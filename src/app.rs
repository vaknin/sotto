//! Programs that take a dictation themselves, to the place it was started in, instead of by a paste.
//!
//! A program inside a window connects to Sotto's socket, says `join {"pid":1234,"wants":[…]}` and
//! stays. A dictation started while its window is in front is then offered to it. Sotto sends one
//! JSON line for each change, the program answers in plain lines (docs/NOTES.md, "Programs that
//! join").

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[derive(Deserialize)]
pub struct Join {
    /// Of the program itself: its window is the one of a process above it.
    pub pid: i64,
    /// The dictations it has a place for and no text yet, from before it was started again.
    #[serde(default)]
    pub wants: Vec<u64>,
}

/// What is pressed after the text.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub enum Press {
    #[serde(rename = "")]
    Nothing,
    #[serde(rename = "enter")]
    Enter,
    /// Enter, and a program that joined is done with what was answered. Any other gets Enter alone.
    #[serde(rename = "enter+done")]
    EnterDone,
}

/// What a program is told of a dictation.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Recording,
    /// It was stopped. The program does what `Press` does in it, without waiting for the text.
    Writing(Press),
    Text(String),
    /// The sound is kept, and `again` has it transcribed once more.
    Failed(String),
    /// It ended without text, and trying again won't help.
    Nothing(String),
    /// Cancelled, or gone elsewhere: it needs no place.
    Gone,
    /// A key while nothing is recorded: it is for what was typed there. Of no dictation, so its id is 0.
    Pressed(Press),
}

impl State {
    fn line(&self, id: u64) -> Value {
        match self {
            State::Recording => json!({ "id": id, "state": "recording" }),
            State::Writing(press) => json!({ "id": id, "state": "writing", "press": press }),
            State::Text(text) => json!({ "id": id, "state": "text", "text": text }),
            State::Failed(why) => json!({ "id": id, "state": "failed", "why": why }),
            State::Nothing(why) => json!({ "id": id, "state": "nothing", "why": why }),
            State::Gone => json!({ "id": id, "state": "gone" }),
            State::Pressed(press) => json!({ "id": id, "state": "pressed", "press": press }),
        }
    }
}

/// What a program says of a dictation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said {
    /// It has a place for it. Until then the text would be pasted.
    Placed(u64),
    /// It keeps the text now.
    Taken(u64),
    /// The place is gone; the history has the text.
    Dropped(u64),
    Again(u64),
    /// Its place is on the screen, or no longer is.
    Shown(u64),
    Hidden(u64),
    Stop(u64),
}

pub fn said(line: &str) -> Option<Said> {
    let (word, id) = line.trim().split_once(' ')?;
    let id = id.parse().ok()?;
    Some(match word {
        "placed" => Said::Placed(id),
        "taken" => Said::Taken(id),
        "dropped" => Said::Dropped(id),
        "again" => Said::Again(id),
        "stop" => Said::Stop(id),
        "shown" => Said::Shown(id),
        "hidden" => Said::Hidden(id),
        _ => return None,
    })
}

struct App {
    id: u64,
    pid: i64,
    out: UnixStream,
}

#[derive(Default)]
pub struct Apps(Vec<App>);

impl Apps {
    pub fn join(&mut self, id: u64, pid: i64, out: UnixStream) {
        // One that hangs must not hold up Sotto.
        let _ = out.set_write_timeout(Some(Duration::from_millis(500)));
        self.0.push(App { id, pid, out });
    }

    pub fn leave(&mut self, id: u64) {
        self.0.retain(|a| a.id != id);
    }

    /// The program that runs in the window of this process, the newest if there are more.
    pub fn in_window(&self, pid: i64) -> Option<u64> {
        self.0.iter().rev().find(|a| is_under(a.pid, pid)).map(|a| a.id)
    }

    /// False: it did not get there.
    pub fn tell(&mut self, app: Option<u64>, id: u64, state: &State) -> bool {
        let Some(a) = self.0.iter_mut().find(|a| Some(a.id) == app) else { return false };
        let sent = a.out.write_all(format!("{}\n", state.line(id)).as_bytes()).is_ok();
        if !sent {
            // Half a line may be out. It joins again and asks for what it misses.
            let _ = a.out.shutdown(std::net::Shutdown::Both);
        }
        sent
    }
}

fn parent(pid: i64) -> Option<i64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it can hold anything, brackets too.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn is_under(pid: i64, window: i64) -> bool {
    let mut at = Some(pid);
    // A window without a process says 0 or -1.
    while let Some(p) = at.filter(|p| *p > 1) {
        if p == window {
            return true;
        }
        at = parent(p);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn a_program_is_found_by_the_process_of_its_window() {
        let me = std::process::id() as i64;
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut apps = Apps::default();
        apps.join(7, me, ours);
        assert_eq!(apps.in_window(me), Some(7));
        assert_eq!(apps.in_window(parent(me).unwrap()), Some(7));
        for other in [0, -1, 1, i64::MAX] {
            assert_eq!(apps.in_window(other), None);
        }
        assert!(apps.tell(Some(7), 5, &State::Text("a \"b\"\nc".into())));
        let mut line = String::new();
        BufReader::new(theirs).read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({ "id": 5, "state": "text", "text": "a \"b\"\nc" }));
        // Its other end is closed now.
        assert!(!apps.tell(Some(7), 5, &State::Gone));
        apps.leave(7);
        assert_eq!(apps.in_window(me), None);
    }

    #[test]
    fn a_line_that_is_none_of_the_answers_is_passed_over() {
        assert_eq!(said("taken 12\n"), Some(Said::Taken(12)));
        for line in ["", "taken", "taken x", "toggle", "burn 12"] {
            assert_eq!(said(line), None, "{line}");
        }
    }
}
