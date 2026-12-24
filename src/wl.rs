//! The Wayland side, on one thread: the pill, the clipboard, and a still picture of the screen
//! that hides the moment another window is brought forward to receive text.

use crate::draw::{HEIGHT, Levels, Painter, View, WIDTH};
use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd, poll};
use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;
use wayland_client::backend::ObjectId;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer::{self, WlBuffer}, wl_callback::{self, WlCallback}, wl_compositor::WlCompositor, wl_output::{self, WlOutput}, wl_region::WlRegion, wl_registry::WlRegistry, wl_seat::WlSeat, wl_shm::{self, WlShm}, wl_shm_pool::WlShmPool, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop, event_created_child};
use wayland_protocols::ext::data_control::v1::client::{ext_data_control_device_v1::{self as device, ExtDataControlDeviceV1}, ext_data_control_manager_v1::ExtDataControlManagerV1, ext_data_control_offer_v1::{self as offer, ExtDataControlOfferV1}, ext_data_control_source_v1::{self as source, ExtDataControlSourceV1}};
use wayland_protocols::wp::{fractional_scale::v1::client::{wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1::{self as fraction, WpFractionalScaleV1}}, viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter}};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1}, zwlr_layer_surface_v1::{self as layer, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1}};
use wayland_protocols_wlr::screencopy::v1::client::{zwlr_screencopy_frame_v1::{self as copy, ZwlrScreencopyFrameV1}, zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1};

/// Asks clipboard histories not to keep what is only passing through.
const PRIVATE: &str = "x-kde-passwordManagerHint";

pub type Item = (String, Vec<u8>);

pub enum Cmd {
    Show(View),
    Hide,
    Read(Sender<Vec<(String, OwnedFd)>>),
    Offer(Vec<Item>, Sender<()>),
    /// Puts back an earlier clipboard, unless something new was copied in the meantime.
    Restore(Vec<Item>),
    Freeze(String, Sender<bool>),
    Unfreeze,
}

/// When another program last asked for the text on offer.
#[derive(Default)]
pub struct Asked {
    last: Mutex<Option<Instant>>,
    bell: Condvar,
}

impl Asked {
    fn ring(&self) {
        *self.last.lock().unwrap() = Some(Instant::now());
        self.bell.notify_all();
    }

    pub fn last(&self) -> Option<Instant> {
        *self.last.lock().unwrap()
    }

    pub fn wait_after(&self, moment: Instant, at_most: Duration) -> bool {
        let g = self.last.lock().unwrap();
        let (g, _) = self.bell.wait_timeout_while(g, at_most, |l| l.is_none_or(|l| l < moment)).unwrap();
        g.is_some_and(|l| l >= moment)
    }
}

#[derive(Clone)]
pub struct Screen {
    tx: Sender<Cmd>,
    wake: Arc<OwnedFd>,
    pub asked: Arc<Asked>,
    pub levels: Arc<Mutex<Levels>>,
}

impl Screen {
    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        let _ = rustix::io::write(&*self.wake, &1u64.to_ne_bytes());
    }

    /// Everything on the clipboard that is worth putting back.
    pub fn read_clipboard(&self) -> Vec<Item> {
        let (tx, rx) = channel();
        self.send(Cmd::Read(tx));
        let mut out = Vec::new();
        for (mime, fd) in rx.recv_timeout(Duration::from_millis(500)).unwrap_or_default() {
            let (mut data, mut buf) = (Vec::new(), vec![0u8; 1 << 16]);
            let give_up = Instant::now() + Duration::from_millis(400);
            let whole = loop {
                let left = give_up.saturating_duration_since(Instant::now());
                if left.is_zero() || data.len() > 48 << 20 {
                    break false;
                }
                let wait = rustix::time::Timespec::try_from(left).unwrap();
                if poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&wait)).unwrap_or(0) == 0 {
                    break false;
                }
                match rustix::io::read(&fd, &mut buf) {
                    Ok(0) => break true,
                    Ok(n) => data.extend_from_slice(&buf[..n]),
                    Err(_) => break false,
                }
            };
            if whole && !data.is_empty() {
                out.push((mime, data));
            }
        }
        out
    }

    pub fn offer_text(&self, text: &str) {
        let (tx, rx) = channel();
        let data = text.as_bytes().to_vec();
        let mimes = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"];
        self.send(Cmd::Offer(mimes.iter().map(|m| (m.to_string(), data.clone())).collect(), tx));
        let _ = rx.recv_timeout(Duration::from_secs(1));
    }

    pub fn freeze(&self, output: &str) -> bool {
        let (tx, rx) = channel();
        self.send(Cmd::Freeze(output.into(), tx));
        rx.recv_timeout(Duration::from_millis(400)).unwrap_or(false)
    }
}

struct Buffer {
    map: memmap2::MmapMut,
    buffer: WlBuffer,
    busy: bool,
}

struct Surface {
    surface: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    view: Option<WpViewport>,
    fraction: Option<WpFractionalScaleV1>,
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(f) = &self.fraction {
            f.destroy();
        }
        if let Some(v) = &self.view {
            v.destroy();
        }
        self.layer.destroy();
        self.surface.destroy();
    }
}

struct Pill {
    on: Surface,
    scale: f32,
    configured: bool,
    waiting: bool,
    drawn: Instant,
    stats: Stats,
    buffers: Vec<Buffer>,
    size: (u32, u32),
}

/// How smoothly the pill ran, for the log.
struct Stats {
    began: Instant,
    frames: u32,
    paint: Duration,
    longest_paint: Duration,
    longest_gap: Duration,
}

impl Drop for Stats {
    fn drop(&mut self) {
        let s = self.began.elapsed().as_secs_f32();
        eprintln!(
            "pill: {:.0} frames a second for {s:.1} s; longest gap {} ms; drawing took {:.1} ms, at most {:.1}",
            self.frames as f32 / s,
            self.longest_gap.as_millis(),
            self.paint.as_secs_f32() * 1000.0 / self.frames.max(1) as f32,
            self.longest_paint.as_secs_f32() * 1000.0,
        );
    }
}

struct Freeze {
    frame: ZwlrScreencopyFrameV1,
    output: WlOutput,
    size: (u32, u32),
    buffer: Option<Buffer>,
    on: Option<Surface>,
    reply: Option<Sender<bool>>,
}

struct State {
    qh: QueueHandle<State>,
    compositor: WlCompositor,
    shm: WlShm,
    layers: ZwlrLayerShellV1,
    viewporter: Option<WpViewporter>,
    fractions: Option<WpFractionalScaleManagerV1>,
    copier: Option<ZwlrScreencopyManagerV1>,
    clipboard: Option<(ExtDataControlManagerV1, ExtDataControlDeviceV1)>,
    outputs: Vec<(WlOutput, String)>,
    offers: HashMap<ObjectId, Vec<String>>,
    selection: Option<ExtDataControlOfferV1>,
    mine: Option<(ExtDataControlSourceV1, Arc<Vec<Item>>)>,
    asked: Arc<Asked>,
    levels: Arc<Mutex<Levels>>,
    painter: Painter,
    show: Option<View>,
    pill: Option<Pill>,
    freeze: Option<Freeze>,
}

fn memory(shm: &WlShm, qh: &QueueHandle<State>, w: u32, h: u32, stride: u32, format: wl_shm::Format) -> Option<Buffer> {
    let size = (stride * h) as usize;
    let fd = rustix::fs::memfd_create("sotto", rustix::fs::MemfdFlags::CLOEXEC).ok()?;
    rustix::fs::ftruncate(&fd, size as u64).ok()?;
    let map = unsafe { memmap2::MmapMut::map_mut(&fd).ok()? };
    let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(0, w as i32, h as i32, stride as i32, format, qh, ());
    pool.destroy();
    Some(Buffer { map, buffer, busy: false })
}

impl State {
    fn surface(&self, output: Option<&WlOutput>, name: &str) -> Surface {
        let surface = self.compositor.create_surface(&self.qh, ());
        let region = self.compositor.create_region(&self.qh, ());
        surface.set_input_region(Some(&region));
        region.destroy();
        let layer = self.layers.get_layer_surface(&surface, output, Layer::Overlay, name.into(), &self.qh, ());
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_exclusive_zone(-1);
        let view = self.viewporter.as_ref().map(|v| v.get_viewport(&surface, &self.qh, ()));
        Surface { surface, layer, view, fraction: None }
    }

    fn handle(&mut self, c: Cmd) {
        match c {
            Cmd::Show(v) => {
                if self.pill.is_none() {
                    self.painter.reset();
                    let mut on = self.surface(None, "sotto");
                    on.layer.set_size(WIDTH, HEIGHT);
                    on.layer.set_anchor(Anchor::Bottom);
                    on.layer.set_margin(0, 0, 8, 0);
                    on.fraction = self.fractions.as_ref().map(|f| f.get_fractional_scale(&on.surface, &self.qh, ()));
                    on.surface.commit();
                    self.pill = Some(Pill { on, scale: 1.0, configured: false, waiting: false, drawn: Instant::now(), stats: Stats { began: Instant::now(), frames: 0, paint: Duration::ZERO, longest_paint: Duration::ZERO, longest_gap: Duration::ZERO }, buffers: vec![], size: (0, 0) });
                }
                self.show = Some(v);
            }
            Cmd::Hide => self.show = None,
            Cmd::Read(reply) => {
                let _ = reply.send(self.read());
            }
            Cmd::Offer(items, reply) => {
                self.offer(items);
                let _ = reply.send(());
            }
            Cmd::Restore(items) => {
                if self.mine.is_some() {
                    if items.is_empty() {
                        if let Some((_, d)) = &self.clipboard {
                            d.set_selection(None);
                        }
                    } else {
                        self.offer(items);
                    }
                }
            }
            Cmd::Freeze(name, reply) => {
                let output = self.outputs.iter().find(|(_, n)| *n == name).map(|(o, _)| o.clone());
                match (&self.copier, output) {
                    (Some(c), Some(output)) => {
                        let frame = c.capture_output(0, &output, &self.qh, ());
                        self.freeze = Some(Freeze { frame, output, size: (0, 0), buffer: None, on: None, reply: Some(reply) });
                    }
                    _ => {
                        let _ = reply.send(false);
                    }
                }
            }
            Cmd::Unfreeze => {
                if let Some(f) = self.freeze.take() {
                    f.frame.destroy();
                    if let Some(b) = &f.buffer {
                        b.buffer.destroy();
                    }
                }
            }
        }
    }

    fn read(&mut self) -> Vec<(String, OwnedFd)> {
        let Some(o) = &self.selection else { return vec![] };
        let has = self.offers.get(&o.id()).cloned().unwrap_or_default();
        let plain = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].iter().find(|m| has.iter().any(|h| h == *m)).map(|m| m.to_string());
        let rich = has.iter().filter(|m| ["text/html", "text/uri-list", "image/png", "image/jpeg", "x-special/gnome-copied-files"].contains(&m.as_str())).cloned();
        let mut out = Vec::new();
        for m in plain.into_iter().chain(rich) {
            if let Ok((r, w)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC) {
                o.receive(m.clone(), w.as_fd());
                out.push((m, r));
            }
        }
        out
    }

    fn offer(&mut self, mut items: Vec<Item>) {
        let Some((manager, device)) = &self.clipboard else { return };
        if let Some((m, d)) = items.iter().find(|(m, _)| m.starts_with("text/plain")).cloned()
            && items.len() < 5
        {
            for other in ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"].iter().filter(|o| **o != m) {
                items.push((other.to_string(), d.clone()));
            }
        }
        let s = manager.create_data_source(&self.qh, ());
        for (m, _) in &items {
            s.offer(m.clone());
        }
        s.offer(PRIVATE.into());
        device.set_selection(Some(&s));
        self.mine = Some((s, Arc::new(items)));
    }

    fn draw(&mut self) {
        if let Some(v) = &self.show
            && v.lifetime().is_some_and(|l| v.since.elapsed() >= l)
        {
            self.show = None;
        }
        let Some(v) = &self.show else {
            if let Some(p) = self.pill.take() {
                p.buffers.iter().for_each(|b| b.buffer.destroy());
            }
            return;
        };
        let Some(p) = &mut self.pill else { return };
        // The compositor says when it wants the next frame, so the pill runs at the screen's own rate.
        if !p.configured || p.waiting {
            return;
        }
        let size = ((WIDTH as f32 * p.scale).round() as u32, (HEIGHT as f32 * p.scale).round() as u32);
        if p.size != size {
            p.buffers.drain(..).for_each(|b| b.buffer.destroy());
            p.size = size;
        }
        if !p.buffers.iter().any(|b| !b.busy) && p.buffers.len() < 3 {
            p.buffers.extend(memory(&self.shm, &self.qh, size.0, size.1, size.0 * 4, wl_shm::Format::Argb8888));
        }
        let Some(b) = p.buffers.iter_mut().find(|b| !b.busy) else { return };
        let begin = Instant::now();
        let Some(mut pix) = Pixmap::new(size.0, size.1) else { return };
        let levels = self.levels.lock().unwrap().clone();
        self.painter.paint(&mut pix, p.scale, v, &levels);
        for (d, s) in b.map.chunks_exact_mut(4).zip(pix.data().chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
        }
        if let Some(view) = &p.on.view {
            view.set_destination(WIDTH as i32, HEIGHT as i32);
        }
        p.on.surface.attach(Some(&b.buffer), 0, 0);
        p.on.surface.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        p.on.surface.frame(&self.qh, Frame::Pill);
        p.on.surface.commit();
        b.busy = true;
        p.waiting = true;
        if p.stats.frames > 0 {
            p.stats.longest_gap = p.stats.longest_gap.max(p.drawn.elapsed());
        }
        p.drawn = Instant::now();
        p.stats.frames += 1;
        p.stats.paint += begin.elapsed();
        p.stats.longest_paint = p.stats.longest_paint.max(begin.elapsed());
    }

    fn frozen(&mut self, ok: bool) {
        if let Some(r) = self.freeze.as_mut().and_then(|f| f.reply.take()) {
            let _ = r.send(ok);
        }
    }
}

#[derive(Clone, Copy)]
enum Frame {
    Pill,
    Freeze,
}

pub fn start() -> Result<Screen, String> {
    let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    let need = |n: &str| format!("the compositor has no {n}");
    let asked = Arc::new(Asked::default());
    let levels = Arc::new(Mutex::new(Levels::default()));
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(|_| need("seat"))?;
    let clipboard = globals.bind::<ExtDataControlManagerV1, _, _>(&qh, 1..=1, ()).ok().map(|m| {
        let d = m.get_data_device(&seat, &qh, ());
        (m, d)
    });
    if clipboard.is_none() {
        return Err(need("ext-data-control"));
    }
    let outputs = globals.contents().with_list(|l| {
        l.iter().filter(|g| g.interface == "wl_output").map(|g| (globals.registry().bind::<WlOutput, _, _>(g.name, g.version.min(4), &qh, ()), String::new())).collect()
    });
    let mut state = State {
        compositor: globals.bind(&qh, 4..=6, ()).map_err(|_| need("compositor"))?,
        shm: globals.bind(&qh, 1..=1, ()).map_err(|_| need("shared memory"))?,
        layers: globals.bind(&qh, 1..=4, ()).map_err(|_| need("layer shell"))?,
        viewporter: globals.bind(&qh, 1..=1, ()).ok(),
        fractions: globals.bind(&qh, 1..=1, ()).ok(),
        copier: globals.bind(&qh, 1..=3, ()).ok(),
        clipboard,
        outputs,
        offers: HashMap::new(),
        selection: None,
        mine: None,
        asked: asked.clone(),
        levels: levels.clone(),
        painter: Painter::new(),
        show: None,
        pill: None,
        freeze: None,
        qh,
    };
    queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
    let wake = Arc::new(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map_err(|e| e.to_string())?);
    let (tx, rx) = channel();
    let screen = Screen { tx, wake: wake.clone(), asked, levels };
    std::thread::spawn(move || {
        if let Err(e) = run(&conn, &mut queue, &mut state, &rx, &wake) {
            eprintln!("lost the screen: {e}");
        }
        // Without a compositor there is nothing to dictate into; systemd starts it again.
        std::process::exit(1);
    });
    Ok(screen)
}

fn run(conn: &Connection, queue: &mut wayland_client::EventQueue<State>, state: &mut State, rx: &Receiver<Cmd>, wake: &OwnedFd) -> Result<(), String> {
    loop {
        queue.dispatch_pending(state).map_err(|e| e.to_string())?;
        while let Ok(c) = rx.try_recv() {
            state.handle(c);
        }
        state.draw();
        let _ = conn.flush();
        let Some(guard) = queue.prepare_read() else { continue };
        // Only when every buffer is still in use does a frame have to wait without being told.
        let nap = state.pill.as_ref().filter(|p| p.configured && !p.waiting).map(|_| rustix::time::Timespec { tv_sec: 0, tv_nsec: 2_000_000 });
        let ready = {
            let fd = guard.connection_fd();
            let mut fds = [PollFd::new(&fd, PollFlags::IN), PollFd::new(wake, PollFlags::IN)];
            let _ = poll(&mut fds, nap.as_ref());
            !fds[0].revents().is_empty()
        };
        let _ = rustix::io::read(wake, &mut [0u8; 8]);
        if ready {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WpViewport);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpFractionalScaleManagerV1);
delegate_noop!(State: ignore ZwlrLayerShellV1);
delegate_noop!(State: ignore ZwlrScreencopyManagerV1);
delegate_noop!(State: ignore ExtDataControlManagerV1);

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(s: &mut Self, r: &WlRegistry, e: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, qh: &QueueHandle<Self>) {
        use wayland_client::protocol::wl_registry::Event;
        if let Event::Global { name, interface, version } = e
            && interface == "wl_output"
        {
            s.outputs.push((r.bind(name, version.min(4), qh, ()), String::new()));
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(s: &mut Self, o: &WlOutput, e: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Name { name } = e
            && let Some(x) = s.outputs.iter_mut().find(|(x, _)| x == o)
        {
            x.1 = name;
        }
    }
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(s: &mut Self, b: &WlBuffer, e: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_buffer::Event::Release = e
            && let Some(x) = s.pill.iter_mut().flat_map(|p| &mut p.buffers).find(|x| x.buffer == *b)
        {
            x.busy = false;
        }
    }
}

impl Dispatch<WlCallback, Frame> for State {
    fn event(s: &mut Self, _: &WlCallback, e: wl_callback::Event, which: &Frame, _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = e {
            match which {
                Frame::Pill => {
                    if let Some(p) = &mut s.pill {
                        p.waiting = false;
                    }
                }
                Frame::Freeze => s.frozen(true),
            }
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for State {
    fn event(s: &mut Self, _: &WpFractionalScaleV1, e: fraction::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let fraction::Event::PreferredScale { scale } = e
            && let Some(p) = &mut s.pill
        {
            p.scale = scale as f32 / 120.0;
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(s: &mut Self, l: &ZwlrLayerSurfaceV1, e: layer::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        match e {
            layer::Event::Configure { serial, width, height } => {
                l.ack_configure(serial);
                if let Some(p) = s.pill.as_mut().filter(|p| p.on.layer == *l) {
                    p.configured = true;
                } else if let Some(f) = &s.freeze
                    && let (Some(on), Some(b)) = (&f.on, &f.buffer)
                    && on.layer == *l
                {
                    if let Some(v) = &on.view {
                        v.set_destination(width as i32, height as i32);
                    }
                    on.surface.attach(Some(&b.buffer), 0, 0);
                    on.surface.damage_buffer(0, 0, f.size.0 as i32, f.size.1 as i32);
                    on.surface.frame(qh, Frame::Freeze);
                    on.surface.commit();
                }
            }
            layer::Event::Closed => {
                if s.pill.as_ref().is_some_and(|p| p.on.layer == *l) {
                    s.pill = None;
                    // The screen it was on is gone; show it again on another one.
                    if let Some(v) = s.show.take() {
                        s.handle(Cmd::Show(v));
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(s: &mut Self, frame: &ZwlrScreencopyFrameV1, e: copy::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        let Some(f) = s.freeze.as_mut().filter(|f| f.frame == *frame) else { return };
        match e {
            copy::Event::Buffer { format: WEnum::Value(format), width, height, stride } if f.buffer.is_none() => {
                f.size = (width, height);
                f.buffer = memory(&s.shm, qh, width, height, stride, format);
                if let Some(b) = &f.buffer {
                    frame.copy(&b.buffer);
                }
            }
            copy::Event::Ready { .. } => {
                let output = f.output.clone();
                let on = s.surface(Some(&output), "sotto-still");
                on.layer.set_anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right);
                on.surface.commit();
                s.freeze.as_mut().unwrap().on = Some(on);
            }
            copy::Event::Failed => s.frozen(false),
            _ => {}
        }
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for State {
    fn event(s: &mut Self, _: &ExtDataControlDeviceV1, e: device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            device::Event::DataOffer { id } => {
                s.offers.insert(id.id(), vec![]);
            }
            device::Event::Selection { id } => {
                if let Some(old) = std::mem::replace(&mut s.selection, id) {
                    s.offers.remove(&old.id());
                    old.destroy();
                }
            }
            device::Event::PrimarySelection { id: Some(o) } => {
                s.offers.remove(&o.id());
                o.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(State, ExtDataControlDeviceV1, [
        device::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for State {
    fn event(s: &mut Self, o: &ExtDataControlOfferV1, e: offer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let offer::Event::Offer { mime_type } = e {
            s.offers.entry(o.id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for State {
    fn event(s: &mut Self, src: &ExtDataControlSourceV1, e: source::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match e {
            source::Event::Send { mime_type, fd } => {
                if mime_type == PRIVATE {
                    let _ = std::fs::File::from(fd).write_all(b"secret");
                    return;
                }
                if let Some((_, items)) = s.mine.as_ref().filter(|m| m.0 == *src) {
                    let items = items.clone();
                    std::thread::spawn(move || {
                        if let Some((_, d)) = items.iter().find(|i| i.0 == mime_type) {
                            let _ = std::fs::File::from(fd).write_all(d);
                        }
                    });
                    s.asked.ring();
                }
            }
            source::Event::Cancelled => {
                if s.mine.as_ref().is_some_and(|m| m.0 == *src) {
                    s.mine = None;
                }
                src.destroy();
            }
            _ => {}
        }
    }
}
