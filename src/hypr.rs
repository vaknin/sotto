//! Talking to Hyprland: which window is focused, and reaching one that is not.

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn dir() -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("hypr");
    if let Some(sig) = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        let d = root.join(sig);
        if d.join(".socket.sock").exists() {
            return Some(d);
        }
    }
    let mut all: Vec<_> = std::fs::read_dir(root).ok()?.flatten().filter(|e| e.path().join(".socket.sock").exists()).collect();
    all.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    Some(all.pop()?.path())
}

pub fn request(what: &str) -> Option<String> {
    let mut s = UnixStream::connect(dir()?.join(".socket.sock")).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(what.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

fn json(what: &str) -> Option<Value> {
    serde_json::from_str(&request(&format!("j/{what}"))?).ok()
}

pub fn eval(lua: &str) -> bool {
    match request(&format!("/eval {lua}")) {
        Some(r) if r.trim() == "ok" => true,
        r => {
            eprintln!("hyprland: {r:?} for {lua}");
            false
        }
    }
}

/// Workspaces go by name: special ones have no number.
fn name(workspace: &Value) -> String {
    workspace["name"].as_str().unwrap_or("").to_string()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub address: String,
    pub class: String,
    pub pid: i64,
    pub workspace: String,
    pub monitor: i64,
    pub terminal: bool,
    /// Hyprland's own fullscreen state and the one the app was told about.
    pub fullscreen: (i64, i64),
}

impl Window {
    fn read(v: &Value) -> Option<Window> {
        let class = v["class"].as_str().unwrap_or("").to_string();
        let tagged = v["tags"].as_array().is_some_and(|t| t.iter().any(|t| t.as_str().unwrap_or("").trim_end_matches('*') == "terminal"));
        let known = ["alacritty", "foot", "kitty", "ghostty", "wezterm", "konsole", "gnome-terminal"];
        let pid = v["pid"].as_i64()?;
        // Terminals are often opened under another class, so the program's name counts too.
        let program = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        let lower = format!("{class} {program}").to_lowercase();
        Some(Window {
            address: v["address"].as_str().filter(|a| a.len() > 3)?.to_string(),
            pid,
            workspace: name(&v["workspace"]),
            monitor: v["monitor"].as_i64().unwrap_or(0),
            terminal: tagged || known.iter().any(|k| lower.contains(k)),
            fullscreen: (v["fullscreen"].as_i64().unwrap_or(0), v["fullscreenClient"].as_i64().unwrap_or(0)),
            class,
        })
    }

    /// A name for people: "com.mitchellh.ghostty" is "Ghostty", "brave-origin" is "Brave".
    pub fn name(&self) -> String {
        let last = self.class.rsplit('.').next().unwrap_or("");
        let word = last.split(['-', '_', ' ']).next().unwrap_or("");
        let mut c = word.chars();
        c.next().map_or("the window".into(), |f| f.to_uppercase().chain(c).collect())
    }
}

pub fn active() -> Option<Window> {
    Window::read(&json("activewindow")?)
}

/// The same window as it is now, or nothing if it was closed.
pub fn find(w: &Window) -> Option<Window> {
    json("clients")?.as_array()?.iter().filter_map(Window::read).find(|x| x.address == w.address && x.pid == w.pid)
}

pub fn locked() -> bool {
    request("/locked").is_some_and(|r| r.trim() == "true")
}

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub id: i64,
    pub name: String,
    pub focused: bool,
    pub workspace: String,
    /// Empty when none is open.
    pub special: String,
}

pub fn monitors() -> Vec<Monitor> {
    json("monitors")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|m| Monitor {
            id: m["id"].as_i64().unwrap_or(0),
            name: m["name"].as_str().unwrap_or("").into(),
            focused: m["focused"] == true,
            workspace: name(&m["activeWorkspace"]),
            special: name(&m["specialWorkspace"]),
        })
        .collect()
}

pub fn focus(address: &str) -> String {
    format!("hl.dispatch(hl.dsp.focus({{window='address:{address}'}}))")
}

pub fn set_fullscreen(w: &Window) {
    let (internal, client) = w.fullscreen;
    eval(&format!("hl.dispatch(hl.dsp.window.fullscreen_state({{internal={internal}, client={client}, window='address:{}'}}))", w.address));
}

pub fn show_workspace(name: &str) -> String {
    let kind = if name.parse::<i64>().is_ok() { "" } else { "name:" };
    format!("hl.dispatch(hl.dsp.focus({{workspace='{kind}{name}'}}));")
}

/// Presses a key given by its evdev code. A name would not do: Hyprland looks it up in the active
/// layout, and "V" is on no key of a Hebrew one.
pub fn press(address: &str, mods: &str, key: u32) -> bool {
    let code = key + 8; // xkb counts from 8
    let send = |state| format!("hl.dispatch(hl.dsp.send_key_state({{mods='{mods}', key='code:{code}', state='{state}', window='address:{address}'}}))");
    let down = eval(&send("down"));
    std::thread::sleep(Duration::from_millis(12));
    eval(&send("up")) && down
}

/// Waits until no key has been touched for a moment, so a window that briefly takes the focus
/// doesn't catch what is being typed elsewhere. Only a count of key events is kept.
pub fn wait_for_quiet_keyboard(quiet: Duration, at_most: Duration, mut waiting: impl FnMut()) {
    eval("sotto = sotto or {n=0}; if not sotto.hook then sotto.hook = hl.on('input.keyboard.key', function() sotto.n = sotto.n + 1 end) end");
    let count = || request("/repl return sotto.n");
    let (start, mut since, mut last) = (Instant::now(), Instant::now(), count());
    while since.elapsed() < quiet && start.elapsed() < at_most {
        std::thread::sleep(Duration::from_millis(40));
        let now = count();
        if now != last {
            (last, since) = (now, Instant::now());
        }
        if start.elapsed() > Duration::from_millis(700) {
            waiting();
        }
    }
}

/// Calls back with the address of each window that gets the focus. Runs until Hyprland ends.
pub fn follow_focus(mut f: impl FnMut(String)) {
    let Some(s) = dir().and_then(|d| UnixStream::connect(d.join(".socket2.sock")).ok()) else { return };
    for line in BufReader::new(s).lines().map_while(Result::ok) {
        if let Some(a) = line.strip_prefix("activewindowv2>>") {
            f(format!("0x{}", a.trim().trim_start_matches("0x")));
        }
    }
}
