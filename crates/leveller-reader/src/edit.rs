//! What a person decides, and the edit it describes.
//!
//! Decisions are kept apart from the analysis. The analysis is a pure function
//! of the script and the recording and can be recomputed; the decisions are
//! the person's work and are never thrown away by a re-run. Nothing here
//! touches audio: the edit is a list of spans of the recording ([`Piece`]),
//! and [`crate::render`] is what cuts them.

use std::collections::BTreeMap;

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
}

/// A piece of the edit and where it lands in it: `start..end` of the
/// recording plays from `at` seconds into the edit.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Placed {
    pub start: f64,
    pub end: f64,
    pub at: f64,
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
                let placed = Placed { start: p.start, end: p.end, at };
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
    pub fn to_edit(&self, source: f64) -> Option<f64> {
        self.placed
            .iter()
            .find(|p| source >= p.start - 1e-6 && source <= p.end + 1e-6)
            .map(|p| p.at + (source - p.start).clamp(0.0, p.end - p.start))
    }

    /// Where a moment of the edit comes from in the recording.
    pub fn to_source(&self, edit: f64) -> f64 {
        let p = self.placed.iter().rev().find(|p| p.at <= edit + 1e-9).or(self.placed.first());
        p.map_or(edit, |p| p.start + (edit - p.at).clamp(0.0, p.end - p.start))
    }

    /// The stretches of the recording that make up `from..to` of the edit.
    pub fn sources(&self, from: f64, to: f64) -> Vec<(f64, f64)> {
        self.placed
            .iter()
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
}

/// The longest a cut point may wander from the word into the gap beside it.
const MAX_WINDOW: f64 = 0.4;

impl Decisions {
    pub fn is_empty(&self) -> bool {
        self.resolutions.is_empty()
            && self.groups.is_empty()
            && self.overrides.is_empty()
            && self.cuts.is_empty()
            && self.pickups.is_empty()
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
        let decision = self.groups.entry(group.id.clone()).or_default();
        decision.owner = (owner != group.suggested).then_some(owner);
        decision.status = GroupStatus::Open;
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
            for (i, m) in self.owner(g).into_iter().enumerate() {
                out[g.from + i] = m.map(|m| g.passes[m]);
            }
        }
        out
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
            return true;
        }
        let owns = |w: usize| owners.get(w).copied().flatten() == Some(divergence.pass);
        match divergence.kind {
            Kind::Insertion => {
                let before = divergence.from.checked_sub(1).is_none_or(owns);
                let after = divergence.from >= owners.len() || owns(divergence.from);
                before && after
            }
            Kind::Substitution => owns(divergence.from),
            Kind::Deletion => {
                divergence.from.checked_sub(1).is_some_and(owns) || owns(divergence.to)
            }
        }
    }

    /// The edit: what to keep of the recording, in order.
    pub fn pieces(&self, analysis: &Analysis) -> Vec<Piece> {
        let mut replacements: Vec<(f64, f64, Vec<Piece>)> = Vec::new();
        for g in &analysis.groups {
            if self.status(g) == GroupStatus::Rejected {
                continue;
            }
            // The comp goes where the first stretch of the group was; the
            // other stretches are cut and the audio between them is kept.
            let mut comp = Some(comp_pieces(analysis, g, &self.owner(g)));
            for (r0, r1) in group_cuts(analysis, g) {
                replacements.push((r0, r1, comp.take().unwrap_or_default()));
            }
        }
        for d in &analysis.divergences {
            if d.kind != Kind::Insertion || self.resolution(&d.id) != Resolution::Cut {
                continue;
            }
            let pass = &analysis.passes[d.pass];
            let before = pass.read(d.from.wrapping_sub(1)).map_or(d.start, |r| r.end.min(d.start));
            let after = pass.read(d.from).map_or(d.end, |r| r.start.max(d.end));
            replacements.push((
                before,
                after,
                vec![
                    Piece { start: before, end: before, lead: 0.0, tail: (d.start - before).min(MAX_WINDOW) },
                    Piece { start: after, end: after, lead: (after - d.end).min(MAX_WINDOW), tail: 0.0 },
                ],
            ));
        }
        replacements.sort_by(|a, b| a.0.total_cmp(&b.0));
        // An insertion cut inside an applied group's region is part of that
        // group's decision; drop overlapping replacements after the first.
        let mut kept: Vec<(f64, f64, Vec<Piece>)> = Vec::new();
        for r in replacements {
            if kept.last().is_some_and(|k| r.0 < k.1) {
                continue;
            }
            kept.push(r);
        }

        let mut out: Vec<Piece> = Vec::new();
        let mut cursor = 0.0;
        for (r0, r1, pieces) in kept {
            out.push(Piece { start: cursor, end: r0, lead: 0.0, tail: 0.0 });
            out.extend(pieces);
            cursor = r1;
        }
        out.push(Piece { start: cursor, end: analysis.duration, lead: 0.0, tail: 0.0 });
        merge(subtract(merge(out), &self.cuts))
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
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for d in &analysis.divergences {
            if self.resolution(&d.id) != Resolution::AcceptRead {
                continue;
            }
            match d.kind {
                Kind::Substitution => {
                    let w = &script.words[d.from];
                    edits.push((w.from, w.to, respell(&w.raw, &d.heard)));
                }
                Kind::Deletion => {
                    let (a, b) = (&script.words[d.from], &script.words[d.to - 1]);
                    // Take the space before the run with it.
                    let start = a.from - a.before.len();
                    edits.push((start, b.to, String::new()));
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
            Some(last) if a <= last.1 || !read_between(last.1, a) => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The whole span a group covers, from the first time any member reads its
/// words to the last: where to point at it, not what to cut.
pub fn group_region(analysis: &Analysis, group: &RetakeGroup) -> Option<(f64, f64)> {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for &p in &group.passes {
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

/// The pieces a comp keeps, joins given room to move into the pauses beside
/// them.
pub fn comp_pieces(analysis: &Analysis, group: &RetakeGroup, owner: &[Option<usize>]) -> Vec<Piece> {
    let segs = segments(owner, group.from);
    let count = segs.len();
    segs.iter()
        .enumerate()
        .filter_map(|(k, s)| {
            let pass = &analysis.passes[group.passes[s.member]];
            let first = pass.read(s.from)?;
            let last = pass.read(s.to - 1)?;
            Some(Piece {
                start: first.start,
                end: last.end,
                lead: if k == 0 { 0.0 } else { first.gap_before.min(MAX_WINDOW) },
                tail: if k + 1 == count { 0.0 } else { last.gap_after.min(MAX_WINDOW) },
            })
        })
        .collect()
}

/// The pieces with the hand cuts taken out of them.
fn subtract(pieces: Vec<Piece>, cuts: &[(f64, f64)]) -> Vec<Piece> {
    let mut out = Vec::new();
    for p in pieces {
        let mut rest = Some(p);
        for &(a, b) in cuts {
            let Some(r) = rest else { break };
            if b <= r.start || a >= r.end {
                continue;
            }
            if a > r.start {
                out.push(Piece { end: a, tail: CUT_WINDOW, ..r });
            }
            rest = (b < r.end).then_some(Piece { start: b, lead: CUT_WINDOW, ..r });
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
            Some(last) if (last.end - p.start).abs() < 1e-6 && last.tail == 0.0 && p.lead == 0.0 => {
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
        .filter(|d| decisions.resolution(&d.id) == Resolution::KeepScript)
        .map(|d| {
            // Out to the sentence around the problem.
            let sentence_of = |w: usize| script.words.get(w).map(|s| s.sentence);
            let anchor = d.from.min(script.words.len().saturating_sub(1));
            let s = sentence_of(anchor);
            let mut a = anchor;
            while a > 0 && sentence_of(a - 1) == s {
                a -= 1;
            }
            let mut b = d.to.max(anchor + 1);
            while b < script.words.len() && sentence_of(b) == s {
                b += 1;
            }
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
    use crate::synthetic::analyse_said;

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
        let pieces = [
            Piece { start: 0.0, end: 2.0, lead: 0.0, tail: 0.0 },
            Piece { start: 5.0, end: 6.0, lead: 0.0, tail: 0.0 },
        ];
        let map = EditMap::new(&pieces);
        assert_eq!(map.duration(), 3.0);
        assert_eq!(map.to_edit(5.5), Some(2.5));
        assert_eq!(map.to_edit(3.0), None, "cut");
        assert_eq!(map.to_source(2.5), 5.5);
        assert_eq!(map.sources(1.5, 2.5), [(1.5, 2.0), (5.0, 5.5)]);
        let rest = map.from(&pieces, 2.5);
        assert_eq!(rest, [Piece { start: 5.5, end: 6.0, lead: 0.0, tail: 0.0 }]);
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
