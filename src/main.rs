mod app;
mod audio;
mod deliver;
mod difflib;
mod draw;
mod engine;
mod history;
mod hypr;
mod relay;
mod text;
mod theme;
mod wl;

use app::{Apps, Press, Said, State};
use draw::{Kind, View};
use engine::{Done, Job};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

const HELP: &str = "\
sotto toggle        start dictating, or stop and paste
sotto send          start dictating, or stop, paste and press Enter
sotto send-done     the same, and a program that joined puts away what was answered; there it starts none
sotto start, stop   for a key that is held while talking
sotto cancel        stop and throw the recording away
sotto history       pick an earlier dictation and paste it where you are
sotto last          print the latest dictation
sotto status        what Sotto is doing
sotto file X.wav    transcribe a 16 kHz mono WAV and print the text
sotto daemon        run in the background (the systemd service does this)";

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from)
}

pub fn data_dir() -> PathBuf {
    let d = std::env::var_os("SOTTO_DATA").map_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/sotto"), PathBuf::from);
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    d
}

fn socket() -> PathBuf {
    std::env::var_os("SOTTO_SOCKET").map_or_else(|| runtime_dir().join("sotto.sock"), PathBuf::from)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["daemon"] => daemon(),
        ["toggle" | "send" | "send-done" | "start" | "stop" | "cancel" | "status"] => ask(&args[0]).map(|a| println!("{a}")),
        ["history"] => pick(),
        ["last"] => {
            if let Some(e) = history::list().first() {
                println!("{}", e.text);
            }
            Ok(())
        }
        ["file", path] => file(path),
        _ => {
            println!("{HELP}");
            Ok(())
        }
    };
    if let Err(e) = r {
        eprintln!("sotto: {e}");
        std::process::exit(1);
    }
}

fn ask(what: &str) -> Result<String, String> {
    let mut s = UnixStream::connect(socket()).map_err(|_| "Sotto isn't running (systemctl --user start sotto)".to_string())?;
    writeln!(s, "{what}").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line.trim_end().to_string())
}

/// Shows recent dictations in the Omarchy menu and pastes the chosen one.
fn pick() -> Result<(), String> {
    let all = history::list();
    let recent: Vec<_> = all.iter().filter(|e| !e.text.is_empty()).take(60).collect();
    if recent.is_empty() {
        let _ = std::process::Command::new("notify-send").args(["-a", "Sotto", "No dictations yet"]).status();
        return Ok(());
    }
    let ids: Vec<String> = recent.iter().map(|e| (e.id / 1000).to_string()).collect();
    let when = std::process::Command::new("date").arg("+%a %H:%M:%S").args(["-f", "-"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().and_then(|mut c| {
        c.stdin.take().unwrap().write_all(ids.iter().map(|i| format!("@{i}\n")).collect::<String>().as_bytes())?;
        c.wait_with_output()
    });
    let when = when.map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let rows: Vec<String> = recent
        .iter()
        .zip(when.lines())
        .map(|(e, t)| {
            let flat = e.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let short: String = flat.chars().take(90).collect();
            let more = if flat.chars().count() > 90 { "…" } else { "" };
            let arrived = matches!(e.outcome.as_str(), "pasted" | "sent");
            let outcome = if e.outcome.is_empty() { "not pasted" } else { &e.outcome };
            let place = if e.app.is_empty() { String::new() } else { format!(" · {}", e.app) };
            format!("{}\t{short}{more}\t{t}{place} · {outcome}", if arrived { "󰄬" } else { "󰀦" })
        })
        .collect();
    let out = std::process::Command::new("omarchy-menu-select").arg("Dictations").args(&rows).args(["--", "--width", "760"]).output().map_err(|e| e.to_string())?;
    let chosen = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match rows.iter().position(|r| !chosen.is_empty() && r.split_once('\t').is_some_and(|r| r.1 == chosen)) {
        Some(i) => ask(&format!("paste {}", recent[i].id)).map(|_| ()),
        None => Ok(()),
    }
}

fn file(path: &str) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let pcm = audio::samples(bytes.get(44..).ok_or("not a WAV file")?);
    let (mut vad, mut win, mut e) = (audio::Vad::new()?, audio::Windows::default(), engine::Engine::new());
    e.verbose = true;
    e.load()?;
    for b in pcm.chunks_exact(audio::BLOCK) {
        let speech = vad.speech(b)?;
        if let Some(w) = win.feed(b, speech) {
            e.run(Job::Window(0, w));
        }
    }
    let t = Instant::now();
    let d = e.run(Job::Finish(0, win.finish())).unwrap();
    eprintln!("{:.0} s of audio; {:.2} s after the end", win.seconds(), t.elapsed().as_secs_f32());
    println!("{}", d.text);
    d.error.map_or(Ok(()), Err)
}

enum Event {
    Ask(String, UnixStream),
    /// A program that takes dictations itself, by the number it gets here.
    Joined(u64, app::Join, UnixStream),
    Said(u64, Said),
    Left(u64),
    /// The first sound arrived.
    Hearing(u64),
    Deaf(u64, bool),
    Recorded { id: u64, seconds: f32, speech: bool, error: Option<String> },
    Text(Done),
    Waiting(u64),
    Delivered(u64, Result<hypr::Window, deliver::Missed>),
    Focus(String),
    /// The program it was offered to has had its time to answer.
    Offered,
}

/// How long the pill waits for the program a dictation is offered to, which answers in some ms.
/// Longer than that without a sign would look as if the key had not worked.
const OFFER: Duration = Duration::from_millis(300);

const GO: u8 = 0;
const STOP: u8 = 1;
const CANCEL: u8 = 2;

struct Dictation {
    /// Started by a key that is held down, so letting go of it ends the recording.
    held: bool,
    target: Option<hypr::Window>,
    press: Press,
    control: Arc<AtomicU8>,
    started: Instant,
    stopped: Option<Instant>,
    seconds: f32,
    text: String,
    /// The program it was started in, while that is there.
    app: Option<u64>,
    /// That program has a place for it, so it is never pasted.
    placed: bool,
    /// And the place is on the screen.
    shown: bool,
}

struct Parcel {
    id: u64,
    target: Option<hypr::Window>,
    text: String,
    press: Press,
}

struct Daemon {
    tx: Sender<Event>,
    jobs: Sender<Job>,
    parcels: Sender<Parcel>,
    screen: wl::Screen,
    cancelled: Arc<Mutex<Vec<u64>>>,
    vad: Arc<Mutex<audio::Vad>>,
    meter: Arc<Mutex<audio::Meter>>,
    all: HashMap<u64, Dictation>,
    recording: Option<u64>,
    view: Option<(u64, View)>,
    focus: String,
    apps: Apps,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn backup(id: u64) -> PathBuf {
    data_dir().join(format!("recording-{id}.s16"))
}

fn daemon() -> Result<(), String> {
    let path = socket();
    if UnixStream::connect(&path).is_ok() {
        return Err("already running".into());
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let screen = wl::start()?;
    let vad = Arc::new(Mutex::new(audio::Vad::new()?));
    let (tx, rx) = channel();

    let t = tx.clone();
    std::thread::spawn(move || {
        let joined = Arc::new(AtomicU64::new(0));
        for s in listener.incoming().flatten() {
            let (t, joined) = (t.clone(), joined.clone());
            std::thread::spawn(move || {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut line = String::new();
                let mut lines = BufReader::new(&s);
                if lines.read_line(&mut line).is_err() {
                    return;
                }
                let join = line.strip_prefix("join ").and_then(|j| serde_json::from_str::<app::Join>(j).ok());
                match (join, s.try_clone()) {
                    (Some(join), Ok(out)) => {
                        let id = joined.fetch_add(1, SeqCst);
                        let _ = s.set_read_timeout(None);
                        let _ = t.send(Event::Joined(id, join, out));
                        for said in lines.lines().map_while(Result::ok).filter_map(|l| app::said(&l)) {
                            let _ = t.send(Event::Said(id, said));
                        }
                        let _ = t.send(Event::Left(id));
                    }
                    _ => drop(t.send(Event::Ask(line.trim().to_string(), s))),
                }
            });
        }
    });

    let (jobs, work) = channel();
    let cancelled = Arc::new(Mutex::new(Vec::new()));
    let (c, t) = (cancelled.clone(), tx.clone());
    engine::spawn(work, move |id| c.lock().unwrap().contains(&id), move |d| drop(t.send(Event::Text(d))));

    let (parcels, post) = channel::<Parcel>();
    let (t, s) = (tx.clone(), screen.clone());
    std::thread::spawn(move || {
        for p in post {
            let r = deliver::deliver(&s, p.target.as_ref(), &p.text, p.press, || drop(t.send(Event::Waiting(p.id))));
            let _ = t.send(Event::Delivered(p.id, r));
        }
    });

    let t = tx.clone();
    std::thread::spawn(move || {
        loop {
            hypr::follow_focus(|a| drop(t.send(Event::Focus(a))));
            std::thread::sleep(Duration::from_secs(1));
        }
    });

    std::thread::spawn(|| match relay::prepare() {
        Ok(()) => eprintln!("relay: ready"),
        Err(e) => eprintln!("relay: {e}; switching windows instead"),
    });

    let mut d = Daemon { tx, jobs, parcels, screen, cancelled, vad, meter: Arc::default(), all: HashMap::new(), recording: None, view: None, focus: String::new(), apps: Apps::default() };
    d.recover();
    println!("ready");
    for e in rx {
        d.event(e);
    }
    Ok(())
}

impl Daemon {
    fn event(&mut self, e: Event) {
        match e {
            Event::Ask(what, mut s) => {
                let answer = self.command(&what);
                let _ = writeln!(s, "{answer}");
            }
            Event::Joined(app, join, out) => self.joined(app, join, out),
            Event::Said(app, said) => self.said(app, said),
            Event::Left(app) => {
                self.apps.leave(app);
                let left: Vec<u64> = self.all.iter().filter(|(_, d)| d.app == Some(app)).map(|(id, _)| *id).collect();
                self.all.values_mut().filter(|d| d.app == Some(app)).for_each(|d| d.app = None);
                self.leave_in_history();
                self.show_again();
                // Nobody else says now that one is still being written.
                let written = left.into_iter().filter(|id| self.recording != Some(*id) && self.all.get(id).is_some_and(|d| d.placed)).max();
                if let Some(id) = written {
                    self.show(id, Kind::Finishing);
                }
            }
            Event::Hearing(id) => {
                if self.recording == Some(id) {
                    self.show(id, Kind::Listening);
                }
            }
            Event::Deaf(id, deaf) => {
                if self.recording == Some(id) {
                    self.show(id, if deaf { Kind::Deaf } else { Kind::Listening });
                }
            }
            Event::Recorded { id, seconds, speech, error } => self.recorded(id, seconds, speech, error),
            Event::Text(d) => self.text(d),
            Event::Waiting(id) => self.show(id, Kind::Waiting),
            Event::Delivered(id, r) => self.delivered(id, r),
            Event::Offered => self.show_again(),
            Event::Focus(a) => {
                self.focus = a;
                self.show_again();
            }
        }
    }

    fn command(&mut self, what: &str) -> String {
        match what {
            "send-done" if self.recording.is_none() && self.pressed(Press::EnterDone) => "pressed".into(),
            "toggle" | "send" | "send-done" => match self.recording {
                None => self.start(false),
                Some(id) => {
                    self.stop(id, match what {
                        "send" => Press::Enter,
                        "send-done" => Press::EnterDone,
                        _ => Press::Nothing,
                    });
                    "finishing".into()
                }
            },
            "start" => match self.recording {
                None => self.start(true),
                Some(_) => "recording".into(),
            },
            "stop" => match self.recording.filter(|id| self.all.get(id).is_some_and(|d| d.held)) {
                Some(id) => {
                    self.stop(id, Press::Nothing);
                    "finishing".into()
                }
                None => "not recording".into(),
            },
            "cancel" => match self.recording.take() {
                Some(id) => {
                    self.cancelled.lock().unwrap().push(id);
                    if let Some(d) = self.all.get(&id) {
                        d.control.store(CANCEL, SeqCst);
                    }
                    self.tell(id, &State::Gone);
                    self.hide(id);
                    "cancelled".into()
                }
                None => "nothing to cancel".into(),
            },
            "status" => match (self.recording, self.all.len()) {
                (Some(_), _) => "recording".into(),
                (None, 0) => "idle".into(),
                _ => "finishing".into(),
            },
            _ => match what.strip_prefix("paste ").and_then(|id| id.parse::<u64>().ok()) {
                Some(id) => {
                    let Some(e) = history::list().into_iter().find(|e| e.id == id) else { return "no such dictation".into() };
                    // The menu needs a moment to close and give the focus back.
                    let (parcels, text) = (self.parcels.clone(), e.text);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(250));
                        let _ = parcels.send(Parcel { id: 0, target: None, text, press: Press::Nothing });
                    });
                    "pasting".into()
                }
                None => "unknown command".into(),
            },
        }
    }

    fn start(&mut self, held: bool) -> String {
        let id = now_ms();
        let target = hypr::active();
        self.focus = target.as_ref().map(|w| w.address.clone()).unwrap_or_default();
        let app = target.as_ref().and_then(|w| self.apps.in_window(w.pid));
        let control = Arc::new(AtomicU8::new(GO));
        self.all.insert(id, Dictation { held, target, press: Press::Nothing, control: control.clone(), started: Instant::now(), stopped: None, seconds: 0.0, text: String::new(), app, placed: false, shown: true });
        self.recording = Some(id);
        self.tell(id, &State::Recording);
        *self.screen.levels.lock().unwrap() = draw::Levels::default();
        self.show(id, Kind::Starting);
        if app.is_some() {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                std::thread::sleep(OFFER);
                tx.send(Event::Offered)
            });
        }
        let _ = self.jobs.send(Job::Wake);
        let meter = self.meter.clone();
        let (tx, jobs, vad, levels) = (self.tx.clone(), self.jobs.clone(), self.vad.clone(), self.screen.levels.clone());
        std::thread::spawn(move || {
            let mut vad = vad.lock().unwrap();
            let (mut win, mut meter) = (audio::Windows::default(), meter.lock().unwrap());
            meter.begin();
            let (mut first, mut silent, mut deaf) = (true, 0, false);
            let step = || match control.load(SeqCst) {
                GO => audio::Step::Go,
                STOP => audio::Step::Stop,
                _ => audio::Step::Cancel,
            };
            let r = audio::record(&backup(id), step, |b| {
                if std::mem::take(&mut first) {
                    let _ = tx.send(Event::Hearing(id));
                }
                let speech = vad.speech(b).unwrap_or(true);
                let level = meter.level(b, speech);
                levels.lock().unwrap().push(level);
                // A muted or dead microphone gives digital silence, which a quiet room never does.
                silent = if b.iter().all(|s| s.unsigned_abs() < 4) { silent + 1 } else { 0 };
                if (silent > 60) != deaf {
                    deaf = !deaf;
                    let _ = tx.send(Event::Deaf(id, deaf));
                }
                if let Some(w) = win.feed(b, speech) {
                    let _ = jobs.send(Job::Window(id, w));
                }
            });
            eprintln!("recorded {:.0} s; room {:.0} dB, voice {:.0} dB", win.seconds(), meter.room, meter.voice);
            let (seconds, speech) = (win.seconds(), win.heard_speech());
            if control.load(SeqCst) == CANCEL {
                let _ = jobs.send(Job::Drop(id));
            } else {
                let _ = jobs.send(Job::Finish(id, win.finish()));
            }
            let _ = tx.send(Event::Recorded { id, seconds, speech, error: r.err() });
        });
        "recording".into()
    }

    fn stop(&mut self, id: u64, press: Press) {
        self.recording = None;
        if let Some(d) = self.all.get_mut(&id) {
            d.press = press;
            d.stopped = Some(Instant::now());
            d.control.store(STOP, SeqCst);
        }
        self.finishing(id);
    }

    /// The recording is over. Where a program has a place for it, that place says so.
    fn finishing(&mut self, id: u64) {
        let Some(d) = self.all.get(&id) else { return };
        let (press, there) = (d.press, d.placed && d.app.is_some());
        self.tell(id, &State::Writing(press));
        if there { self.hide(id) } else { self.show(id, Kind::Finishing) }
    }

    // ---- Programs that join ----

    fn tell(&mut self, id: u64, state: &State) -> bool {
        let app = self.all.get(&id).and_then(|d| d.app);
        self.apps.tell(app, id, state)
    }

    /// Gives a key to the program in the window in front. False: there is none.
    fn pressed(&mut self, press: Press) -> bool {
        let app = hypr::active().and_then(|w| self.apps.in_window(w.pid));
        self.apps.tell(app, 0, &State::Pressed(press))
    }

    /// Says how each dictation stands that the program still waits for.
    fn joined(&mut self, app: u64, join: app::Join, out: UnixStream) {
        self.apps.join(app, join.pid, out);
        let history = if join.wants.is_empty() { Vec::new() } else { history::list() };
        for id in join.wants {
            let state = match self.all.get_mut(&id) {
                Some(d) => {
                    (d.app, d.placed, d.shown) = (Some(app), true, true);
                    match () {
                        _ if self.recording == Some(id) => State::Recording,
                        _ if !d.text.is_empty() => State::Text(d.text.clone()),
                        _ => State::Writing(d.press),
                    }
                }
                None if backup(id).exists() => State::Failed("it could not be transcribed".into()),
                None => match history.iter().find(|e| e.id == id && !e.text.is_empty()) {
                    Some(e) => {
                        // Until it is taken.
                        self.all.insert(id, Dictation { text: e.text.clone(), app: Some(app), ..Dictation::kept(e.seconds) });
                        State::Text(e.text.clone())
                    }
                    None => State::Nothing("Sotto no longer has it".into()),
                },
            };
            self.apps.tell(Some(app), id, &state);
            if self.recording != Some(id) {
                self.hide(id);
            }
        }
        self.show_again();
    }

    fn said(&mut self, app: u64, said: Said) {
        let its = |id: &u64| self.all.get(id).is_some_and(|d| d.app == Some(app));
        match said {
            Said::Placed(id) if its(&id) => self.all.get_mut(&id).unwrap().placed = true,
            Said::Taken(id) if its(&id) => {
                let d = self.all.remove(&id).unwrap();
                history::outcome(id, if d.press != Press::Nothing { "sent" } else { "pasted" });
            }
            // One still being spoken or written goes to the history when it is ready.
            Said::Dropped(id) if its(&id) => {
                if self.all[&id].text.is_empty() {
                    self.all.get_mut(&id).unwrap().app = None;
                } else {
                    self.all.remove(&id);
                    history::outcome(id, "not pasted");
                }
            }
            Said::Stop(id) if its(&id) && self.recording == Some(id) => self.stop(id, Press::Nothing),
            Said::Again(id) if !self.all.contains_key(&id) && backup(id).exists() => {
                self.all.insert(id, Dictation { app: Some(app), ..Dictation::kept(0.0) });
                self.tell(id, &State::Writing(Press::Nothing));
                self.replay(id);
            }
            Said::Shown(id) if its(&id) => self.all.get_mut(&id).unwrap().shown = true,
            Said::Hidden(id) if its(&id) => self.all.get_mut(&id).unwrap().shown = false,
            _ => {}
        }
        self.show_again();
    }

    /// Texts nobody is there to take: a program that joins again finds them in the history.
    fn leave_in_history(&mut self) {
        let left: Vec<u64> = self.all.iter().filter(|(_, d)| d.placed && d.app.is_none() && !d.text.is_empty()).map(|(id, _)| *id).collect();
        for id in left {
            self.all.remove(&id);
            history::outcome(id, "not pasted");
        }
    }

    /// The end of a dictation that a program has a place for.
    fn text_to_app(&mut self, id: u64, state: &State) {
        let there = self.tell(id, state);
        if !matches!(state, State::Text(_)) {
            self.all.remove(&id);
        }
        if there {
            return;
        }
        if let Some(d) = self.all.get_mut(&id) {
            d.app = None;
        }
        self.leave_in_history();
        match state {
            State::Text(_) => self.show(id, Kind::Problem("Its place is gone – it's in the history".into())),
            State::Failed(_) => self.show(id, Kind::Problem("Transcribing failed – the recording is kept".into())),
            _ => {}
        }
    }

    fn recorded(&mut self, id: u64, seconds: f32, speech: bool, error: Option<String>) {
        let cancelled = self.cancelled.lock().unwrap().contains(&id);
        let Some(d) = self.all.get_mut(&id) else { return };
        d.seconds = seconds;
        if cancelled {
            self.all.remove(&id);
            let _ = std::fs::remove_file(backup(id));
            return;
        }
        if let Some(e) = error {
            eprintln!("{e}");
            // What was said until then is still finished and delivered.
            let cut = self.recording == Some(id);
            if cut {
                d.stopped = Some(Instant::now());
                self.recording = None;
            }
            if !speech {
                let words = "The microphone didn't start";
                self.tell(id, &State::Nothing(words.into()));
                self.all.remove(&id);
                let _ = std::fs::remove_file(backup(id));
                self.show(id, Kind::Problem(words.into()));
            } else if cut && self.all[&id].placed {
                self.finishing(id);
            }
        }
    }

    fn text(&mut self, done: Done) {
        let id = done.id;
        let Some(d) = self.all.get_mut(&id) else { return };
        let wait = d.stopped.map_or(0.0, |s| s.elapsed().as_secs_f32());
        let app = d.target.as_ref().map(|w| w.name()).unwrap_or_default();
        let failed = done.error.is_some();
        let tapped = d.seconds < 1.0;
        let placed = d.placed;
        // Half a text is not given to a program: it may send it on by itself.
        if !failed || !placed {
            d.text = done.text.clone();
        }
        if done.text.is_empty() {
            if placed {
                let state = match &done.error {
                    Some(e) => {
                        eprintln!("{e}; the recording is kept in {}", backup(id).display());
                        State::Failed("it could not be transcribed".into())
                    }
                    None => {
                        let _ = std::fs::remove_file(backup(id));
                        if tapped { State::Gone } else { State::Nothing("nothing was heard".into()) }
                    }
                };
                self.text_to_app(id, &state);
                return;
            }
            self.tell(id, &State::Gone);
            self.all.remove(&id);
            if let Some(e) = done.error {
                eprintln!("{e}; the recording is kept in {}", backup(id).display());
                self.show(id, Kind::Problem("Transcribing failed – the recording is kept".into()));
            } else {
                let _ = std::fs::remove_file(backup(id));
                // A key brushed by accident isn't worth a message.
                if tapped {
                    self.hide(id);
                } else {
                    self.show(id, Kind::Problem("Heard nothing".into()));
                }
            }
            return;
        }
        history::add(&history::Entry { id, seconds: d.seconds, wait, app, text: done.text.clone(), heard: done.heard, outcome: String::new() });
        if failed {
            eprintln!("part of dictation {id} could not be transcribed; the recording is kept in {}", backup(id).display());
        } else {
            let _ = std::fs::remove_file(backup(id));
        }
        if placed {
            let state = if failed { State::Failed("a part of it could not be transcribed".into()) } else { State::Text(done.text) };
            self.text_to_app(id, &state);
            return;
        }
        // A program that never answered gets it as any window does, and must not keep a place.
        self.apps.tell(d.app.take(), id, &State::Gone);
        let parcel = Parcel { id, target: d.target.clone(), text: done.text, press: d.press };
        let _ = self.parcels.send(parcel);
    }

    fn delivered(&mut self, id: u64, r: Result<hypr::Window, deliver::Missed>) {
        let d = self.all.remove(&id);
        let enter = d.as_ref().is_some_and(|d| d.press != Press::Nothing);
        let away = |w: &hypr::Window| w.address != self.focus;
        let (outcome, kind) = match &r {
            Ok(w) => {
                let word = if enter { "Sent" } else { "Pasted" };
                let to = if enter { "to" } else { "into" };
                let place = if away(w) { format!(" {to} {}", w.name()) } else { String::new() };
                (word.to_lowercase(), Kind::Done(word.to_string() + &place))
            }
            Err(deliver::Missed::Closed) => ("window closed".into(), Kind::Problem("That window is closed – it's in the history".into())),
            Err(deliver::Missed::Locked) => ("screen locked".into(), Kind::Problem("The screen was locked – it's in the history".into())),
            Err(deliver::Missed::NotTaken) => ("not pasted".into(), Kind::Problem("Couldn't paste – it's in the history".into())),
        };
        if d.is_some() {
            history::outcome(id, &outcome);
        }
        if id != 0 || r.is_err() {
            self.show(id, kind);
        }
    }

    /// Whether the program it was started in shows it, so that the pill would say it twice. Not once
    /// another window has the keyboard, and what is wrong with the microphone only the pill can say.
    fn is_shown_by_app(&self, id: u64, kind: &Kind) -> bool {
        let Some(d) = self.all.get(&id).filter(|d| d.app.is_some()) else { return false };
        let shows = if d.placed { d.shown } else { d.started.elapsed() < OFFER };
        let in_front = d.target.as_ref().is_some_and(|w| w.address == self.focus);
        shows && in_front && matches!(kind, Kind::Starting | Kind::Listening)
    }

    /// The same as it stands, where it is or who shows it may have changed.
    fn show_again(&mut self) {
        if let Some((id, v)) = self.view.as_ref().filter(|(_, v)| v.lifetime().is_none()) {
            self.show(*id, v.kind.clone());
        }
    }

    /// The pill belongs to the dictation being recorded; older ones only get it when it is free.
    fn show(&mut self, id: u64, kind: Kind) {
        if self.recording.is_some_and(|r| r != id) {
            return;
        }
        let d = self.all.get(&id);
        let target = d.and_then(|d| d.target.as_ref()).filter(|w| w.address != self.focus).map(|w| w.name());
        let started = d.map_or_else(|| self.view.as_ref().map_or_else(Instant::now, |v| v.1.started), |d| d.started);
        let since = match &self.view {
            Some((i, v)) if *i == id && v.kind == kind => v.since,
            _ => Instant::now(),
        };
        let view = View { kind, target, started, since };
        let is_shown = self.is_shown_by_app(id, &view.kind);
        self.view = Some((id, view.clone()));
        self.screen.send(if is_shown { wl::Cmd::Hide } else { wl::Cmd::Show(view) });
    }

    fn hide(&mut self, id: u64) {
        if self.view.as_ref().is_some_and(|v| v.0 == id) {
            self.view = None;
            self.screen.send(wl::Cmd::Hide);
        }
    }

    /// Finishes recordings that a crash or a shutdown cut short. They go to the history only.
    fn recover(&mut self) {
        let Ok(dir) = std::fs::read_dir(data_dir()) else { return };
        for f in dir.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_prefix("recording-").and_then(|n| n.strip_suffix(".s16")).and_then(|n| n.parse::<u64>().ok()) else { continue };
            self.all.insert(id, Dictation { placed: false, ..Dictation::kept(0.0) });
            self.replay(id);
        }
    }

    /// Transcribes a kept recording from its start. On a thread of its own: whoever records now has
    /// the voice detection until they stop.
    fn replay(&self, id: u64) {
        let (tx, jobs, vad) = (self.tx.clone(), self.jobs.clone(), self.vad.clone());
        std::thread::spawn(move || {
            let bytes = std::fs::read(backup(id)).unwrap_or_default();
            let (mut win, mut vad) = (audio::Windows::default(), vad.lock().unwrap());
            for b in audio::samples(&bytes).chunks_exact(audio::BLOCK) {
                let speech = vad.speech(b).unwrap_or(true);
                if let Some(w) = win.feed(b, speech) {
                    let _ = jobs.send(Job::Window(id, w));
                }
            }
            eprintln!("transcribing {:.0} s of a kept recording", win.seconds());
            let _ = tx.send(Event::Recorded { id, seconds: win.seconds(), speech: win.heard_speech(), error: None });
            let _ = jobs.send(Job::Finish(id, win.finish()));
        });
    }
}

impl Dictation {
    /// One that is spoken already, and that a program has a place for.
    fn kept(seconds: f32) -> Self {
        // A window that can't exist: the text is kept, not pasted out of the blue.
        let target = Some(hypr::Window { address: "0x0".into(), class: "recovered".into(), pid: 0, workspace: String::new(), monitor: 0, terminal: false, fullscreen: (0, 0) });
        Dictation { held: false, target, press: Press::Nothing, control: Arc::default(), started: Instant::now(), stopped: None, seconds, text: String::new(), app: None, placed: true, shown: true }
    }
}
