//! Recordings spelled out as text, for tests here and in the crates above.
//!
//! The model's output is a matrix of log-probabilities; these build one that
//! says a given text clearly, so the whole pipeline (routing, pinning,
//! grouping, comping) can be exercised without weights or audio. They are
//! nothing like real speech, which is why the bounds that matter belong on a
//! labelled real recording, not on these.

use crate::analysis::{Analysis, Levels, Memo, Overrides, Take, Timeline, analyse, analyse_remembering};
use crate::ctc::{self, BLANK, Emissions, Heard, SEPARATOR, VOCAB, symbol};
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

/// The inputs of an analysis for a "recording" spelled out as text. Each
/// word of `said` is spoken; `/` is a half-second pause.
pub fn said(script: &str, said: &str) -> (ScriptDoc, Emissions, Vec<Heard>, Vec<f32>) {
    let doc = ScriptDoc::parse(script);
    let text: String = said
        .split(' ')
        .map(|w| if w == "/" { ".........................".to_string() } else { w.to_string() })
        .collect::<Vec<_>>()
        .join(" ");
    let e = emissions_for(&format!("..{text}.."), 2);
    let heard = ctc::greedy(&e);
    let levels = vec![-20.0f32; e.frames];
    (doc, e, heard, levels)
}

/// Run the whole analysis on a [`said`] recording.
pub fn analyse_said(script: &str, text: &str) -> (ScriptDoc, Analysis) {
    let (doc, e, heard, levels) = said(script, text);
    let a = analyse(&doc, &e, &heard, &Levels { frame_db: &levels });
    (doc, a)
}

/// Run the whole analysis on a [`said`] recording with takes after it, each
/// what was said in it and the script words it was recorded for.
pub fn analyse_takes(script: &str, text: &str, takes: &[(&str, Option<(usize, usize)>)]) -> (ScriptDoc, Analysis) {
    let (doc, mut e, mut heard, _) = said(script, text);
    let recording = e.seconds(e.frames);
    let mut timeline = Vec::new();
    for &(text, words) in takes {
        let (_, take, own, _) = said(script, text);
        let at = e.frames + 50;
        e.extend_at(at, &take);
        heard.extend(own.into_iter().map(|h| Heard { start: h.start + at, end: h.end + at, ..h }));
        timeline.push(Take { start: e.seconds(at), end: e.seconds(e.frames), words });
    }
    let levels = vec![-20.0f32; e.frames];
    let a = analyse_remembering(
        &doc,
        &e,
        &heard,
        &Levels { frame_db: &levels },
        Timeline { recording, takes: &timeline },
        &Overrides::default(),
        &Memo::default(),
    );
    (doc, a)
}
