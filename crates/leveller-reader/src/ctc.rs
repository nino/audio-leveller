//! What the acoustic model heard, and two ways of reading it.
//!
//! The model (wav2vec2, run in `leveller-model`) produces one row of
//! log-probabilities over its alphabet every 20 ms. Everything here works on
//! that matrix and nothing else, so it is tested with matrices built by hand
//! and never needs the weights.
//!
//! - [`greedy`] reads the most likely symbol per frame, with no idea what the
//!   script says. It is the only part of the pipeline that has not been told
//!   what it should hear, which makes it the honest witness when the read and
//!   the script disagree.
//! - [`force_align`] asks where a *given* text sits in a stretch of frames.
//!   It is total and monotone, so it is only asked about short stretches whose
//!   text is already known from routing; over a whole recording with retakes
//!   it would produce a plausible path that is silently wrong.

use serde::{Deserialize, Serialize};

/// The model's alphabet, by output index. Index 0 is the CTC blank (the
/// tokeniser's padding symbol), 1–3 are special tokens the model never emits
/// in practice, and 4 is the word separator.
pub const VOCAB: [char; 32] = [
    '_', '<', '>', '?', '|', 'e', 't', 'a', 'o', 'n', 'i', 'h', 's', 'r', 'd', 'l', 'u', 'm', 'w', 'c', 'f',
    'g', 'y', 'p', 'b', 'v', 'k', '\'', 'x', 'j', 'q', 'z',
];
pub const BLANK: usize = 0;
pub const SEPARATOR: usize = 4;

/// The output index of a spoken character, or `None` for anything the model
/// has no symbol for.
pub fn symbol(c: char) -> Option<usize> {
    let c = c.to_ascii_lowercase();
    VOCAB
        .iter()
        .skip(SEPARATOR + 1)
        .position(|v| *v == c)
        .map(|p| p + SEPARATOR + 1)
}

/// Frame-by-frame log-probabilities, row-major `[frame][symbol]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Emissions {
    pub frame_sec: f64,
    pub symbols: usize,
    pub frames: usize,
    pub logp: Vec<f32>,
}

impl Emissions {
    pub fn new(frame_sec: f64, symbols: usize, logp: Vec<f32>) -> Self {
        let frames = logp.len() / symbols.max(1);
        Self {
            frame_sec,
            symbols,
            frames,
            logp,
        }
    }

    /// Put what was heard in another recording at `frame`, with nothing heard
    /// between the end of this one and there.
    ///
    /// # Panics
    /// If `frame` is inside this one, or the two have different alphabets.
    pub fn extend_at(&mut self, frame: usize, other: &Self) {
        assert!(frame >= self.frames && other.symbols == self.symbols, "a recording goes after the ones before it");
        for _ in self.frames..frame {
            // Certain of a blank, as the model all but is of silence.
            self.logp.extend((0..self.symbols).map(|s| if s == BLANK { 0.0 } else { -30.0 }));
        }
        self.logp.extend_from_slice(&other.logp);
        self.frames = frame + other.frames;
    }

    pub fn row(&self, frame: usize) -> &[f32] {
        &self.logp[frame * self.symbols..(frame + 1) * self.symbols]
    }

    pub fn seconds(&self, frame: usize) -> f64 {
        frame as f64 * self.frame_sec
    }

    pub fn frame_at(&self, seconds: f64) -> usize {
        ((seconds / self.frame_sec).round().max(0.0) as usize).min(self.frames)
    }

    /// Mean of each frame's best log-probability over a span: how clearly the
    /// model heard *something* there, whatever it was.
    pub fn clarity(&self, from: usize, to: usize) -> f32 {
        let to = to.min(self.frames);
        if from >= to {
            return f32::NEG_INFINITY;
        }
        let sum: f32 = (from..to)
            .map(|t| self.row(t).iter().copied().fold(f32::NEG_INFINITY, f32::max))
            .sum();
        sum / (to - from) as f32
    }
}

/// A word as the greedy reading heard it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Heard {
    pub text: String,
    /// First and one-past-last frame of its letters.
    pub start: usize,
    pub end: usize,
    /// Mean best log-probability over its frames.
    pub score: f32,
}

/// The most likely symbol in every frame, repeats collapsed and blanks
/// dropped, cut into words at the separator.
pub fn greedy(emissions: &Emissions) -> Vec<Heard> {
    let mut words = Vec::new();
    let mut current: Option<Heard> = None;
    let mut previous = BLANK;
    let finish = |word: Option<Heard>, words: &mut Vec<Heard>| {
        if let Some(mut w) = word {
            w.score = emissions.clarity(w.start, w.end);
            words.push(w);
        }
    };
    for t in 0..emissions.frames {
        let row = emissions.row(t);
        let best = argmax(row);
        if best == SEPARATOR {
            finish(current.take(), &mut words);
        } else if best > SEPARATOR {
            match current.as_mut() {
                Some(word) => {
                    if best != previous {
                        word.text.push(VOCAB[best]);
                    }
                    word.end = t + 1;
                }
                None => {
                    current = Some(Heard {
                        text: VOCAB[best].to_string(),
                        start: t,
                        end: t + 1,
                        score: 0.0,
                    });
                }
            }
        }
        previous = best;
    }
    finish(current.take(), &mut words);
    words
}

fn argmax(row: &[f32]) -> usize {
    let mut best = 0;
    for (i, v) in row.iter().enumerate() {
        if *v > row[best] {
            best = i;
        }
    }
    best
}

/// Where one word of a forced alignment fell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub start: usize,
    pub end: usize,
    /// Mean log-probability of the path through the word's letters: how well
    /// the *script's* spelling explains this audio.
    pub score: f32,
}

/// Force a known sequence of words onto frames `from..to`.
///
/// Each word is a list of model symbols. The usual CTC topology: a blank may
/// sit between any two symbols, a symbol may last several frames, and the
/// separator between two words may be skipped, because the model does not
/// always emit one when words run together. Returns `None` when the frames are
/// too few to hold the letters, which is the caller's signal to keep the
/// routing's own timings.
pub fn force_align(emissions: &Emissions, from: usize, to: usize, words: &[Vec<usize>]) -> Option<Vec<Placed>> {
    let to = to.min(emissions.frames);
    if words.is_empty() || words.iter().any(Vec::is_empty) || from >= to {
        return None;
    }
    // Labels with blanks around every one, as CTC lays them out.
    let mut labels = vec![BLANK];
    let mut owner = vec![usize::MAX];
    for (w, word) in words.iter().enumerate() {
        if w > 0 {
            labels.push(SEPARATOR);
            owner.push(usize::MAX);
            labels.push(BLANK);
            owner.push(usize::MAX);
        }
        for &s in word {
            labels.push(s);
            owner.push(w);
            labels.push(BLANK);
            owner.push(usize::MAX);
        }
    }
    let states = labels.len();
    let frames = to - from;
    let letters: usize = words.iter().map(Vec::len).sum();
    if frames < letters {
        return None;
    }

    // Which earlier states can lead to each state.
    let steps: Vec<Vec<usize>> = (0..states)
        .map(|s| {
            let mut from = vec![0];
            if s >= 1 {
                from.push(1);
            }
            if s >= 2 && labels[s] != BLANK && labels[s] != labels[s - 2] {
                from.push(2);
            }
            // Skipping a separator: from the last letter of the previous word
            // straight to the first letter of this one.
            if s >= 4
                && labels[s] != BLANK
                && labels[s - 2] == SEPARATOR
                && labels[s - 4] != labels[s]
            {
                from.push(4);
            }
            from
        })
        .collect();

    let mut score = vec![f32::NEG_INFINITY; states];
    let mut back = vec![0u8; frames * states];
    let first = emissions.row(from);
    score[0] = first[labels[0]];
    score[1] = first[labels[1]];
    let mut next = vec![f32::NEG_INFINITY; states];
    for t in 1..frames {
        let row = emissions.row(from + t);
        for s in 0..states {
            let mut best = f32::NEG_INFINITY;
            let mut step = 0u8;
            for &k in &steps[s] {
                let v = score[s - k];
                if v > best {
                    best = v;
                    step = k as u8;
                }
            }
            next[s] = best + row[labels[s]];
            back[t * states + s] = step;
        }
        std::mem::swap(&mut score, &mut next);
    }

    let end = if score[states - 1] >= score[states - 2] { states - 1 } else { states - 2 };
    if !score[end].is_finite() {
        return None;
    }
    let mut path = vec![0usize; frames];
    let mut s = end;
    for t in (0..frames).rev() {
        path[t] = s;
        if t > 0 {
            s -= back[t * states + s] as usize;
        }
    }

    let mut placed: Vec<Option<(usize, usize, f32, usize)>> = vec![None; words.len()];
    for (t, &s) in path.iter().enumerate() {
        let w = owner[s];
        if w == usize::MAX {
            continue;
        }
        let lp = emissions.row(from + t)[labels[s]];
        let entry = placed[w].get_or_insert((from + t, from + t + 1, 0.0, 0));
        entry.1 = from + t + 1;
        entry.2 += lp;
        entry.3 += 1;
    }
    placed
        .into_iter()
        .map(|p| {
            p.map(|(start, end, sum, n)| Placed {
                start,
                end,
                score: sum / n.max(1) as f32,
            })
        })
        .collect()
}

/// Spell a spoken token in model symbols. `None` when a character has no
/// symbol, which the script's expansion should already have prevented.
pub fn spell(token: &str) -> Option<Vec<usize>> {
    token.chars().map(symbol).collect()
}

/// How much better the greedy reading explains frames `f0..f1` than the
/// given spelling does, in nats per written letter. Small means the
/// spelling fits: the analysis asks it about the script's word, to tell a
/// misreading from the decoder's spelling, and [`crate::vocabulary`] asks it
/// about the script's rare words, to decide whether to hear one.
///
/// Per letter rather than per frame, because most frames of any word are
/// blanks that both readings share: averaged over frames, "cold" for "old"
/// would vanish into the silence around it.
pub fn margin(emissions: &Emissions, f0: usize, f1: usize, spelled: &[Vec<usize>]) -> Option<f32> {
    let letters: usize = spelled.iter().map(Vec::len).sum();
    // A little room either side: the pinned span is tight around the letters.
    let lo = f0.saturating_sub(2);
    let hi = (f1 + 2).min(emissions.frames);
    let placed = force_align(emissions, lo, hi, spelled)?;
    let script_total: f32 = placed.iter().map(|p| p.score * (p.end - p.start) as f32).sum();
    let best_total: f32 = placed
        .iter()
        .map(|p| emissions.clarity(p.start, p.end) * (p.end - p.start) as f32)
        .sum();
    // The greedy reading may have put letters outside the script word's own
    // frames (the "c" of "cold" before the "o" of "old"); count the clearest
    // frames of the heard word that the forced path spent on blanks. Only the
    // heard word's own frames: the padding may hold a neighbour's letters.
    let outside: Vec<f32> = (f0..f1)
        .filter(|&t| !placed.iter().any(|p| t >= p.start && t < p.end))
        .map(|t| {
            let row = emissions.row(t);
            let best_letter = row[SEPARATOR + 1..].iter().copied().fold(f32::NEG_INFINITY, f32::max);
            best_letter - row[BLANK]
        })
        .filter(|gain| *gain > 0.0)
        .collect();
    let missed: f32 = outside.iter().sum();
    Some(((best_total - script_total).max(0.0) + missed) / letters.max(1) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::emissions_for;

    #[test]
    fn the_alphabet_round_trips() {
        assert_eq!(symbol('E'), Some(5));
        assert_eq!(symbol('\''), Some(27));
        assert_eq!(symbol('z'), Some(31));
        assert_eq!(symbol('|'), None);
        assert_eq!(symbol('1'), None);
    }

    #[test]
    fn greedy_reads_words_and_their_frames() {
        let e = emissions_for("..the cat.. sat", 2);
        let heard = greedy(&e);
        let texts: Vec<_> = heard.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, ["the", "cat", "sat"]);
        assert_eq!(heard[0].start, 4, "after four frames of silence");
        assert!(heard[0].end <= heard[1].start);
        assert!(heard.iter().all(|h| h.score > -0.1));
    }

    #[test]
    fn greedy_keeps_double_letters_split_by_a_blank() {
        let e = emissions_for("all", 1);
        assert_eq!(greedy(&e)[0].text, "all");
    }

    #[test]
    fn forced_alignment_finds_each_word() {
        let e = emissions_for("...one two..... three..", 2);
        let words: Vec<Vec<usize>> = ["one", "two", "three"].iter().map(|w| spell(w).unwrap()).collect();
        let placed = force_align(&e, 0, e.frames, &words).expect("an alignment");
        let heard = greedy(&e);
        for (p, h) in placed.iter().zip(&heard) {
            assert!(p.start.abs_diff(h.start) <= 1, "{p:?} vs {h:?}");
            assert!(p.end.abs_diff(h.end) <= 2, "{p:?} vs {h:?}");
            assert!(p.score > -0.5);
        }
    }

    #[test]
    fn a_wrong_script_scores_worse_than_the_right_one() {
        let e = emissions_for("..cat..", 2);
        let right = force_align(&e, 0, e.frames, &[spell("cat").unwrap()]).unwrap();
        let wrong = force_align(&e, 0, e.frames, &[spell("dog").unwrap()]).unwrap();
        assert!(right[0].score > wrong[0].score + 2.0);
    }

    #[test]
    fn too_few_frames_is_a_refusal_not_a_guess() {
        let e = emissions_for("ab", 1);
        assert!(force_align(&e, 0, 2, &[spell("abcdef").unwrap()]).is_none());
    }
}
