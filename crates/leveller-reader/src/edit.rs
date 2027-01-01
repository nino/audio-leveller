//! What a person decides, and the edit it describes.
//!
//! Decisions are kept apart from the analysis. The analysis is a pure function
//! of the script and the recording and can be recomputed; the decisions are
//! the person's work and are never thrown away by a re-run. Nothing here
//! touches audio: the edit is a list of spans of the recording ([`Piece`]),
//! and [`crate::render`] is what cuts them.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::analysis::{Analysis, Class, Divergence, Kind, Overrides, Pass, RetakeGroup};
use crate::script::ScriptDoc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Resolution {
    #[default]
    Open,
    /// The read is fine. For a substitution or added words, the script is
    /// updated to match what was said.
    AcceptRead,
    /// The script is right and the read is wrong: it goes on the punch-list
    /// to be recorded again.
    KeepScript,
    Ignore,
    /// Remove the audio. Only for added words.
    Cut,
    /// The recording reads the script and the transcript misheard it, as an
    /// aligner will with a name it has never seen. The words show as read
    /// and nothing changes in the edit or the script. Unlike `Ignore`, which
    /// leaves the flag standing for someone to come back to, this settles
    /// what was said.
    Misheard,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupStatus {
    /// Not looked at yet. The comp is already in the edit: a recording with
    /// every take left in is never what anyone wants to hear, so a retake's
    /// comp is the edit's starting point and the person reviews it, rather
    /// than the recording being the starting point and every retake a chore.
    #[default]
    Open,
    /// The person listened and the comp stands.
    Applied,
    /// Keep every take as recorded (a deliberate repetition, say).
    Rejected,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupDecision {
    /// The comp, when it differs from the suggestion: for each word of the
    /// group, the member pass it comes from.
    pub owner: Option<Vec<Option<usize>>>,
    pub status: GroupStatus,
    /// Edges of the comp's segments the person moved by hand.
    #[serde(default)]
    pub trims: Vec<Trim>,
}

/// Where the person put the start or the end of one segment of a comp, in
/// seconds of the recording.
///
/// Word edges are where the aligner put them, and a comp built only from
/// words can neither keep a breath before a take nor reach a word the
/// transcript missed. A trim is time, not words, so it can do both. It
/// names its segment by take and words, and holds only while the comp has
/// that segment: taking words from another take makes new segments, and a
/// trim made for the old ones would put an edge somewhere nobody chose.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trim {
    /// Member index within the group, and script words `from..to`.
    pub member: usize,
    pub from: usize,
    pub to: usize,
    pub start: Option<f64>,
    pub end: Option<f64>,
}

/// Which edge of a segment a trim moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Side {
    Start,
    End,
}

/// A segment of a comp as it plays: its take, its words, and where in the
/// recording it starts and ends, trims included. `reach` is how far either
/// edge may be moved: the stretch of the recording the group replaces, and
/// the pauses either side of it, so a trim can never play audio the edit
/// already plays outside the group. Within that it is free: an edge can
/// reveal a breath, or words a take went on to read, even where another
/// segment plays them too, because that is what the person dragged it to.
/// `stretch` is which of the group's stretches (see [`group_cuts`]) the
/// segment was read in: two segments meet at a changeover only within one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompSegment {
    pub member: usize,
    pub from: usize,
    pub to: usize,
    pub start: f64,
    pub end: f64,
    pub trimmed_start: bool,
    pub trimmed_end: bool,
    pub reach: (f64, f64),
    pub stretch: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Decisions {
    pub resolutions: BTreeMap<String, Resolution>,
    pub groups: BTreeMap<String, GroupDecision>,
    /// Corrections to what the analysis took for retakes. Unlike the rest,
    /// these change the analysis itself, which runs again when they do.
    #[serde(default)]
    pub overrides: Overrides,
    /// Stretches of the recording the person cut by hand, in seconds of the
    /// recording rather than script words, so a breath, a page turn or half
    /// a word can go as easily as a sentence.
    #[serde(default)]
    pub cuts: Vec<(f64, f64)>,
    /// Script words `from..to` the person wants recorded again, beyond the
    /// misreadings they sent to the list.
    #[serde(default)]
    pub pickups: Vec<(usize, usize)>,
    /// Pauses the person tightened, each a silence of the recording and how
    /// much of it the edit keeps.
    #[serde(default)]
    pub shortened: Vec<Shortened>,
    /// Pauses the person added, filled with the recording's own room tone.
    #[serde(default)]
    pub added: Vec<AddedPause>,
}

/// A pause set to `keep` seconds. Kept as the silence it was, rather than as
/// a cut, so it can be told from a cut in the list and so changing the
/// length later is changing a number, not finding the cut again. Shorter
/// than the silence, its middle goes; longer, room tone from `tone` fills
/// the difference in its middle, as an added pause does.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shortened {
    /// The silence, in seconds of the recording.
    pub start: f64,
    pub end: f64,
    pub keep: f64,
    /// For a pause made longer, the stretch of the recording its extra
    /// length is filled from, chosen once as an added pause's is.
    #[serde(default)]
    pub tone: Option<(f64, f64)>,
}

/// `seconds` of room tone added at `at` seconds of the recording.
///
/// The tone is a stretch of the recording chosen once, when the pause is
/// added, and kept with it: chosen again at every render, a pause would
/// change its sound whenever the analysis or the envelope did.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddedPause {
    pub at: f64,
    pub seconds: f64,
    pub tone: (f64, f64),
}

/// A silence between two things heard that the edit plays whole, or one the
/// person shortened: what the text offers to tighten.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pause {
    /// In seconds of the recording.
    pub start: f64,
    pub end: f64,
    /// Its entry in [`Decisions::shortened`], when it has been tightened.
    pub shortened: Option<usize>,
}

/// A piece of the edit and where it lands in it: `start..end` of the
/// recording plays from `at` seconds into the edit.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Placed {
    pub start: f64,
    pub end: f64,
    pub at: f64,
    /// Room tone for a pause added at this moment of the recording, as in
    /// [`Piece::fill`].
    pub fill: Option<f64>,
}

/// The edit as a map between the recording's time and the edit's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditMap {
    pub placed: Vec<Placed>,
}

impl EditMap {
    /// Crossfades overlap neighbouring pieces by milliseconds, which no
    /// display or cursor can show, so the map ignores them.
    pub fn new(pieces: &[Piece]) -> Self {
        let mut at = 0.0;
        let placed = pieces
            .iter()
            .map(|p| {
                let placed = Placed { start: p.start, end: p.end, at, fill: p.fill };
                at += p.end - p.start;
                placed
            })
            .collect();
        Self { placed }
    }

    pub fn duration(&self) -> f64 {
        self.placed.last().map_or(0.0, |p| p.at + p.end - p.start)
    }

    /// Where a moment of the recording is in the edit, if the edit keeps it.
    /// Room tone is not where its stretch of the recording is: that plays
    /// where the recording put it, if the edit keeps it there.
    ///
    /// A pause added where the edit took the recording out (in the middle of
    /// a shortened pause, say) is the one place that moment still has: its
    /// start.
    pub fn to_edit(&self, source: f64) -> Option<f64> {
        self.placed
            .iter()
            .find(|p| p.fill.is_none() && source >= p.start - 1e-6 && source <= p.end + 1e-6)
            .map(|p| p.at + (source - p.start).clamp(0.0, p.end - p.start))
            .or_else(|| self.placed.iter().find(|p| p.fill.is_some_and(|f| (f - source).abs() < 1e-9)).map(|p| p.at))
    }

    /// Where a moment of the recording is in the edit, or where the edit
    /// carries on after it if the edit removed it. Carries on in the same
    /// recording: every take is later on the timeline than the whole chapter,
    /// and the end of the chapter does not carry on in one.
    pub fn near(&self, analysis: &Analysis, source: f64) -> f64 {
        let take = analysis.take_at(source);
        self.to_edit(source).unwrap_or_else(|| {
            self.placed
                .iter()
                .filter(|p| p.start >= source && analysis.take_at(p.start) == take)
                .min_by(|x, y| x.start.total_cmp(&y.start))
                .map_or(self.duration(), |p| p.at)
        })
    }

    /// Where a moment of the edit comes from in the recording. In an added
    /// pause, that is the moment it was added at.
    pub fn to_source(&self, edit: f64) -> f64 {
        let p = self.placed.iter().rev().find(|p| p.at <= edit + 1e-9).or(self.placed.first());
        p.map_or(edit, |p| p.fill.unwrap_or_else(|| p.start + (edit - p.at).clamp(0.0, p.end - p.start)))
    }

    /// The stretches of the recording that make up `from..to` of the edit.
    /// Room tone is left out: cutting across an added pause cuts the
    /// recording either side of it, not the place its tone came from.
    pub fn sources(&self, from: f64, to: f64) -> Vec<(f64, f64)> {
        self.placed
            .iter()
            .filter(|p| p.fill.is_none())
            .filter_map(|p| {
                let a = from.max(p.at);
                let b = to.min(p.at + p.end - p.start);
                (b > a + 1e-6).then_some((p.start + a - p.at, p.start + b - p.at))
            })
            .collect()
    }

    /// The pieces that play the edit from `from` seconds on.
    pub fn from(&self, pieces: &[Piece], from: f64) -> Vec<Piece> {
        pieces
            .iter()
            .zip(&self.placed)
            .filter(|(_, p)| p.at + p.end - p.start > from)
            .map(|(piece, p)| {
                if p.at >= from {
                    *piece
                } else {
                    Piece { start: p.start + from - p.at, lead: 0.0, ..*piece }
                }
            })
            .collect()
    }
}

/// How far either edge of a hand cut may move to find a quiet place: less
/// than a word's own margin, because the person put the edge where they want
/// it.
const CUT_WINDOW: f64 = 0.03;
/// How far either edge of a shortened pause may move. The two edges move
/// towards each other or apart, so the pause comes out within this of the
/// length asked for; the room lets a cut miss a breath's edge or a click.
const PAUSE_WINDOW: f64 = 0.05;
/// Two silences this close at both ends are the same one, found again by an
/// analysis that moved a word's edge by a frame or two.
const SAME_PAUSE: f64 = 0.1;
/// The least room tone worth looping, and the most taken from one silence.
const TONE_MIN: f64 = 0.4;
const TONE_MAX: f64 = 2.5;
/// Room tone is taken from inside a silence, clear of the breath and the
/// tail of the word either side of it.
const TONE_MARGIN: f64 = 0.15;

/// A stretch of the recording the edit plays something else in place of.
struct Replacement {
    r0: f64,
    r1: f64,
    pieces: Vec<Piece>,
    pre: f64,
    post: f64,
    until: f64,
    resume: f64,
}

/// A run of words a comp takes from one pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// Member index within the group.
    pub member: usize,
    /// Script words `from..to`.
    pub from: usize,
    pub to: usize,
}

/// A span of the recording to keep, in output order.
///
/// The edges are where routing put the words; the windows say how far an edge
/// may move into the silence beside it when the render looks for the quietest
/// place to cut. A window of zero means the edge continues straight into the
/// next piece and is not a cut at all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    pub start: f64,
    pub end: f64,
    /// How far `start` may move earlier.
    pub lead: f64,
    /// How far `end` may move later.
    pub tail: f64,
    /// Room tone filling a pause added at this moment of the recording:
    /// `start..end` is where the tone comes from, not where it plays.
    pub fill: Option<f64>,
}

impl Piece {
    /// `start..end` of the recording, joined straight on at both edges.
    pub fn span(start: f64, end: f64) -> Self {
        Self { start, end, lead: 0.0, tail: 0.0, fill: None }
    }
}

/// The longest a cut point may wander from the word into the gap beside it.
const MAX_WINDOW: f64 = 0.4;

/// How far a word may be from where it was when what follows it is heard as
/// well, and still be the same word.
const PLACED_ANEW: f64 = 0.1;

/// The shortest a trimmed segment may be. Trimmed shorter, it is left out:
/// its words are played from no take.
const MIN_SEGMENT: f64 = 0.05;

/// The most of a kept pause a join may leave out, so it never cuts into the
/// first sound of the word after: aligned word edges are good to a few
/// tens of milliseconds.
const JOIN_GUARD: f64 = 0.08;

impl Decisions {
    pub fn is_empty(&self) -> bool {
        self.resolutions.is_empty()
            && self.groups.is_empty()
            && self.overrides.is_empty()
            && self.cuts.is_empty()
            && self.pickups.is_empty()
            && self.shortened.is_empty()
            && self.added.is_empty()
    }

    pub fn resolution(&self, id: &str) -> Resolution {
        self.resolutions.get(id).copied().unwrap_or_default()
    }

    pub fn status(&self, group: &RetakeGroup) -> GroupStatus {
        self.groups.get(&group.id).map(|d| d.status).unwrap_or_default()
    }

    /// The group's comp as it stands: the person's, or the suggestion.
    pub fn owner(&self, group: &RetakeGroup) -> Vec<Option<usize>> {
        self.groups
            .get(&group.id)
            .and_then(|d| d.owner.clone())
            // A comp saved against a different analysis of this group (the
            // script changed, or the analysis did) may name passes it no
            // longer has; the suggestion stands in for it.
            .filter(|o| o.len() == group.suggested.len() && o.iter().flatten().all(|&m| m < group.passes.len()))
            .unwrap_or_else(|| group.suggested.clone())
    }

    fn set_owner(&mut self, group: &RetakeGroup, owner: Vec<Option<usize>>) {
        let segs = segments(&owner, group.from);
        let decision = self.groups.entry(group.id.clone()).or_default();
        decision.trims.retain(|t| segs.iter().any(|s| (s.member, s.from, s.to) == (t.member, t.from, t.to)));
        decision.owner = (owner != group.suggested).then_some(owner);
        decision.status = GroupStatus::Open;
    }

    /// The trims that hold for the comp as it stands.
    pub fn trims(&self, group: &RetakeGroup) -> Vec<Trim> {
        let segs = segments(&self.owner(group), group.from);
        self.groups
            .get(&group.id)
            .map(|d| {
                d.trims
                    .iter()
                    .filter(|t| segs.iter().any(|s| (s.member, s.from, s.to) == (t.member, t.from, t.to)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The trims that fit the comp as this analysis has it. A trim made
    /// against another analysis (the person said what was read, and the
    /// words moved) may no longer fit the segment it names, or leave it too
    /// short to hear; then it is set aside, not played.
    fn fitting_trims(&self, analysis: &Analysis, group: &RetakeGroup) -> Vec<Trim> {
        let owner = self.owner(group);
        let spans = group_cuts(analysis, group);
        let mut trims: Vec<Trim> = self
            .trims(group)
            .into_iter()
            .filter_map(|t| {
                let s = Segment { member: t.member, from: t.from, to: t.to };
                let (lo, hi) = reach(analysis, group, &spans, &s)?;
                let within = |x: &f64| (lo..=hi).contains(x);
                let t = Trim { start: t.start.filter(within), end: t.end.filter(within), ..t };
                (t.start.is_some() || t.end.is_some()).then_some(t)
            })
            .collect();
        let short: Vec<Segment> = comp_parts(analysis, group, &owner, &trims)
            .into_iter()
            .filter(|(_, p)| p.end - p.start < MIN_SEGMENT)
            .map(|(s, _)| s)
            .collect();
        trims.retain(|t| !short.iter().any(|s| (s.member, s.from, s.to) == (t.member, t.from, t.to)));
        trims
    }

    /// The comp's segments as they play: each edge where its piece of the
    /// recording starts or ends, which for an edge nobody moved is not
    /// always its word's edge (a take that carries on past a join keeps the
    /// pause after its last word).
    pub fn comp_segments(&self, analysis: &Analysis, group: &RetakeGroup) -> Vec<CompSegment> {
        let trims = self.fitting_trims(analysis, group);
        let spans = group_cuts(analysis, group);
        comp_parts(analysis, group, &self.owner(group), &trims)
            .into_iter()
            .map(|(s, p)| {
                let trim = trims.iter().find(|t| (t.member, t.from, t.to) == (s.member, s.from, s.to));
                let (lo, hi) = reach(analysis, group, &spans, &s).unwrap_or((p.start, p.end));
                let pass = &analysis.passes[group.passes[s.member]];
                let first = pass.read(s.from).map_or(p.start, |r| r.start);
                CompSegment {
                    member: s.member,
                    from: s.from,
                    to: s.to,
                    start: p.start,
                    end: p.end,
                    trimmed_start: trim.is_some_and(|t| t.start.is_some()),
                    trimmed_end: trim.is_some_and(|t| t.end.is_some()),
                    reach: (lo.min(p.start), hi.max(p.end)),
                    stretch: spans.iter().position(|&(a, b)| first >= a - 1e-9 && first <= b + 1e-9).unwrap_or(0),
                }
            })
            .collect()
    }

    /// Move one edge of the comp's segment of member `member`'s words
    /// `from..to` to `at` seconds of the recording, as far as its reach
    /// allows and never so far that the segment is too short to hear.
    /// Returns why it could not move.
    #[allow(clippy::too_many_arguments)]
    pub fn trim(
        &mut self,
        analysis: &Analysis,
        group: &RetakeGroup,
        member: usize,
        from: usize,
        to: usize,
        side: Side,
        at: f64,
    ) -> Result<(), String> {
        let segs = self.comp_segments(analysis, group);
        let seg = segs.iter().find(|s| (s.member, s.from, s.to) == (member, from, to)).ok_or("The comp has no such segment.")?;
        let at = match side {
            Side::Start => at.min(seg.end - MIN_SEGMENT).max(seg.reach.0),
            Side::End => at.max(seg.start + MIN_SEGMENT).min(seg.reach.1),
        };
        if (at - if side == Side::Start { seg.start } else { seg.end }).abs() < 1e-6 {
            return Ok(());
        }
        // Made from the trim as it plays, so an edge of it set aside (for an
        // analysis that put the words elsewhere) does not come back with
        // the edge the person moved; the other segments' trims stay as
        // saved, set aside or not.
        let mut trim = self
            .fitting_trims(analysis, group)
            .into_iter()
            .find(|t| (t.member, t.from, t.to) == (member, from, to))
            .unwrap_or(Trim { member, from, to, start: None, end: None });
        match side {
            Side::Start => trim.start = Some(at),
            Side::End => trim.end = Some(at),
        }
        let decision = self.groups.entry(group.id.clone()).or_default();
        decision.trims.retain(|t| (t.member, t.from, t.to) != (member, from, to));
        decision.trims.push(trim);
        decision.status = GroupStatus::Open;
        Ok(())
    }

    /// Slide the changeover after the comp's segment of member `member`'s
    /// words `from..to` by `by` seconds: that take plays on for as long as
    /// the next one starts later, so the edit keeps its length and the
    /// takes either side stay where they are. Each word goes to the take
    /// that now plays it, so the script follows what is heard.
    #[allow(clippy::too_many_arguments)]
    pub fn slide(
        &mut self,
        analysis: &Analysis,
        group: &RetakeGroup,
        member: usize,
        from: usize,
        to: usize,
        by: f64,
    ) -> Result<(), String> {
        let segs = self.comp_segments(analysis, group);
        let k = segs.iter().position(|s| (s.member, s.from, s.to) == (member, from, to)).ok_or("The comp has no such segment.")?;
        let (a, b) = match (segs.get(k), segs.get(k + 1)) {
            (Some(a), Some(b)) if b.from == a.to && b.stretch == a.stretch => (*a, *b),
            _ => return Err("No other take follows this one here.".into()),
        };
        let lo = (a.start + MIN_SEGMENT - a.end).max(b.reach.0 - b.start);
        let hi = (a.reach.1 - a.end).min(b.end - MIN_SEGMENT - b.start);
        if lo > hi {
            return Ok(());
        }
        let by = by.clamp(lo, hi);
        if by.abs() < 1e-6 {
            return Ok(());
        }
        let (a_end, b_start) = (a.end + by, b.start + by);
        let (pa, pb) = (&analysis.passes[group.passes[a.member]], &analysis.passes[group.passes[b.member]]);
        let mid = |r: &crate::analysis::ReadWord| (r.start + r.end) / 2.0;
        // Words go only to the take that grew, and only those it read and
        // now plays; each take keeps at least one word.
        let mut split = a.to;
        if by > 0.0 {
            while split + 1 < b.to && pa.read(split).is_some_and(|r| mid(r) < a_end) {
                split += 1;
            }
        } else {
            while split - 1 > a.from && pb.read(split - 1).is_some_and(|r| mid(r) >= b_start) {
                split -= 1;
            }
        }
        let fitted = self.fitting_trims(analysis, group);
        let old = |t: &Trim, s: &CompSegment| (t.member, t.from, t.to) == (s.member, s.from, s.to);
        let a_start = fitted.iter().find(|t| old(t, &a)).and_then(|t| t.start);
        let b_end = fitted.iter().find(|t| old(t, &b)).and_then(|t| t.end);
        let mut owner = self.owner(group);
        for w in a.from..b.to {
            owner[w - group.from] = Some(if w < split { a.member } else { b.member });
        }
        self.set_owner(group, owner);
        // As in `trim`, the two segments' trims are made from how they
        // play; the other segments' stay as saved, set aside or not.
        let decision = self.groups.entry(group.id.clone()).or_default();
        decision.trims.retain(|t| !old(t, &a) && !old(t, &b));
        decision.trims.push(Trim { member: a.member, from: a.from, to: split, start: a_start, end: Some(a_end) });
        decision.trims.push(Trim { member: b.member, from: split, to: b.to, start: Some(b_start), end: b_end });
        Ok(())
    }

    pub fn set_status(&mut self, group: &RetakeGroup, status: GroupStatus) {
        self.groups.entry(group.id.clone()).or_default().status = status;
    }

    pub fn reset(&mut self, group: &RetakeGroup) {
        self.groups.remove(&group.id);
    }

    /// Take script words `from..=to` of a group from member `member`, as far
    /// as that pass read them. Returns a note for the person when it could
    /// only take some, or none.
    pub fn take(&mut self, passes: &[Pass], group: &RetakeGroup, member: usize, from: usize, to: usize) -> Option<String> {
        let Some(&p) = group.passes.get(member) else {
            return Some(format!("There is no pass {} in this group.", member + 1));
        };
        let pass = &passes[p];
        let mut owner = self.owner(group);
        let (lo, hi) = (from.max(group.from), to.min(group.to - 1));
        let mut taken = Vec::new();
        for w in lo..=hi {
            if pass.reads(w) {
                owner[w - group.from] = Some(member);
                taken.push(w);
            }
        }
        if taken.is_empty() {
            // Nothing taken is nothing changed: setting the comp would also
            // set the group back to open.
            return Some(format!("Pass {} did not read those words.", pass.number));
        }
        self.set_owner(group, owner);
        if taken.len() < hi + 1 - lo {
            Some(format!("Pass {} only read some of those words; the rest are unchanged.", pass.number))
        } else {
            None
        }
    }

    /// Move the join before word `at` one word left (`-1`) or right (`+1`).
    /// Returns where the join now is, or why it could not move.
    pub fn nudge(&mut self, passes: &[Pass], group: &RetakeGroup, at: usize, direction: i32) -> Result<Option<usize>, String> {
        let mut owner = self.owner(group);
        let i = at.checked_sub(group.from).filter(|&i| i > 0 && i < owner.len()).ok_or("There is no join there.")?;
        let (Some(left), Some(right)) = (owner[i - 1], owner[i]) else {
            return Err("There is no join there.".into());
        };
        if left == right {
            return Err("There is no join there.".into());
        }
        let pass = |m: usize| &passes[group.passes[m]];
        let joined_at = if direction < 0 {
            if !pass(right).reads(at - 1) {
                return Err(format!("Pass {} did not read the word before the join.", pass(right).number));
            }
            owner[i - 1] = Some(right);
            (i >= 2 && owner[i - 2].is_some_and(|o| o != right)).then(|| at - 1)
        } else {
            if !pass(left).reads(at) {
                return Err(format!("Pass {} stops before the word after the join.", pass(left).number));
            }
            owner[i] = Some(left);
            (i + 1 < owner.len() && owner[i + 1].is_some_and(|o| o != left)).then_some(at + 1)
        };
        self.set_owner(group, owner);
        Ok(joined_at)
    }

    /// Which pass (index into `passes`) the edit keeps each word from, for
    /// the words in groups. Outside groups at most one pass read a word.
    pub fn owners(&self, analysis: &Analysis, words: usize) -> Vec<Option<usize>> {
        let mut out = vec![None; words];
        for (k, p) in analysis.passes.iter().enumerate() {
            for r in &p.words {
                out[r.word] = Some(k);
            }
        }
        for g in &analysis.groups {
            let own = |k: &usize| analysis.passes[*k].take.is_none();
            for (i, m) in self.owner(g).into_iter().enumerate() {
                let w = g.from + i;
                let k = m.map(|m| g.passes[m]);
                out[w] = if self.status(g) == GroupStatus::Rejected {
                    // Kept as the chapter was recorded, which no take is in.
                    k.filter(own).or_else(|| g.passes.iter().copied().rev().filter(own).find(|&k| analysis.passes[k].reads(w)))
                } else {
                    k
                };
            }
        }
        out
    }

    /// The first word of the script that is still to be read: where the
    /// reading stopped ([`Analysis::read_until`]), past any sentences from
    /// there on that the edit has from takes. Whole ones only: a take can run
    /// a word or two into the next, and that is not where to begin reading.
    pub fn read_until(&self, analysis: &Analysis, doc: &ScriptDoc) -> Option<usize> {
        let words = doc.words.len();
        let mut from = analysis.read_until(words)?;
        let owners = self.owners(analysis, words);
        while from < words {
            let (_, end) = doc.sentences_around(from, from + 1);
            if !owners[from..end].iter().all(|k| k.is_some_and(|k| analysis.passes[k].take.is_some())) {
                return Some(from);
            }
            from = end;
        }
        None
    }

    /// Whether a divergence is in audio the comps keep. One in a pass the
    /// comp does not take is in audio that will be cut, so it is not worth
    /// anyone's attention. A group whose takes are all kept has no comp, so
    /// every take of it is heard, whoever `owners` names for its words.
    pub fn live(&self, analysis: &Analysis, divergence: &Divergence, owners: &[Option<usize>]) -> bool {
        let every_take_kept = analysis.groups.iter().any(|g| {
            self.status(g) == GroupStatus::Rejected
                && g.passes.contains(&divergence.pass)
                && (g.from..=g.to).contains(&divergence.from)
        });
        if every_take_kept {
            // All of them as the chapter was recorded, which a take made
            // since was not part of.
            return analysis.passes[divergence.pass].take.is_none();
        }
        let owns = |w: usize| owners.get(w).copied().flatten() == Some(divergence.pass);
        match divergence.kind {
            Kind::Insertion => {
                let before = divergence.from.checked_sub(1).is_none_or(owns);
                let after = divergence.from >= owners.len() || owns(divergence.from);
                before && after
            }
            Kind::Substitution => owns(divergence.from),
            // Not once every word of it is read by something the edit plays.
            Kind::Deletion => {
                let read = (divergence.from..divergence.to).all(|w| owners.get(w).copied().flatten().is_some());
                !read && (divergence.from.checked_sub(1).is_some_and(owns) || owns(divergence.to))
            }
        }
    }

    /// The edit: what to keep of the recording, in order, with the pauses
    /// tightened and the added ones filled.
    pub fn pieces(&self, analysis: &Analysis) -> Vec<Piece> {
        let tightened: Vec<(f64, f64)> = self
            .shortened
            .iter()
            .filter(|s| s.tone.is_none())
            .filter_map(|s| {
                // The middle goes, so the breath before the next phrase and
                // the decay of the last word both stay.
                let keep = s.keep.max(PAUSE_WINDOW);
                let (a, b) = (s.start + keep / 2.0 - PAUSE_WINDOW / 2.0, s.end - keep / 2.0 + PAUSE_WINDOW / 2.0);
                (b - a > 1e-3).then_some((a, b))
            })
            .collect();
        let pieces = merge(subtract(self.kept(analysis), &tightened, PAUSE_WINDOW));
        // A pause made longer is room tone added in its middle.
        let mut added = self.added.clone();
        for s in &self.shortened {
            if let Some(tone) = s.tone {
                added.push(AddedPause { at: (s.start + s.end) / 2.0, seconds: s.keep - (s.end - s.start), tone });
            }
        }
        added.sort_by(|x, y| x.at.total_cmp(&y.at));
        add_pauses(analysis, pieces, &added)
    }

    /// What to keep of the recording, in order, before any pause is changed:
    /// the comps, and the cuts.
    fn kept(&self, analysis: &Analysis) -> Vec<Piece> {
        // Each replacement: the stretch it takes out, what plays instead,
        // how much of the pause before and after the stretch the kept audio
        // either side may search for its cut, and where in those pauses a
        // comp's own audio starts or ends, which that search must stop
        // short of.
        let mut replacements: Vec<Replacement> = Vec::new();
        // Words added in a take, which are not in the way of anything but the
        // comp that plays it: each with how far its edges may settle.
        let mut in_takes: Vec<((f64, f64), f64)> = Vec::new();
        for g in &analysis.groups {
            if self.status(g) == GroupStatus::Rejected {
                continue;
            }
            // The comp goes where the first stretch of the group was; the
            // other stretches are cut and the audio between them is kept.
            // The trims as they fit this analysis, not as saved.
            let trims = self.fitting_trims(analysis, g);
            let all = comp_pieces(analysis, g, &self.owner(g), &trims);
            let mut comp = Some(all.clone());
            for (r0, r1) in group_cuts(analysis, g) {
                let mut pieces = comp.take().unwrap_or_default();
                // Where the comp carries straight on from the audio beside
                // the stretch (it starts with the take recorded there) there
                // is no cut; elsewhere both sides of the join get room to
                // settle into the pause beside their word, as every other
                // join of a comp does.
                let starts_there = pieces.first().is_some_and(|p| (p.start - r0).abs() < 1e-9);
                let ends_there = pieces.last().is_some_and(|p| (p.end - r1).abs() < 1e-9);
                // A trimmed edge, which no word's pause is found at, keeps
                // the window it has, which is none: it is where the person
                // put it.
                if let Some(first) = pieces.first_mut().filter(|_| !starts_there) {
                    first.lead = first.lead.max(gap_at(analysis, g, first.start, true));
                }
                if let Some(last) = pieces.last_mut().filter(|_| !ends_there) {
                    last.tail = last.tail.max(gap_at(analysis, g, last.end, false));
                }
                let pre = if starts_there { 0.0 } else { gap_at(analysis, g, r0, true) };
                let post = if ends_there { 0.0 } else { gap_at(analysis, g, r1, false) };
                // Any piece of the comp, wherever it plays in the edit, that
                // a trim took out into one of these pauses.
                let until = all.iter().map(|p| p.start).filter(|&t| t >= r0 - pre && t < r0).fold(r0, f64::min);
                let resume = all.iter().map(|p| p.end).filter(|&t| t > r1 && t <= r1 + post).fold(r1, f64::max);
                replacements.push(Replacement { r0, r1, pieces, pre, post, until, resume });
            }
        }
        for d in &analysis.divergences {
            if d.kind != Kind::Insertion || self.resolution(&d.id) != Resolution::Cut {
                continue;
            }
            let pass = &analysis.passes[d.pass];
            let before = pass.read(d.from.wrapping_sub(1)).map_or(d.start, |r| r.end.min(d.start));
            let after = pass.read(d.from).map_or(d.end, |r| r.start.max(d.end));
            if pass.take.is_some() {
                in_takes.push(((before, after), (d.start - before).min(after - d.end).min(MAX_WINDOW)));
                continue;
            }
            replacements.push(Replacement {
                r0: before,
                r1: after,
                pieces: vec![
                    Piece { tail: (d.start - before).min(MAX_WINDOW), ..Piece::span(before, before) },
                    Piece { lead: (after - d.end).min(MAX_WINDOW), ..Piece::span(after, after) },
                ],
                pre: 0.0,
                post: 0.0,
                until: before,
                resume: after,
            });
        }
        // A take plays only where a comp puts it; what it stands on beyond
        // the end of the chapter's own recording is not in the edit to begin
        // with.
        replacements.retain(|r| r.r0 < analysis.duration);
        replacements.sort_by(|a, b| a.r0.total_cmp(&b.r0));
        // An insertion cut inside an applied group's region is part of that
        // group's decision; drop overlapping replacements after the first.
        let mut kept: Vec<Replacement> = Vec::new();
        for r in replacements {
            if kept.last().is_some_and(|k| r.r0 < k.r1) {
                continue;
            }
            kept.push(r);
        }

        let mut out: Vec<Piece> = Vec::new();
        let mut cursor = 0.0;
        let mut lead = 0.0;
        for (k, Replacement { r0, r1, pieces, pre, post, until, resume }) in kept.iter().enumerate() {
            // The audio before the stretch stops short of its first word by
            // the pause before it, free to settle anywhere in that pause; the
            // audio after starts the same way past its last word. Never into
            // the audio the neighbouring replacements take, nor, where a trim
            // took a comp's edge out into that pause, into the audio the
            // comp now plays.
            let end = (r0 - pre).max(cursor);
            let room = until.max(end);
            out.push(Piece { lead, tail: room - end, ..Piece::span(cursor, end) });
            out.extend(pieces.iter().copied());
            let next = kept.get(k + 1).map_or(analysis.duration, |n| n.r0);
            cursor = (r1 + post).min(next).max(*r1);
            let from = resume.min(cursor);
            lead = cursor - from;
        }
        out.push(Piece { lead, ..Piece::span(cursor, analysis.duration) });
        let mut out = merge(out);
        for (span, window) in in_takes {
            out = subtract(out, &[span], window);
        }
        // What is silent goes at its very edges, where sessions are faded.
        merge(subtract(subtract(out, &self.cuts, CUT_WINDOW), &analysis.silent, 0.0))
    }

    /// The silences the text offers to tighten: each one the edit plays
    /// whole that is at least `longer_than`, and every one already
    /// tightened, however long, so it can be put back.
    pub fn pauses(&self, analysis: &Analysis, longer_than: f64) -> Vec<Pause> {
        let kept = self.kept(analysis);
        let mut matched = vec![false; self.shortened.len()];
        let mut out = Vec::new();
        for (a, b) in silences(analysis) {
            let shortened = self.shortened_at(a, b);
            if let Some(i) = shortened {
                matched[i] = true;
            // Kept whole, counting the room a join keeps to settle in: a
            // comp keeps the pause before words given up on that way.
            } else if b - a < longer_than || !kept.iter().any(|p| p.start <= a + 1e-6 && p.end + p.tail >= b - 1e-6) {
                continue;
            }
            out.push(Pause { start: a, end: b, shortened });
        }
        for (i, s) in self.shortened.iter().enumerate() {
            if !matched[i] {
                out.push(Pause { start: s.start, end: s.end, shortened: Some(i) });
            }
        }
        out.sort_by(|x, y| x.start.total_cmp(&y.start));
        out
    }

    fn shortened_at(&self, start: f64, end: f64) -> Option<usize> {
        self.shortened.iter().position(|s| (s.start - start).abs() < SAME_PAUSE && (s.end - end).abs() < SAME_PAUSE)
    }

    /// Tighten the silence `start..end` to `keep` seconds, or change how much
    /// of it an earlier tightening kept. False when it is that short already.
    pub fn shorten(&mut self, start: f64, end: f64, keep: f64) -> bool {
        let existing = self.shortened_at(start, end);
        if keep >= end - start - PAUSE_WINDOW {
            return false;
        }
        let entry = Shortened { start, end, keep, tone: None };
        match existing {
            Some(i) => self.shortened[i] = entry,
            None => {
                self.shortened.push(entry);
                self.shortened.sort_by(|x, y| x.start.total_cmp(&y.start));
            }
        }
        true
    }

    /// Add `seconds` of `tone` at `at` seconds of the recording, onto any
    /// pause already added there.
    /// Make the silence `start..end` `keep` seconds long, filling the extra
    /// with room tone from `tone`. False when that is no longer than it is.
    pub fn lengthen(&mut self, start: f64, end: f64, keep: f64, tone: (f64, f64)) -> bool {
        if keep < end - start + PAUSE_WINDOW || tone.1 - tone.0 < 0.05 {
            return false;
        }
        let entry = Shortened { start, end, keep, tone: Some(tone) };
        match self.shortened_at(start, end) {
            Some(i) => self.shortened[i] = entry,
            None => {
                self.shortened.push(entry);
                self.shortened.sort_by(|x, y| x.start.total_cmp(&y.start));
            }
        }
        true
    }

    pub fn add_pause(&mut self, at: f64, seconds: f64, tone: (f64, f64)) -> bool {
        if seconds < 0.05 || tone.1 - tone.0 < 0.05 {
            return false;
        }
        if let Some(p) = self.added.iter_mut().find(|p| (p.at - at).abs() < 1e-3) {
            p.seconds += seconds;
        } else {
            self.added.push(AddedPause { at, seconds, tone });
            self.added.sort_by(|x, y| x.at.total_cmp(&y.at));
        }
        true
    }

    /// Cut `start..end` of the recording, merged with any cut it touches.
    pub fn cut(&mut self, start: f64, end: f64) {
        let (mut a, mut b) = (start.min(end), start.max(end));
        if b - a < 0.01 {
            return;
        }
        self.cuts.retain(|&(x, y)| {
            let touches = x <= b && y >= a;
            if touches {
                a = a.min(x);
                b = b.max(y);
            }
            !touches
        });
        self.cuts.push((a, b));
        self.cuts.sort_by(|x, y| x.0.total_cmp(&y.0));
    }

    /// Send script words `from..to` to be recorded again, merged with any
    /// pick-up they touch so the list never asks for the same words twice.
    pub fn pickup(&mut self, from: usize, to: usize) {
        if to <= from {
            return;
        }
        let (mut a, mut b) = (from, to);
        self.pickups.retain(|&(x, y)| {
            let touches = x <= b && y >= a;
            if touches {
                a = a.min(x);
                b = b.max(y);
            }
            !touches
        });
        self.pickups.push((a, b));
        self.pickups.sort_unstable();
    }

    /// Take script words `from..to` off the pick-ups: they have been recorded.
    pub fn picked_up(&mut self, from: usize, to: usize) {
        let left = self.pickups.iter().flat_map(|&(a, b)| [(a, b.min(from)), (a.max(to), b)]).filter(|(a, b)| a < b).collect();
        self.pickups = left;
    }

    /// These decisions for `new`, an analysis of the same script and the
    /// same recording as `old` with takes added or taken away, or with the
    /// reading carried on, which puts the takes `by` seconds later. That has
    /// been done to the decisions already: see [`Self::moved`].
    ///
    /// A take joins the group of the words it reads, or makes one, or runs
    /// two together, and a group that changed is not the one a comp was made
    /// for. So a person's comp is carried over word by word: each word stays
    /// with the pass it was given to, except those a new take was recorded
    /// for, which are left to the suggestion, and that takes them from it.
    #[must_use]
    pub fn carried(&self, old: &Analysis, new: &Analysis, by: f64) -> Self {
        // Not to the last bit: a time read back from a saved project can be
        // one bit from the one that was written.
        let same_time = |x: f64, y: f64| (x - y).abs() < 1e-6;
        // The pass that was being read when the recording ended, when it goes
        // on now: it has more words, and its last ones may have been placed
        // anew with the ones after them.
        let read_on = old.passes.iter().rposition(|p| p.take.is_none()).filter(|_| new.duration > old.duration + 1e-6);
        let now = |k: usize| {
            let p = &old.passes[k];
            let by = if p.take.is_some() { by } else { 0.0 };
            new.passes.iter().position(|q| {
                let same = (q.from, q.to) == (p.from, p.to) && same_time(q.start, p.start + by) && same_time(q.end, p.end + by);
                let longer = read_on == Some(k) && q.take.is_none() && q.from == p.from && q.to >= p.to;
                same || (longer && (q.start - p.start).abs() < PLACED_ANEW)
            })
        };
        let is_new = |t: usize| !old.takes.iter().any(|o| same_time(o.start + by, new.takes[t].start));
        let mut groups = self.groups.clone();
        groups.retain(|id, _| !old.groups.iter().any(|g| &g.id == id));
        for g in &new.groups {
            let same = old.groups.iter().find(|o| {
                (o.from, o.to) == (g.from, g.to) && o.passes.iter().map(|&k| now(k)).eq(g.passes.iter().map(|&k| Some(k)))
            });
            if let Some(o) = same {
                groups.extend(self.groups.get(&o.id).map(|d| (g.id.clone(), d.clone())));
                continue;
            }
            // What was recorded again is what was asked for and read: the
            // words a take stopped short of are as they were.
            let again = |w: usize| {
                g.passes.iter().map(|&k| &new.passes[k]).any(|p| {
                    let asked = p.take.filter(|&t| is_new(t)).and_then(|t| new.takes[t].words);
                    asked.is_some_and(|(a, b)| (a..b).contains(&w)) && p.reads(w)
                })
            };
            // A repetition kept on purpose stays kept when a take is taken
            // away; recording its words again is what asks for a comp.
            let mut before = old.groups.iter().filter(|o| o.from < g.to && o.to > g.from).peekable();
            if !(g.from..g.to).any(again) && before.peek().is_some() && before.all(|o| self.status(o) == GroupStatus::Rejected) {
                groups.insert(g.id.clone(), GroupDecision { status: GroupStatus::Rejected, ..GroupDecision::default() });
                continue;
            }
            let mut decided = Self::default();
            let mut owner = g.suggested.clone();
            let mut trims = Vec::new();
            for o in old.groups.iter().filter(|o| o.from < g.to && o.to > g.from) {
                // A group kept as it was recorded has no comp to carry, and
                // recording its words again asks for one.
                let Some(d) = self.groups.get(&o.id).filter(|d| d.status != GroupStatus::Rejected) else { continue };
                let member = |m: usize| now(o.passes[m]).and_then(|k| g.passes.iter().position(|&p| p == k));
                for (w, m) in (o.from..o.to).zip(self.owner(o)) {
                    if let Some(i) = w.checked_sub(g.from).filter(|&i| i < owner.len() && !again(w))
                        && let Some(m) = m.and_then(member)
                    {
                        owner[i] = Some(m);
                    }
                }
                trims.extend(d.trims.iter().filter_map(|t| Some(Trim { member: member(t.member)?, ..t.clone() })));
            }
            decided.set_owner(g, owner);
            decided.groups.entry(g.id.clone()).or_default().trims = trims;
            let trims = decided.trims(g);
            let owner = decided.groups.remove(&g.id).and_then(|d| d.owner);
            if owner.is_some() || !trims.is_empty() {
                groups.insert(g.id.clone(), GroupDecision { owner, trims, status: GroupStatus::Open });
            }
        }
        // A divergence is named by where it is, so those are named anew too.
        let mut resolutions = self.resolutions.clone();
        let there = |id: &String| new.divergences.iter().any(|d| &d.id == id);
        for d in old.divergences.iter().filter(|d| read_on == Some(d.pass) && !there(&d.id)) {
            let Some(&resolution) = self.resolutions.get(&d.id) else { continue };
            let same = new.divergences.iter().find(|n| {
                (n.kind, n.from, n.to) == (d.kind, d.from, d.to) && now(d.pass) == Some(n.pass) && (n.start - d.start).abs() < PLACED_ANEW
            });
            if let Some(n) = same {
                resolutions.remove(&d.id);
                resolutions.insert(n.id.clone(), resolution);
            }
        }
        Self { groups, resolutions, ..self.clone() }
    }

    /// These with every moment in `when` put `by` seconds later, for what was
    /// recorded there and is somewhere else on the timeline now: a cut made in
    /// a take goes with it.
    #[must_use]
    pub fn moved(&self, when: &Range<f64>, by: f64) -> Self {
        let later = |t: f64| if when.contains(&t) { t + by } else { t };
        let both = |(a, b): (f64, f64)| (later(a), later(b));
        // A divergence is named by where it is, in hundredths of a second.
        let named = |id: &String| {
            let (name, at) = id.rsplit_once('-')?;
            let at: f64 = at.parse().ok()?;
            Some(format!("{name}-{:.0}", later(at / 100.0) * 100.0))
        };
        let trims = |d: &GroupDecision| {
            d.trims.iter().map(|t| Trim { start: t.start.map(later), end: t.end.map(later), ..t.clone() }).collect()
        };
        Self {
            resolutions: self.resolutions.iter().map(|(id, r)| (named(id).unwrap_or_else(|| id.clone()), *r)).collect(),
            groups: self.groups.iter().map(|(id, d)| (id.clone(), GroupDecision { trims: trims(d), ..d.clone() })).collect(),
            overrides: self.overrides.moved(when, by),
            cuts: self.cuts.iter().copied().map(both).collect(),
            pickups: self.pickups.clone(),
            shortened: self
                .shortened
                .iter()
                .map(|s| Shortened { start: later(s.start), end: later(s.end), tone: s.tone.map(both), ..*s })
                .collect(),
            added: self.added.iter().map(|p| AddedPause { at: later(p.at), tone: both(p.tone), ..*p }).collect(),
        }
    }

    /// Put back whatever hand cuts overlap `start..end` of the recording.
    pub fn restore(&mut self, start: f64, end: f64) -> bool {
        let before = self.cuts.len();
        self.cuts.retain(|&(x, y)| !(x < end && y > start));
        self.cuts.len() != before
    }

    /// Seconds the edit removes.
    pub fn removed(&self, analysis: &Analysis) -> f64 {
        let kept: f64 = self.pieces(analysis).iter().map(|p| p.end - p.start).sum();
        (analysis.duration - kept).max(0.0)
    }

    /// The script with every accepted read written in.
    pub fn revised_script(&self, script: &ScriptDoc, analysis: &Analysis) -> String {
        let owners = self.owners(analysis, script.words.len());
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for d in &analysis.divergences {
            // One the edit no longer plays has been read again since, and the
            // script is to say what is heard.
            if self.resolution(&d.id) != Resolution::AcceptRead || !self.live(analysis, d, &owners) {
                continue;
            }
            match d.kind {
                Kind::Substitution => {
                    let w = &script.words[d.from];
                    edits.push((w.from, w.to, respell(&w.raw, &d.heard)));
                }
                Kind::Deletion => {
                    let (a, b) = (&script.words[d.from], &script.words[d.to - 1]);
                    // Take the spaces before the run with it, but not a
                    // paragraph break or a dash: at the start of a paragraph
                    // the spaces after the run go instead.
                    let spaces = a.before.len() - a.before.trim_end_matches([' ', '\t']).len();
                    let (start, end) = if spaces > 0 {
                        (a.from - spaces, b.to)
                    } else {
                        let after = &script.text[b.to..];
                        (a.from, b.to + after.len() - after.trim_start_matches([' ', '\t']).len())
                    };
                    edits.push((start, end, String::new()));
                }
                Kind::Insertion => {
                    let at = script.words.get(d.from).map_or(script.text.len(), |w| w.from);
                    let text = if d.from < script.words.len() { format!("{} ", d.heard) } else { format!(" {}", d.heard) };
                    edits.push((at, at, text));
                }
            }
        }
        edits.sort_by_key(|e| (e.0, e.1));
        let mut out = String::new();
        let mut cursor = 0;
        for (from, to, text) in edits {
            if from < cursor {
                continue;
            }
            out.push_str(&script.text[cursor..from]);
            out.push_str(&text);
            cursor = to;
        }
        out.push_str(&script.text[cursor..]);
        out
    }
}

/// The stretches of the recording an applied group takes out: each member
/// pass's reading of the group's words, merged with the next where nothing
/// but the reader's own restarts lies between them (the pause, "sorry, again").
///
/// Not one span from the first member's reading to the last's: a group's
/// passes need not be adjacent, and a pick-up at the end of a session for
/// words read an hour earlier would then have taken the hour with it.
pub fn group_cuts(analysis: &Analysis, group: &RetakeGroup) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = group
        .passes
        .iter()
        .filter_map(|&p| {
            let reads = analysis.passes[p].words.iter().filter(|r| r.word >= group.from && r.word < group.to);
            reads.fold(None, |span: Option<(f64, f64)>, r| {
                Some(span.map_or((r.start, r.end), |(a, b)| (a.min(r.start), b.max(r.end))))
            })
        })
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Script read between two stretches, outside the group: that audio stays.
    let read_between = |a: f64, b: f64| {
        analysis.passes.iter().flat_map(|p| &p.words).any(|r| {
            (r.word < group.from || r.word >= group.to) && r.start >= a && r.end <= b
        })
    };
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            // Nor from one recording into the next: the end of the chapter
            // lies between them, whatever is in it.
            Some(last) if a <= last.1 || (analysis.take_at(last.0) == analysis.take_at(a) && !read_between(last.1, a)) => {
                last.1 = last.1.max(b);
            }
            _ => out.push((a, b)),
        }
    }
    out
}

/// The whole span a group covers, from the first time the chapter's own
/// recording reads its words to the last: where to point at it, not what to
/// cut. A take of it is the length of the chapter away.
pub fn group_region(analysis: &Analysis, group: &RetakeGroup) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &p in group.passes.iter().filter(|&&p| analysis.passes[p].take.is_none()) {
        for r in &analysis.passes[p].words {
            if r.word >= group.from && r.word < group.to {
                lo = lo.min(r.start);
                hi = hi.max(r.end);
            }
        }
    }
    (lo < hi).then_some((lo, hi))
}

pub fn segments(owner: &[Option<usize>], from: usize) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    for (i, m) in owner.iter().enumerate() {
        let Some(m) = *m else { continue };
        let w = from + i;
        match out.last_mut() {
            Some(s) if s.member == m && s.to == w => s.to = w + 1,
            _ => out.push(Segment { member: m, from: w, to: w + 1 }),
        }
    }
    out
}

/// The pause beside a member's reading of a group's words that starts
/// (`before`) or ends at `t`, as far as a cut may wander into it.
fn gap_at(analysis: &Analysis, group: &RetakeGroup, t: f64, before: bool) -> f64 {
    group
        .passes
        .iter()
        .flat_map(|&p| &analysis.passes[p].words)
        .find(|r| if before { (r.start - t).abs() < 1e-9 } else { (r.end - t).abs() < 1e-9 })
        .map_or(0.0, |r| if before { r.gap_before } else { r.gap_after })
        .min(MAX_WINDOW)
}

/// How far either edge of a comp's segment may go: the stretch of the
/// group its words were read in, and the pause either side of it.
fn reach(analysis: &Analysis, group: &RetakeGroup, spans: &[(f64, f64)], s: &Segment) -> Option<(f64, f64)> {
    let pass = &analysis.passes[*group.passes.get(s.member)?];
    let (first, last) = (pass.read(s.from)?, pass.read(s.to - 1)?);
    let (r0, r1) = spans
        .iter()
        .copied()
        .find(|&(a, b)| first.start >= a - 1e-9 && last.end <= b + 1e-9)
        .unwrap_or((first.start, last.end));
    let lo = (r0 - gap_at(analysis, group, r0, true)).max(0.0);
    let hi = (r1 + gap_at(analysis, group, r1, false)).min(match pass.take {
        Some(t) => analysis.takes[t].end,
        None => analysis.duration,
    });
    Some((lo, hi))
}

/// The pieces a comp keeps, joins given room to move into the pauses beside
/// them.
pub fn comp_pieces(analysis: &Analysis, group: &RetakeGroup, owner: &[Option<usize>], trims: &[Trim]) -> Vec<Piece> {
    comp_parts(analysis, group, owner, trims).into_iter().map(|(_, p)| p).collect()
}

/// Each segment of a comp with the piece of the recording it plays.
///
/// A trimmed edge is exactly where the person put it, give or take the
/// zero crossing every cut lands on: it has no window to search for a quiet
/// place in, because a cut that moved after it was let go of would not be
/// where the person saw it.
fn comp_parts(analysis: &Analysis, group: &RetakeGroup, owner: &[Option<usize>], trims: &[Trim]) -> Vec<(Segment, Piece)> {
    let segs = segments(owner, group.from);
    let trim = |s: &Segment| trims.iter().find(|t| (t.member, t.from, t.to) == (s.member, s.from, s.to));
    let mut out: Vec<(Segment, Piece)> = Vec::with_capacity(segs.len());
    // Whether the piece before kept the reader's pause, so this one starts
    // at its word with only room to settle.
    let mut paused = false;
    // Where the next piece starts, when that is before its word: in the pause
    // it was given to play.
    let mut early: Option<(f64, f64)> = None;
    for (k, s) in segs.iter().enumerate() {
        let pass = &analysis.passes[group.passes[s.member]];
        let (Some(first), Some(last)) = (pass.read(s.from), pass.read(s.to - 1)) else { continue };
        let lead = match k {
            0 => 0.0,
            _ if paused => first.gap_before.min(JOIN_GUARD),
            _ => first.gap_before.min(MAX_WINDOW),
        };
        let trimmed = trim(s);
        let (start, lead) = match (trimmed.and_then(|t| t.start), early.take()) {
            (Some(t), _) => (t, 0.0),
            (None, Some(early)) => early,
            (None, None) => (first.start, lead),
        };
        if let Some(end) = trimmed.and_then(|t| t.end) {
            out.push((*s, Piece { start, end, lead, tail: 0.0, fill: None }));
            paused = false;
            continue;
        }
        if k + 1 == segs.len() {
            out.push((*s, Piece { start, end: last.end, lead, tail: 0.0, fill: None }));
            break;
        }
        // Back from a take to the chapter's own recording, the pause is the
        // one the chapter has there. The take's own is how long it was until
        // the person reached the Stop button.
        let next = segs.get(k + 1).filter(|n| n.from == s.to && trim(n).is_none_or(|t| t.start.is_none()));
        let pause = next
            .map(|n| (&analysis.passes[group.passes[n.member]], n.from))
            .filter(|(own, _)| pass.take.is_some() && own.take.is_none())
            .filter(|(own, w)| own.read(w - 1).is_some())
            .and_then(|(own, w)| own.read(w));
        if let Some(after) = pause {
            let pause = after.gap_before;
            // The end of a word dies away after where it is timed to end, so
            // some of the silence is the take's.
            let taken = last.gap_after.min(pause / 2.0).min(MAX_WINDOW);
            // Half the guard each side of the cut, which is in silence twice.
            let guard = (taken / 2.0).min(JOIN_GUARD / 2.0);
            early = Some((after.start - (pause - taken) + guard, guard));
            paused = false;
            out.push((*s, Piece { start, end: last.end + taken - guard, lead, tail: guard, fill: None }));
            continue;
        }
        // Where the take carries on past the join, the pause after its last
        // word is the one the reader made there, before the words given up
        // on ("relax. … The— The blood"), and it is kept whole but for a
        // guard against the next word's first sound. Cut to a window, as
        // the pause after a word a take ends on is (that one is the reader
        // stopping to start again), it would run the sentences together.
        let gap = last.gap_after;
        paused = last.end + gap < pass.end - 1e-9;
        let (end, tail) = if paused {
            let guard = (gap / 2.0).min(JOIN_GUARD);
            (last.end + gap - guard, guard)
        } else {
            (last.end, gap.min(MAX_WINDOW))
        };
        out.push((*s, Piece { start, end, lead, tail, fill: None }));
    }
    out
}

/// The stretches of the recording with nothing heard in them, between two
/// things heard: a word of any pass, or words added to the script. The
/// silence before the first word and after the last is not a pause, in the
/// chapter's own recording or in any take.
pub fn silences(analysis: &Analysis) -> Vec<(f64, f64)> {
    let mut speech: Vec<(f64, f64)> = analysis
        .passes
        .iter()
        .flat_map(|p| {
            // A misreading's letters can reach past the pinned word.
            let words = p.words.iter().map(|r| (r.start.min(r.heard_span.0), r.end.max(r.heard_span.1)));
            words.chain(p.inserted.iter().map(|i| (i.start, i.end)))
        })
        .collect();
    speech.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut out = Vec::new();
    let mut heard_until: Option<f64> = None;
    for (s, e) in speech {
        if let Some(h) = heard_until
            && s > h
            && analysis.take_at(h) == analysis.take_at(s)
        {
            out.push((h, s));
        }
        heard_until = Some(heard_until.map_or(e, |h| h.max(e)));
    }
    out
}

/// Where to add a pause asked for at `source` seconds of the recording: the
/// middle of the silence there, or of the one it is closest to within a
/// third of a second, so the edit opens up between words rather than in
/// one. A cursor put on a word sits at the word's start, so a silence that
/// ends there wins over one that begins there.
pub fn pause_point(analysis: &Analysis, source: f64) -> f64 {
    let distance = |(a, b): (f64, f64)| if source < a { a - source } else if source > b { source - b } else { 0.0 };
    silences(analysis)
        .into_iter()
        .filter(|&s| distance(s) <= 0.3)
        .min_by(|&x, &y| distance(x).total_cmp(&distance(y)).then((x.1 - source).abs().total_cmp(&(y.1 - source).abs())))
        .map_or(source, |(a, b)| (a + b) / 2.0)
}

/// What of a stretch is in none of `silent`.
fn outside(stretch: (f64, f64), silent: &[(f64, f64)]) -> Vec<(f64, f64)> {
    subtract(vec![Piece::span(stretch.0, stretch.1)], silent, 0.0).into_iter().map(|p| (p.start, p.end)).collect()
}

/// A stretch of the recording to fill an added pause with: the quietest
/// part of any silence long enough to hold one, judged by its loudest peak
/// so a click or a breath rules a stretch out. `envelope` holds the peak of
/// every `envelope_sec` of the recording; without it, the longest silence.
///
/// Only the chapter's own: a take has its own room and microphone, and can be
/// taken away again. Nor where there is silence for want of a file.
pub fn room_tone(analysis: &Analysis, envelope: &[f32], envelope_sec: f64) -> Option<(f64, f64)> {
    let own = silences(analysis).into_iter().flat_map(|s| outside(s, &analysis.silent)).filter(|s| s.1 <= analysis.duration);
    let candidates = own.filter_map(|(a, b)| {
        let (a, b) = (a + TONE_MARGIN, b - TONE_MARGIN);
        let length = (b - a).min(TONE_MAX);
        (length >= TONE_MIN).then(|| {
            let start = (a + b - length) / 2.0;
            (start, start + length)
        })
    });
    let loudest = |(a, b): (f64, f64)| {
        let (i, j) = ((a / envelope_sec) as usize, ((b / envelope_sec).ceil() as usize).min(envelope.len()));
        envelope.get(i..j).map_or(0.0, |peaks| peaks.iter().copied().fold(0.0f32, f32::max))
    };
    candidates.min_by(|&x, &y| loudest(x).total_cmp(&loudest(y)).then((y.1 - y.0).total_cmp(&(x.1 - x.0))))
}

/// The pieces with each added pause put in: the piece it falls in is split
/// there, and the tone repeats until the pause is as long as asked.
fn add_pauses(analysis: &Analysis, pieces: Vec<Piece>, added: &[AddedPause]) -> Vec<Piece> {
    let mut out = pieces;
    for pause in added.iter().filter(|p| analysis.holds(p.at)) {
        // Tone that was in a file that is gone is another room now.
        let gone = analysis.silent.iter().any(|&(a, b)| a < pause.tone.1 && b > pause.tone.0);
        let (t0, t1) = gone.then(|| room_tone(analysis, &[], 1.0)).flatten().unwrap_or(pause.tone);
        let length = t1 - t0;
        if length <= 1e-3 {
            continue;
        }
        let mut fill = Vec::new();
        let mut left = pause.seconds;
        while left > 1e-3 {
            let take = left.min(length);
            fill.push(Piece { fill: Some(pause.at), ..Piece::span(t0, t0 + take) });
            left -= take;
        }
        // The piece the moment is in; or, where the edit removed it, the
        // piece that carries on after it in the same recording. Not the first
        // piece that ends after it: a comp can take a pick-up recorded at the
        // end of the session early in the edit, and a take is always later on
        // the timeline than the end of the chapter.
        let inside = out.iter().position(|p| p.fill.is_none() && p.start < pause.at - 1e-6 && p.end > pause.at + 1e-6);
        if let Some(k) = inside {
            let p = out[k];
            out[k] = Piece { end: pause.at, tail: 0.0, ..p };
            out.insert(k + 1, Piece { start: pause.at, lead: 0.0, ..p });
            out.splice(k + 1..k + 1, fill);
        } else {
            let take = analysis.take_at(pause.at);
            let beside = || out.iter().enumerate().filter(|(_, p)| p.fill.is_none() && analysis.take_at(p.start) == take);
            let next = beside().filter(|(_, p)| p.start >= pause.at - 1e-6).min_by(|x, y| x.1.start.total_cmp(&y.1.start));
            let k = match (next, take) {
                (Some((k, _)), _) => k,
                (None, None) => out.len(),
                // After what is left of the take, and nowhere when the edit
                // plays none of it.
                (None, Some(_)) => match beside().max_by(|x, y| x.1.start.total_cmp(&y.1.start)) {
                    Some((k, _)) => k + 1,
                    None => continue,
                },
            };
            out.splice(k..k, fill);
        }
    }
    out
}

/// The pieces with `cuts` taken out of them, each new edge free to move
/// `window` to find a quiet place.
fn subtract(pieces: Vec<Piece>, cuts: &[(f64, f64)], window: f64) -> Vec<Piece> {
    let mut out = Vec::new();
    for p in pieces {
        let mut rest = Some(p);
        for &(a, b) in cuts {
            let Some(r) = rest else { break };
            if b <= r.start || a >= r.end {
                continue;
            }
            // Half the cut each at most, so the two edges cannot cross and
            // play the same audio twice.
            let window = window.min((b - a) / 2.0);
            if a > r.start {
                out.push(Piece { end: a, tail: window, ..r });
            }
            rest = (b < r.end).then_some(Piece { start: b, lead: window, ..r });
        }
        out.extend(rest);
    }
    out
}

/// Join pieces that continue straight on from each other.
fn merge(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    for p in pieces {
        if p.end - p.start <= 1e-6 && p.lead == 0.0 && p.tail == 0.0 {
            continue;
        }
        match out.last_mut() {
            Some(last)
                if (last.end - p.start).abs() < 1e-6
                    && last.tail == 0.0
                    && p.lead == 0.0
                    && last.fill.is_none()
                    && p.fill.is_none() =>
            {
                last.end = p.end;
                last.tail = p.tail;
            }
            _ => out.push(p),
        }
    }
    out
}

/// Write a heard word in the place of a written one, keeping its capital and
/// its punctuation.
fn respell(raw: &str, heard: &str) -> String {
    let start = raw.find(|c: char| c.is_alphanumeric()).unwrap_or(0);
    let end = raw.rfind(|c: char| c.is_alphanumeric()).map_or(raw.len(), |i| i + raw[i..].chars().next().map_or(1, char::len_utf8));
    let mut word = heard.to_string();
    if raw[start..].chars().next().is_some_and(char::is_uppercase) {
        let mut chars = word.chars();
        word = chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
    }
    format!("{}{}{}", &raw[..start], word, &raw[end..])
}

/// One line of a group's explanation.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhyLine {
    /// "" for a segment, "warn" for a problem, "join" for a join.
    pub tone: &'static str,
    pub text: String,
}

/// Why each segment of a comp comes from where it does, in words. "Last
/// complete pass" is a reason a person can check; a number between 0 and 1 is
/// not.
pub fn why(script: &ScriptDoc, analysis: &Analysis, group: &RetakeGroup, owner: &[Option<usize>]) -> Vec<WhyLine> {
    let mut out = Vec::new();
    let segs = segments(owner, group.from);
    let word = |w: usize| script.words[w].raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'').to_string();
    let quote = |a: usize, b: usize| {
        if a == b {
            format!("“{}”", word(a))
        } else {
            format!("“{} … {}”", word(a), word(b))
        }
    };
    let member_pass = |m: usize| &analysis.passes[group.passes[m]];
    let diverges = |m: usize, w: usize| -> Option<&Divergence> {
        analysis.divergences.iter().find(|d| {
            d.pass == group.passes[m] && d.kind != Kind::Insertion && d.from <= w && w < d.to.max(d.from + 1)
        })
    };
    let filler = |m: usize, w: usize| member_pass(m).inserted.iter().find(|i| i.before == w && i.filler);
    let restart = |m: usize, w: usize| {
        let p = member_pass(m);
        w == p.from && group.passes.iter().any(|&q| q < group.passes[m] && analysis.passes[q].reads(w.wrapping_sub(1)))
    };

    for (k, s) in segs.iter().enumerate() {
        let p = member_pass(s.member);
        let (a, b) = (s.from, s.to - 1);
        let suggested: Vec<usize> = group.suggested[a - group.from..=b - group.from].iter().flatten().copied().collect();
        let manual = suggested.len() != b + 1 - a || suggested.iter().any(|&m| m != s.member);
        let mut line = format!("{} from pass {}", quote(a, b), p.number);
        if manual {
            let mut from: Vec<String> = suggested.iter().map(|m| format!("pass {}", member_pass(*m).number)).collect();
            from.dedup();
            line += &format!(" — your choice; the suggestion was {}.", if from.is_empty() { "nothing".into() } else { from.join(" and ") });
        } else {
            let later: Vec<usize> = (s.member + 1..group.passes.len())
                .filter(|&m| member_pass(m).reads(a) && member_pass(m).reads(b))
                .collect();
            if later.is_empty() {
                line += &format!(" — the last pass that reads {}.", if a == b { "this word" } else { "these words" });
            } else {
                let reasons: Vec<String> = later
                    .iter()
                    .map(|&m| {
                        let q = member_pass(m);
                        if let Some((from, to)) = q.take.and_then(|t| analysis.takes[t].words)
                            && (b < from || a >= to)
                        {
                            return format!("pass {} was recorded for {}", q.number, quote(from, to - 1));
                        }
                        if restart(m, a) {
                            return format!("pass {} starts its restart on “{}”", q.number, word(a));
                        }
                        if q.level_offset_db.abs() > 3.0 {
                            return format!("pass {} is {:.1} dB {}", q.number, q.level_offset_db.abs(), if q.level_offset_db < 0.0 { "down, muttered" } else { "up" });
                        }
                        if let Some(d) = (a..=b).find_map(|w| diverges(m, w)) {
                            return match d.kind {
                                Kind::Deletion => format!("pass {} skips “{}”", q.number, word(d.from)),
                                _ => format!("pass {} reads “{}” as “{}”", q.number, word(d.from), d.heard),
                            };
                        }
                        if let Some(w) = (a..=b).find(|&w| filler(m, w).is_some()) {
                            return format!("pass {} has “{}” before “{}”", q.number, filler(m, w).map_or("", |f| f.text.as_str()), word(w));
                        }
                        if q.truncated && q.to > a && q.to - 1 <= b {
                            return format!("pass {} is cut off in “{}”", q.number, word(q.to - 1));
                        }
                        format!("pass {} would need an extra join", q.number)
                    })
                    .collect();
                line += &format!(" — later passes read {} too, but {}.", if a == b { "it" } else { "them" }, reasons.join("; "));
            }
        }
        out.push(WhyLine { tone: "", text: line });

        for w in a..=b {
            if let Some(d) = diverges(s.member, w) {
                let text = match d.kind {
                    Kind::Deletion => format!("⚠ Pass {} skips “{}”.", p.number, word(w)),
                    _ => format!("⚠ Pass {} reads “{}” as “{}”.", p.number, word(w), d.heard),
                };
                out.push(WhyLine { tone: "warn", text });
            }
            if let Some(f) = filler(s.member, w).filter(|_| w > a) {
                out.push(WhyLine { tone: "warn", text: format!("⚠ Pass {} has “{}” before “{}”.", p.number, f.text, word(w)) });
            }
            if p.truncated && w + 1 == p.to {
                out.push(WhyLine { tone: "warn", text: format!("⚠ Pass {} is cut off in “{}”.", p.number, word(w)) });
            }
        }
        if p.level_offset_db.abs() > 3.0 {
            out.push(WhyLine {
                tone: "warn",
                text: format!("⚠ Pass {} is {:.1} dB {} the rest of the recording.", p.number, p.level_offset_db.abs(), if p.level_offset_db < 0.0 { "below" } else { "above" }),
            });
        }
        if k > 0 && k + 1 < segs.len() && b - a < 2 {
            out.push(WhyLine { tone: "warn", text: format!("⚠ A {}-word segment means two joins close together. Listen to both.", b + 1 - a) });
        }
        if k > 0 {
            let prev = a - 1;
            let at = if script.words[prev].boundary.is_pause() {
                format!("after “{}”, in a pause", word(prev))
            } else {
                format!("between “{}” and “{}”, mid-phrase", word(prev), word(a))
            };
            let mut text = format!("Join {k}: {at}.");
            if restart(s.member, a) {
                text += &format!(" It lands on the first word of pass {}'s restart, which often carries sentence-start emphasis. ⌥→ moves it a word later.", p.number);
            } else if a >= 1 && a - 1 == p.from && p.from > group.from && !manual {
                text += &format!(" Placed one word into pass {}, so its restart word “{}” comes from pass {}. ⌥← joins at the restart instead.", p.number, word(p.from), member_pass(segs[k - 1].member).number);
            }
            out.push(WhyLine { tone: "join", text });
        }
    }
    out
}

/// Spans to record again: every divergence resolved "keep the script".
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PunchItem {
    pub id: String,
    pub from: usize,
    pub to: usize,
    /// The script text to read, a little wider than the problem so the new
    /// recording has somewhere natural to start and stop.
    pub text: String,
    pub start: f64,
    pub end: f64,
    pub class: Class,
}

pub fn punch_list(script: &ScriptDoc, analysis: &Analysis, decisions: &Decisions) -> Vec<PunchItem> {
    let owners = decisions.owners(analysis, script.words.len());
    let span = |from: usize, to: usize| -> (f64, f64) {
        let read = |w: usize| owners.get(w).copied().flatten().and_then(|k| analysis.passes[k].read(w));
        let a = (from..to).find_map(read).map_or(0.0, |r| r.start);
        let b = (from..to).rev().find_map(read).map_or(a, |r| r.end);
        (a, b)
    };
    let picked = decisions.pickups.iter().map(|&(from, to)| {
        let (start, end) = span(from, to);
        PunchItem {
            id: format!("pickup-{from}-{to}"),
            from,
            to,
            text: script.excerpt(from, to),
            start,
            end,
            class: Class::Misreading,
        }
    });
    let mut out: Vec<PunchItem> = analysis
        .divergences
        .iter()
        // One the comp no longer plays has been recorded again, or another
        // take read it right.
        .filter(|d| decisions.resolution(&d.id) == Resolution::KeepScript && decisions.live(analysis, d, &owners))
        .map(|d| {
            // Out to the sentence around the problem.
            let (a, b) = script.sentences_around(d.from, d.to);
            PunchItem {
                id: d.id.clone(),
                from: a,
                to: b,
                text: script.excerpt(a, b),
                start: d.start,
                end: d.end,
                class: d.class,
            }
        })
        .collect();
    out.extend(picked);
    out.sort_by_key(|p| p.from);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::{analyse_said, analyse_takes};

    const SENTENCE: &str = "Nobody has ever found a reliable way to notice it from the inside, which is why the second pass exists at all.";
    const SAID: &str = "nobody has ever found a reliable way to notice it from the inside which is why the second pass exists at all / \
                        nobody has ever found a dependable way to notice it from the inside which is why the second pass exists at all / \
                        which is why the secon / \
                        which is why the second pass exists at all";

    #[test]
    fn taking_words_from_a_pass_changes_the_comp_and_only_where_it_read() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        // Pass 4 (member 3) only read the second half.
        let note = d.take(&a.passes, g, 3, 0, g.to - 1);
        assert!(note.is_some_and(|n| n.contains("only read some")));
        let owner = d.owner(g);
        assert_eq!(owner[0], g.suggested[0], "the first half is unchanged");
        assert_eq!(owner[g.to - 1 - g.from], Some(3));
        d.reset(g);
        assert_eq!(d.owner(g), g.suggested);
    }

    const MISREAD: &str = "nobody has ever found a dependable way to notice it from the inside / which is why the second pass exists at all";

    #[test]
    fn a_take_plays_where_its_words_are_and_nowhere_else() {
        let (_, a) = analyse_takes(SENTENCE, MISREAD, &[("found a reliable way to", Some((5, 6)))]);
        let pieces = Decisions::default().pieces(&a);
        let take = a.takes[0];
        let inside: Vec<bool> = pieces.iter().map(|p| p.start >= take.start && p.end <= take.end).collect();
        assert_eq!(inside, [false, true, false], "{pieces:?}");
        assert!(pieces.iter().zip(&inside).all(|(p, take)| *take || p.end <= a.duration + 1e-9), "nothing plays from the gap: {pieces:?}");
        let word = a.passes.last().unwrap().read(5).unwrap();
        assert!(pieces[1].start == word.start && (word.end..word.end + 0.1).contains(&pieces[1].end), "{pieces:?}");
        // Kept as recorded, the chapter is what was recorded first.
        let mut d = Decisions::default();
        d.set_status(&a.groups[0], GroupStatus::Rejected);
        assert_eq!(d.pieces(&a), [Piece::span(0.0, a.duration)]);
    }

    #[test]
    fn a_line_recorded_later_goes_in_between_the_lines_around_it() {
        let script = "One morning in the kitchen the cat sat on the mat. It was a very old rug indeed. Then the dog came in and barked at it until lunch.";
        let said = "one morning in the kitchen the cat sat on the mat / then the dog came in and barked at it until lunch";
        let (_, a) = analyse_takes(script, said, &[("it was a very old rug indeed", Some((11, 18)))]);
        let pieces = Decisions::default().pieces(&a);
        let middle = pieces.iter().position(|p| p.start >= a.duration).expect("the take plays");
        assert!(middle > 0 && middle + 1 < pieces.len(), "{pieces:?}");
        let map = EditMap::new(&pieces);
        let at = |w: usize| {
            let r = a.passes.iter().find_map(|p| p.read(w)).unwrap();
            map.to_edit(r.start).unwrap_or_else(|| panic!("word {w} is not in the edit"))
        };
        assert!((0..script.split(' ').count() - 1).all(|w| at(w) < at(w + 1)));
    }

    #[test]
    fn the_gap_before_a_take_is_not_a_pause_or_room_tone() {
        let (_, a) = analyse_takes(SENTENCE, MISREAD, &[("found a reliable way to", Some((3, 8)))]);
        assert!(silences(&a).iter().all(|&(x, y)| a.take_at(x) == a.take_at(y)));
        let (from, to) = room_tone(&a, &[], 0.01).unwrap_or((0.0, 0.0));
        assert!(to <= a.duration, "{from}..{to}");
    }

    #[test]
    fn the_pause_after_a_take_is_the_chapters() {
        let script = "It was late. The old cat sat down by the fire. Then the rain came and we went home.";
        let said = "it was late the cold cat sat down by the fire / then the rain came and we went home";
        for words in [(3, 11), (10, 11)] {
            let (_, a) = analyse_takes(script, said, &[("the old cat sat down by the fire", Some(words))]);
            let d = Decisions::default();
            let own = a.passes.iter().filter(|p| p.take.is_none()).find_map(|p| p.read(11)).unwrap();
            let fire = a.passes.iter().find(|p| p.take.is_some()).and_then(|p| p.read(10)).unwrap();
            assert!(own.gap_before > 0.5, "{}", own.gap_before);
            let map = EditMap::new(&d.pieces(&a));
            let pause = map.to_edit(own.start).unwrap() - map.to_edit(fire.end - 1e-6).unwrap();
            assert!((pause - own.gap_before).abs() < 2.0 * JOIN_GUARD, "{pause} for {}", own.gap_before);
        }
    }

    #[test]
    fn a_comp_made_by_hand_keeps_every_word_but_the_ones_recorded_again() {
        let (_, old) = analyse_said(SENTENCE, SAID);
        let g = &old.groups[0];
        let mut d = Decisions::default();
        // The second half from the first pass, not the last.
        assert!(g.suggested[14..18].iter().all(|m| *m != Some(0)));
        d.take(&old.passes, g, 0, 13, g.to - 1);
        let (_, new) = analyse_takes(SENTENCE, SAID, &[("found a reliable way to", Some((3, 8)))]);
        let carried = d.carried(&old, &new, 0.0);
        let owner = carried.owner(&new.groups[0]);
        let take = new.groups[0].passes.len() - 1;
        assert!((3..8).all(|w| owner[w] == Some(take)), "{owner:?}");
        assert!((13..g.to).all(|w| owner[w] == Some(0)), "{owner:?}");
        // All of it asked for, but not all of it read: the rest is as it was.
        let (_, short) = analyse_takes(SENTENCE, SAID, &[("found a reliable way to", Some((3, g.to)))]);
        let owner = d.carried(&old, &short, 0.0).owner(&short.groups[0]);
        assert!((13..g.to).all(|w| owner[w] == Some(0)), "{owner:?}");
        // And back, without the take, to what the person had made.
        assert_eq!(carried.carried(&new, &old, 0.0), d);
        // Where nothing changed, nothing does.
        assert_eq!(d.carried(&old, &old, 0.0), d);
    }

    const STORY: &str = "It was late. The old cat sat down by the fire. Then the rain came and we went home.";
    const TOLD: &str = "it was late / the cold cat sat down by the fire / then the rain came and we went home";

    #[test]
    fn what_was_decided_stays_when_the_reading_is_carried_on() {
        // The comp takes the first reading, and the second is the pass that is
        // read on from.
        let (_, old) = analyse_takes(STORY, "it was late the cold cat sat the cold cat sat down by the fire", &[("the old cat sat", Some((3, 7)))]);
        let (_, new) = analyse_takes(STORY, "it was late the cold cat sat the cold cat sat down by the fire / then the rain came", &[("the old cat sat", Some((3, 7)))]);
        let by = new.takes[0].start - old.takes[0].start;
        assert!(by > 1.0);
        let g = &old.groups[0];
        let mut d = Decisions::default();
        d.take(&old.passes, g, 1, g.from + 1, g.to - 1);
        d.take(&old.passes, g, 2, g.to - 1, g.to - 1);
        let misread = old.divergences.iter().find(|x| x.pass == 1 && x.kind == Kind::Substitution).expect("cold for old");
        d.resolutions.insert(misread.id.clone(), Resolution::Ignore);
        // As it would be, had the words after it put it elsewhere.
        let mut placed = new.clone();
        let at = placed.divergences.iter().position(|x| x.id == misread.id).unwrap();
        placed.divergences[at].id = "sub-4-placed-anew".into();
        placed.passes[1].start += 0.02;
        let carried = d.moved(&(old.takes[0].start..f64::INFINITY), by).carried(&old, &placed, by);
        assert_eq!(carried.owner(&placed.groups[0]), d.owner(g));
        assert_eq!(carried.resolution("sub-4-placed-anew"), Resolution::Ignore);
        assert_eq!(carried.resolutions.len(), 1);
    }

    #[test]
    fn a_comp_is_carried_over_times_a_saved_project_rounded() {
        let (_, mut old) = analyse_said(SENTENCE, SAID);
        let mut d = Decisions::default();
        d.take(&old.passes, &old.groups[0], 0, 13, old.groups[0].to - 1);
        let (_, new) = analyse_takes(SENTENCE, SAID, &[("found a reliable way to", Some((3, 8)))]);
        for p in &mut old.passes {
            (p.start, p.end) = (p.start.next_up(), p.end.next_down());
        }
        let owner = d.carried(&old, &new, 0.0).owner(&new.groups[0]);
        assert!((13..new.groups[0].to).all(|w| owner[w] == Some(0)), "{owner:?}");
    }

    #[test]
    fn a_repetition_kept_on_purpose_stays_kept_when_a_take_goes() {
        let (_, without) = analyse_said(SENTENCE, SAID);
        let (_, with) = analyse_takes(SENTENCE, SAID, &[("found a reliable way to", Some((3, 8)))]);
        let mut d = Decisions::default();
        d.set_status(&with.groups[0], GroupStatus::Rejected);
        let carried = d.carried(&with, &without, 0.0);
        assert_eq!(carried.status(&without.groups[0]), GroupStatus::Rejected);
        // Its words recorded again, it is asked about again.
        assert_eq!(carried.carried(&without, &with, 0.0).status(&with.groups[0]), GroupStatus::Open);
    }

    #[test]
    fn recording_the_last_words_again_leaves_what_the_chapter_has_after_them() {
        let told = format!("{TOLD} / / /");
        let (_, a) = analyse_takes(STORY, &told, &[("we went home", Some((16, 19)))]);
        let pieces = Decisions::default().pieces(&a);
        assert!(pieces.iter().any(|p| p.start >= a.duration), "the take plays: {pieces:?}");
        let last = pieces.last().unwrap();
        assert!((last.end - a.duration).abs() < 1e-9 && last.end - last.start > 0.5, "{pieces:?}");
    }

    #[test]
    fn a_line_left_out_and_then_recorded_is_no_longer_missing() {
        let script = "One morning in the kitchen the cat sat on the mat. It was a very old rug indeed. Then the dog came in and barked at it until lunch.";
        let said = "one morning in the kitchen the cat sat on the mat / then the dog came in and barked at it until lunch";
        let missing = |takes: &[(&str, Option<(usize, usize)>)]| {
            let (doc, a) = analyse_takes(script, said, takes);
            let mut d = Decisions::default();
            for x in a.divergences.iter().filter(|x| x.kind == Kind::Deletion) {
                d.resolutions.insert(x.id.clone(), Resolution::KeepScript);
            }
            assert!(!d.resolutions.is_empty(), "the line is known to be left out");
            punch_list(&doc, &a, &d).len()
        };
        assert_eq!(missing(&[]), 1);
        assert_eq!(missing(&[("it was a very old rug indeed", Some((11, 18)))]), 0);
    }

    #[test]
    fn a_misreading_taken_into_the_script_leaves_it_when_read_again() {
        let (doc, a) = analyse_takes(STORY, TOLD, &[("the old cat sat down", Some((3, 8)))]);
        let mut d = Decisions::default();
        let misread = a.divergences.iter().find(|d| d.kind == Kind::Substitution).expect("cold for old");
        d.resolutions.insert(misread.id.clone(), Resolution::AcceptRead);
        assert_eq!(d.revised_script(&doc, &a), STORY);
        // Kept as recorded, it is heard, and the chapter's reading is the one
        // the words show.
        d.set_status(&a.groups[0], GroupStatus::Rejected);
        assert!(d.revised_script(&doc, &a).contains("The cold cat"));
        let owners = d.owners(&a, doc.words.len());
        assert!(owners.iter().all(|k| k.is_some_and(|k| a.passes[k].take.is_none())), "{owners:?}");
    }

    #[test]
    fn room_tone_and_what_comes_after_a_moment_stay_in_its_recording() {
        let (_, a) = analyse_takes(STORY, TOLD, &[("the old cat sat / / / down by the fire", Some((3, 11)))]);
        // Quieter in the take than anywhere in the chapter.
        let envelope: Vec<f32> = (0..(a.end() * 100.0) as usize).map(|k| if k as f64 * 0.01 < a.duration { 0.1 } else { 0.0 }).collect();
        if let Some((_, to)) = room_tone(&a, &envelope, 0.01) {
            assert!(to <= a.duration);
        }
        // A pause near the end, and then the end cut off with it.
        let mut d = Decisions::default();
        let tone = (0.0, 0.3);
        let at = a.duration - 0.05;
        assert!(d.add_pause(at, 1.0, tone));
        d.cut(a.duration - 0.5, a.duration);
        let pieces = d.pieces(&a);
        assert!(pieces.iter().any(|p| p.start >= a.duration));
        assert!(pieces.last().unwrap().fill.is_some(), "{pieces:?}");
        let map = EditMap::new(&d.pieces(&a).into_iter().filter(|p| p.fill.is_none()).collect::<Vec<_>>());
        assert_eq!(map.near(&a, at), map.duration());
    }

    #[test]
    fn what_is_silent_for_want_of_a_file_is_not_in_the_edit_or_its_pauses() {
        let (_, a) = analyse_takes(STORY, TOLD, &[]);
        let tone = room_tone(&a, &[], 0.01).expect("a silence long enough for tone");
        let mut d = Decisions::default();
        assert!(d.add_pause(a.duration - 0.05, 1.0, tone));
        let gone = Analysis { silent: vec![(tone.0 - 0.1, tone.1 + 0.1)], ..a.clone() };
        assert_ne!(room_tone(&gone, &[], 0.01), Some(tone));
        let (from, to) = gone.silent[0];
        let pieces = d.pieces(&gone);
        assert!(pieces.iter().filter(|p| p.fill.is_none()).all(|p| p.end <= from || p.start >= to), "{pieces:?}");
        assert!(room_tone(&gone, &[], 0.01).is_some());
        assert!(pieces.iter().all(|p| p.end <= from || p.start >= to), "{pieces:?}");
        // With the file there again nothing was decided about it.
        assert!(d.pieces(&a).iter().any(|p| p.start < from && p.end > to));
    }

    #[test]
    fn sentences_the_edit_has_from_a_take_are_not_left_to_read() {
        const TWO: &str = "The old cat sat by the fire. It was late. The dog was out.";
        let doc = ScriptDoc::parse(TWO);
        let left = |takes: &[(&str, Option<(usize, usize)>)]| {
            let (_, a) = analyse_takes(TWO, "the old cat sat by the fire", takes);
            (Decisions::default().read_until(&a, &doc), a)
        };
        assert_eq!(left(&[]).0, Some(7));
        let (from, a) = left(&[("it was late", Some((7, 10)))]);
        assert_eq!(from, Some(10));
        assert_eq!(left(&[("it was late the dog was out", Some((7, 14)))]).0, None);
        // Not one it was only begun in.
        assert_eq!(left(&[("sat by the fire it was", Some((3, 7)))]).0, Some(7));
        // Nor one it was taken out of again.
        let mut d = Decisions::default();
        for g in &a.groups {
            d.set_status(g, GroupStatus::Rejected);
        }
        assert!(!a.groups.is_empty());
        assert_eq!(d.read_until(&a, &doc), Some(7));
    }

    #[test]
    fn added_words_in_a_take_can_be_cut() {
        let (_, a) = analyse_takes(STORY, TOLD, &[("the old cat um sat down by the fire", Some((3, 11)))]);
        let um = a.divergences.iter().find(|d| d.kind == Kind::Insertion && d.start > a.duration).expect("um");
        let mut d = Decisions::default();
        let plays = |d: &Decisions| EditMap::new(&d.pieces(&a)).to_edit((um.start + um.end) / 2.0).is_some();
        assert!(plays(&d));
        d.resolutions.insert(um.id.clone(), Resolution::Cut);
        assert!(!plays(&d));
        let map = EditMap::new(&d.pieces(&a));
        let take = a.passes.iter().find(|p| p.take.is_some()).unwrap();
        assert!(take.words.iter().all(|r| map.to_edit((r.start + r.end) / 2.0).is_some()), "and nothing else with it");
    }

    #[test]
    fn a_correction_made_in_a_take_goes_with_it() {
        use crate::analysis::{Levels, Memo, Overrides, Said, Timeline, analyse_remembering};
        let (doc, emissions, heard, levels) = crate::synthetic::said(STORY, TOLD);
        let analysed = |overrides: &Overrides| {
            let levels = Levels { frame_db: &levels };
            analyse_remembering(&doc, &emissions, &heard, &levels, Timeline::of(&emissions), overrides, &Memo::default())
        };
        let plain = analysed(&Overrides::default());
        let at = plain.duration + 2.0;
        let said = vec![Said { start: at, end: at + 0.5, text: "old".into() }];
        assert_eq!(analysed(&Overrides { said, ..Overrides::default() }), plain);
    }

    #[test]
    fn what_was_done_in_a_take_does_nothing_without_it() {
        let takes = [("the old cat sat down by the fire", Some((3, 11)))];
        let (_, with) = analyse_takes(STORY, TOLD, &takes);
        let (_, without) = analyse_said(STORY, TOLD);
        let at = with.takes[0].start + 1.0;
        let mut d = Decisions::default();
        assert!(d.add_pause(at, 2.0, (0.0, 0.3)));
        assert!(d.pieces(&with).iter().any(|p| p.fill.is_some()));
        assert!(d.pieces(&without).iter().all(|p| p.fill.is_none()));

        // Moved with the take, when that is moved.
        d.cut(at, at + 0.2);
        d.cut(1.0, 1.2);
        d.resolutions.insert(format!("ins-4-{:.0}", at * 100.0), Resolution::Cut);
        d.resolutions.insert("sub-4-80".into(), Resolution::Ignore);
        let moved = d.moved(&(with.takes[0].start..f64::INFINITY), 30.0);
        assert_eq!(moved.cuts, [(1.0, 1.2), (at + 30.0, at + 0.2 + 30.0)]);
        assert_eq!((moved.added[0].at, moved.added[0].tone), (at + 30.0, (0.0, 0.3)));
        assert!(moved.resolutions.contains_key("sub-4-80"));
        assert!(moved.resolutions.contains_key(&format!("ins-4-{:.0}", (at + 30.0) * 100.0)));
    }

    #[test]
    fn words_recorded_leave_the_pickups_and_the_rest_of_them_stay() {
        let mut d = Decisions::default();
        d.pickup(2, 10);
        d.pickup(20, 22);
        d.picked_up(4, 6);
        assert_eq!(d.pickups, [(2, 4), (6, 10), (20, 22)]);
        d.picked_up(0, 30);
        assert!(d.pickups.is_empty());
    }

    #[test]
    fn a_join_moves_a_word_at_a_time_where_both_passes_read() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        let owner = d.owner(g);
        let join = (1..owner.len()).find(|&i| owner[i] != owner[i - 1]).expect("a stitched comp") + g.from;
        let moved = d.nudge(&a.passes, g, join, 1).expect("the earlier pass read on");
        assert_eq!(moved, Some(join + 1));
        let back = d.nudge(&a.passes, g, join + 1, -1).expect("and back");
        assert_eq!(back, Some(join));
        assert_eq!(d.owner(g), g.suggested);
    }

    #[test]
    fn a_comp_edge_moves_in_time_within_its_reach_and_goes_with_its_segment() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        let segs = d.comp_segments(&a, g);
        let last = *segs.last().expect("a comp");
        assert!(!last.trimmed_start);

        // A little earlier: into the pause before its first word, where the
        // reader's breath is.
        let earlier = last.start - 0.1;
        d.trim(&a, g, last.member, last.from, last.to, Side::Start, earlier).unwrap();
        let now = *d.comp_segments(&a, g).last().unwrap();
        assert!(now.trimmed_start && (now.start - earlier.max(now.reach.0)).abs() < 1e-9, "{now:?}");
        let pieces = d.pieces(&a);
        assert!(
            pieces.iter().any(|p| (p.start - now.start).abs() < 1e-9),
            "the edit starts the take where it was put: {pieces:?}"
        );
        // Nothing plays twice.
        let mut spans: Vec<(f64, f64)> = pieces.iter().filter(|p| p.fill.is_none()).map(|p| (p.start, p.end)).collect();
        spans.sort_by(|x, y| x.0.total_cmp(&y.0));
        assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0 + 1e-9), "{spans:?}");

        // Never past its reach, however far it is dragged.
        d.trim(&a, g, last.member, last.from, last.to, Side::Start, -100.0).unwrap();
        assert!((d.comp_segments(&a, g).last().unwrap().start - last.reach.0).abs() < 1e-9);

        // Moving the join makes other segments, and the trim goes with the
        // one it was made for.
        assert_eq!(d.trims(g).len(), 1);
        d.nudge(&a.passes, g, last.from, 1).or_else(|_| d.nudge(&a.passes, g, last.from, -1)).expect("the join moves");
        assert!(d.trims(g).is_empty(), "{:?}", d.groups[&g.id].trims);
        assert!(!d.comp_segments(&a, g).last().unwrap().trimmed_start);
        d.reset(g);
        assert!(d.trims(g).is_empty());
    }

    #[test]
    fn an_edge_goes_anywhere_in_its_stretch_but_never_out_of_it_nor_past_the_other() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        let spans = group_cuts(&a, g);
        for s in d.comp_segments(&a, g) {
            d.trim(&a, g, s.member, s.from, s.to, Side::End, 1e9).unwrap();
            d.trim(&a, g, s.member, s.from, s.to, Side::Start, -1e9).unwrap();
        }
        let segs = d.comp_segments(&a, g);
        for x in &segs {
            let (r0, r1) = spans[x.stretch];
            assert!(x.start >= r0 - MAX_WINDOW - 1e-9 && x.end <= r1 + MAX_WINDOW + 1e-9, "{x:?} leaves {r0}..{r1}");
            assert!((x.start - x.reach.0).abs() < 1e-9 && (x.end - x.reach.1).abs() < 1e-9, "{x:?} went as far as it could");
        }
        // Dragged past its other edge, an edge stops a moment short of it.
        let s = segs[0];
        d.trim(&a, g, s.member, s.from, s.to, Side::End, s.start - 5.0).unwrap();
        let now = d.comp_segments(&a, g)[0];
        assert_eq!((now.member, now.from, now.to), (s.member, s.from, s.to));
        assert!((now.end - now.start - MIN_SEGMENT).abs() < 1e-9, "{now:?}");
    }

    #[test]
    fn a_trimmed_edge_is_cut_where_it_was_put() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        let s = d.comp_segments(&a, g)[0];
        let before = d.pieces(&a);
        let length = |p: &[Piece]| p.iter().map(|p| p.end - p.start).sum::<f64>();
        d.trim(&a, g, s.member, s.from, s.to, Side::End, s.end + 0.05).unwrap();
        let after = d.pieces(&a);
        let piece = after.iter().find(|p| (p.end - (s.end + 0.05)).abs() < 1e-9).expect("a piece ends at the edge");
        assert_eq!(piece.tail, 0.0, "no room to wander from it");
        // The edit is longer by just what the edge moved: the handle moves
        // with the pointer and nothing else does.
        assert!((length(&after) - length(&before) - 0.05).abs() < 1e-6, "{before:?} {after:?}");
    }

    #[test]
    fn sliding_a_changeover_keeps_the_edit_as_long_and_moves_the_words_with_it() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        let segs = d.comp_segments(&a, g);
        let k = (0..segs.len() - 1).find(|&k| segs[k + 1].from == segs[k].to && segs[k + 1].stretch == segs[k].stretch).expect("a changeover");
        let (x, y) = (segs[k], segs[k + 1]);
        let length = |d: &Decisions| d.pieces(&a).iter().map(|p| p.end - p.start).sum::<f64>();
        let before = length(&d);
        // Later, by a word of the take before it, if that take read it.
        let pass = &a.passes[g.passes[x.member]];
        let by = pass.read(x.to).map_or(0.2, |r| r.end - x.end + 0.01).min(y.end - y.start - MIN_SEGMENT - 0.01);
        d.slide(&a, g, x.member, x.from, x.to, by).unwrap();
        let now = d.comp_segments(&a, g);
        let (nx, ny) = (now[k], now[k + 1]);
        assert!((nx.end - x.end - by).abs() < 1e-9 && (ny.start - y.start - by).abs() < 1e-9, "{nx:?} {ny:?}");
        assert!(nx.trimmed_end && ny.trimmed_start);
        assert!((length(&d) - before).abs() < 1e-6, "the edit keeps its length");
        if pass.read(x.to).is_some_and(|r| (r.start + r.end) / 2.0 < nx.end) && x.to + 1 < y.to {
            assert_eq!(nx.to, x.to + 1, "the word it now plays is its");
            assert_eq!(d.owner(g)[x.to - g.from], Some(x.member));
        }
        // And back, to where it was.
        d.slide(&a, g, nx.member, nx.from, nx.to, -by).unwrap();
        let back = d.comp_segments(&a, g);
        assert!((back[k].end - x.end).abs() < 1e-9 && (back[k + 1].start - y.start).abs() < 1e-9);
        assert_eq!(d.owner(g), g.suggested);

        // However far it slides either way, every word goes to a take that
        // read it, and no take drops out of the comp.
        for by in [-5.0, -0.3, 0.3, 5.0] {
            let mut d = Decisions::default();
            d.slide(&a, g, x.member, x.from, x.to, by).unwrap();
            let owner = d.owner(g);
            for (i, m) in owner.iter().enumerate() {
                if let Some(m) = m {
                    assert!(a.passes[g.passes[*m]].read(g.from + i).is_some(), "by {by}: take {m} never read word {}", g.from + i);
                }
            }
            assert_eq!(d.comp_segments(&a, g).len(), segs.len(), "by {by}");
        }
    }

    #[test]
    fn the_audio_after_each_stretch_of_a_split_group_still_settles_into_its_pause() {
        let script = "The cold came down from the hills in the night. By morning the well had frozen solid, \
                      and the children were sent to the river with buckets and a long rope.";
        let said = "the cold came down from the hills in the night by morning the well had frozen solid \
                    and the children were sent to the river with buckets and a long rope / \
                    from the hills in the night";
        let (_, a) = analyse_said(script, said);
        let g = &a.groups[0];
        // The comp ends on the pick-up, recorded after the audio that
        // follows the first stretch.
        let mut d = Decisions::default();
        let pickup = g.passes.len() - 1;
        d.take(&a.passes, g, pickup, g.from, g.to - 1);
        // The word of context after it only the first take read; leave it out.
        let last = *d.comp_segments(&a, g).last().unwrap();
        if last.member != pickup {
            let mut owner = d.owner(g);
            for w in last.from..last.to {
                owner[w - g.from] = None;
            }
            d.set_owner(g, owner);
        }
        assert_eq!(d.comp_segments(&a, g).last().unwrap().member, pickup);
        let (_, r1) = group_cuts(&a, g)[0];
        let after = d.pieces(&a).into_iter().find(|p| (r1 - 1e-9..r1 + MAX_WINDOW).contains(&p.start)).expect("the audio after the first stretch");
        assert!(after.lead > 0.0, "{after:?}");
    }

    #[test]
    fn a_trim_that_no_longer_fits_its_segment_is_set_aside() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        let s = d.comp_segments(&a, g)[0];
        // As if made against another analysis, where the words were elsewhere.
        d.groups.entry(g.id.clone()).or_default().trims.push(Trim {
            member: s.member,
            from: s.from,
            to: s.to,
            start: Some(s.end + 30.0),
            end: Some(s.start - 30.0),
        });
        assert_eq!(d.comp_segments(&a, g)[0], s);
        assert_eq!(d.pieces(&a), Decisions::default().pieces(&a));
        d.trim(&a, g, s.member, s.from, s.to, Side::End, s.end - 0.01).unwrap();
    }

    #[test]
    fn a_retake_is_comped_until_the_person_keeps_every_take() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        d.set_status(g, GroupStatus::Rejected);
        assert_eq!(d.pieces(&a).len(), 1, "every take kept, nothing cut");
        d.set_status(g, GroupStatus::Open);
        let pieces = d.pieces(&a);
        let kept: f64 = pieces.iter().map(|p| p.end - p.start).sum();
        let pass = |k: usize| &a.passes[k];
        // Roughly one reading's worth of the four survives.
        assert!(kept < (pass(0).end - pass(0).start) * 1.4 + 2.0, "{pieces:?}");
        assert!(d.removed(&a) > 10.0);
        assert!(pieces.windows(2).all(|w| w[0].end <= w[1].start + 1e-9 || w[1].start < w[0].start));
    }

    #[test]
    fn a_pick_up_at_the_end_does_not_take_what_was_read_in_between() {
        let script = "The cold came down from the hills in the night. By morning the well had frozen solid, \
                      and the children were sent to the river with buckets and a long rope.";
        // The whole paragraph, then the first sentence's end read again.
        let said = "the cold came down from the hills in the night by morning the well had frozen solid \
                    and the children were sent to the river with buckets and a long rope / \
                    from the hills in the night";
        let (doc, a) = analyse_said(script, said);
        let g = a.groups.first().expect("the pick-up makes a group");
        let mut d = Decisions::default();
        d.set_status(g, GroupStatus::Applied);
        let pieces = d.pieces(&a);
        let rope = doc.words.iter().position(|w| w.raw == "rope.").unwrap();
        let read = a.passes[0].read(rope).expect("the first pass read the last word");
        assert!(
            pieces.iter().any(|p| p.start <= read.start && read.end <= p.end + 1e-9),
            "the second sentence stays in the edit: {pieces:?}"
        );
        assert_eq!(group_cuts(&a, g).len(), 2, "two stretches, with the second sentence between them");
    }

    #[test]
    fn a_hand_cut_comes_out_of_the_edit_and_can_be_put_back() {
        let (_, a) = analyse_said("The cat sat on the mat.", "the cat sat on the mat");
        let mut d = Decisions::default();
        let whole = d.pieces(&a);
        assert_eq!(whole.len(), 1);
        d.cut(0.5, 0.9);
        d.cut(0.8, 1.2);
        assert_eq!(d.cuts, [(0.5, 1.2)], "touching cuts merge");
        let pieces = d.pieces(&a);
        assert_eq!(pieces.len(), 2);
        assert!((pieces[0].end - 0.5).abs() < 1e-9 && (pieces[1].start - 1.2).abs() < 1e-9);
        assert!((d.removed(&a) - 0.7).abs() < 1e-6);
        assert!(d.restore(1.0, 1.1));
        assert_eq!(d.pieces(&a), whole);
    }

    #[test]
    fn the_edit_map_runs_both_ways() {
        let pieces = [Piece::span(0.0, 2.0), Piece::span(5.0, 6.0)];
        let map = EditMap::new(&pieces);
        assert_eq!(map.duration(), 3.0);
        assert_eq!(map.to_edit(5.5), Some(2.5));
        assert_eq!(map.to_edit(3.0), None, "cut");
        assert_eq!(map.to_source(2.5), 5.5);
        assert_eq!(map.sources(1.5, 2.5), [(1.5, 2.0), (5.0, 5.5)]);
        let rest = map.from(&pieces, 2.5);
        assert_eq!(rest, [Piece::span(5.5, 6.0)]);
    }

    #[test]
    fn a_long_pause_is_offered_and_tightened_from_its_middle() {
        let (_, a) = analyse_said("The cat sat. It slept on the mat.", "the cat sat / / it slept on the mat");
        let mut d = Decisions::default();
        let long = d.pauses(&a, 1.0);
        assert_eq!(long.len(), 1, "only the pause between the sentences: {long:?}");
        let Pause { start, end, shortened } = long[0];
        assert!(end - start > 1.5 && shortened.is_none(), "{long:?}");
        let before = d.pieces(&a).iter().map(|p| p.end - p.start).sum::<f64>();

        assert!(d.shorten(start, end, 0.5));
        let pieces = d.pieces(&a);
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        let after = pieces.iter().map(|p| p.end - p.start).sum::<f64>();
        let kept = (end - start) - (before - after);
        assert!((kept - 0.5).abs() <= PAUSE_WINDOW + 1e-9, "the pause keeps about half a second: {kept}");
        assert!(pieces[0].end > start && pieces[1].start < end, "both sides keep some of the silence");
        assert_eq!(d.pauses(&a, 1.0)[0].shortened, Some(0), "still offered, to be put back");
        assert_eq!(d.pauses(&a, 10.0).len(), 1, "a tightened pause is offered whatever the threshold");

        assert!(d.shorten(start, end, 0.8), "a new length replaces the old");
        assert_eq!(d.shortened.len(), 1);
        assert!(!d.shorten(start, end, 5.0), "longer than the pause is nothing to do");
    }

    #[test]
    fn an_added_pause_plays_room_tone_and_maps_back_to_where_it_was_added() {
        let (_, a) = analyse_said("The cat sat. It slept on the mat.", "the cat sat / it slept on the mat");
        let mut d = Decisions::default();
        let silence = silences(&a).into_iter().max_by(|x, y| (x.1 - x.0).total_cmp(&(y.1 - y.0))).expect("the pause");
        // A cursor on “It” sits at the end of the silence; the pause goes in its middle.
        let at = pause_point(&a, silence.1);
        assert!((at - (silence.0 + silence.1) / 2.0).abs() < 1e-9);
        let tone = room_tone(&a, &[], 0.01).expect("a silence long enough for tone");
        assert!(tone.0 >= silence.0 && tone.1 <= silence.1);

        let length = tone.1 - tone.0;
        assert!(d.add_pause(at, length * 2.5, tone));
        let pieces = d.pieces(&a);
        let fills: Vec<&Piece> = pieces.iter().filter(|p| p.fill.is_some()).collect();
        assert_eq!(fills.len(), 3, "the tone loops to fill the pause: {pieces:?}");
        let added: f64 = fills.iter().map(|p| p.end - p.start).sum();
        assert!((added - length * 2.5).abs() < 1e-9);

        let map = EditMap::new(&pieces);
        assert!((map.duration() - (a.duration + added)).abs() < 1e-9);
        let start = map.to_edit(at).expect("the moment it was added");
        assert!((map.to_source(start + 0.3) - at).abs() < 1e-9, "inside the pause is where it was added");
        // Tone taken from just after the pause was added plays after it.
        let own = map.to_edit(tone.1 - 0.05).expect("the tone's own place is still in the edit");
        assert!(own > start + added, "and it plays there, not in the added pause: {own}");
        assert!(map.sources(start, start + added).is_empty(), "the added pause holds none of the recording");

        assert!(d.add_pause(at, 1.0, tone), "a second press at the same place lengthens it");
        assert_eq!(d.added.len(), 1);
        assert!((d.added[0].seconds - (length * 2.5 + 1.0)).abs() < 1e-9);
    }

    #[test]
    fn every_join_of_an_applied_comp_has_room_to_settle() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let pieces = Decisions::default().pieces(&a);
        for w in pieces.windows(2) {
            if (w[0].end - w[1].start).abs() > 1e-9 {
                assert!(w[0].tail > 0.0 || w[1].lead > 0.0, "a hard cut at the word's edge: {w:?}");
            }
        }
    }

    #[test]
    fn a_comp_keeps_the_pause_before_the_words_given_up_on_and_it_can_be_shortened() {
        // "relax. [a long pause] The blood sugar— The blood sugar room": the
        // comp takes "relax." from the first take and the rest from the
        // second, and the pause after "relax." is the reader's own.
        let (_, a) = analyse_said(
            "Time to relax. The blood sugar room is sweet.",
            "time to relax / / / / the blood sugar / the blood sugar room is sweet",
        );
        assert_eq!(a.groups.len(), 1);
        let relax = a.passes[0].read(2).unwrap();
        let given_up = a.passes[0].read(3).unwrap().start;
        let back = a.passes[1].read(3).unwrap().start;
        // The pause between "relax." and "The" in the edit, and how far
        // the join may reach into the first take.
        let heard = |d: &Decisions| {
            let pieces = d.pieces(&a);
            let map = EditMap::new(&pieces);
            let reach = pieces.iter().filter(|p| p.end <= given_up).map(|p| p.end + p.tail).fold(0.0, f64::max);
            (map.to_edit(back).unwrap() - map.to_edit(relax.end).unwrap(), reach)
        };
        let (gap, reach) = heard(&Decisions::default());
        assert!((gap - relax.gap_after).abs() <= JOIN_GUARD + 1e-9, "the reader's pause: {gap} of {}", relax.gap_after);
        assert!(reach <= given_up + 1e-9, "never into the words given up on: {reach} past {given_up}");

        let mut d = Decisions::default();
        let pauses = d.pauses(&a, 1.0);
        assert_eq!(pauses.len(), 1, "offered to shorten: {pauses:?}");
        assert!(d.shorten(pauses[0].start, pauses[0].end, 0.7));
        let (gap, _) = heard(&d);
        // Short of 0.7 s on the map by no more than the join's guard and a
        // cut's window, which the render gives back as it settles the cuts.
        assert!(gap <= 0.7 + 1e-9 && 0.7 - gap <= JOIN_GUARD + PAUSE_WINDOW + 1e-6, "shortened: {gap}");
    }

    #[test]
    fn a_pause_made_longer_is_filled_with_room_tone_in_its_middle() {
        let (_, a) = analyse_said("The cat sat. It slept on the mat.", "the cat sat / / it slept on the mat");
        let mut d = Decisions::default();
        let Pause { start, end, .. } = d.pauses(&a, 0.5)[0];
        let before = EditMap::new(&d.pieces(&a)).duration();
        let tone = room_tone(&a, &[], 0.01).unwrap();
        assert!(!d.lengthen(start, end, end - start, tone), "its own length is nothing to do");
        assert!(d.lengthen(start, end, end - start + 1.5, tone));
        let pieces = d.pieces(&a);
        let fill = pieces.iter().find(|p| p.fill.is_some()).expect("room tone");
        assert!((fill.fill.unwrap() - (start + end) / 2.0).abs() < 1e-9, "in the middle: {pieces:?}");
        assert!((EditMap::new(&pieces).duration() - before - 1.5).abs() < 1e-6);
        // Back below its length, it is shortened, with no tone.
        assert!(d.shorten(start, end, 0.3));
        assert!(d.pieces(&a).iter().all(|p| p.fill.is_none()));
        assert_eq!(d.pauses(&a, 0.5).len(), 1);
    }

    #[test]
    fn a_short_cut_cannot_play_its_edges_twice() {
        let (_, a) = analyse_said("The cat sat on the mat.", "the cat sat on the mat");
        let mut d = Decisions::default();
        d.cut(1.0, 1.015);
        let pieces = d.pieces(&a);
        assert_eq!(pieces.len(), 2);
        assert!(pieces[0].end + pieces[0].tail <= pieces[1].start - pieces[1].lead + 1e-9, "{pieces:?}");
    }

    #[test]
    fn a_pause_goes_where_it_was_added_even_after_a_pick_up_in_the_edit() {
        // A pick-up from the end of the session plays early in the edit.
        let pieces = vec![Piece::span(0.0, 100.0), Piece::span(3600.0, 3610.0), Piece::span(110.0, 3600.0), Piece::span(3610.0, 4000.0)];
        let (_, mut a) = analyse_said("The cat sat.", "the cat sat");
        a.duration = 1000.0;
        let out = add_pauses(&a, pieces, &[AddedPause { at: 500.0, seconds: 1.0, tone: (10.0, 11.0) }]);
        let k = out.iter().position(|p| p.fill.is_some()).unwrap();
        assert_eq!((out[k - 1].start, out[k - 1].end, out[k + 1].start), (110.0, 500.0, 500.0), "{out:?}");
    }

    #[test]
    fn a_pause_added_inside_a_shortened_one_still_has_a_place_in_the_edit() {
        let (_, a) = analyse_said("The cat sat. It slept on the mat.", "the cat sat / / it slept on the mat");
        let mut d = Decisions::default();
        let Pause { start, end, .. } = d.pauses(&a, 1.0)[0];
        d.shorten(start, end, 0.5);
        let at = pause_point(&a, end);
        d.add_pause(at, 2.0, room_tone(&a, &[], 0.01).unwrap());
        let map = EditMap::new(&d.pieces(&a));
        let t = map.to_edit(at).expect("the pause's own moment");
        assert!((map.to_source(t + 1.0) - at).abs() < 1e-9);
    }

    #[test]
    fn accepting_a_skipped_first_word_keeps_the_paragraph_break() {
        let (doc, a) = analyse_said("It ended.\n\nThen she left.", "it ended she left");
        let skip = a.divergences.iter().find(|d| d.kind == Kind::Deletion).expect("“Then” skipped");
        let mut d = Decisions::default();
        d.resolutions.insert(skip.id.clone(), Resolution::AcceptRead);
        assert_eq!(d.revised_script(&doc, &a), "It ended.\n\nshe left.");
    }

    #[test]
    fn taking_nothing_changes_nothing() {
        let (_, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let mut d = Decisions::default();
        d.set_status(g, GroupStatus::Applied);
        let before = d.clone();
        // Words past the group are words no member of it read there.
        let note = d.take(&a.passes, g, 0, g.to + 5, g.to + 6);
        assert!(note.is_some());
        assert_eq!(d, before);
    }

    #[test]
    fn divergences_in_passes_the_comp_drops_are_not_live() {
        let (doc, a) = analyse_said(SENTENCE, SAID);
        let mut d = Decisions::default();
        let owners = d.owners(&a, doc.words.len());
        let misread = a.divergences.iter().find(|x| x.class == Class::Misreading).expect("pass 2's misreading");
        assert!(!d.live(&a, misread, &owners), "the comp does not keep pass 2's “dependable”");
        d.set_status(&a.groups[0], GroupStatus::Rejected);
        let owners = d.owners(&a, doc.words.len());
        assert!(d.live(&a, misread, &owners), "with every take kept, pass 2's “dependable” is heard");
    }

    #[test]
    fn the_explanation_names_the_reasons() {
        let (doc, a) = analyse_said(SENTENCE, SAID);
        let g = &a.groups[0];
        let lines = why(&doc, &a, g, &g.suggested);
        let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert!(text.iter().any(|t| t.contains("from pass 1") && t.contains("“dependable”")), "{text:#?}");
        assert!(text.iter().any(|t| t.starts_with("Join 1")), "{text:#?}");
    }

    #[test]
    fn accepted_reads_rewrite_the_script_and_keep_its_punctuation() {
        let (doc, a) = analyse_said("The old cat sat. It slept.", "the cold cat sat it slept");
        let sub = a.divergences.iter().find(|d| d.kind == Kind::Substitution).expect("old → cold");
        let mut d = Decisions::default();
        d.resolutions.insert(sub.id.clone(), Resolution::AcceptRead);
        assert_eq!(d.revised_script(&doc, &a), "The cold cat sat. It slept.");
        assert_eq!(respell("“Old,", "cold"), "“Cold,");
    }

    #[test]
    fn a_cut_insertion_is_removed_from_the_edit() {
        let (_, a) = analyse_said("The cat sat on the mat.", "the cat sat and then it slept on the mat");
        let aside = a.divergences.iter().find(|d| d.kind == Kind::Insertion).expect("the aside");
        let mut d = Decisions::default();
        d.resolutions.insert(aside.id.clone(), Resolution::Cut);
        let pieces = d.pieces(&a);
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert!(pieces[0].end <= aside.start + 1e-9);
        assert!(pieces[1].start >= aside.end - 1e-9);
    }

    #[test]
    fn keeping_the_script_puts_the_sentence_on_the_punch_list() {
        let (doc, a) = analyse_said("It was late. The old cat sat down. Then rain.", "it was late the cold cat sat down then rain");
        let sub = a.divergences.iter().find(|d| d.kind == Kind::Substitution).expect("old → cold");
        let mut d = Decisions::default();
        d.resolutions.insert(sub.id.clone(), Resolution::KeepScript);
        let list = punch_list(&doc, &a, &d);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, "The old cat sat down.");
    }
}
