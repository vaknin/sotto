//! Getting the text into the window the dictation was started in, wherever the focus is now.
//!
//! An app only sees the clipboard while it has the keyboard. The relay lends it to a window in the
//! background without anything changing on the screen. Where the relay can't be used, that window
//! is focused for a moment behind a still picture of the screen. Either way, the paste counts as
//! done only once the app has actually asked for the text.

use crate::app::Press;
use crate::hypr::{self, Window};
use crate::relay;
use crate::wl::{Cmd, Screen};
use std::time::{Duration, Instant};

const LONGEST_ASK: Duration = Duration::from_millis(1500);

pub enum Missed {
    Closed,
    Locked,
    NotTaken,
}

const V: u32 = 47;
const INSERT: u32 = 110;
const RETURN: u32 = 28;

/// The modifiers and the evdev code of the key that paste in this window.
fn keys(w: &Window) -> (&'static str, u32) {
    match w.class.to_lowercase().as_str() {
        "emacs" | "gvim" | "neovide" | "xterm" | "urxvt" | "st-256color" => ("SHIFT", INSERT),
        _ if w.terminal => ("CTRL SHIFT", V),
        _ => ("CTRL", V),
    }
}

/// Pastes and waits until the app has taken the text.
fn paste(screen: &Screen, w: &Window) -> bool {
    let (mods, key) = keys(w);
    let moment = Instant::now();
    hypr::press(&w.address, mods, key) && screen.asked.wait_after(moment, LONGEST_ASK)
}

pub fn deliver(screen: &Screen, target: Option<&Window>, text: &str, press: Press, waiting: impl FnMut()) -> Result<Window, Missed> {
    if hypr::locked() {
        return Err(Missed::Locked);
    }
    let window = match target {
        Some(t) => hypr::find(t),
        None => hypr::active(),
    }
    .ok_or(Missed::Closed)?;
    if hypr::active().is_some_and(|a| a.address != window.address) || hypr::active().is_none() {
        // What is typed while the other window has the keyboard would end up there.
        let quiet = if relay::ready() { 150 } else { 350 };
        hypr::wait_for_quiet_keyboard(Duration::from_millis(quiet), Duration::from_secs(20), waiting);
    }

    let before = screen.read_clipboard();
    screen.offer_text(text);
    // Clipboard watchers read a new copy at once; let them, so they aren't taken for the app.
    let offered = Instant::now();
    while screen.asked.last().unwrap_or(offered).max(offered).elapsed() < Duration::from_millis(60) && offered.elapsed() < Duration::from_millis(400) {
        std::thread::sleep(Duration::from_millis(5));
    }

    let taken = match hypr::active() {
        Some(a) if a.address == window.address => paste(screen, &window),
        other => paste_by_relay(screen, &window) || paste_in_background(screen, &window, other.as_ref()),
    };
    if taken && press != Press::Nothing {
        // The app has the text but may still be putting it in.
        std::thread::sleep(Duration::from_millis(120 + (text.len() as u64 / 20).min(400)));
        hypr::press(&window.address, "", RETURN);
    }
    let screen = screen.clone();
    std::thread::sleep(Duration::from_millis(150));
    screen.send(Cmd::Restore(before));
    if taken { Ok(window) } else { Err(Missed::NotTaken) }
}

fn paste_by_relay(screen: &Screen, window: &Window) -> bool {
    let (mods, key) = keys(window);
    let mods = match mods {
        "CTRL SHIFT" => 5,
        "SHIFT" => 1,
        _ => 4,
    };
    let moment = Instant::now();
    if !relay::paste(&window.address, mods, key) {
        return false;
    }
    let taken = screen.asked.wait_after(moment, Duration::from_millis(500));
    std::thread::sleep(Duration::from_millis(10));
    relay::back();
    eprintln!("relay: {} after {} ms", if taken { "pasted" } else { "the text was not taken" }, moment.elapsed().as_millis());
    taken
}

fn paste_in_background(screen: &Screen, window: &Window, focused: Option<&Window>) -> bool {
    let monitors = hypr::monitors();
    let on = monitors.iter().find(|m| m.id == window.monitor);
    let visible = on.is_some_and(|m| m.workspace == window.workspace || m.special == window.workspace);
    // Settings come back by themselves, even if this program were to stop halfway.
    hypr::eval(
        "sotto = sotto or {n=0}; if not sotto.was then sotto.was = {hl.get_config('animations.enabled'), hl.get_config('cursor.no_warps')} end; \
         hl.config({animations={enabled=false}, cursor={no_warps=true}}); \
         sotto.back = function() if sotto.was then hl.config({animations={enabled=sotto.was[1]}, cursor={no_warps=sotto.was[2]}}); sotto.was = nil end end; \
         hl.timer(function() sotto.back() end, {timeout=4000, type='oneshot'})",
    );
    // On the same workspace, a fullscreen window has to make room for a moment.
    let covered = focused.is_some_and(|f| f.fullscreen.0 > 0 && f.workspace == window.workspace);
    let still = (!visible || covered) && on.is_some_and(|m| screen.freeze(&m.name));

    let switched = Instant::now();
    hypr::eval(&hypr::focus(&window.address));
    std::thread::sleep(Duration::from_millis(15));
    let there = hypr::active().is_some_and(|a| a.address == window.address);
    let taken = there && paste(screen, window);
    // The app reads through a pipe after asking; leaving at once has been enough, but a
    // long text deserves a moment.
    std::thread::sleep(Duration::from_millis(15));

    let mut back = String::new();
    for m in &monitors {
        if hypr::monitors().iter().any(|n| n.id == m.id && n.workspace != m.workspace) {
            back += &hypr::show_workspace(&m.workspace);
        }
    }
    let shown = hypr::monitors().into_iter().find(|n| !n.special.is_empty() && monitors.iter().any(|m| m.id == n.id && m.special != n.special));
    if let Some(n) = shown {
        back += &format!("hl.dispatch(hl.dsp.workspace.toggle_special('{}'));", n.special.trim_start_matches("special:"));
    }
    match focused {
        Some(f) => back += &hypr::focus(&f.address),
        None => {
            if let Some(m) = monitors.iter().find(|m| m.focused) {
                back += &hypr::show_workspace(&m.workspace);
            }
        }
    }
    hypr::eval(&back);
    // The window that isn't fullscreen goes first: putting it back can end the other one's.
    let mut both: Vec<&Window> = focused.into_iter().chain([window]).collect();
    both.sort_by_key(|w| w.fullscreen.0);
    for w in both {
        if hypr::find(w).is_some_and(|now| now.fullscreen != w.fullscreen) {
            hypr::set_fullscreen(w);
        }
    }
    eprintln!("switched windows for {} ms, screen held still: {still}", switched.elapsed().as_millis());
    std::thread::sleep(Duration::from_millis(if still { 50 } else { 0 }));
    screen.send(Cmd::Unfreeze);
    hypr::eval("if sotto and sotto.back then hl.timer(function() sotto.back() end, {timeout=60, type='oneshot'}) end");
    taken
}
