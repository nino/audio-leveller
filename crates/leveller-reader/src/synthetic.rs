//! Recordings spelled out as text, for tests here and in the crates above.
//!
//! The model's output is a matrix of log-probabilities; these build one that
//! says a given text clearly, so the whole pipeline (routing, pinning,
//! grouping, comping) can be exercised without weights or audio. They are
//! nothing like real speech, which is why the bounds that matter belong on a
//! labelled real recording, not on these.

use crate::analysis::{Analysis, Levels, analyse};
use crate::ctc::{self, BLANK, Emissions, SEPARATOR, VOCAB, symbol};
use crate::script::ScriptDoc;

/// Emissions that say `text` clearly, one symbol per `per` frames with a
/// blank between letters and the separator between words. A `.` in the
/// text is a frame of silence (blank).
pub fn emissions_for(text: &str, per: usize) -> Emissions {
    let mut frames: Vec<usize> = Vec::new();
    for c in text.chars() {
        let s = match c {
            ' ' => SEPARATOR,
            '.' => BLANK,
            c => symbol(c).expect("a letter of the alphabet"),
        };
        for _ in 0..per {
            frames.push(s);
        }
        if c != ' ' && c != '.' {
            frames.push(BLANK);
        }
    }
    let mut logp = Vec::new();
    for s in frames {
        for k in 0..VOCAB.len() {
            logp.push(if k == s { -0.05 } else { -6.0 });
        }
    }
    Emissions::new(0.02, VOCAB.len(), logp)
}

/// Run the whole analysis on a "recording" spelled out as text. Each word
/// of `said` is spoken; `/` is a half-second pause.
pub fn analyse_said(script: &str, said: &str) -> (ScriptDoc, Analysis) {
    let doc = ScriptDoc::parse(script);
    let text: String = said
        .split(' ')
        .map(|w| if w == "/" { ".........................".to_string() } else { w.to_string() })
        .collect::<Vec<_>>()
        .join(" ");
    let e = emissions_for(&format!("..{text}.."), 2);
    let heard = ctc::greedy(&e);
    let levels = vec![-20.0f32; e.frames];
    let a = analyse(&doc, &e, &heard, &Levels { frame_db: &levels });
    (doc, a)
}

