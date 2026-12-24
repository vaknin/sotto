//! The Hyprland plugin that pastes into an unfocused window: building it, loading it, asking it.
//!
//! It has to match the running Hyprland exactly, so it is compiled here and again after every
//! Hyprland update. Without it, Sotto switches windows for a moment instead.

use crate::hypr;
use std::path::PathBuf;
use std::process::Command;

const SOURCE: &str = include_str!("../relay/relay.cpp");

fn dir() -> PathBuf {
    let d = crate::data_dir().join("relay");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Present while the plugin is being loaded or used. If it is still there when Sotto starts,
/// Hyprland went down in the middle, and this build of the plugin isn't touched again.
fn marker() -> PathBuf {
    dir().join("in-use")
}

fn version() -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&hypr::request("j/version")?).ok()?;
    let mut source = 0xcbf29ce484222325u64;
    for b in SOURCE.bytes() {
        source = (source ^ b as u64).wrapping_mul(0x100000001b3);
    }
    Some(format!("{}-{source:016x}", v["abiHash"].as_str()?))
}

pub fn ready() -> bool {
    hypr::request("/sotto-relay").is_some_and(|r| r.trim() == "ready")
}

/// Has the plugin loaded, building it first if Hyprland has changed.
pub fn prepare() -> Result<(), String> {
    if ready() {
        return Ok(());
    }
    let version = version().ok_or("Hyprland didn't say which version it is")?;
    let bad = dir().join("bad");
    if marker().exists() {
        let _ = std::fs::write(&bad, &version);
        let _ = std::fs::remove_file(marker());
    }
    if std::fs::read_to_string(&bad).is_ok_and(|b| b == version) {
        return Err(format!("not used, because Hyprland ended while it was working (delete {} to try again)", bad.display()));
    }
    let plugin = dir().join(format!("{version}.so"));
    if !plugin.exists() {
        for old in std::fs::read_dir(dir()).into_iter().flatten().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "so")) {
            let _ = std::fs::remove_file(old.path());
        }
        build(&plugin)?;
    }
    let _ = std::fs::write(marker(), "");
    let answer = hypr::request(&format!("/plugin load {}", plugin.display())).unwrap_or_default();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let ok = ready();
    if hypr::request("/version").is_some() {
        let _ = std::fs::remove_file(marker());
    }
    if ok { Ok(()) } else { Err(answer.trim().to_string()) }
}

fn build(plugin: &std::path::Path) -> Result<(), String> {
    let source = dir().join("relay.cpp");
    std::fs::write(&source, SOURCE).map_err(|e| e.to_string())?;
    let part = plugin.with_extension("part");
    let out = Command::new("nice")
        .args(["sh", "-c", "exec g++ -shared -fPIC -std=c++26 -O2 $(pkg-config --cflags hyprland pixman-1 libdrm) \"$0\" -o \"$1\""])
        .args([&source, &part])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("could not be built: {}", why.lines().find(|l| l.contains("error")).unwrap_or("no compiler or Hyprland headers")));
    }
    std::fs::rename(&part, plugin).map_err(|e| e.to_string())
}

/// Lends the keyboard to the window and presses the paste keys in it.
pub fn paste(address: &str, mods: u32, key: u32) -> bool {
    let _ = std::fs::write(marker(), "");
    let answer = hypr::request(&format!("/sotto-relay paste {address} {mods} {key}"));
    let ok = answer.as_deref().is_some_and(|a| a.trim() == "ok");
    if !ok {
        eprintln!("relay: {}", answer.as_deref().unwrap_or("no answer").trim());
        settle();
    }
    ok
}

pub fn back() {
    hypr::request("/sotto-relay back");
    settle();
}

fn settle() {
    if hypr::request("/version").is_some() {
        let _ = std::fs::remove_file(marker());
    }
}
