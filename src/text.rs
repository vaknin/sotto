//! Joining overlapping transcripts and deciding how much of the text is settled.

use crate::difflib;
use regex_lite::Regex;
use std::sync::LazyLock;

/// Sentences and words always kept back from cleanup, so a correction can still reach them.
const HOLD_SENTENCES: usize = 2;
const HOLD_WORDS: usize = 25;
/// Clean once this much settled text is waiting.
const CLEAN_CHARS: usize = 200;
/// By now, accept a cut before "and", "so"…, but never before a correction.
const FORCE_CHARS: usize = 450;
/// Words of already cleaned text remembered for joining.
const SENT_WORDS: usize = 30;

static CORRECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(and |but |oh |um |uh |so )*(actually|no\b|wait|sorry|scratch|scrap|forget|never ?mind|i mean|i meant|or rather|rather|make (that|it)|correction|not )",
    )
    .unwrap()
});
/// A pause often puts a full stop in mid-sentence; these openings say the thought goes on.
static CONTINUES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(and|but|or|so|then|when|while|that|which|who|where|because|since|to|if|unless|until|with|without|for|from|in|on|at|of|as|like|only|even|especially|preferably|maybe)\b",
    )
    .unwrap()
});

fn norm(w: &str) -> String {
    w.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '\'').collect()
}

fn words(t: &str) -> Vec<&str> {
    t.split_whitespace().collect()
}

fn key(w: &[&str]) -> Vec<u8> {
    w.iter().map(|w| norm(w)).collect::<Vec<_>>().join(" ").into_bytes()
}

/// Joins two transcripts that share a few seconds of audio.
///
/// The end of `old` and the start of `new` are the same speech, perhaps heard differently.
/// Every possible overlap is scored on how alike the two readings are; when none is convincing
/// both are kept, because a repeated word is better than a lost one. `sent` is the end of the
/// text already cleaned: the overlap can reach back into it, and those words must not come out
/// twice.
pub fn merge(sent: &str, old: &str, new: &str) -> String {
    let mut a = words(sent);
    let done = a.len();
    a.extend(words(old));
    let b = words(new);
    if a.is_empty() || b.is_empty() {
        return [&a[done..], &b[..]].concat().join(" ");
    }
    let (mut best, mut at, mut upto) = (1.5, 0, 0);
    for n in 1..=a.len().min(60) {
        let x = key(&a[a.len() - n..]);
        for k in n.saturating_sub(2).max(1)..=b.len().min(n + 2) {
            let y = key(&b[..k]);
            let score = (difflib::ratio(&x, &y) - 0.6) * x.len().min(y.len()) as f64;
            if score > best {
                (best, at, upto) = (score, n, k);
            }
        }
    }
    if at == 0 {
        return [&a[done..], &b[..]].concat().join(" ");
    }
    // The first word or two of a window can be clipped, so the older reading is kept until the
    // two have agreed on two words; from there on the newer one has more context.
    let first = a.len() - at;
    let x: Vec<String> = a[first..].iter().map(|w| norm(w)).collect();
    let y: Vec<String> = b[..upto].iter().map(|w| norm(w)).collect();
    let (i, mut k) =
        difflib::blocks(&x, &y).iter().find(|m| m.2 >= 2).map_or((0, 0), |m| (m.0 + 2, m.1 + 2));
    let mut keep = first + i;
    if keep < done {
        k = (k + done - keep).min(b.len());
        keep = done;
    }
    [&a[done..keep], &b[k..]].concat().join(" ")
}

fn sentences(t: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut open = false;
    for w in t.split_whitespace() {
        match out.last_mut() {
            Some(s) if open => {
                s.push(' ');
                s.push_str(w);
            }
            _ => out.push(w.to_string()),
        }
        open = !w.ends_with(['.', '?', '!']);
    }
    out
}

/// The transcript of one dictation as it grows.
#[derive(Default)]
pub struct Growing {
    /// Not cleaned yet, including the held-back end.
    raw: String,
    sent: String,
    pub cleaned: Vec<String>,
    pub heard: Vec<String>,
}

impl Growing {
    pub fn add(&mut self, transcript: &str) {
        self.raw = merge(&self.sent, &self.raw, transcript);
    }

    /// Takes the text that is safe to clean now, if there is enough of it.
    pub fn settled(&mut self) -> Option<String> {
        let s = sentences(&self.raw);
        let chars = |n: usize| s[..n].join(" ").len();
        let mut cut = s.len().saturating_sub(HOLD_SENTENCES);
        while cut > 0 && s[cut..].iter().map(|x| words(x).len()).sum::<usize>() < HOLD_WORDS {
            cut -= 1;
        }
        let mut latest = cut;
        while latest > 0 && CORRECTION.is_match(&s[latest]) {
            latest -= 1;
        }
        while cut > 0 && (CORRECTION.is_match(&s[cut]) || CONTINUES.is_match(&s[cut])) {
            cut -= 1;
        }
        if chars(cut) < CLEAN_CHARS && chars(latest) > FORCE_CHARS {
            cut = latest;
        }
        if cut == 0 || chars(cut) < CLEAN_CHARS {
            return None;
        }
        let text = s[..cut].join(" ");
        self.raw = s[cut..].join(" ");
        self.remember(&text);
        Some(text)
    }

    /// Takes everything that is left.
    pub fn rest(&mut self) -> Option<String> {
        let text = std::mem::take(&mut self.raw);
        self.remember(&text);
        (!text.is_empty()).then_some(text)
    }

    fn remember(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let w = words(text);
        self.sent = w[w.len().saturating_sub(SENT_WORDS)..].join(" ");
        self.heard.push(text.to_string());
    }
}

/// The cleanup model sometimes swallows text. When far too little comes back, what was heard is
/// safer than what was cleaned.
pub fn plausible(heard: &str, cleaned: &str) -> bool {
    let (h, c) = (words(heard).len(), words(cleaned).len());
    c > 0 && (h < 12 || (c * 10 >= h * 4 && c <= h * 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_is_joined_once() {
        assert_eq!(merge("", "We need milk and some fresh bread", "some fresh bread for tomorrow."), "We need milk and some fresh bread for tomorrow.");
    }

    #[test]
    fn overlap_that_was_already_cleaned_is_not_repeated() {
        let sent = "I'll look at the garden fence again in a while.";
        let old = "Um then water the plants. This time we use a hose";
        let new = "in a while. Um then water the plants. This time we use a hose so it goes faster.";
        assert_eq!(merge(sent, old, new), "Um then water the plants. This time we use a hose so it goes faster.");
    }

    #[test]
    fn clipped_first_word_keeps_the_older_reading() {
        assert_eq!(merge("", "I'm not sure. So we'll have to truly", "will have to truly think about it."), "I'm not sure. So we'll have to truly think about it.");
    }

    #[test]
    fn unrelated_text_is_kept_whole() {
        assert_eq!(merge("", "The weather is nice.", "Please call the bank."), "The weather is nice. Please call the bank.");
    }

    #[test]
    fn a_similar_phrase_further_back_is_not_mistaken_for_the_overlap() {
        let old = "there is no reason I will ever paint it, Oh, we repaired something. No, I'm do that";
        let new = "something. No, undo that. I will never paint it that way.";
        assert!(merge("", old, new).starts_with("there is no reason I will ever paint it, Oh, we repaired something. No,"));
    }

    #[test]
    fn a_correction_stays_with_what_it_corrects() {
        let mut g = Growing::default();
        let filler = "The report covers every project we finished during the last three months of the year. ".repeat(3);
        g.add(&format!("{filler}Let's meet on Tuesday at the office near the station. Actually, make it Wednesday, because the office near the station is closed for the whole day on Tuesday. And bring the printed report with you please."));
        let out = g.settled().unwrap();
        assert!(!out.contains("Tuesday"), "{out}");
    }
}
