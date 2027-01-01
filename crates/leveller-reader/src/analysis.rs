//! From a route to what a person reviews: passes, divergences, retake groups
//! and the suggested comp for each group.
//!
//! The route says, for every heard word, which script token it was an attempt
//! at, and where the reader went back. Everything here is a transformation of
//! that:
//!
//! - A **pass** is a run of the route with no backward jump: one continuous
//!   attempt at one stretch of the script.
//! - Word timings are then **pinned** by forcing the script's own spelling onto
//!   short stretches of frames that routing has already paired with known
//!   words. Short spans are where forced alignment is trustworthy, and the
//!   forced score also says how well the script explains the audio, which is
//!   what separates a misreading from the greedy decoder's spelling.
//! - A **divergence** is a word read differently, a word skipped, or words
//!   added.
//! - A **retake group** is a stretch of script read by more than one pass. Its
//!   *suggested comp* chooses, word by word, which pass to keep, with a small
//!   dynamic program over script positions (see [`suggest`]).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::ctc::{self, Emissions, Heard};
use crate::route::{self, Costs, Step, Target, distance, is_filler};
use crate::script::{Boundary, ScriptDoc, spoken_form};

/// One script word as one pass read it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadWord {
    pub word: usize,
    /// Seconds into the recording.
    pub start: f64,
    pub end: f64,
    /// What the greedy decode heard, when it is not the script's spelling.
    pub heard: Option<String>,
    /// Silence (or at least no aligned speech) before and after the word, in
    /// this pass: where a cut can go.
    pub gap_before: f64,
    pub gap_after: f64,
    /// Whether the times were pinned by forced alignment, rather than taken
    /// from the greedy decode.
    pub pinned: bool,
    /// Where the greedy decode put it, before pinning. A misreading's extra
    /// letters can sit outside the pinned span of the written word, so this
    /// is the span a divergence is judged over.
    pub heard_span: (f64, f64),
    /// Heard as another reading of the script than the one the aligner looks
    /// for ([`crate::readings`]). Only for the analysis: the divergences
    /// report what it means.
    #[serde(skip)]
    pub(crate) said: Option<SaidAs>,
}

/// How a word was read where it was read another way than the aligner's.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SaidAs {
    /// What was said, as the decoder spelled it.
    text: String,
    /// The first script word of what was said; any others it covers are
    /// followers.
    lead: bool,
    group: usize,
    /// The script's spelling it was taken for.
    written: Vec<String>,
    minor: bool,
}

/// Heard words that are not in the script, in one place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inserted {
    /// The script word they come before (the script's length when after the
    /// last word).
    pub before: usize,
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// Only "um", "uh" and the like.
    pub filler: bool,
    /// Where each of its words starts, so a correction can name one.
    #[serde(default)]
    pub starts: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pass {
    /// Its number, counting from 1 in recording order.
    pub number: usize,
    pub start: f64,
    pub end: f64,
    /// Script words `from..to`.
    pub from: usize,
    pub to: usize,
    pub words: Vec<ReadWord>,
    pub inserted: Vec<Inserted>,
    /// The last word stops short of its spelling, as a word broken off by a
    /// restart does.
    pub truncated: bool,
    /// Mean level of its speech, in dB relative to the recording's median
    /// pass. A pass far below the others is usually muttered, not read.
    pub level_offset_db: f32,
    pub words_per_sec: f64,
    /// The take it is in, as an index into [`Analysis::takes`]; none for the
    /// chapter's own recording.
    #[serde(default)]
    pub take: Option<usize>,
}

impl Pass {
    pub fn read(&self, word: usize) -> Option<&ReadWord> {
        if word < self.from || word >= self.to {
            return None;
        }
        self.words
            .binary_search_by_key(&word, |w| w.word)
            .ok()
            .map(|k| &self.words[k])
    }

    pub fn reads(&self, word: usize) -> bool {
        self.read(word).is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Substitution,
    Insertion,
    Deletion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Class {
    /// A different word from the one written.
    Misreading,
    /// a/the, toward/towards, a near miss: usually fine.
    Minor,
    /// um, uh.
    Disfluency,
    /// Words begun or repeated and then read again properly.
    FalseStart,
    /// Words added that are not in the script.
    Aside,
    /// Words not read.
    Skip,
    /// The acoustics do not support any confident reading. A statement about
    /// the tool, not about the read.
    Uncertain,
}

impl Class {
    pub const ALL: [Self; 7] = [
        Self::Misreading,
        Self::Skip,
        Self::Aside,
        Self::FalseStart,
        Self::Disfluency,
        Self::Minor,
        Self::Uncertain,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Misreading => "misreading",
            Self::Minor => "minor",
            Self::Disfluency => "filler",
            Self::FalseStart => "false start",
            Self::Aside => "added words",
            Self::Skip => "skipped",
            Self::Uncertain => "uncertain",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Divergence {
    /// Stable across runs on the same input: kind, pass and word.
    pub id: String,
    pub pass: usize,
    pub kind: Kind,
    pub class: Class,
    /// Script words `from..to`; for an insertion both are the word it
    /// precedes.
    pub from: usize,
    pub to: usize,
    pub start: f64,
    pub end: f64,
    pub heard: String,
    /// 0 to 1. Low means the aligner is unsure, not that the reader was wrong.
    pub confidence: f32,
    /// One sentence on why it was classed this way.
    pub why: String,
    /// For added words, where the reader would have gone back if this were
    /// a retake: the first of them that, with the rest, reads the script
    /// just before. A leading word that belongs to the abandoned reading
    /// ("took *the*, Mr. Bucket took") stays with it. Where the added words
    /// are instead a first go at what follows ("miss brown, Mrs Brown"), the
    /// reader went back where they end.
    #[serde(default)]
    pub retake_at: Option<f64>,
}

/// The person's corrections to what was taken for a retake, as times in the
/// recording, so they survive a new analysis that renumbers everything else.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Overrides {
    /// The reader went back here.
    pub retakes: Vec<f64>,
    /// And did not go back anywhere in these spans.
    pub not_retakes: Vec<(f64, f64)>,
    /// What was really said over a stretch, where the transcript misheard
    /// it.
    #[serde(default)]
    pub said: Vec<Said>,
}

/// The words the person says were spoken from `start` to `end` seconds of
/// the recording. They stand in for whatever the transcript heard there,
/// before routing, so a correction moves everything that follows from what
/// was heard: which words are misread, which are added, and where a retake
/// goes back to. Correcting a divergence's label alone could do none of that.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Said {
    pub start: f64,
    pub end: f64,
    /// As the person typed it: written out by the script's own rules, so
    /// "Mrs" or "1984" can be typed as they would be in the script.
    pub text: String,
}

impl Said {
    /// Whether a word heard from `t` seconds is one this correction
    /// replaces. By its start, with the slack a selection made on the
    /// pinned words needs against the transcript's own timings.
    pub fn covers(&self, t: f64) -> bool {
        (self.start - OVERRIDE_SLACK..self.end).contains(&t)
    }

    /// The words of `text` as the model's alphabet spells them, or the
    /// first typed word that has no such spelling. Nothing typed is no
    /// words: the stretch was silence, or noise the transcript took for
    /// speech.
    pub fn words(text: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for typed in text.split_whitespace() {
            // Capitalised, so "mrs" typed in a hurry is the title it would
            // be in the script; nothing else the expansion knows depends on
            // case.
            let mut chars = typed.chars();
            let typed_title: String = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
            let spoken = spoken_form(&typed_title).0;
            if spoken.is_empty() || spoken.iter().any(|w| ctc::spell(w).is_none()) {
                return Err(typed.to_string());
            }
            out.extend(spoken);
        }
        Ok(out)
    }
}

/// How far a heard word may start from a time and still be the word meant.
const OVERRIDE_SLACK: f64 = 0.03;

impl Overrides {
    pub fn is_empty(&self) -> bool {
        self.retakes.is_empty() && self.not_retakes.is_empty() && self.said.is_empty()
    }

    /// Say what was spoken over `start..end`, in place of any earlier
    /// correction that overlaps it. The stretch should cover those whole:
    /// see [`Self::said_around`].
    pub fn mark_said(&mut self, start: f64, end: f64, text: &str) {
        self.said.retain(|s| s.end <= start || s.start >= end);
        self.said.push(Said { start, end, text: text.split_whitespace().collect::<Vec<_>>().join(" ") });
        self.said.sort_by(|a, b| a.start.total_cmp(&b.start));
    }

    /// `start..end`, widened to take in whole any correction it overlaps,
    /// so a new one replaces the words of an earlier one rather than
    /// leaving part of its stretch to the transcript again.
    pub fn said_around(&self, mut start: f64, mut end: f64) -> (f64, f64) {
        for s in &self.said {
            if s.end > start && s.start < end {
                start = start.min(s.start);
                end = end.max(s.end);
            }
        }
        (start, end)
    }

    /// The heard words with the person's corrections in place of what the
    /// transcript heard under them. Each correction's words are forced onto
    /// its stretch of frames, so they get real timings; where they will not
    /// fit (more letters than frames), they share the stretch evenly.
    fn heard_with_said(&self, heard: &[Heard], emissions: &Emissions, sections: &[(f64, f64)]) -> Vec<Heard> {
        // A correction the model cannot spell changes nothing: taking the
        // transcript's words away with nothing in their place would make
        // them skipped words nobody skipped.
        // Nor does one made in a take that was since taken out: it is kept,
        // for the take to come back to, and its words are nowhere.
        let there = |s: &&Said| sections.iter().any(|&(start, end)| s.start < end && s.end > start);
        let said: Vec<(&Said, Vec<String>)> = self.said.iter().filter(there).filter_map(|s| Some((s, Said::words(&s.text).ok()?))).collect();
        if said.is_empty() {
            return heard.to_vec();
        }
        let sec = |frame: usize| emissions.seconds(frame);
        let mut out: Vec<Heard> = heard.iter().filter(|h| !said.iter().any(|(s, _)| s.covers(sec(h.start)))).cloned().collect();
        for (s, words) in said {
            if words.is_empty() {
                continue;
            }
            let f0 = emissions.frame_at(s.start);
            let f1 = emissions.frame_at(s.end).max(f0 + 1);
            let spelled: Vec<Vec<usize>> = words.iter().filter_map(|w| ctc::spell(w)).collect();
            let placed = ctc::force_align(emissions, f0, f1, &spelled);
            let n = words.len();
            for (k, text) in words.into_iter().enumerate() {
                let (start, end, score) = match &placed {
                    Some(p) => (p[k].start, p[k].end.max(p[k].start + 1), p[k].score),
                    None => {
                        let start = f0 + (f1 - f0) * k / n;
                        (start, (f0 + (f1 - f0) * (k + 1) / n).max(start + 1), 0.0)
                    }
                };
                out.push(Heard { text, start, end, score });
            }
        }
        out.sort_by_key(|h| h.start);
        out
    }

    /// These with every moment in `when` put `by` seconds later.
    pub(crate) fn moved(&self, when: &Range<f64>, by: f64) -> Self {
        let later = |t: f64| if when.contains(&t) { t + by } else { t };
        Self {
            retakes: self.retakes.iter().map(|&t| later(t)).collect(),
            not_retakes: self.not_retakes.iter().map(|&(a, b)| (later(a), later(b))).collect(),
            said: self.said.iter().map(|s| Said { start: later(s.start), end: later(s.end), ..s.clone() }).collect(),
        }
    }

    /// These up to `at`, and from there on those `then` were.
    #[must_use]
    pub fn up_to(&self, at: f64, then: &Self) -> Self {
        let before = |t: f64| t < at;
        let mut out = self.clone();
        out.retakes.retain(|&t| before(t));
        out.not_retakes.retain(|s| before(s.0));
        out.said.retain(|s| before(s.start));
        out.retakes.extend(then.retakes.iter().filter(|&&t| !before(t)));
        out.not_retakes.extend(then.not_retakes.iter().filter(|s| !before(s.0)));
        out.said.extend(then.said.iter().filter(|s| !before(s.start)).cloned());
        out
    }

    /// Mark a retake at `at`, undoing any "not a retake" that covered it.
    pub fn mark_retake(&mut self, at: f64) {
        self.not_retakes.retain(|&(a, b)| !(a - OVERRIDE_SLACK..=b + OVERRIDE_SLACK).contains(&at));
        if !self.retakes.iter().any(|t| (t - at).abs() < OVERRIDE_SLACK) {
            self.retakes.push(at);
        }
    }

    /// Mark `from..to` as read once, undoing any retake marked inside it.
    pub fn mark_not_retake(&mut self, from: f64, to: f64) {
        self.retakes.retain(|t| !(from - OVERRIDE_SLACK..=to + OVERRIDE_SLACK).contains(t));
        self.not_retakes.push((from, to));
    }

    /// The route's hints from the corrections made in the recording that
    /// `heard` is from, which lies within `span` of the timeline.
    fn hints(&self, heard: &[Heard], sec: impl Fn(usize) -> f64 + Copy, span: (f64, f64)) -> route::Hints {
        // Row `h` is the point just before heard word `h`.
        let first_from = |t: f64| heard.iter().position(|h| sec(h.start) >= t - OVERRIDE_SLACK);
        route::Hints {
            force: self.retakes.iter().filter(|&&t| (span.0..span.1).contains(&t)).filter_map(|&t| first_from(t)).collect(),
            forbid: self
                .not_retakes
                .iter()
                .flat_map(|&(a, b)| {
                    (0..=heard.len()).filter(move |&h| {
                        let t = heard.get(h).map_or(f64::INFINITY, |w| sec(w.start));
                        // The row after the span's last word too, so the
                        // route cannot go back just as the span ends.
                        let previous = h.checked_sub(1).and_then(|p| heard.get(p)).map_or(f64::NEG_INFINITY, |w| sec(w.start));
                        (a - OVERRIDE_SLACK..=b + OVERRIDE_SLACK).contains(&t)
                            || (a - OVERRIDE_SLACK..=b + OVERRIDE_SLACK).contains(&previous)
                    })
                })
                .collect(),
        }
    }
}

/// A recording made after the chapter's own, to replace some of its words.
///
/// It sits on the chapter's timeline past the end of that recording, with a
/// gap between them, so that a moment of any of a chapter's audio is one
/// number. Everything that names a moment (a cut, a trim, a correction, a
/// piece of the edit) then works in a take without knowing it is one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Take {
    /// Seconds of the timeline.
    pub start: f64,
    pub end: f64,
    /// Script words `from..to` it was recorded for. None when the script has
    /// changed since and they are no longer in it: then it counts wherever it
    /// reads, and is preferred nowhere.
    pub words: Option<(usize, usize)>,
}

/// What was recorded for a chapter: where its own recording ends, and the
/// takes after it, in order.
#[derive(Clone, Copy, Debug)]
pub struct Timeline<'a> {
    pub recording: f64,
    pub takes: &'a [Take],
}

impl<'a> Timeline<'a> {
    /// Only the chapter's own recording.
    pub fn of(emissions: &Emissions) -> Self {
        Self { recording: emissions.seconds(emissions.frames), takes: &[] }
    }

    /// Each recording's start and end, the chapter's own first.
    fn sections(&self) -> Vec<(f64, f64)> {
        std::iter::once((0.0, self.recording)).chain(self.takes.iter().map(|t| (t.start, t.end))).collect()
    }
}

/// A backward jump between two passes, and what in the audio supports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Jump {
    /// The pass it ends (index into `passes`).
    pub after: usize,
    pub from_word: usize,
    pub to_word: usize,
    pub gap: f64,
    /// Pause, cut-off word, filled pause, level step. Empty means nothing in
    /// the audio marks a restart.
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetakeGroup {
    pub id: String,
    /// Script words `from..to`: the stretch read more than once, with one word
    /// of context on each side where there is one.
    pub from: usize,
    pub to: usize,
    /// Indices into `passes` of the passes that read any of it, in recording
    /// order.
    pub passes: Vec<usize>,
    /// For each word, the pass (index into `passes`) the suggested comp takes
    /// it from. `None` where no pass read the word.
    pub suggested: Vec<Option<usize>>,
    pub confidence: f32,
    /// Why the group exists: the jumps that made it, and what supports them.
    pub notes: Vec<String>,
    /// A jump into it has nothing in the audio to mark a restart, and the
    /// script repeats itself there. Reported, never applied in bulk.
    pub doubtful: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    /// The chapter's own recording's length, which is where the timeline of
    /// a chapter without takes ends.
    pub duration: f64,
    /// What was recorded after it: see [`Take`].
    #[serde(default)]
    pub takes: Vec<Take>,
    pub passes: Vec<Pass>,
    pub jumps: Vec<Jump>,
    pub divergences: Vec<Divergence>,
    pub groups: Vec<RetakeGroup>,
    /// Script words `from..to` no pass read.
    pub unread: Vec<(usize, usize)>,
    /// The reader's own pause after a word, by what follows it in the script:
    /// within a phrase, at a comma, at a sentence end, at a paragraph end.
    pub pauses: Pauses,
    /// Mean clarity of the heard words: how well the model could hear this
    /// recording at all.
    pub clarity: f32,
}

impl Analysis {
    /// The first of a script's `words` that the chapter's own recording has
    /// not come to, or none when it is read to the end.
    ///
    /// Not the one after the last word read: a stray "the end", or a remark
    /// about tomorrow, can be taken for the last line of a chapter that is
    /// half read. Nor the first that was not: a word left out on page one is
    /// not where the reading stopped. It is where the most was read before
    /// and the least after, a word read weighing as much as several not; and
    /// past any words from there on that a take has read already.
    pub fn read_until(&self, words: usize) -> Option<usize> {
        const READ: i64 = 4;
        let mut read = vec![false; words];
        for r in self.passes.iter().filter(|p| p.take.is_none()).flat_map(|p| &p.words) {
            if let Some(read) = read.get_mut(r.word) {
                *read = true;
            }
        }
        let (mut until, mut most, mut so_far) = (0, 0, 0);
        for (w, read) in read.iter().enumerate() {
            so_far += if *read { READ } else { -1 };
            if so_far > most {
                (until, most) = (w + 1, so_far);
            }
        }
        let in_a_take = |w: usize| self.passes.iter().any(|p| p.take.is_some() && p.words.iter().any(|r| r.word == w));
        (until..words).find(|&w| !in_a_take(w))
    }

    /// Where the timeline ends, takes and all.
    pub fn end(&self) -> f64 {
        self.takes.last().map_or(self.duration, |t| t.end.max(self.duration))
    }

    /// The take a moment of the timeline is in, as an index into `takes`.
    pub fn take_at(&self, seconds: f64) -> Option<usize> {
        self.takes.iter().rposition(|t| seconds >= t.start - 1e-9)
    }

    /// Whether a moment of the timeline is in any recording, and not where a
    /// take was that has since been taken out.
    pub fn holds(&self, seconds: f64) -> bool {
        seconds <= self.duration + 1e-6 || self.take_at(seconds).is_some_and(|t| seconds <= self.takes[t].end + 1e-6)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pauses {
    pub word: f64,
    pub phrase: f64,
    pub sentence: f64,
    pub paragraph: f64,
}

impl Pauses {
    pub fn after(&self, boundary: Boundary) -> f64 {
        match boundary {
            Boundary::Word => self.word,
            Boundary::Phrase => self.phrase,
            Boundary::Sentence => self.sentence,
            Boundary::Paragraph => self.paragraph,
        }
    }
}

/// What the analysis needs besides the script and the model's output.
pub struct Levels<'a> {
    /// Level of each emission frame in dB, from the recording itself.
    pub frame_db: &'a [f32],
}

/// Below this many nats per letter, the script's own spelling explains the
/// audio about as well as the greedy reading does, so a "substitution" is the
/// decoder's spelling and not the reader's.
const MARGIN_NOISE: f32 = 0.5;
/// Above this, the audio is clearly not the written word. Both margins are
/// reasoned from the shape of the scores, not fitted; the labelled fixture the
/// plan calls for is what should set them.
pub(crate) const MARGIN_MISREAD: f32 = 1.5;
/// Greedy-only fallback: a normalised edit distance this small is spelling.
const DISTANCE_NOISE: f32 = 0.25;
/// Clarity below which a span is "could not follow", not a reading error.
const UNCERTAIN_CLARITY: f32 = -1.2;
/// A pause this long at a jump is evidence of a deliberate restart.
const RESTART_PAUSE: f64 = 0.25;
/// Contested runs closer than this many words are one decision.
const MERGE_GAP: usize = 3;
/// Words per forced-alignment chunk.
const PIN_CHUNK: usize = 24;

/// Words a reader swaps for the written one without changing what it says:
/// articles, and the forms that British and American English spell or say
/// differently. Compared exactly: one letter is the difference between
/// "burned" and "turned".
const MINOR_PAIRS: [(&str, &str); 22] = [
    ("a", "the"),
    ("an", "the"),
    ("a", "an"),
    ("toward", "towards"),
    ("forward", "forwards"),
    ("upward", "upwards"),
    ("downward", "downwards"),
    ("backward", "backwards"),
    ("afterward", "afterwards"),
    ("onward", "onwards"),
    ("inward", "inwards"),
    ("outward", "outwards"),
    ("amongst", "among"),
    ("whilst", "while"),
    ("till", "until"),
    ("okay", "ok"),
    ("learnt", "learned"),
    ("spelt", "spelled"),
    ("burnt", "burned"),
    ("dreamt", "dreamed"),
    ("leapt", "leaped"),
    ("got", "gotten"),
];

const FUNCTION_WORDS: [&str; 24] = [
    "a", "an", "the", "of", "to", "in", "on", "at", "and", "or", "but", "is", "was", "it", "that", "for",
    "as", "with", "by", "be", "are", "so", "then", "just",
];

pub fn analyse(script: &ScriptDoc, emissions: &Emissions, heard: &[Heard], levels: &Levels) -> Analysis {
    analyse_with(script, emissions, heard, levels, &Overrides::default())
}

/// [`analyse`], with the person's corrections to the retakes.
pub fn analyse_with(
    script: &ScriptDoc,
    emissions: &Emissions,
    heard: &[Heard],
    levels: &Levels,
    overrides: &Overrides,
) -> Analysis {
    analyse_remembering(script, emissions, heard, levels, Timeline::of(emissions), overrides, &Memo::default())
}

/// The forced alignments an analysis has worked out, kept for the next
/// analysis of the same emissions.
///
/// Pinning words to the audio is a third of an analysis, and a correction to
/// the retakes reroutes only the passes around it: every other stretch of
/// words is pinned to the same frames as before, with the same answer. So
/// the app keeps one of these with the emissions it belongs to, and a
/// correction aligns only what it moved. It must not be shared between
/// different emissions, whose alignments differ.
#[derive(Debug, Default)]
pub struct Memo {
    aligned: Mutex<HashMap<AlignKey, Option<Vec<ctc::Placed>>>>,
}

/// The frames and the spelled words of one forced alignment.
type AlignKey = (usize, usize, Vec<Vec<usize>>);

/// How many alignments a [`Memo`] keeps before it starts again. A chapter
/// needs a few thousand; this bounds what a long session of corrections,
/// each adding the few it moved, can grow to.
const MEMO_LIMIT: usize = 100_000;

impl Memo {
    /// The alignments that lie in the first `frames` frames, for emissions
    /// that are the same as these up to there and differ after.
    #[must_use]
    pub fn up_to(&self, frames: usize) -> Self {
        let aligned = self.aligned.lock().expect("the memo lock");
        let kept = aligned.iter().filter(|(k, _)| k.1 <= frames).map(|(k, v)| (k.clone(), v.clone())).collect();
        Self { aligned: Mutex::new(kept) }
    }

    fn force_align(&self, emissions: &Emissions, from: usize, to: usize, words: Vec<Vec<usize>>) -> Option<Vec<ctc::Placed>> {
        let key = (from, to, words);
        if let Some(found) = self.aligned.lock().expect("the memo lock").get(&key) {
            return found.clone();
        }
        let placed = ctc::force_align(emissions, from, to, &key.2);
        let mut aligned = self.aligned.lock().expect("the memo lock");
        if aligned.len() >= MEMO_LIMIT {
            aligned.clear();
        }
        aligned.insert(key, placed.clone());
        placed
    }
}

/// How many script words either side of the ones a take was recorded for it
/// may also read: a run at them from the sentence before, or reading on.
const TAKE_CONTEXT: usize = 60;

/// [`analyse_with`], reusing and adding to the alignments in `memo`, which
/// must have come from analyses of these same `emissions`.
///
/// Each recording on the `timeline` is followed through the script on its
/// own. A take was recorded on purpose for words somebody chose, so it is not
/// the reader going back, and the route of the chapter's own recording must
/// not change because one was added: every decision already made about that
/// recording names its passes and words.
pub fn analyse_remembering(
    script: &ScriptDoc,
    emissions: &Emissions,
    heard: &[Heard],
    levels: &Levels,
    timeline: Timeline,
    overrides: &Overrides,
    memo: &Memo,
) -> Analysis {
    let tokens = script.tokens();
    let targets: Vec<Target> = tokens
        .iter()
        .map(|t| Target {
            text: &t.text,
            wildcard: t.wildcard,
            repeated_nearby: t.repeated_nearby,
            sentence_start: t.sentence_start,
        })
        .collect();
    let sec = |frame: usize| emissions.seconds(frame);
    let nwords = script.words.len();
    let sections = timeline.sections();

    // ---- passes, from each recording's steps ----
    struct Build {
        section: usize,
        reads: Vec<(usize, usize)>,
        deleted: Vec<usize>,
        inserts: Vec<(usize, usize)>,
    }
    let new_build = |section: usize| Build { section, reads: Vec::new(), deleted: Vec::new(), inserts: Vec::new() };
    let mut builds: Vec<Build> = Vec::new();
    let corrected = overrides.heard_with_said(heard, emissions, &sections);
    let mut heard: Vec<Heard> = Vec::new();
    let mut said: Vec<Option<crate::readings::Said>> = Vec::new();
    for (section, &(start, _)) in sections.iter().enumerate() {
        let until = sections.get(section + 1).map_or(f64::INFINITY, |next| next.0);
        let since = if section == 0 { f64::NEG_INFINITY } else { start };
        let own: Vec<Heard> = corrected.iter().filter(|h| (since..until).contains(&sec(h.start))).cloned().collect();
        let (own, own_said) = crate::readings::rewrite(&join_split_words(&own, &tokens), script);
        // A take is looked for only around the words it was recorded for:
        // the same few words elsewhere in the chapter are not what it read.
        let window = match section.checked_sub(1).and_then(|k| timeline.takes[k].words) {
            Some((from, to)) => {
                let first = from.saturating_sub(TAKE_CONTEXT);
                tokens.partition_point(|t| t.word < first)..tokens.partition_point(|t| t.word < to + TAKE_CONTEXT)
            }
            None => 0..tokens.len(),
        };
        let texts: Vec<&str> = own.iter().map(|h| h.text.as_str()).collect();
        let hints = overrides.hints(&own, sec, (since, until));
        let steps = route::route_with(&texts, &targets[window.clone()], Costs::default(), &hints);
        // Words and tokens are numbered over the whole timeline and script
        // from here on.
        let (h0, t0) = (heard.len(), window.start);
        builds.push(new_build(section));
        let mut position = t0;
        for step in &steps {
            let build = builds.last_mut().expect("a pass");
            match *step {
                Step::Read { heard, token } => {
                    build.reads.push((h0 + heard, t0 + token));
                    position = t0 + token + 1;
                }
                Step::Delete { token } => {
                    build.deleted.push(t0 + token);
                    position = t0 + token + 1;
                }
                Step::Insert { heard } => build.inserts.push((h0 + heard, position)),
                Step::Jump { to, .. } => {
                    builds.push(new_build(section));
                    position = t0 + to;
                }
            }
        }
        heard.extend(own);
        said.extend(own_said.into_iter().map(|s| s.map(|s| crate::readings::Said { group: h0 + s.group, ..s })));
    }
    let heard = &heard;
    let word_of = |token: usize| tokens.get(token).map_or(nwords, |t| t.word);
    // A rewrite the route split, part read and part added, is no longer one
    // reading of anything: its pieces are judged as heard, each where it
    // went.
    {
        use std::collections::HashSet;
        let group = |&(h, _): &(usize, usize)| said[h].as_ref().map(|s| s.group);
        let read: HashSet<usize> = builds.iter().flat_map(|b| &b.reads).filter_map(group).collect();
        let added: HashSet<usize> = builds.iter().flat_map(|b| &b.inserts).filter_map(group).collect();
        for s in &mut said {
            if s.as_ref().is_some_and(|s| read.contains(&s.group) && added.contains(&s.group)) {
                *s = None;
            }
        }
    }

    let mut passes: Vec<Pass> = Vec::new();
    // Per pass, per word: the heard words read against it and whether any of
    // its tokens were skipped.
    let mut deleted_words: Vec<Vec<usize>> = Vec::new();
    let mut pass_inserts: Vec<Vec<(usize, usize)>> = Vec::new();
    for build in &builds {
        let take = build.section.checked_sub(1);
        if build.reads.is_empty() {
            // A pass that read nothing is only insertions: they belong to the
            // pass before, as an aside at the point it stopped.
            if let Some(prev) = pass_inserts.last_mut()
                && passes.last().is_some_and(|p| p.take == take)
            {
                prev.extend(build.inserts.iter().copied());
            }
            continue;
        }
        let mut words: Vec<ReadWord> = Vec::new();
        let mut groups_seen: Vec<usize> = Vec::new();
        for &(h, t) in &build.reads {
            let w = word_of(t);
            let heard_word = &heard[h];
            let said_as = said[h].as_ref().map(|s| {
                let lead = !groups_seen.contains(&s.group);
                if lead {
                    groups_seen.push(s.group);
                }
                SaidAs {
                    text: s.text.clone(),
                    lead,
                    group: s.group,
                    written: s.written.clone(),
                    minor: s.minor,
                }
            });
            match words.last_mut() {
                Some(last)
                    if last.word == w
                        && said_as.is_some()
                        && last.said.as_ref().map(|s| s.group)
                            == said_as.as_ref().map(|s| s.group) =>
                {
                    // Another piece of the same rewrite: its text is already there.
                    last.end = sec(heard_word.end);
                    last.heard_span.1 = last.end;
                }
                Some(last) if last.word == w => {
                    last.end = sec(heard_word.end);
                    last.heard_span.1 = last.end;
                    let text = last.heard.get_or_insert_with(String::new);
                    text.push(' ');
                    text.push_str(&heard_word.text);
                }
                _ => words.push(ReadWord {
                    word: w,
                    start: sec(heard_word.start),
                    end: sec(heard_word.end),
                    heard: Some(match &said_as {
                        Some(s) if s.lead => s.text.clone(),
                        // A follower was said with the lead word ("don't"
                        // for "do not"); its piece is spelled as the word it
                        // was taken for, which holds if the rewrite is
                        // vouched for below and is judged as heard if not.
                        Some(_) => heard_word.text.clone(),
                        None => heard_word.text.clone(),
                    }),
                    gap_before: 0.0,
                    gap_after: 0.0,
                    pinned: false,
                    heard_span: (sec(heard_word.start), sec(heard_word.end)),
                    said: said_as,
                }),
            }
        }
        // A rewrite was made before routing, wherever the heard words fit
        // some script word's other reading, so it vouches for the read only
        // where the route put it on words spelled as it was rewritten to.
        // Elsewhere ("two thousand and twenty four" where the script says
        // 2025) the words are judged as heard, like any others.
        let mut k = 0;
        while k < words.len() {
            let Some(s) = words[k].said.clone().filter(|s| s.lead) else {
                k += 1;
                continue;
            };
            let mut end = k + 1;
            while end < words.len() && words[end].said.as_ref().is_some_and(|o| o.group == s.group) {
                end += 1;
            }
            let landed = words[k..end].iter().flat_map(|r| &script.words[r.word].spoken);
            if !landed.eq(s.written.iter()) {
                for r in &mut words[k..end] {
                    r.said = None;
                }
            }
            k = end;
        }
        // A word can be reached twice in one pass only through a
        // read-then-read of its tokens, which the loop above folds; sorting is
        // for safety with the binary search in `Pass::read`.
        words.sort_by_key(|w| w.word);
        words.dedup_by_key(|w| w.word);
        let deleted: Vec<usize> = build
            .deleted
            .iter()
            .map(|&t| word_of(t))
            .filter(|w| words.binary_search_by_key(w, |r| r.word).is_err())
            .collect();
        let from = words.first().map_or(0, |w| w.word);
        let to = words.last().map_or(0, |w| w.word + 1);
        passes.push(Pass {
            number: passes.len() + 1,
            start: words.first().map_or(0.0, |w| w.start),
            end: words.last().map_or(0.0, |w| w.end),
            from,
            to,
            words,
            inserted: Vec::new(),
            truncated: false,
            level_offset_db: 0.0,
            words_per_sec: 0.0,
            take,
        });
        deleted_words.push(deleted);
        pass_inserts.push(build.inserts.clone());
    }

    // Insertions, grouped into runs at one place.
    for (p, inserts) in passes.iter_mut().zip(&pass_inserts) {
        let mut runs: Vec<Inserted> = Vec::new();
        for &(h, before_token) in inserts {
            let before = word_of(before_token);
            let hw = &heard[h];
            // Added words that were rewritten are reported as they were said,
            // once, by the first of their pieces.
            let hw = &match &said[h] {
                Some(s) if s.group == h => Heard {
                    text: s.text.clone(),
                    ..hw.clone()
                },
                Some(s) => {
                    if let Some(run) = runs
                        .last_mut()
                        .filter(|r| r.end >= sec(heard[s.group].start))
                    {
                        run.end = sec(hw.end);
                    }
                    continue;
                }
                None => hw.clone(),
            };
            match runs.last_mut() {
                Some(run) if run.before == before && sec(hw.start) - run.end < 1.0 => {
                    run.end = sec(hw.end);
                    run.text.push(' ');
                    run.text.push_str(&hw.text);
                    run.filler &= is_filler(&hw.text);
                    run.starts.push(sec(hw.start));
                }
                _ => runs.push(Inserted {
                    before,
                    start: sec(hw.start),
                    end: sec(hw.end),
                    text: hw.text.clone(),
                    filler: is_filler(&hw.text),
                    starts: vec![sec(hw.start)],
                }),
            }
        }
        p.inserted = runs;
    }

    // The greedy decode sometimes splits a word in two or runs two together.
    // Fold an insertion into its neighbour when that makes the neighbour
    // closer to the script.
    for p in &mut passes {
        let mut keep = Vec::new();
        for ins in std::mem::take(&mut p.inserted) {
            if ins.filler || ins.text.contains(' ') {
                keep.push(ins);
                continue;
            }
            let expected = |w: usize| script.words.get(w).map(|s| s.spoken.concat());
            let mut absorbed = false;
            // Into the word after it, or the word before it.
            for target in [Some(ins.before), ins.before.checked_sub(1)].into_iter().flatten() {
                let Some(k) = p.words.iter().position(|r| r.word == target) else { continue };
                let Some(exp) = expected(target) else { continue };
                let current = p.words[k].heard.clone().unwrap_or_default().replace(' ', "");
                let joined = if target == ins.before {
                    format!("{}{}", ins.text, current)
                } else {
                    format!("{}{}", current, ins.text)
                };
                if distance(&joined, &exp) + 0.05 < distance(&current, &exp) {
                    let r = &mut p.words[k];
                    r.start = r.start.min(ins.start);
                    r.end = r.end.max(ins.end);
                    r.heard = Some(joined);
                    r.heard_span = (r.start, r.end);
                    absorbed = true;
                    break;
                }
            }
            if !absorbed {
                keep.push(ins);
            }
        }
        p.inserted = keep;
    }

    // ---- pinning ----
    for p in &mut passes {
        pin(script, emissions, memo, p);
    }
    // A contraction said for two words ("don't" for "do not") was pinned
    // whole onto the first; share its time out between them by letters, so
    // that the words do not overlap.
    for p in &mut passes {
        let mut k = 0;
        while k < p.words.len() {
            let Some(group) = p.words[k].said.as_ref().filter(|s| s.lead).map(|s| s.group) else {
                k += 1;
                continue;
            };
            let mut end = k + 1;
            while end < p.words.len() && p.words[end].said.as_ref().is_some_and(|s| s.group == group) {
                end += 1;
            }
            if end > k + 1 && p.words[k].pinned {
                let (start, stop) = (p.words[k].start, p.words[k].end);
                let letters: Vec<usize> =
                    p.words[k..end].iter().map(|r| script.words[r.word].spoken.concat().len().max(1)).collect();
                let total: usize = letters.iter().sum();
                let (mut at, mut so_far) = (start, 0);
                for (r, n) in p.words[k..end].iter_mut().zip(&letters) {
                    so_far += n;
                    let to = start + (stop - start) * so_far as f64 / total as f64;
                    r.start = at;
                    r.end = to;
                    r.pinned = true;
                    at = to;
                }
            }
            k = end;
        }
    }

    // Heard text equal to the script's spelling is not worth keeping.
    for p in &mut passes {
        for r in &mut p.words {
            let sw = &script.words[r.word];
            let heard = r.heard.as_deref().map(|h| h.replace([' ', '\''], ""));
            let as_written = heard.as_ref().is_some_and(|h| {
                std::iter::once(&sw.spoken)
                    .chain(&sw.alternatives)
                    .any(|reading| reading.concat().replace('\'', "") == *h)
            });
            if as_written || r.said.as_ref().is_some_and(|s| !s.minor) {
                r.heard = None;
            }
        }
    }

    // ---- gaps, rate, level ----
    for k in 0..passes.len() {
        let (start, end) = sections[passes[k].take.map_or(0, |t| t + 1)];
        let next_start = passes.get(k + 1).filter(|n| n.take == passes[k].take).map_or(end, |n| n.start);
        let prev_end = k.checked_sub(1).map(|j| &passes[j]).filter(|p| p.take == passes[k].take).map_or(start, |p| p.end);
        let p = &mut passes[k];
        let mut events: Vec<(f64, f64)> = p.words.iter().map(|w| (w.start, w.end)).collect();
        events.extend(p.inserted.iter().map(|i| (i.start, i.end)));
        events.sort_by(|a, b| a.0.total_cmp(&b.0));
        for r in &mut p.words {
            let before = events
                .iter()
                .filter(|e| e.1 <= r.start + 1e-9 && e.0 < r.start)
                .map(|e| e.1)
                .fold(prev_end, f64::max);
            let after = events
                .iter()
                .filter(|e| e.0 >= r.end - 1e-9 && e.1 > r.end)
                .map(|e| e.0)
                .fold(next_start, f64::min);
            r.gap_before = (r.start - before).max(0.0);
            r.gap_after = (after - r.end).max(0.0);
        }
        let speaking = p.end - p.start;
        p.words_per_sec = if speaking > 0.0 { p.words.len() as f64 / speaking } else { 0.0 };
    }
    let pass_levels: Vec<f32> = passes
        .iter()
        .map(|p| {
            let frames: Vec<f32> = p
                .words
                .iter()
                .flat_map(|w| emissions.frame_at(w.start)..emissions.frame_at(w.end))
                .filter_map(|f| levels.frame_db.get(f).copied())
                .collect();
            power_mean_db(&frames)
        })
        .collect();
    // Against the chapter's own recording: takes made with the microphone
    // somewhere else must not move what every other pass is measured by.
    let own_levels: Vec<f32> = passes.iter().zip(&pass_levels).filter(|(p, _)| p.take.is_none()).map(|(_, l)| *l).collect();
    let median_level = median_f32(if own_levels.is_empty() { &pass_levels } else { &own_levels });
    for (p, level) in passes.iter_mut().zip(&pass_levels) {
        p.level_offset_db = level - median_level;
    }

    // Whether the reader went back after pass `k`, rather than stopping.
    let went_back: Vec<bool> = (0..passes.len()).map(|k| passes.get(k + 1).is_some_and(|n| n.take == passes[k].take)).collect();

    // ---- truncation: the last word of a pass that is followed by a jump ----
    for k in (0..passes.len()).filter(|&k| went_back[k]) {
        let Some(last) = passes[k].words.last() else { continue };
        let expected = script.words[last.word].spoken.concat();
        let truncated = last.heard.as_deref().is_some_and(|h| {
            let h = h.replace(' ', "");
            h.len() < expected.len() && expected.starts_with(&h[..h.len().min(2)])
        });
        passes[k].truncated = truncated;
    }

    // ---- jumps, and what supports them ----
    let mut jumps = Vec::new();
    for k in (0..passes.len()).filter(|&k| went_back[k]) {
        let (a, b) = (&passes[k], &passes[k + 1]);
        let gap = b.start - a.end;
        let mut evidence = Vec::new();
        if gap >= RESTART_PAUSE {
            evidence.push(format!("a {gap:.1} s pause"));
        }
        if a.truncated {
            evidence.push(format!("“{}” is cut off", script.words[a.to - 1].raw));
        }
        if a.inserted.iter().chain(&b.inserted).any(|i| i.filler && (i.before == a.to || i.before == b.from)) {
            evidence.push("a filled pause".into());
        }
        if (a.level_offset_db - b.level_offset_db).abs() > 3.0 {
            evidence.push("a level step".into());
        }
        jumps.push(Jump {
            after: k,
            from_word: a.to,
            to_word: b.from,
            gap,
            evidence,
        });
    }

    // ---- divergences ----
    let mut divergences = Vec::new();
    for (k, p) in passes.iter().enumerate() {
        let abandoned_tail = went_back[k];
        for r in &p.words {
            let Some(heard_text) = r.heard.as_deref() else { continue };
            let sw = &script.words[r.word];
            if sw.wildcard {
                continue;
            }
            if abandoned_tail && p.truncated && r.word + 1 == p.to {
                // Cut off by the restart; the retake group deals with it.
                continue;
            }
            if let Some(s) = &r.said {
                // Said another way, and checked when it was found. Only a
                // contraction made or undone is worth a mention, once, by
                // the first word it covers.
                if s.minor && s.lead {
                    let to = p
                        .words
                        .iter()
                        .filter(|o| o.said.as_ref().is_some_and(|o| o.group == s.group))
                        .map(|o| o.word + 1)
                        .max()
                        .unwrap_or(r.word + 1);
                    let written = script.excerpt(r.word, to);
                    divergences.push(Divergence {
                        id: format!("sub-{}-{:.0}", r.word, r.start * 100.0),
                        pass: k,
                        kind: Kind::Substitution,
                        class: Class::Minor,
                        from: r.word,
                        to,
                        start: r.start,
                        end: p
                            .words
                            .iter()
                            .filter(|o| o.word < to && o.word >= r.word)
                            .map(|o| o.end)
                            .fold(r.end, f64::max),
                        heard: s.text.clone(),
                        confidence: 0.9,
                        why: format!(
                            "“{}” for “{written}”: the same words, contracted differently.",
                            s.text
                        ),
                        retake_at: None,
                    });
                }
                continue;
            }
            let expected = sw.spoken.join(" ");
            let (lo, hi) = (r.start.min(r.heard_span.0), r.end.max(r.heard_span.1));
            let (f0, f1) = (emissions.frame_at(lo), emissions.frame_at(hi).max(emissions.frame_at(lo) + 1));
            let clarity = emissions.clarity(f0, f1);
            // Against every reading of the word, so "street" for "St." is
            // judged as the road it is and not as a misread "saint".
            let readings = || std::iter::once(&sw.spoken).chain(&sw.alternatives);
            let heard_letters = heard_text.replace(' ', "");
            let d = readings().map(|reading| distance(&heard_letters, &reading.concat())).fold(f32::INFINITY, f32::min);
            let margin = if r.pinned {
                readings()
                    .filter_map(|reading| {
                        let spelled = reading.iter().map(|t| ctc::spell(t)).collect::<Option<Vec<_>>>()?;
                        ctc::margin(emissions, f0, f1, &spelled)
                    })
                    .reduce(f32::min)
            } else {
                None
            };
            let noise = match margin {
                Some(m) => m < MARGIN_NOISE,
                None => d <= DISTANCE_NOISE,
            };
            if noise {
                continue;
            }
            let minor_pair = MINOR_PAIRS
                .iter()
                .any(|&(x, y)| (heard_letters == x && expected == y) || (heard_letters == y && expected == x));
            // With a forced score, a large margin says the audio really is not
            // the written word, however similar the spellings look ("reliable"
            // and "dependable" are four edits apart). Without one, spelling is
            // all there is.
            // A very large margin is a different word even when the spellings
            // are close: "old" for "cold" is one letter away and means
            // something else.
            // A number read with other number words than any of its readings
            // is a different number, however few letters it changes:
            // "twenty four" for "twenty five" is one word in a long reading.
            // A misspelled one ("eighty fore") is judged like any word.
            let numeric = sw.raw.chars().any(|c| c.is_ascii_digit());
            let other_number = numeric && {
                let numbers = |words: &mut dyn Iterator<Item = &str>| {
                    let mut n: Vec<String> = words.filter(|w| is_number_word(w)).map(str::to_string).collect();
                    n.sort();
                    n
                };
                let heard_numbers = numbers(&mut heard_text.split(' '));
                readings().all(|reading| numbers(&mut reading.iter().map(String::as_str)) != heard_numbers)
            };
            let clearly_different = other_number
                || match margin {
                    Some(m) => m >= MARGIN_MISREAD && (d > 0.3 || m >= 2.0 * MARGIN_MISREAD),
                    None => d > 0.5,
                };
            let (class, why) = if clarity < UNCERTAIN_CLARITY {
                (Class::Uncertain, "The model could not hear this clearly enough to say what was read.".to_string())
            } else if minor_pair {
                (Class::Minor, format!("“{heard_text}” for “{expected}” rarely changes the meaning."))
            } else if !clearly_different {
                (Class::Minor, "Close to the written word; may be the decoder's spelling rather than the read.".to_string())
            } else {
                (Class::Misreading, format!("Heard “{heard_text}” where the script says “{}”.", sw.raw))
            };
            let confidence = match margin {
                Some(m) => 1.0 - (-m).exp(),
                None => d,
            };
            divergences.push(Divergence {
                // Named by word and time, not by pass, so a correction that
                // adds a pass does not reopen every decision after it.
                id: format!("sub-{}-{:.0}", r.word, r.start * 100.0),
                pass: k,
                kind: Kind::Substitution,
                class,
                from: r.word,
                to: r.word + 1,
                start: r.start,
                end: r.end,
                heard: heard_text.to_string(),
                confidence: confidence.clamp(0.0, 1.0),
                why,
                retake_at: None,
            });
        }

        // Skipped words, in runs.
        let mut skipped: Vec<usize> = deleted_words[k].clone();
        skipped.sort_unstable();
        skipped.dedup();
        let mut s = 0;
        while s < skipped.len() {
            let mut e = s + 1;
            while e < skipped.len() && skipped[e] == skipped[e - 1] + 1 {
                e += 1;
            }
            let (from, to) = (skipped[s], skipped[e - 1] + 1);
            if from >= p.from && to <= p.to {
                let at = p.read(from.saturating_sub(1)).map_or(p.start, |r| r.end);
                let single_function = to - from == 1
                    && FUNCTION_WORDS.contains(&script.words[from].spoken.concat().as_str());
                let (class, why) = if single_function {
                    (Class::Minor, "One small word left out; the sentence may still read.".to_string())
                } else {
                    (Class::Skip, format!("“{}” was not read.", script.excerpt(from, to)))
                };
                divergences.push(Divergence {
                    id: format!("del-{}-{:.0}", from, at * 100.0),
                    pass: k,
                    kind: Kind::Deletion,
                    class,
                    from,
                    to,
                    start: at,
                    end: at,
                    heard: String::new(),
                    confidence: 0.8,
                    why,
                    retake_at: None,
                });
            }
            s = e;
        }

        for ins in &p.inserted {
            let words: Vec<&str> = ins.text.split(' ').collect();
            let (class, why) = if ins.filler {
                (Class::Disfluency, "A filled pause.".to_string())
            } else if is_false_start(script, ins.before, &words) {
                (Class::FalseStart, "Words from around here said and then said again.".to_string())
            } else {
                (Class::Aside, format!("“{}” is not in the script.", ins.text))
            };
            let f0 = emissions.frame_at(ins.start);
            let clarity = emissions.clarity(f0, emissions.frame_at(ins.end).max(f0 + 1));
            let class = if clarity < UNCERTAIN_CLARITY && class == Class::Aside { Class::Uncertain } else { class };
            divergences.push(Divergence {
                id: format!("ins-{}-{:.0}", ins.before, ins.start * 100.0),
                pass: k,
                kind: Kind::Insertion,
                class,
                from: ins.before,
                to: ins.before,
                start: ins.start,
                end: ins.end,
                heard: ins.text.clone(),
                confidence: clarity.exp().clamp(0.0, 1.0),
                why,
                retake_at: (!ins.filler)
                    .then(|| {
                        retake_offset(script, ins.before, &words)
                            .and_then(|k| ins.starts.get(k).copied())
                            .or_else(|| reads_ahead(script, ins.before, &words).then_some(ins.end))
                    })
                    .flatten(),
            });
        }
    }
    divergences.sort_by(|a, b| a.start.total_cmp(&b.start));

    // ---- retake groups ----
    let mut coverage = vec![0usize; nwords];
    for p in &passes {
        for r in &p.words {
            coverage[r.word] += 1;
        }
    }
    // The edit plays a take only where a group's comp takes words from it, so
    // whatever one reads is a choice to make, also where nothing else read
    // it: recording a skipped line is how it gets into the chapter.
    let reads = |own: bool| {
        let mut read = vec![false; nwords];
        for r in passes.iter().filter(|p| p.take.is_none() == own).flat_map(|p| &p.words) {
            read[r.word] = true;
        }
        read
    };
    let (in_recording, in_take) = (reads(true), reads(false));
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for w in (0..nwords).filter(|&w| coverage[w] >= 2 || in_take[w]) {
        match runs.last_mut() {
            Some(run) if w <= run.1 + MERGE_GAP => run.1 = w + 1,
            _ => runs.push((w, w + 1)),
        }
    }
    // A comp plays where the chapter's own recording reads its first words,
    // so a run that recording reads nothing beside reaches back to the last
    // word it does read, or on to the next.
    for run in &mut runs {
        let beside = run.0.saturating_sub(1)..(run.1 + 1).min(nwords);
        if in_recording[beside].contains(&true) {
            continue;
        }
        if let Some(before) = in_recording[..run.0].iter().rposition(|&r| r) {
            run.0 = before + 1;
        } else if let Some(after) = in_recording[run.1..].iter().position(|&r| r) {
            run.1 += after;
        }
    }
    let runs = runs.into_iter().fold(Vec::<(usize, usize)>::new(), |mut out, run| {
        match out.last_mut() {
            Some(last) if run.0 <= last.1 + MERGE_GAP => last.1 = last.1.max(run.1),
            _ => out.push(run),
        }
        out
    });
    let mut groups = Vec::new();
    for (a, b) in runs {
        let from = a.saturating_sub(1);
        let to = (b + 1).min(nwords);
        let members: Vec<usize> = (0..passes.len())
            .filter(|&k| passes[k].words.iter().any(|r| r.word >= from && r.word < to))
            .collect();
        if members.len() < 2 {
            continue;
        }
        let suggested = suggest(script, &passes, timeline.takes, &divergences, &members, from, to);
        let group_jumps: Vec<&Jump> = jumps
            .iter()
            .filter(|j| members.contains(&j.after) && members.contains(&(j.after + 1)))
            .collect();
        let doubtful = group_jumps
            .iter()
            .any(|j| j.evidence.is_empty() && script.words.get(j.to_word).is_some_and(|w| w.repeated_nearby));
        let mut notes: Vec<String> = group_jumps
            .iter()
            .map(|j| {
                let landing = &script.words[j.to_word.min(nwords - 1)].raw;
                if j.evidence.is_empty() {
                    format!("Back to “{landing}” with nothing in the audio marking a restart.")
                } else {
                    format!("Back to “{landing}” after {}.", j.evidence.join(", "))
                }
            })
            .collect();
        if doubtful {
            notes.push("The script repeats itself here, so this may be the text, not a retake.".into());
        }
        let recorded: std::collections::BTreeSet<usize> = members.iter().filter_map(|&k| passes[k].take).collect();
        for (from, to) in recorded.into_iter().filter_map(|t| timeline.takes[t].words) {
            notes.push(format!("“{}” was recorded again.", script.excerpt(from, to)));
        }
        let joins = suggested.windows(2).filter(|w| w[0].is_some() && w[1].is_some() && w[0] != w[1]).count();
        let mut confidence = 0.97 - 0.06 * joins as f32;
        if group_jumps.iter().any(|j| j.evidence.is_empty()) {
            confidence -= 0.25;
        }
        if doubtful {
            confidence -= 0.3;
        }
        groups.push(RetakeGroup {
            id: format!("g{from}"),
            from,
            to,
            passes: members,
            suggested,
            confidence: confidence.clamp(0.05, 0.99),
            notes,
            doubtful,
        });
    }

    // ---- what was never read ----
    let mut unread = Vec::new();
    let mut w = 0;
    while w < nwords {
        if coverage[w] == 0 {
            let s = w;
            while w < nwords && coverage[w] == 0 {
                w += 1;
            }
            unread.push((s, w));
        } else {
            w += 1;
        }
    }

    // ---- the reader's pauses ----
    let mut by_boundary: [Vec<f64>; 4] = Default::default();
    let only_takes = passes.iter().all(|p| p.take.is_some());
    for p in passes.iter().filter(|p| p.take.is_none() || only_takes) {
        for pair in p.words.windows(2) {
            if pair[1].word != pair[0].word + 1 {
                continue;
            }
            let gap = pair[1].start - pair[0].end;
            let has_insert = p.inserted.iter().any(|i| i.before == pair[1].word);
            if has_insert || !(0.0..3.0).contains(&gap) {
                continue;
            }
            let slot = match script.words[pair[0].word].boundary {
                Boundary::Word => 0,
                Boundary::Phrase => 1,
                Boundary::Sentence => 2,
                Boundary::Paragraph => 3,
            };
            by_boundary[slot].push(gap);
        }
    }
    let fallback = [0.05, 0.25, 0.5, 0.9];
    let pause = |k: usize| median_f64(&by_boundary[k]).unwrap_or(fallback[k]);

    let own: Vec<f32> = heard.iter().filter(|h| sec(h.start) < timeline.recording).map(|h| h.score).collect();
    let clarity = if own.is_empty() { f32::NEG_INFINITY } else { own.iter().sum::<f32>() / own.len() as f32 };

    Analysis {
        duration: timeline.recording,
        takes: timeline.takes.to_vec(),
        passes,
        jumps,
        divergences,
        groups,
        unread,
        pauses: Pauses {
            word: pause(0),
            phrase: pause(1),
            sentence: pause(2),
            paragraph: pause(3),
        },
        clarity,
    }
}

/// Refine a pass's word times by forcing the script onto short stretches.
///
/// Chunks break at inserted words and at wildcards, because the forced
/// alignment would have to put those somewhere and would put them in the
/// neighbouring words. Each chunk runs from halfway through the gap before its
/// first word to halfway through the gap after its last. A pinned time that
/// lands far from where routing put the word is discarded: when the two
/// disagree that much, the forced path has gone wrong, not the route.
fn pin(script: &ScriptDoc, emissions: &Emissions, memo: &Memo, pass: &mut Pass) {
    let n = pass.words.len();
    let mut k = 0;
    while k < n {
        let mut end = k;
        while end < n && end - k < PIN_CHUNK {
            let w = &pass.words[end];
            let sw = &script.words[w.word];
            if sw.wildcard {
                break;
            }
            if end > k && pass.inserted.iter().any(|i| i.before == w.word) {
                break;
            }
            end += 1;
        }
        if end == k {
            k += 1;
            continue;
        }
        let lo = if k == 0 {
            (pass.words[k].start - 0.3).max(0.0)
        } else {
            (pass.words[k - 1].end + pass.words[k].start) / 2.0
        };
        let hi = if end == n {
            pass.words[n - 1].end + 0.3
        } else {
            (pass.words[end - 1].end + pass.words[end].start) / 2.0
        };
        // Never across an insertion: stop the chunk where it begins.
        let hi = pass
            .inserted
            .iter()
            .filter(|i| i.start > pass.words[end - 1].start && i.start < hi)
            .map(|i| i.start)
            .fold(hi, f64::min);
        let lo = pass
            .inserted
            .iter()
            .filter(|i| i.end < pass.words[k].end && i.end > lo)
            .map(|i| i.end)
            .fold(lo, f64::max);

        // Every spoken token is a CTC word; remember which script word each
        // belongs to.
        let mut spelled = Vec::new();
        let mut owner = Vec::new();
        let mut ok = true;
        for (j, r) in pass.words[k..end].iter().enumerate() {
            for tok in &spelling(script, r) {
                match ctc::spell(tok) {
                    Some(s) if !s.is_empty() => {
                        spelled.push(s);
                        owner.push(j);
                    }
                    _ => ok = false,
                }
            }
        }
        if ok
            && let Some(placed) =
                memo.force_align(emissions, emissions.frame_at(lo), emissions.frame_at(hi), spelled)
        {
            for j in 0..end - k {
                let parts: Vec<_> = placed.iter().zip(&owner).filter(|(_, o)| **o == j).map(|(p, _)| *p).collect();
                let (Some(first), Some(last)) = (parts.first(), parts.last()) else { continue };
                let start = emissions.seconds(first.start);
                let stop = emissions.seconds(last.end);
                let r = &mut pass.words[k + j];
                let centre = (start + stop) / 2.0;
                if centre > r.start - 0.4 && centre < r.end + 0.4 {
                    r.start = start;
                    r.end = stop;
                    r.pinned = true;
                }
            }
        }
        k = end;
    }
    if let (Some(first), Some(last)) = (pass.words.first(), pass.words.last()) {
        pass.start = first.start;
        pass.end = last.end;
    }
}

/// Whether a word names a number or part of one.
fn is_number_word(word: &str) -> bool {
    const NUMBERS: [&str; 34] = [
        "zero", "oh", "nought", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety", "hundred", "thousand",
        "million", "billion",
    ];
    NUMBERS.contains(&word)
}

/// The tokens to force onto a read word's frames: what was said, where it
/// was said another way, or else the script's reading nearest what was
/// heard ("street" for "St.", where the aligner looked for "saint"). Nothing
/// for a word said together with the one before it ("don't" for "do not"):
/// that one is spelled with all of it, and this one keeps its time.
fn spelling(script: &ScriptDoc, r: &ReadWord) -> Vec<String> {
    let sw = &script.words[r.word];
    match &r.said {
        Some(s) if s.lead => return s.text.split(' ').map(str::to_string).collect(),
        Some(_) => return Vec::new(),
        None => {}
    }
    let heard = r.heard.as_deref().unwrap_or_default().replace(' ', "");
    std::iter::once(&sw.spoken)
        .chain(&sw.alternatives)
        .min_by(|a, b| distance(&heard, &a.concat()).total_cmp(&distance(&heard, &b.concat())))
        .unwrap_or(&sw.spoken)
        .clone()
}

/// Heard words put back together where the model split one of the script's
/// words in two: it hears "under ground" as readily as "underground", and the
/// router, which reads word against word, would otherwise charge the split as
/// a misreading plus an added word. That was enough to turn a three-word
/// retake ("Dig deep underground! Dig deep under ground") into an aside.
///
/// Joined only when the two together spell a word of this script and the
/// script never has the two apart, so a script that really says "under
/// ground" keeps both.
fn join_split_words(heard: &[Heard], tokens: &[crate::script::Token]) -> Vec<Heard> {
    use std::collections::HashSet;
    let words: HashSet<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
    let pairs: HashSet<(&str, &str)> = tokens.windows(2).map(|w| (w[0].text.as_str(), w[1].text.as_str())).collect();
    let mut out: Vec<Heard> = Vec::with_capacity(heard.len());
    let mut k = 0;
    while k < heard.len() {
        if let Some(next) = heard.get(k + 1) {
            let (a, b) = (heard[k].text.as_str(), next.text.as_str());
            let joined = format!("{a}{b}");
            if words.contains(joined.as_str()) && !pairs.contains(&(a, b)) {
                let (na, nb) = ((heard[k].end - heard[k].start) as f32, (next.end - next.start) as f32);
                out.push(Heard {
                    score: (heard[k].score * na + next.score * nb) / (na + nb).max(1.0),
                    text: joined,
                    start: heard[k].start,
                    end: next.end,
                });
                k += 2;
                continue;
            }
        }
        out.push(heard[k].clone());
        k += 1;
    }
    out
}

/// Which of some added words start a re-read of the script just before
/// them: the earliest from which the rest spell those script words, so the
/// longest re-read wins over "took" alone. Letters are compared loosely,
/// because the decoder's spelling wanders ("buckett"), but the first word
/// must itself be close, or "the mister" would pass for "so Mr." on the
/// strength of everything after it.
pub fn retake_offset(script: &ScriptDoc, before: usize, words: &[&str]) -> Option<usize> {
    for k in 0..words.len() {
        let tail: String = words[k..].concat();
        if tail.len() < 3 {
            break;
        }
        for m in 1..=(words.len() - k + 1).min(before) {
            let first = script.words[before - m].spoken.concat();
            let target: String = (before - m..before).flat_map(|w| script.words[w].spoken.clone()).collect();
            if distance(words[k], &first) <= 0.34 && distance(&tail, &target) <= 0.2 {
                return Some(k);
            }
        }
    }
    None
}

/// Whether added words are a whole first go at the script words right after
/// them, given up on and read again: "miss brown" before "Mrs Brown". The
/// reader went back where they end. Held to the same loose letters and close
/// first word as [`retake_offset`].
fn reads_ahead(script: &ScriptDoc, before: usize, words: &[&str]) -> bool {
    let tail: String = words.concat();
    let Some(first) = script.words.get(before).map(|w| w.spoken.concat()) else {
        return false;
    };
    if tail.len() < 3 || distance(words[0], &first) > 0.34 {
        return false;
    }
    (1..=(words.len() + 1).min(script.words.len() - before)).any(|m| {
        let target: String = (before..before + m).flat_map(|w| script.words[w].spoken.clone()).collect();
        distance(&tail, &target) <= 0.2
    })
}

/// Whether added words are a start at what comes next ("the ca" before "the
/// cat") or a repeat of what was just read, rather than words of the reader's
/// own. Matched as a run against the script on either side of the
/// insertion: matching single words anywhere nearby took "and so on" for a
/// false start because "on" and "so" (from "solid") were close by.
fn is_false_start(script: &ScriptDoc, before: usize, words: &[&str]) -> bool {
    let spoken = |range: std::ops::Range<usize>| -> Vec<String> {
        range.flat_map(|w| script.words[w].spoken.clone()).collect()
    };
    let n = words.len();
    let next = spoken(before..(before + n).min(script.words.len()));
    let starts_next = next.len() >= n
        && words.iter().zip(&next).enumerate().all(|(i, (w, s))| {
            *w == s.as_str() || (i + 1 == n && w.len() >= 2 && s.starts_with(*w))
        });
    let previous = spoken(before.saturating_sub(n)..before);
    let repeats_previous = previous.len() >= n && previous[previous.len() - n..].iter().zip(words).all(|(s, w)| s == w);
    // The same comparison on letters alone, for a repeat the model heard
    // with a word split or joined differently from the first time.
    let heard: String = words.concat();
    let letters = |range: std::ops::Range<usize>| spoken(range).concat();
    let by_letters = heard.len() >= 4
        && (1..=n + 1).any(|k| {
            letters(before.saturating_sub(k)..before) == heard
                || letters(before..(before + k).min(script.words.len())) == heard
        });
    starts_next || repeats_previous || by_letters
}

/// The suggested comp for one group: for each word in `from..to`, which
/// member pass to keep it from.
///
/// A small dynamic program over script positions. The cost of taking word `w`
/// from pass `p`:
///
/// - later passes are cheaper, so "the last complete pass" — the reader's own
///   judgement, made in the room — falls out as the default whenever nothing
///   argues against it;
/// - a divergence, a filled pause before the word, the cut-off last word of an
///   abandoned pass and a pass far below the others' level are all expensive;
/// - the first word of a mid-sentence restart is charged, because it tends to
///   carry the pitch reset of a sentence start, so a join placed exactly
///   there can sound like a restart even when the cut is clean.
///
/// And every join costs something, more in the middle of a phrase than at a
/// pause, and more where either side has no silence to cut in.
///
/// A take recorded for a word is another matter: somebody asked for that
/// word again and read it, so nothing argues against using it but a better
/// take of the same word. Words it reads on the way in and out were not asked
/// for, and stay with the recording unless a join is better a word or two
/// along.
pub fn suggest(
    script: &ScriptDoc,
    passes: &[Pass],
    takes: &[Take],
    divergences: &[Divergence],
    members: &[usize],
    from: usize,
    to: usize,
) -> Vec<Option<usize>> {
    let len = to - from;
    let n = members.len();
    let recorded_for = |m: usize, w: usize| {
        let p = &passes[members[m]];
        p.reads(w) && p.take.and_then(|t| takes[t].words).is_some_and(|(a, b)| (a..b).contains(&w))
    };
    let word_cost = |m: usize, w: usize| -> Option<f64> {
        let p = &passes[members[m]];
        p.read(w)?;
        let mut c = (n - 1 - m) as f64 * 0.25;
        if !recorded_for(m, w) {
            if (0..n).any(|q| recorded_for(q, w)) {
                // More than two joins in the middle of a phrase and a
                // misreading together.
                c += 20.0;
            } else if p.take.is_some_and(|t| takes[t].words.is_some()) {
                c += 1.0;
            }
        }
        let diverges = divergences.iter().any(|d| {
            d.pass == members[m] && d.kind != Kind::Insertion && d.from <= w && w < d.to.max(d.from + 1)
        });
        if diverges {
            c += 4.0;
        }
        if p.inserted.iter().any(|i| i.before == w && i.filler) {
            c += 2.0;
        }
        if p.truncated && w + 1 == p.to {
            c += 10.0;
        }
        // Of a take it says how the microphone was set that day, not that the
        // words were muttered.
        if p.level_offset_db.abs() > 3.0 && p.take.is_none() {
            c += 3.0;
        }
        // Only a restart in the middle of a sentence: a reader starting a
        // sentence again starts it the way the script does, so its first word
        // carries the right pitch. Charging that too kept the first of two
        // readings of "Dig deep underground!" when the reader meant the second.
        let mid_sentence = w > 0 && matches!(script.words[w - 1].boundary, Boundary::Word | Boundary::Phrase);
        if mid_sentence && w == p.from && members[..m].iter().any(|&q| passes[q].reads(w - 1)) {
            c += 2.0;
        }
        Some(c)
    };
    let splice = |a: usize, b: usize, w: usize| -> f64 {
        let mut c = 1.0;
        // A join inside a phrase is the one a listener hears, so it has to
        // cost more than the preference for later passes gains over a whole
        // phrase. At 0.6 a later pass that misread one word still won the
        // phrase after it, and a clean earlier pass was cut in three.
        if w > 0 && !script.words[w - 1].boundary.is_pause() {
            c += 2.0;
        }
        let left = passes[members[a]].read(w.wrapping_sub(1)).map_or(0.0, |r| r.gap_after);
        let right = passes[members[b]].read(w).map_or(0.0, |r| r.gap_before);
        if left < 0.06 || right < 0.06 {
            c += 0.5;
        }
        c
    };

    let mut best = vec![vec![f64::INFINITY; n]; len];
    let mut back = vec![vec![usize::MAX; n]; len];
    for i in 0..len {
        let w = from + i;
        let previous_any = i > 0 && best[i - 1].iter().any(|v| v.is_finite());
        for m in 0..n {
            let Some(cost) = word_cost(m, w) else { continue };
            if !previous_any {
                best[i][m] = cost;
                continue;
            }
            for q in 0..n {
                let prev = best[i - 1][q];
                if !prev.is_finite() {
                    continue;
                }
                let c = prev + if q == m { 0.0 } else { splice(q, m, w) } + cost;
                if c < best[i][m] {
                    best[i][m] = c;
                    back[i][m] = q;
                }
            }
        }
    }
    let mut owner = vec![None; len];
    let mut current: Option<usize> = None;
    for i in (0..len).rev() {
        let pick = match current {
            Some(m) if best[i][m].is_finite() => Some(m),
            _ => (0..n)
                .filter(|&m| best[i][m].is_finite())
                .min_by(|&a, &b| best[i][a].total_cmp(&best[i][b])),
        };
        owner[i] = pick;
        current = pick.and_then(|m| (back[i][m] != usize::MAX).then_some(back[i][m]));
    }
    owner
}

fn power_mean_db(values: &[f32]) -> f32 {
    if values.is_empty() {
        return -120.0;
    }
    let mean = values.iter().map(|db| 10f64.powf(f64::from(*db) / 10.0)).sum::<f64>() / values.len() as f64;
    (10.0 * mean.max(1e-12).log10()) as f32
}

fn median_f32(values: &[f32]) -> f32 {
    let mut v: Vec<f32> = values.to_vec();
    v.sort_by(f32::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

fn median_f64(values: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = values.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::{analyse_said, analyse_takes};

    const SENTENCE: &str = "Nobody has ever found a reliable way to notice it from the inside, which is why the second pass exists at all.";

    #[test]
    fn the_script_is_read_until_where_hardly_any_of_it_is() {
        let words: Vec<String> = (0..90).map(|i| format!("{}{}", ["ba", "do", "ki", "lu", "me"][i % 5], ["n", "st", "r"][i / 5 % 3])).collect();
        let (_, a) = analyse_said(&words.join(" "), &words[..40].join(" "));
        assert_eq!((a.read_until(90), a.read_until(40)), (Some(40), None));
        // A remark taken for the last line but one.
        let mut stray = a.clone();
        let mut pass = stray.passes[0].clone();
        pass.words.truncate(2);
        pass.words.iter_mut().zip(85..).for_each(|(r, w)| r.word = w);
        stray.passes.push(pass.clone());
        assert_eq!(stray.read_until(90), Some(40));
        // And in a take it is not the chapter's reading at all.
        stray.passes[1].take = Some(0);
        assert_eq!(stray.read_until(90), Some(40));
        // But what is left and is in one is not left to read.
        stray.passes[1].words.iter_mut().zip(40..).for_each(|(r, w)| r.word = w);
        assert_eq!((stray.read_until(90), stray.read_until(42)), (Some(42), None));
        // Nor is a word left out near the start where it stopped.
        let mut skipped = a.clone();
        skipped.passes[0].words.retain(|r| r.word != 3);
        assert_eq!(skipped.read_until(90), Some(40));
        // A page missed in the middle is not where the reading stopped.
        let mut missed = a.clone();
        pass.words = a.passes[0].words.clone();
        pass.words.iter_mut().zip(50..).for_each(|(r, w)| r.word = w);
        missed.passes.push(pass);
        assert_eq!(missed.read_until(90), None);
        assert_eq!(Analysis { passes: Vec::new(), ..a }.read_until(90), Some(0));
    }

    #[test]
    fn a_clean_read_is_one_pass_with_nothing_to_review() {
        let (doc, a) = analyse_said(SENTENCE, "nobody has ever found a reliable way to notice it from the inside / which is why the second pass exists at all");
        assert_eq!(a.passes.len(), 1);
        assert_eq!(a.passes[0].words.len(), doc.words.len());
        assert!(a.divergences.is_empty(), "{:?}", a.divergences);
        assert!(a.groups.is_empty());
        assert!(a.unread.is_empty());
        assert!(a.passes[0].words.iter().all(|w| w.pinned));
    }

    const MISREAD: &str = "nobody has ever found a dependable way to notice it from the inside / which is why the second pass exists at all";

    #[test]
    fn a_take_leaves_what_was_found_in_the_recording_as_it_was() {
        let (_, before) = analyse_said(SENTENCE, MISREAD);
        let (_, after) = analyse_takes(SENTENCE, MISREAD, &[("a reliable way", Some((5, 6)))]);
        let own = before.passes.len();
        assert_eq!(after.passes[..own], before.passes);
        assert_eq!(after.jumps, before.jumps);
        assert_eq!(after.duration, before.duration);
        assert_eq!(after.passes.len(), own + 1);
        assert_eq!(after.passes[own].take, Some(0));
        let ids = |a: &Analysis| a.divergences.iter().filter(|d| d.pass < own).map(|d| d.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&after), ids(&before));
    }

    #[test]
    fn a_take_gives_the_comp_the_words_it_was_recorded_for_and_no_others() {
        // Read from "found" on, to have a run at it, for one word.
        let (_, a) = analyse_takes(SENTENCE, MISREAD, &[("found a reliable way to", Some((5, 6)))]);
        assert_eq!(a.groups.len(), 1);
        let g = &a.groups[0];
        let take = g.passes.iter().position(|&p| a.passes[p].take.is_some()).unwrap();
        for (w, m) in (g.from..g.to).zip(&g.suggested) {
            assert_eq!(*m == Some(take), w == 5, "word {w} of {g:?}");
        }
    }

    #[test]
    fn of_two_takes_of_the_same_words_the_later_is_suggested() {
        let words = Some((3, 8));
        let (_, a) = analyse_takes(SENTENCE, MISREAD, &[("found a reliable way to", words), ("found a reliable way to", words)]);
        let g = &a.groups[0];
        let last = g.passes.len() - 1;
        assert!((3..8).all(|w| g.suggested[w - g.from] == Some(last)), "{g:?}");
        // Unless it is read wrong again and the earlier one was right.
        let (_, a) = analyse_takes(SENTENCE, MISREAD, &[("found a reliable way to", words), ("lost a dependable way to", words)]);
        let g = &a.groups[0];
        assert!((3..8).all(|w| g.suggested[w - g.from] == Some(last - 1)), "{g:?}");
    }

    const SKIPPED: &str = "One morning in the kitchen the cat sat on the mat. It was a very old rug indeed. Then the dog came in and barked at it until lunch.";
    const SKIPPED_SAID: &str = "one morning in the kitchen the cat sat on the mat / then the dog came in and barked at it until lunch";

    #[test]
    fn recording_a_line_that_was_skipped_makes_a_group_for_it() {
        let (_, a) = analyse_takes(SKIPPED, SKIPPED_SAID, &[("it was a very old rug indeed", Some((11, 18)))]);
        assert!(a.unread.is_empty(), "{:?}", a.unread);
        assert_eq!(a.groups.len(), 1);
        let g = &a.groups[0];
        assert_eq!((g.from, g.to), (10, 19));
        assert!(g.suggested.iter().all(Option::is_some), "{g:?}");
    }

    #[test]
    fn a_take_with_nothing_read_beside_it_joins_on_to_the_last_word_read() {
        let script = "The cat sat on the mat. It was a very old rug indeed. Then the dog came in and barked.";
        let (_, a) = analyse_takes(script, "the cat sat on the mat", &[("then the dog came in", Some((13, 18)))]);
        let g = &a.groups[0];
        assert_eq!((g.from, g.to), (5, 19));
        assert!(a.passes[g.passes[0]].take.is_none(), "the chapter's own recording is part of it");
        assert_eq!(a.unread, [(6, 13), (18, 20)]);
    }

    #[test]
    fn a_take_is_followed_only_around_the_words_it_was_recorded_for() {
        let line = "and so they went up the hill";
        let filler = "one two three four five six seven eight nine ten ".repeat(8);
        let script = format!("{line} {filler} {line}");
        let second = 7 + 80;
        let (_, a) = analyse_takes(&script, &script, &[(line, Some((second, second + 7)))]);
        let take = a.passes.last().unwrap();
        assert_eq!((take.take, take.from, take.to), (Some(0), second, second + 7));
    }

    #[test]
    fn the_whole_sentence_then_its_second_half_is_one_group_stitched_from_two_passes() {
        let said = "nobody has ever found a reliable way to notice it from the inside which is why the second pass exists at all / \
                    nobody has ever found a dependable way to notice it from the inside which is why the second pass exists at all / \
                    which is why the secon / \
                    which is why the second pass exists at all";
        let (doc, a) = analyse_said(SENTENCE, said);
        assert_eq!(a.passes.len(), 4, "{:#?}", a.jumps);
        assert_eq!(a.groups.len(), 1);
        let g = &a.groups[0];
        assert_eq!((g.from, g.to), (0, doc.words.len()));
        assert!(a.passes[2].truncated, "“secon” is cut off");
        // The second pass misreads "reliable", so the first half comes from
        // the first pass; the second half from the last.
        let owner_pass = |w: usize| g.suggested[w - g.from].map(|m| g.passes[m]);
        assert_eq!(owner_pass(5), Some(0), "{:?}", g.suggested);
        assert_eq!(owner_pass(doc.words.len() - 1), Some(3));
        // And one join, not a slice of the second pass between them: its
        // words after the misreading are not worth two joins mid-phrase.
        let joins = g.suggested.windows(2).filter(|w| w[0] != w[1]).count();
        assert_eq!(joins, 1, "{:?}", g.suggested);
        assert!(a.divergences.iter().any(|d| d.class == Class::Misreading && d.from == 5 && d.pass == 1), "{:#?}", a.divergences);
        assert!(!g.doubtful);
        assert!(a.jumps.iter().all(|j| !j.evidence.is_empty()));
    }

    #[test]
    fn fillers_skips_and_asides_are_classified() {
        let (_, a) = analyse_said(
            "The cat sat on the old mat by the door.",
            "the cat um sat on the mat by the door and then it left",
        );
        let classes: Vec<_> = a.divergences.iter().map(|d| (d.class, d.heard.as_str())).collect();
        assert!(classes.contains(&(Class::Disfluency, "um")), "{classes:?}");
        assert!(classes.contains(&(Class::Skip, "")), "{classes:?}");
        assert!(classes.contains(&(Class::Aside, "and then it left")), "{classes:?}");
    }

    #[test]
    fn a_false_start_is_a_run_of_the_script_and_an_aside_is_not() {
        let doc = ScriptDoc::parse("The well had frozen solid. The cat sat on the mat. It was not a remarkable cat.");
        let at = |w: &str| doc.words.iter().position(|x| x.raw == w).unwrap();
        assert!(is_false_start(&doc, at("cat"), &["cat"]), "a word said twice");
        assert!(is_false_start(&doc, at("sat"), &["sa"]), "a word begun");
        assert!(is_false_start(&doc, at("on"), &["cat", "sat"]), "the words just read, again");
        // "on" and "so" (from "solid") are both close by, but not as a run.
        assert!(!is_false_start(&doc, at("It"), &["and", "so", "on"]));
        assert!(is_false_start(&doc, at("It"), &["on", "the", "m", "at"]), "a repeat heard with a word split");
    }

    #[test]
    fn a_short_sentence_read_again_with_a_split_word_is_a_retake_kept_from_the_second_reading() {
        // From a real chapter: the model heard the second "underground" as
        // two words, which made the re-read look like an aside.
        let script = "Up into the air! Dig deep underground! Dive into the sea.";
        let said = "up into the air / dig deep underground / dig deep under ground / dive into the sea";
        let (doc, a) = analyse_said(script, said);
        assert!(!a.divergences.iter().any(|d| d.class == Class::Aside), "{:#?}", a.divergences);
        assert_eq!(a.groups.len(), 1, "{:#?}", a.divergences);
        let g = &a.groups[0];
        let dig = doc.words.iter().position(|w| w.raw == "Dig").unwrap();
        let owner_pass = |w: usize| g.suggested[w - g.from].map(|m| g.passes[m]);
        assert_eq!(owner_pass(dig), Some(*g.passes.last().unwrap()), "{:?}", g.suggested);
    }

    #[test]
    fn a_short_reread_is_a_retake_that_the_person_can_call_one_reading() {
        let script = "So Mr. Bucket took his hat off and sat down.";
        let said = "so mister bucket took the mister buckett took his hat off and sat down";
        let (doc, e, heard, levels) = crate::synthetic::said(script, said);
        let levels = Levels { frame_db: &levels };
        let a = analyse(&doc, &e, &heard, &levels);
        assert_eq!(a.groups.len(), 1, "{:#?}", a.divergences);
        let mr = doc.words.iter().position(|w| w.raw == "Mr.").unwrap();
        assert_eq!(
            a.passes[1].from, mr,
            "the retake starts at “Mr.”, not at “the”"
        );

        let mut o = Overrides::default();
        let second = &a.passes[a.groups[0].passes[1]];
        o.mark_not_retake(second.start - 0.2, second.start + 1.0);
        let b = analyse_with(&doc, &e, &heard, &levels, &o);
        assert!(b.groups.is_empty(), "{:#?}", b.divergences);
        let added = b
            .divergences
            .iter()
            .find(|d| d.kind == Kind::Insertion)
            .expect("added words");
        // "the" belongs to the abandoned reading; the retake starts at "mister".
        let at = added.retake_at.expect("a retake can start inside them");
        assert!(at > added.start, "{added:?}");

        o.mark_retake(at);
        assert!(
            o.not_retakes.is_empty(),
            "calling it a retake again undoes “one reading”"
        );
        let c = analyse_with(&doc, &e, &heard, &levels, &o);
        assert_eq!(c.groups.len(), 1, "{:#?}", c.divergences);
        assert_eq!(c.passes[1].from, mr);
    }

    #[test]
    fn spoken_forms_of_the_script_are_not_divergences() {
        for (script, said) in [
            ("Mr Brown met Mrs Brown.", "mister brown met missus brown"),
            (
                "It was 2024 & 1,500 people came.",
                "it was two thousand and twenty four and fifteen hundred people came",
            ),
            (
                "She lived at 4 Baker St with Dr Watson.",
                "she lived at four baker street with doctor watson",
            ),
            (
                "They paid $5.50 for it.",
                "they paid five dollars and fifty cents for it",
            ),
        ] {
            let (_, a) = analyse_said(script, said);
            assert!(a.divergences.is_empty(), "{script}: {:#?}", a.divergences);
            assert!(
                a.passes
                    .iter()
                    .flat_map(|p| &p.words)
                    .all(|w| w.heard.is_none()),
                "{script}: {:#?}",
                a.passes
            );
        }
    }

    #[test]
    fn a_contraction_made_or_undone_is_minor() {
        for (script, said, heard) in [
            (
                "I do not know where it is.",
                "i don't know where it is",
                "don't",
            ),
            ("It's a fine day.", "it is a fine day", "it is"),
        ] {
            let (_, a) = analyse_said(script, said);
            assert_eq!(a.divergences.len(), 1, "{script}: {:#?}", a.divergences);
            let d = &a.divergences[0];
            assert_eq!((d.class, d.heard.as_str()), (Class::Minor, heard), "{d:#?}");
        }
    }

    #[test]
    fn british_and_american_forms_are_minor() {
        let (_, a) = analyse_said("He walked towards the door.", "he walked toward the door");
        assert_eq!(a.divergences.len(), 1, "{:#?}", a.divergences);
        assert_eq!(a.divergences[0].class, Class::Minor, "{:#?}", a.divergences);
    }

    #[test]
    fn another_reading_of_a_different_word_is_still_a_misreading() {
        let (_, a) = analyse_said("In 2024 we met, and in 2025 we wed.", "in twenty twenty four we met and in two thousand and twenty four we wed");
        assert_eq!(a.divergences.len(), 1, "{:#?}", a.divergences);
        assert_eq!(a.divergences[0].class, Class::Misreading, "{:#?}", a.divergences);
    }

    #[test]
    fn a_contraction_said_for_two_words_shares_their_time() {
        let (doc, a) = analyse_said("I do not know.", "i don't know");
        let at = |raw: &str| doc.words.iter().position(|w| w.raw == raw).unwrap();
        let (d, n) = (a.passes[0].read(at("do")).unwrap(), a.passes[0].read(at("not")).unwrap());
        assert!(d.end <= n.start + 1e-9 && d.start < d.end && n.start < n.end, "{d:?} {n:?}");
    }

    #[test]
    fn a_contraction_is_not_heard_across_a_sentence_or_onto_other_words() {
        let (_, a) = analyse_said("What do I do? Not much, he said.", "what do i don't much he said");
        assert!(a.divergences.iter().any(|d| d.class == Class::Misreading || d.class == Class::Skip), "{:#?}", a.divergences);
        let (_, a) = analyse_said("We do not care. They do anything here.", "we do not care they don't here");
        assert!(a.divergences.iter().any(|d| d.class != Class::Minor), "{:#?}", a.divergences);
    }

    #[test]
    fn a_contraction_without_its_apostrophe_is_still_one() {
        let (_, a) = analyse_said("I do not know where it is.", "i dont know where it is");
        assert_eq!(a.divergences.len(), 1, "{:#?}", a.divergences);
        assert_eq!(a.divergences[0].class, Class::Minor, "{:#?}", a.divergences);
    }

    #[test]
    fn a_two_word_reread_is_a_retake() {
        let script = "He sighed. “I’m a very rare sort of bear.”";
        let said = "he sighed i'm a i'm a very rare sort of bear";
        let (_, a) = analyse_said(script, said);
        assert_eq!(a.groups.len(), 1, "{:#?}", a.divergences);
        assert!(
            !a.divergences.iter().any(|d| d.kind == Kind::Insertion),
            "{:#?}",
            a.divergences
        );
    }

    #[test]
    fn a_retake_of_a_title_written_without_its_stop_goes_back_to_the_title() {
        let script = "“A bear? On Paddington station?” Mrs Brown looked at her husband in amazement.";
        let said = "a bear on paddington station miss brown / missus brown looked at her husband in amazement";
        let (doc, e, heard, levels) = crate::synthetic::said(script, said);
        let levels = Levels { frame_db: &levels };
        let a = analyse(&doc, &e, &heard, &levels);
        // The first go reads as added words before "Mrs", which can be cut,
        // or called the retake it is: the reader went back where it ends.
        let added = a.divergences.iter().find(|d| d.kind == Kind::Insertion).expect("added words");
        let mrs = doc.words.iter().position(|w| w.raw == "Mrs").unwrap();
        assert_eq!(added.from, mrs, "{:#?}", a.divergences);
        assert_eq!(added.retake_at, Some(added.end));
        let mut o = Overrides::default();
        o.mark_retake(added.retake_at.unwrap());
        let b = analyse_with(&doc, &e, &heard, &levels, &o);
        assert_eq!(b.groups.len(), 1, "{:#?}", b.divergences);
        assert_eq!(b.passes[b.groups[0].passes[1]].from, mrs, "the retake reads “Mrs” again, not only “Brown”");
        assert!(b.groups[0].from <= mrs);
    }

    #[test]
    fn what_the_person_says_was_read_replaces_what_was_heard() {
        let script = "Mrs Brown looked up at the board.";
        let said = "mess brown looked up at the board";
        let (doc, e, heard, levels) = crate::synthetic::said(script, said);
        let levels = Levels { frame_db: &levels };
        let a = analyse(&doc, &e, &heard, &levels);
        let d = a.divergences.iter().find(|d| d.from == 0).expect("the transcript heard something else");
        let (start, end) = (d.start, d.end);

        let mut o = Overrides::default();
        o.mark_said(start - 0.01, end + 0.01, "Mrs");
        let b = analyse_with(&doc, &e, &heard, &levels, &o);
        assert!(b.divergences.iter().all(|d| d.from != 0), "{:#?}", b.divergences);
        let r = b.passes[0].read(0).expect("the word is read");
        assert!(r.start >= start - 0.05 && r.end <= end + 0.05, "{r:?} keeps its place in {start}..{end}");

        // One the model cannot spell leaves the transcript as it was.
        let mut bad = Overrides::default();
        bad.mark_said(start - 0.01, end + 0.01, "Søren");
        assert_eq!(analyse_with(&doc, &e, &heard, &levels, &bad), a);

        // A second correction over the same stretch replaces the first.
        o.mark_said(start - 0.02, end, "Miss");
        assert_eq!(o.said.len(), 1);
        let c = analyse_with(&doc, &e, &heard, &levels, &o);
        assert!(c.divergences.iter().any(|d| d.from == 0 && d.heard == "miss"), "{:#?}", c.divergences);
    }

    #[test]
    fn correcting_what_was_heard_finds_the_retake_it_hid() {
        // The transcript made a mess of the second reading, so it routed as
        // added words; spelled out, it is the retake it was.
        let script = "So Mr. Bucket took his hat off and sat down.";
        let said = "so mister bucket took his hat off / tok hiz kat orf and sat down";
        let (doc, e, heard, levels) = crate::synthetic::said(script, said);
        let levels = Levels { frame_db: &levels };
        let a = analyse(&doc, &e, &heard, &levels);
        assert!(a.groups.is_empty(), "{:#?}", a.divergences);
        let added = a.divergences.iter().find(|d| d.kind == Kind::Insertion).expect("added words");
        let mut o = Overrides::default();
        o.mark_said(added.start - 0.01, added.end + 0.01, "took his hat off");
        let b = analyse_with(&doc, &e, &heard, &levels, &o);
        assert_eq!(b.groups.len(), 1, "{:#?}", b.divergences);
        assert!(b.divergences.iter().all(|d| d.kind != Kind::Insertion), "{:#?}", b.divergences);
    }

    #[test]
    fn split_words_are_joined_only_where_the_script_has_them_joined() {
        let heard = |words: &[&str]| -> Vec<Heard> {
            words
                .iter()
                .enumerate()
                .map(|(k, w)| Heard { text: (*w).to_string(), start: k * 10, end: k * 10 + 5, score: -0.1 })
                .collect()
        };
        let texts = |doc: &ScriptDoc, words: &[&str]| -> Vec<String> {
            join_split_words(&heard(words), &doc.tokens()).into_iter().map(|h| h.text).collect()
        };
        let joined = ScriptDoc::parse("Dig deep underground.");
        assert_eq!(texts(&joined, &["dig", "under", "ground"]), ["dig", "underground"]);
        let apart = ScriptDoc::parse("Under ground, or underground.");
        assert_eq!(texts(&apart, &["under", "ground"]), ["under", "ground"]);
    }

    #[test]
    fn numbers_are_aligned_through_their_expansion() {
        let (_, a) = analyse_said("In 1984 it rained.", "in nineteen eighty four it rained");
        assert!(a.divergences.is_empty(), "{:?}", a.divergences);
        assert_eq!(a.passes[0].words.len(), 4);
    }

    #[test]
    fn the_readers_pauses_are_measured_by_boundary() {
        let (_, a) = analyse_said("One, two. Three four", "one / two / three four");
        assert!(a.pauses.phrase > 0.3);
        assert!(a.pauses.sentence > 0.3);
        assert!(a.pauses.word < 0.2);
    }
}
