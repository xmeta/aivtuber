//! Rust port of chibi-runtime `js/frontend.js` (v0.1.0): chibi-yomi's layer 1 (ja-l1-1) -> the ids and pitch marks
//! chibi-tts reads, and the sentence/utterance splitting of its `Speaker`. `Frontend::from_layer1` is checked against
//! the JavaScript on golden vectors (`tests/fixtures/frontend-golden.json`, written by `tests/fixtures/make-golden.mjs`).
use std::collections::HashMap;

const PAD: &str = "<pad>";
const BOS: &str = "<bos>";
const EOS: &str = "<eos>";
const SP: &str = "<sp>";
const UNK: &str = "<unk>";
const PUNCTUATION: [&str; 3] = ["_", "?", "!"];
const HIGH: u8 = 2;
const FALL: u8 = 3;
const MORA_END: [&str; 12] = ["a", "i", "u", "e", "o", "A", "I", "U", "E", "O", "N", "cl"];
const VOICELESS_ONSETS: [&str; 15] = [
    "k", "s", "t", "h", "p", "f", "sh", "ch", "ts", "ky", "hy", "py", "fy", "ty", "kw",
];
const FRICATIVES: [&str; 6] = ["s", "sh", "h", "f", "hy", "fy"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub ids: Vec<usize>,
    pub stress: Vec<usize>,
}

pub struct Frontend {
    ids: HashMap<String, usize>,
    phones: std::collections::HashSet<String>,
    pitch_values: usize,
}

struct Mora {
    onset: Vec<String>,
    end: usize,
    pitch: u8,
    after: String,
}

impl Frontend {
    pub fn new(symbols: &[String], pitch_values: usize) -> Self {
        let ids = symbols
            .iter()
            .enumerate()
            .map(|(i, s)| (s.clone(), i))
            .collect();
        let specials = [PAD, BOS, EOS, SP, UNK, "_", "?", "!"];
        let phones = symbols
            .iter()
            .filter(|s| !specials.contains(&s.as_str()))
            .cloned()
            .collect();
        Frontend {
            ids,
            phones,
            pitch_values,
        }
    }

    pub fn from_layer1(&self, layer: &[String], pitch: &[u8]) -> Option<Input> {
        if layer.len() != pitch.len() || pitch.iter().any(|&p| p > 3) {
            return None;
        }
        let named: Vec<String> = layer
            .iter()
            .map(|s| {
                if self.ids.contains_key(s) {
                    s.clone()
                } else {
                    UNK.to_owned()
                }
            })
            .collect();
        if !named.iter().any(|s| self.phones.contains(s) || s == UNK) {
            return None;
        }
        let stress: Vec<usize> = if self.pitch_values == 4 {
            pitch.iter().map(|&p| p as usize).collect()
        } else {
            pitch
                .iter()
                .map(|&p| if p == FALL { HIGH as usize } else { p as usize })
                .collect()
        };
        let out = self.devoice(&named, pitch);
        let ids = out.iter().map(|s| self.ids[s]).collect();
        Some(Input { ids, stress })
    }

    fn devoice(&self, symbols: &[String], stress: &[u8]) -> Vec<String> {
        let mut morae: Vec<Mora> = Vec::new();
        let mut onset: Vec<String> = Vec::new();
        for (i, s) in symbols.iter().enumerate() {
            if s == SP || s == EOS || PUNCTUATION.contains(&s.as_str()) {
                if let Some(last) = morae.last_mut()
                    && (last.after.is_empty() || last.after == SP)
                {
                    last.after = s.clone();
                }
                continue;
            }
            if MORA_END.contains(&s.as_str()) {
                morae.push(Mora {
                    onset: std::mem::take(&mut onset),
                    end: i,
                    pitch: stress[i],
                    after: String::new(),
                });
            } else if self.phones.contains(s) {
                onset.push(s.clone());
            }
        }
        let mut out = symbols.to_vec();
        let mut done = vec![false; morae.len()];
        fn last_onset(m: &Mora) -> Option<&str> {
            m.onset.last().map(String::as_str)
        }
        let candidate = |out: &[String], m: &Mora| {
            (out[m.end] == "i" || out[m.end] == "u")
                && last_onset(m).is_some_and(|o| VOICELESS_ONSETS.contains(&o))
        };
        let can_go = |out: &[String], k: usize| {
            let m = &morae[k];
            let after_final = matches!(m.after.as_str(), "_" | "?" | "!") || m.after == EOS;
            if after_final || k + 1 == morae.len() {
                return last_onset(m) == Some("s") && out[m.end] == "u";
            }
            let next = &morae[k + 1];
            m.pitch != FALL
                && symbols[next.end] != "cl"
                && next
                    .onset
                    .first()
                    .is_some_and(|o| VOICELESS_ONSETS.contains(&o.as_str()))
        };
        let mut k = 0;
        while k < morae.len() {
            if !candidate(&out, &morae[k]) || (k > 0 && done[k - 1]) || !can_go(&out, k) {
                k += 1;
                continue;
            }
            let after_final =
                matches!(morae[k].after.as_str(), "_" | "?" | "!") || morae[k].after == EOS;
            if k + 1 < morae.len() {
                let next = &morae[k + 1];
                if !after_final
                    && next
                        .onset
                        .first()
                        .is_some_and(|o| FRICATIVES.contains(&o.as_str()))
                    && candidate(&out, next)
                    && can_go(&out, k + 1)
                {
                    done[k + 1] = true;
                    k += 2;
                    continue;
                }
            }
            done[k] = true;
            k += 1;
        }
        for (j, m) in morae.iter().enumerate() {
            if done[j] {
                out[m.end] = out[m.end].to_uppercase();
            }
        }
        out
    }
}

const ENDS: &str = "。．！？!?…";
const OPENING: &str = "「『（(【〈《“‘";
const CLOSING: &str = "」』）)】〉》\"'”’";

fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

fn decimal_point(chars: &[char], i: usize) -> bool {
    chars[i] == '．'
        && i > 0
        && i + 1 < chars.len()
        && chars[i - 1].is_numeric()
        && chars[i + 1].is_numeric()
}

pub fn sentences(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for line in text.split(['\r', '\n']).filter(|l| !l.is_empty()) {
        let mut collapsed = String::new();
        let mut in_space = false;
        for c in line.chars() {
            if is_space(c) {
                if !in_space {
                    collapsed.push(' ');
                }
                in_space = true;
            } else {
                collapsed.push(c);
                in_space = false;
            }
        }
        let chars: Vec<char> = collapsed.trim_matches(is_space).chars().collect();
        let (mut current, mut depth, mut ended) = (String::new(), 0usize, false);
        for (i, &c) in chars.iter().enumerate() {
            if ended && (CLOSING.contains(c) || ENDS.contains(c)) {
                if let Some(last) = parts.last_mut() {
                    last.push(c);
                }
                continue;
            }
            ended = false;
            current.push(c);
            if OPENING.contains(c) {
                depth += 1;
            } else if CLOSING.contains(c) && depth > 0 {
                depth -= 1;
            } else if ENDS.contains(c) && depth == 0 && !decimal_point(&chars, i) {
                parts.push(std::mem::take(&mut current));
                ended = true;
            }
        }
        if !current.trim().is_empty() {
            parts.push(current);
        }
    }
    let has_content = |s: &str| s.chars().any(char::is_alphanumeric);
    let mut merged: Vec<String> = Vec::new();
    for part in parts {
        match merged.last_mut() {
            Some(last) if !has_content(&part) => last.push_str(&part),
            _ => merged.push(part),
        }
    }
    merged
        .into_iter()
        .filter(|p| has_content(p))
        .map(|p| p.trim().to_owned())
        .collect()
}

pub fn finished(text: &str) -> String {
    let body = text.trim_end_matches(is_space);
    if body.is_empty() {
        return text.to_owned();
    }
    let trimmed = body.trim_end_matches(|c: char| CLOSING.contains(c));
    match trimmed.chars().last() {
        Some(last) if ENDS.contains(last) || "、，,".contains(last) => text.to_owned(),
        _ => format!("{body}。"),
    }
}

pub fn shorter(text: &str) -> Vec<String> {
    let mut pieces: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        cur.push(c);
        if "、，,；;：:".contains(c) {
            pieces.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        pieces.push(cur);
    }
    if pieces.len() > 1 {
        return pieces;
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 2 {
        return Vec::new();
    }
    let half = chars.len().div_ceil(2);
    vec![
        chars[..half].iter().collect(),
        chars[half..].iter().collect(),
    ]
}

/// The loudest sample the whole clip may reach: the model sometimes peaks above 1.0, which would clip in a 16-bit file.
pub const PEAK: f32 = 0.99;

/// Scales the whole clip down where it peaks above [`PEAK`] (upstream `limitPeak`).
pub fn limit_peak(audio: &mut [f32]) {
    let loudest = audio.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
    if loudest > PEAK {
        let scale = PEAK / loudest;
        for v in audio {
            *v *= scale;
        }
    }
}
