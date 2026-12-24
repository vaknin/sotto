//! The microphone, voice detection, and cutting speech into overlapping windows at pauses.

use ort::session::Session;
use ort::value::Tensor;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

pub const RATE: usize = 16000;
/// One voice-detection step, 32 ms.
pub const BLOCK: usize = 512;
const MIN_WINDOW: f32 = 12.0;
const SOFT_MAX: f32 = 24.0;
const HARD_MAX: f32 = 33.0;
const OVERLAP_MIN: f32 = 2.5;
const OVERLAP_MAX: f32 = 8.0;

const fn blocks(seconds: f32) -> usize {
    (seconds * RATE as f32 / BLOCK as f32) as usize
}

fn seconds(blocks: usize) -> f32 {
    (blocks * BLOCK) as f32 / RATE as f32
}

pub struct Vad {
    session: Session,
    /// Must outlive the session.
    _env: ort::environment::Environment,
    state: Vec<f32>,
    context: Vec<f32>,
}

impl Vad {
    pub fn new() -> Result<Self, String> {
        let err = |e: ort::Error| e.to_string();
        let env = ort::init_from(format!("{}/lib/libonnxruntime.so", crate::engine::dir())).map_err(|e| e.to_string())?.build().map_err(err)?;
        env.set_log_level(ort::logging::LogLevel::Error);
        let session = Session::builder(&env)
            .map_err(err)?
            .with_intra_threads(1)
            .map_err(|e| e.to_string())?
            .with_inter_threads(1)
            .map_err(|e| e.to_string())?
            .commit_from_file(format!("{}/models/vad-v2.onnx", crate::engine::dir()))
            .map_err(err)?;
        Ok(Vad { session, _env: env, state: vec![0.0; 256], context: vec![0.0; 64] })
    }

    pub fn speech(&mut self, block: &[i16]) -> Result<bool, String> {
        let err = |e: ort::Error| e.to_string();
        let mut x = std::mem::take(&mut self.context);
        x.extend(block.iter().map(|s| *s as f32 / 32768.0));
        self.context = x[x.len() - 64..].to_vec();
        let n = x.len() as i64;
        let out = self
            .session
            .run(ort::inputs![
                "input" => Tensor::from_array(([1i64, n], x)).map_err(err)?,
                "state" => Tensor::from_array(([2i64, 1, 128], self.state.clone())).map_err(err)?,
                "sr" => Tensor::from_array((Vec::<i64>::new(), vec![RATE as i64])).map_err(err)?,
            ])
            .map_err(err)?;
        let p = out["output"].try_extract_tensor::<f32>().map_err(err)?.1[0];
        self.state = out["stateN"].try_extract_tensor::<f32>().map_err(err)?.1.to_vec();
        Ok(p > 0.35)
    }
}

/// Turns a stream of blocks into windows cut at pauses. Each window starts a few seconds before
/// the previous one ended, so the words around a cut are heard twice, the second time in context.
#[derive(Default)]
pub struct Windows {
    pub pcm: Vec<i16>,
    speech: Vec<bool>,
    start: usize,
    quiet: usize,
    /// Something was said that is in no window yet.
    has_new: bool,
    pauses: Vec<usize>,
}

impl Windows {
    pub fn feed(&mut self, block: &[i16], speech: bool) -> Option<Vec<i16>> {
        self.pcm.extend_from_slice(block);
        self.speech.push(speech);
        let now = self.speech.len();
        if speech {
            if seconds(self.quiet) >= 0.3 {
                self.pauses.push(now - 1 - self.quiet / 2);
            }
            self.quiet = 0;
            self.has_new = true;
        } else {
            self.quiet += 1;
        }
        if !self.has_new {
            // However long the silence is, what comes after it begins a window of its own.
            self.start = self.start.max(now.saturating_sub(blocks(OVERLAP_MAX)));
            return None;
        }
        let length = seconds(now - self.start);
        let need = if length < SOFT_MAX { 0.6 } else { 0.3 };
        if length >= MIN_WINDOW && seconds(self.quiet) >= need {
            Some(self.cut(now - self.quiet / 2))
        } else if length >= HARD_MAX {
            Some(self.cut(now))
        } else {
            None
        }
    }

    fn cut(&mut self, at: usize) -> Vec<i16> {
        let w = self.audio(self.start, at);
        self.has_new = false;
        let (lo, hi) = (at.saturating_sub(blocks(OVERLAP_MAX)), at.saturating_sub(blocks(OVERLAP_MIN)));
        let spot = self.pauses.iter().rev().find(|p| (lo..=hi).contains(*p) && **p > self.start);
        self.start = spot.copied().unwrap_or(hi.max(self.start + 1));
        w
    }

    /// The audio between two blocks, with long silences shortened to half a second.
    fn audio(&self, from: usize, to: usize) -> Vec<i16> {
        let flags = &self.speech[from..to];
        let limit = blocks(0.25);
        let mut keep = vec![false; flags.len()];
        for (i, _) in flags.iter().enumerate().filter(|(_, s)| **s) {
            keep[i.saturating_sub(limit)..(i + limit + 1).min(flags.len())].fill(true);
        }
        let mut out = Vec::new();
        for (i, _) in keep.iter().enumerate().filter(|(_, k)| **k) {
            let a = (from + i) * BLOCK;
            out.extend_from_slice(&self.pcm[a..a + BLOCK]);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<i16> {
        // A very short last window is misheard more often, so it gets a longer run-up.
        let early = self.speech.len().saturating_sub(blocks(10.0));
        if self.start > early {
            self.start = self.pauses.iter().rev().find(|p| **p <= early).copied().unwrap_or(0);
        }
        self.audio(self.start, self.speech.len())
    }

    pub fn seconds(&self) -> f32 {
        seconds(self.speech.len())
    }

    pub fn heard_speech(&self) -> bool {
        self.speech.iter().any(|s| *s)
    }
}

pub fn wav(pcm: &[i16]) -> Vec<u8> {
    let n = (pcm.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + n as usize);
    v.extend(b"RIFF");
    v.extend((36 + n).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend((RATE as u32).to_le_bytes());
    v.extend((RATE as u32 * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(n.to_le_bytes());
    v.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    v
}

pub fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

/// Loudness from 0 to 1 for the waveform: 0 is this room when nobody speaks, 1 is this voice at
/// its usual loudest. Both are learnt while recording and kept for the next dictation.
#[derive(Default)]
pub struct Meter {
    /// Blocks still to skip: the microphone gives a loud thump as it wakes.
    waking: usize,
    recent: std::collections::VecDeque<f32>,
    pub room: f32,
    pub voice: f32,
}

impl Meter {
    /// Called before each recording.
    pub fn begin(&mut self) {
        self.waking = blocks(0.35);
        self.recent.clear();
    }

    pub fn level(&mut self, block: &[i16], speech: bool) -> f32 {
        if self.waking > 0 {
            self.waking -= 1;
            return 0.0;
        }
        let sum: f64 = block.iter().map(|s| (*s as f64).powi(2)).sum();
        let db = (20.0 * ((sum / block.len() as f64).sqrt() / 32768.0).max(1e-6).log10()) as f32;
        if db < -90.0 {
            return 0.0;
        }
        self.recent.push_back(db);
        if self.recent.len() > blocks(5.0) {
            self.recent.pop_front();
        }
        let mut sorted: Vec<f32> = self.recent.iter().copied().collect();
        sorted.sort_by(f32::total_cmp);
        self.room = sorted[sorted.len() / 10].clamp(-75.0, -35.0);
        if self.voice == 0.0 {
            self.voice = self.room + 25.0;
        }
        if speech {
            // Settles where about one block in ten is louder.
            self.voice += if db > self.voice { 0.9 } else { -0.1 };
        }
        // In a silent room the scale would be so long that every word looks equally loud.
        let floor = (self.room + 3.0).max(self.voice - 30.0);
        let top = self.voice.max(floor + 10.0) + 2.0;
        ((db - floor) / (top - floor)).clamp(0.0, 1.0).powf(1.5)
    }
}

/// Takes out the constant offset some microphones add. It is inaudible, but it hides how quiet
/// the room really is.
#[derive(Default)]
struct Offset {
    last: Option<f32>,
    out: f32,
}

impl Offset {
    fn remove(&mut self, block: &mut [i16]) {
        for s in block {
            let x = *s as f32;
            self.out = x - self.last.unwrap_or(x) + 0.995 * self.out;
            self.last = Some(x);
            *s = self.out.round().clamp(-32768.0, 32767.0) as i16;
        }
    }
}

pub enum Step {
    Go,
    /// Hear out the last bit of speech still on its way from the microphone, then end.
    Stop,
    Cancel,
}

/// Records until told otherwise, handing over every block as it arrives. What was recorded is
/// also written to `backup` as it comes in, so a crash loses nothing.
pub fn record(backup: &std::path::Path, mut step: impl FnMut() -> Step, mut block: impl FnMut(&[i16])) -> Result<(), String> {
    let mut cmd = match std::env::var("SOTTO_MIC") {
        Ok(c) => {
            let mut s = Command::new("sh");
            s.args(["-c", &format!("exec {c}")]);
            s
        }
        Err(_) => {
            let mut p = Command::new("pw-record");
            p.args(["--raw", "--rate", "16000", "--channels", "1", "--format", "s16", "--latency", "20ms"]);
            p.args(["--properties", "{ node.name = sotto, application.name = Sotto }", "-"]);
            p
        }
    };
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("microphone: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut file = std::fs::File::create(backup).ok();
    let mut buf = [0u8; BLOCK * 2];
    let mut offset = Offset::default();
    let mut tail = None;
    let mut result = Ok(());
    loop {
        if let Err(e) = out.read_exact(&mut buf) {
            result = if tail.is_none() { Err(format!("the microphone stopped: {e}")) } else { Ok(()) };
            break;
        }
        let mut pcm = samples(&buf);
        offset.remove(&mut pcm);
        if let Some(f) = &mut file {
            let _ = f.write_all(&pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>());
        }
        block(&pcm);
        match step() {
            Step::Go => {}
            Step::Stop => {
                let left = tail.get_or_insert(blocks(0.2));
                if *left == 0 {
                    break;
                }
                *left -= 1;
            }
            Step::Cancel => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(pattern: &[(f32, bool)]) -> (Windows, usize) {
        let (mut w, mut cuts) = (Windows::default(), 0);
        for (secs, speech) in pattern {
            for _ in 0..blocks(*secs) {
                cuts += w.feed(&[1; BLOCK], *speech).is_some() as usize;
            }
        }
        (w, cuts)
    }

    #[test]
    fn short_speech_is_one_window() {
        let (mut w, cuts) = run(&[(5.0, true), (1.0, false), (3.0, true)]);
        assert_eq!(cuts, 0);
        assert!(w.finish().len() > 8 * RATE);
    }

    #[test]
    fn cuts_at_a_pause_and_overlaps() {
        let (w, cuts) = run(&[(8.0, true), (0.5, false), (5.0, true), (1.0, false)]);
        assert_eq!(cuts, 1);
        assert!((seconds(w.start) - 8.25).abs() < 0.1, "{}", seconds(w.start));
    }

    #[test]
    fn speech_without_pauses_is_still_cut() {
        assert_eq!(run(&[(70.0, true)]).1, 2);
    }

    #[test]
    fn a_constant_offset_does_not_hide_the_voice() {
        let (mut o, mut m) = (Offset::default(), Meter::default());
        let mut quiet = 1.0;
        let mut loud = 0.0;
        for i in 0..400 {
            let talking = i % 40 > 20;
            let size = if talking { 900.0 } else { 40.0 };
            let mut b: Vec<i16> = (0..BLOCK).map(|k| (-812.0 + size * (k as f32 * 0.2).sin()) as i16).collect();
            o.remove(&mut b);
            let l = m.level(&b, talking);
            if i > 100 {
                if talking { loud = l } else if i % 40 > 2 { quiet = l }
            }
        }
        assert!(quiet < 0.1 && loud > 0.6, "{quiet} {loud}");
    }

    /// They think for a minute, before a word or in the middle.
    #[test]
    fn a_long_silence_is_no_window_and_ends_no_recording() {
        for pattern in [&[(60.0, false), (5.0, true)][..], &[(5.0, true), (60.0, false), (5.0, true), (60.0, false)][..]] {
            let (mut w, cuts) = run(pattern);
            assert!(cuts <= pattern.len() / 2, "{cuts}");
            let left = seconds(w.finish().len() / BLOCK);
            assert!((5.0..6.0).contains(&left) || (10.0..12.0).contains(&left), "{left}");
        }
    }

    #[test]
    fn silence_sends_nothing() {
        let (mut w, _) = run(&[(20.0, false)]);
        assert!(w.finish().is_empty() && !w.heard_speech());
    }
}
