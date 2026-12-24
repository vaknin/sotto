//! Speech recognition and cleanup, through workers and models copied from Superwhisper 1.4.1.
//! They are proprietary: fine to use here, not to pass on with Sotto.
//!
//! Both workers take one JSON request per line on stdin and answer with one line.

use crate::text::{self, Growing};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

/// Sotto's own copy of the workers, their libraries and the models.
pub fn dir() -> String {
    format!("{}/.local/share/sotto/engine", std::env::var("HOME").unwrap_or_default())
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    count: u64,
}

impl Worker {
    fn start(program: &str, args: &[&str]) -> Result<Self, String> {
        let mut child = Command::new(format!("{}/bin/{program}", dir()))
            .args(args)
            .env("LD_LIBRARY_PATH", format!("{}/lib", dir()))
            .env("SW_CHAT_TEMPLATE", format!("{}/qwen3.jinja", dir()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{program}: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let w = Worker { child, stdin, lines, count: 0 };
        let hello = w.lines.recv_timeout(Duration::from_secs(60)).map_err(|_| format!("{program} did not start"))?;
        match serde_json::from_str::<Value>(&hello) {
            Ok(v) if v["ready"] == true => Ok(w),
            _ => Err(format!("{program} did not start: {hello}")),
        }
    }

    fn ask(&mut self, mut req: Value) -> Result<Value, String> {
        self.count += 1;
        req["id"] = self.count.into();
        writeln!(self.stdin, "{req}").and_then(|_| self.stdin.flush()).map_err(|e| e.to_string())?;
        let line = self.lines.recv_timeout(Duration::from_secs(60)).map_err(|_| "no answer".to_string())?;
        let v: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        match v["error"].as_str() {
            Some(e) => Err(e.to_string()),
            None => Ok(v),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Loads a model when it is first needed and starts it again if it dies.
struct Model {
    program: &'static str,
    args: Vec<String>,
    worker: Option<Worker>,
}

impl Model {
    fn ready(&mut self) -> Result<&mut Worker, String> {
        if self.worker.is_none() {
            let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
            self.worker = Some(Worker::start(self.program, &args)?);
        }
        Ok(self.worker.as_mut().unwrap())
    }

    fn ask(&mut self, req: Value) -> Result<String, String> {
        let mut last = String::new();
        for _ in 0..2 {
            match self.ready().and_then(|w| w.ask(req.clone())) {
                Ok(v) => return Ok(v["text"].as_str().unwrap_or("").trim().to_string()),
                Err(e) => {
                    eprintln!("{}: {e}; starting it again", self.program);
                    last = e;
                    self.worker = None;
                }
            }
        }
        Err(last)
    }
}

pub struct Models {
    asr: Model,
    llm: Model,
}

impl Models {
    pub fn new() -> Self {
        let dir = format!("{}/models", dir());
        Models {
            asr: Model {
                program: "asr-worker",
                args: vec![format!("{dir}/parakeet-tdt-0.6b-v3-Q4_K_M.gguf"), "vulkan".into()],
                worker: None,
            },
            llm: Model {
                program: "cleanup-worker-vulkan",
                args: vec![format!("{dir}/s1-mini-v080-iq4_xs.gguf"), "99".into()],
                worker: None,
            },
        }
    }

    pub fn load(&mut self) -> Result<(), String> {
        self.asr.ready()?;
        self.llm.ready()?;
        Ok(())
    }

    fn transcribe(&mut self, pcm: &[i16]) -> Result<String, String> {
        if pcm.len() < crate::audio::RATE / 5 {
            return Ok(String::new());
        }
        let path = crate::runtime_dir().join(format!("sotto-{}.wav", std::process::id()));
        std::fs::write(&path, crate::audio::wav(pcm)).map_err(|e| e.to_string())?;
        let r = self.asr.ask(json!({ "wav": path }));
        let _ = std::fs::remove_file(&path);
        r
    }

    /// Cleanup is a bonus: when it fails, what was heard is used as it is.
    fn clean(&mut self, heard: &str) -> String {
        match self.llm.ask(json!({ "text": heard, "tone": "semi-formal" })) {
            Ok(c) if text::plausible(heard, &c) => c,
            Ok(c) => {
                eprintln!("cleanup returned {} characters for {}; keeping what was heard", c.len(), heard.len());
                heard.to_string()
            }
            Err(_) => heard.to_string(),
        }
    }
}

/// Models are put away after this long without a dictation; they come back while one is spoken.
const IDLE: Duration = Duration::from_secs(20 * 60);

pub enum Job {
    /// A dictation has begun: have the models ready by the time there is something to hear.
    Wake,
    Window(u64, Vec<i16>),
    Finish(u64, Vec<i16>),
    Drop(u64),
}

pub struct Done {
    pub id: u64,
    pub text: String,
    pub heard: String,
    pub error: Option<String>,
}

#[derive(Default)]
struct Session {
    grow: Growing,
    error: Option<String>,
}

pub struct Engine {
    models: Models,
    sessions: HashMap<u64, Session>,
    pub verbose: bool,
}

impl Engine {
    pub fn new() -> Self {
        Engine { models: Models::new(), sessions: HashMap::new(), verbose: false }
    }

    pub fn load(&mut self) -> Result<(), String> {
        self.models.load()
    }

    fn hear(&mut self, id: u64, pcm: &[i16]) {
        let t = Instant::now();
        let r = self.models.transcribe(pcm);
        if self.verbose {
            let s = pcm.len() as f32 / crate::audio::RATE as f32;
            eprintln!("  heard {s:.1} s in {:.2} s", t.elapsed().as_secs_f32());
        }
        let s = self.sessions.entry(id).or_default();
        match r {
            Ok(t) => s.grow.add(&t),
            Err(e) => s.error = Some(e),
        }
    }

    fn clean(&mut self, id: u64, heard: Option<String>) {
        let Some(heard) = heard else { return };
        let t = Instant::now();
        let c = self.models.clean(&heard);
        if self.verbose {
            eprintln!("  cleaned {} characters in {:.2} s", heard.len(), t.elapsed().as_secs_f32());
        }
        self.sessions.entry(id).or_default().grow.cleaned.push(c);
    }

    pub fn run(&mut self, job: Job) -> Option<Done> {
        match job {
            Job::Wake => {
                if let Err(e) = self.load() {
                    eprintln!("could not load the models: {e}");
                }
                None
            }
            Job::Window(id, pcm) => {
                self.hear(id, &pcm);
                let settled = self.sessions.entry(id).or_default().grow.settled();
                self.clean(id, settled);
                None
            }
            Job::Finish(id, pcm) => {
                self.hear(id, &pcm);
                let rest = self.sessions.entry(id).or_default().grow.rest();
                self.clean(id, rest);
                let s = self.sessions.remove(&id).unwrap_or_default();
                Some(Done { id, text: s.grow.cleaned.join(" "), heard: s.grow.heard.join(" "), error: s.error })
            }
            Job::Drop(id) => {
                self.sessions.remove(&id);
                None
            }
        }
    }
}

/// Runs the engine on its own thread. `cancelled` lets it skip work for a dropped dictation.
pub fn spawn(jobs: Receiver<Job>, cancelled: impl Fn(u64) -> bool + Send + 'static, done: impl Fn(Done) + Send + 'static) {
    std::thread::spawn(move || {
        let mut e = Engine::new();
        e.verbose = std::env::var_os("SOTTO_VERBOSE").is_some();
        e.run(Job::Wake);
        loop {
            let job = match jobs.recv_timeout(IDLE) {
                Ok(j) => j,
                Err(RecvTimeoutError::Timeout) => {
                    e.models.asr.worker = None;
                    e.models.llm.worker = None;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let id = match &job {
                Job::Wake => None,
                Job::Window(id, _) | Job::Finish(id, _) | Job::Drop(id) => Some(*id),
            };
            if let Some(id) = id.filter(|id| cancelled(*id)) {
                e.run(Job::Drop(id));
            } else if let Some(d) = e.run(job) {
                done(d);
            }
        }
    });
}
