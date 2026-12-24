//! Every dictation, kept as one JSON line each, whether or not it reached a window.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Entry {
    /// Milliseconds since 1970; also the dictation's identity.
    pub id: u64,
    #[serde(default)]
    pub seconds: f32,
    /// How long the text took after the recording was stopped.
    #[serde(default)]
    pub wait: f32,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub heard: String,
    /// What became of it: "pasted", "sent", or why it did not arrive.
    #[serde(default)]
    pub outcome: String,
}

fn file() -> PathBuf {
    crate::data_dir().join("history.jsonl")
}

fn append(line: String) {
    let r = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(file()).and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = r {
        eprintln!("could not write the history: {e}");
    }
}

pub fn add(e: &Entry) {
    append(serde_json::to_string(e).unwrap());
}

pub fn outcome(id: u64, outcome: &str) {
    append(serde_json::json!({ "id": id, "outcome": outcome }).to_string());
}

/// Newest first.
pub fn list() -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for e in std::fs::read_to_string(file()).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Entry>(l).ok()) {
        match out.iter_mut().rev().find(|x| x.id == e.id) {
            Some(x) if e.text.is_empty() => x.outcome = e.outcome,
            // Transcribed once more, now whole.
            Some(x) => *x = e,
            None => out.push(e),
        }
    }
    out.reverse();
    out
}
