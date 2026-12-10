//! Routing: which part of the script each heard word was an attempt at.
//!
//! A Needleman–Wunsch alignment of the heard words against the script's spoken
//! tokens, with one extra move: a **backward jump** in the script, at a fixed
//! cost plus a little per token jumped. Plain alignment is monotone in both
//! sequences, and a recording with retakes is not monotone in the script; with
//! the jump it becomes exactly the object the rest of the pipeline wants,
//! script position as a function of audio time, allowed to go back.
//!
//! Jumps may land on any token, not only on sentence starts, because the most
//! common retake in practice repeats only the second half of a sentence. The
//! best jump into a cell is a suffix minimum along its row, so the grid stays
//! O(heard × script). Storing a move for every cell of an hour-long chapter
//! would be over a hundred megabytes, so the forward pass keeps one row in
//! every [`CHECKPOINT`] and the traceback recomputes the rows of one block at
//! a time.
//!
//! The jump cost decides what counts as a retake rather than a few inserted
//! words. At the defaults a re-read of three words that starts a sentence is
//! a jump, as is any re-read of four or more; anything shorter is cheaper as
//! insertions. Two checks follow the grid: a shorter re-read of the words
//! just read is turned into the jump it is ([`restarts`]), and a pass that
//! is mostly misreadings has its jumps forbidden and is routed again
//! ([`unearned_rows`]). A word the model splits in
//! two ("under ground") is joined before routing, in the analysis, or it
//! would add an insertion to every re-read it falls in.
//! The plan says this should be calibrated on a labelled recording; until one
//! exists the constants below are reasoned, not fitted.

use std::collections::HashMap;

/// Rows between stored checkpoints.
const CHECKPOINT: usize = 128;

/// The costs of the moves. All relative to a word heard exactly as written,
/// which costs nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Costs {
    /// A heard word that is not in the script.
    pub insert: f32,
    /// An inserted "um" or "uh", which a reader says all the time.
    pub insert_filler: f32,
    /// A script word that was not heard.
    pub delete: f32,
    /// A substitution of a completely different word. Below `insert + delete`,
    /// so a misreading is reported as one rather than as a skip and an aside.
    pub substitute: f32,
    /// Going back in the script.
    pub jump: f32,
    /// And for each token gone back, so that among otherwise equal landing
    /// points the nearest wins.
    pub jump_per_token: f32,
    /// Landing in a phrase that the script itself repeats nearby, where a jump
    /// is more likely to be the wrong copy than a retake.
    pub jump_into_repeat: f32,
    /// Landing on the first word of a sentence, where retakes usually start.
    /// A preference, not a rule.
    pub jump_to_sentence_start: f32,
}

impl Default for Costs {
    fn default() -> Self {
        Self {
            insert: 1.0,
            insert_filler: 0.3,
            delete: 1.0,
            substitute: 1.6,
            jump: 3.2,
            jump_per_token: 0.002,
            jump_into_repeat: 2.0,
            jump_to_sentence_start: -0.3,
        }
    }
}

/// The person's corrections, as rows of the grid: a row is the point after
/// that many heard words.
///
/// A forced row makes any jump there nearly free, so the route goes back at
/// that point and lands wherever the words that follow fit best; the person
/// says *that* it is a retake, the router still finds *of what*. A forbidden
/// row allows no jump at all, so a re-read there is routed as added words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hints {
    pub force: Vec<usize>,
    pub forbid: Vec<usize>,
}

/// What a forced jump is worth: more than any stretch of a chapter could
/// charge against it, so the route takes it whatever else it costs.
const FORCE_BONUS: f32 = 1000.0;

/// What the router sees of a script token.
#[derive(Clone, Debug, PartialEq)]
pub struct Target<'a> {
    pub text: &'a str,
    pub wildcard: bool,
    pub repeated_nearby: bool,
    pub sentence_start: bool,
}

/// One step of the route, in audio order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Heard word `heard` was an attempt at token `token`.
    Read { heard: usize, token: usize },
    /// Heard word `heard` is not in the script here.
    Insert { heard: usize },
    /// Token `token` was not read.
    Delete { token: usize },
    /// After the heard word before this step, the reader went back from just
    /// before token `from` to just before token `to`.
    Jump { from: usize, to: usize },
}

pub const FILLERS: [&str; 12] = ["uh", "um", "er", "erm", "ah", "mm", "hmm", "uhm", "eh", "em", "hm", "mhm"];

pub fn is_filler(word: &str) -> bool {
    FILLERS.contains(&word)
}

/// Edit distance over bytes, normalised by the longer word: 0 for the same
/// word, 1 for nothing in common.
pub fn distance(a: &str, b: &str) -> f32 {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let longest = a.len().max(b.len());
    if longest == 0 {
        return 0.0;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut diag = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let above = row[j];
            row[j] = (diag + usize::from(a[i - 1] != b[j - 1]))
                .min(row[j - 1] + 1)
                .min(above + 1);
            diag = above;
        }
    }
    row[b.len()] as f32 / longest as f32
}

// Moves recorded per cell during the traceback's recomputation.
const BASE_READ: u8 = 0;
const BASE_INSERT: u8 = 1;
const FINAL_BASE: u8 = 0;
const FINAL_JUMP: u8 = 1 << 2;
const FINAL_DELETE: u8 = 2 << 2;

struct Grid<'a> {
    heard: &'a [&'a str],
    hints: &'a Hints,
    targets: &'a [Target<'a>],
    costs: Costs,
    /// Substitution cost of each heard word against each distinct token text,
    /// quantised to a byte. Computing an edit distance per cell would be most
    /// of the run time; a chapter has a few thousand distinct words.
    substitution: Vec<Vec<u8>>,
    heard_kind: Vec<usize>,
    target_kind: Vec<usize>,
    /// Extra cost of landing a jump on each token.
    landing: Vec<f32>,
}

impl<'a> Grid<'a> {
    fn new(heard: &'a [&'a str], targets: &'a [Target<'a>], costs: Costs, hints: &'a Hints) -> Self {
        let mut kinds: HashMap<&str, usize> = HashMap::new();
        let target_kind: Vec<usize> = targets
            .iter()
            .map(|t| {
                let n = kinds.len();
                *kinds.entry(t.text).or_insert(n)
            })
            .collect();
        let mut texts = vec![""; kinds.len()];
        for (text, &k) in &kinds {
            texts[k] = text;
        }
        let mut heard_kinds: HashMap<&str, usize> = HashMap::new();
        let heard_kind: Vec<usize> = heard
            .iter()
            .map(|h| {
                let n = heard_kinds.len();
                *heard_kinds.entry(h).or_insert(n)
            })
            .collect();
        let mut substitution = vec![Vec::new(); heard_kinds.len()];
        for (h, &k) in &heard_kinds {
            substitution[k] = texts
                .iter()
                .map(|t| (distance(h, t) * 255.0).round() as u8)
                .collect();
        }
        let landing = targets
            .iter()
            .map(|t| {
                let mut c = 0.0;
                if t.repeated_nearby {
                    c += costs.jump_into_repeat;
                }
                if t.sentence_start {
                    c += costs.jump_to_sentence_start;
                }
                c
            })
            .chain(std::iter::once(0.0))
            .collect();
        Self {
            heard,
            hints,
            targets,
            costs,
            substitution,
            heard_kind,
            target_kind,
            landing,
        }
    }

    fn read_cost(&self, i: usize, j: usize) -> f32 {
        let t = &self.targets[j];
        if t.wildcard {
            // A wildcard absorbs whatever was said, at about the price of a
            // near miss, so it neither attracts nor repels the route.
            return 0.3;
        }
        let q = self.substitution[self.heard_kind[i]][self.target_kind[j]];
        f32::from(q) / 255.0 * self.costs.substitute
    }

    fn insert_cost(&self, i: usize) -> f32 {
        if is_filler(self.heard[i]) {
            self.costs.insert_filler
        } else {
            self.costs.insert
        }
    }

    /// Row `i` (after `i` heard words) from row `i - 1`. When `moves` is
    /// given, the move into each cell is written to it, with the jump source.
    fn row(&self, i: usize, previous: &[f32], out: &mut [f32], mut moves: Option<(&mut [u8], &mut [u32])>) {
        let m = self.targets.len();
        let insert = self.insert_cost(i - 1);
        // Read or insert.
        let mut base_move = vec![BASE_INSERT; m + 1];
        for j in 0..=m {
            let mut best = previous[j] + insert;
            if j > 0 {
                let read = previous[j - 1] + self.read_cost(i - 1, j - 1);
                if read < best {
                    best = read;
                    base_move[j] = BASE_READ;
                }
            }
            out[j] = best;
        }
        // Backward jumps: the best source to the right of each cell, as a
        // running minimum of `base[j'] + λ·j'` from the right.
        let lambda = self.costs.jump_per_token;
        let mut finals = vec![FINAL_BASE; m + 1];
        let mut sources = vec![0u32; m + 1];
        let mut best_right = f32::INFINITY;
        let mut best_source = m;
        let base = out.to_vec();
        let allowed = self.hints.forbid.binary_search(&i).is_err();
        let jump = if self.hints.force.binary_search(&i).is_ok() { self.costs.jump - FORCE_BONUS } else { self.costs.jump };
        for j in (0..=m).rev() {
            if allowed && best_right.is_finite() {
                let jumped = best_right - lambda * j as f32 + jump + self.landing[j];
                if jumped < out[j] {
                    out[j] = jumped;
                    finals[j] = FINAL_JUMP;
                    sources[j] = best_source as u32;
                }
            }
            let candidate = base[j] + lambda * j as f32;
            if candidate < best_right {
                best_right = candidate;
                best_source = j;
            }
        }
        // Deletions, left to right.
        for j in 1..=m {
            let deleted = out[j - 1] + self.costs.delete;
            if deleted < out[j] {
                out[j] = deleted;
                finals[j] = FINAL_DELETE;
            }
        }
        if let Some((cells, jumps)) = moves.as_mut() {
            for j in 0..=m {
                cells[j] = finals[j] | base_move[j];
                jumps[j] = sources[j];
            }
        }
    }
}

/// Route heard words through the script.
///
/// Free at both ends of the script: starting and stopping at any token costs
/// nothing, so an excerpt routes as well as a whole chapter, and chatter
/// before the first line is simply inserted words.
pub fn route(heard: &[&str], targets: &[Target<'_>], costs: Costs) -> Vec<Step> {
    route_with(heard, targets, costs, &Hints::default())
}

/// [`route`], with the person's corrections.
pub fn route_with(
    heard: &[&str],
    targets: &[Target<'_>],
    costs: Costs,
    hints: &Hints,
) -> Vec<Step> {
    // Sorted, so each row of the grid finds its own hints by bisection: an
    // unearned pass can forbid thousands of rows.
    let mut hints = hints.clone();
    hints.force.sort_unstable();
    hints.forbid.sort_unstable();
    hints.forbid.dedup();
    let mut start_by = None;
    let mut steps = route_once(heard, targets, costs, &hints, start_by);
    // Each unearned pass forbids its own jumps, so this ends; the bound is
    // there so that a pathological recording costs a few routes, not one
    // per pass.
    for _ in 0..4 {
        let (unearned, opening) = unearned_rows(&steps, heard, targets, &hints);
        if unearned.is_empty() && (opening.is_none() || start_by.is_some()) {
            break;
        }
        // Forbidding the opening pass's rows only moves it: the next route
        // reads the same words a few rows later onto the same far stretch.
        // What is wrong is where the route began, so the start is held near
        // the place the reader went back to.
        start_by = start_by.or(opening);
        hints.forbid.extend(unearned);
        hints.forbid.sort_unstable();
        hints.forbid.dedup();
        steps = route_once(heard, targets, costs, &hints, start_by);
    }
    restarts(steps, heard, targets, &hints)
}

/// A first pass shorter than this many words that is followed by a jump back
/// to before its own start is taken for words said before the script began
/// (see [`unearned_rows`]). Thirty words is longer than any title or remark,
/// and far shorter than a take worth re-reading.
const OPENING_PASS: usize = 30;
/// How far past the place the reader went back to the route may then start:
/// a few tokens, for a first word or two the model did not catch.
const OPENING_SLACK: usize = 5;

/// Whether a heard word is the written one, allowing for the apostrophes
/// the decoder drops ("im" for "i'm") and, in longer words, a letter or so of
/// its own spelling.
pub fn same_word(heard: &str, written: &str) -> bool {
    let (a, b) = (heard.replace('\'', ""), written.replace('\'', ""));
    a == b || (a.len().max(b.len()) >= 5 && distance(&a, &b) <= 0.2)
}

/// The rows to forbid a jump at, around passes that did not earn theirs, and
/// the token the route should start by when its opening pass did not.
///
/// Starting anywhere in the script is free, and a substitution of a word
/// that shares a letter or two with the script's costs less than an
/// insertion. So a long aside said before the first line ("this is gonna be
/// going straight down the tube…") can cost less read as a sloppy pass over
/// whatever stretch of the script it most resembles, followed by one jump
/// back to the real start, than as a dozen added words. The pass that makes
/// is mostly misreadings, which is not what a retake looks like: a reader
/// going back reads the words again, near enough as written. A pass where
/// fewer than half the words routed onto the script are close to it is taken
/// for words that were not the script, and routed again without the jumps that
/// let it in.
///
/// The same goes for a short first pass that is followed by a jump back to
/// before its own start. The route may start anywhere so that an
/// excerpt routes, but a recording that opens with a few words matching the
/// script's last line ("please look after this bear", said as a title), or
/// a line a little way in ("a bear called Paddington" taken for "a bear, for
/// Paddington"), and then goes back to the beginning is not a reader who read
/// ahead first: it
/// is words said before the script began, and the route is run again
/// starting no later than near where the reader went back to. A long first
/// pass, a whole take read before a second, keeps its jump.
///
/// A jump the person forced is left alone.
fn unearned_rows(
    steps: &[Step],
    heard: &[&str],
    targets: &[Target<'_>],
    hints: &Hints,
) -> (Vec<usize>, Option<usize>) {
    let close = |h: &str, t: &str| {
        same_word(h, t) || distance(&h.replace('\'', ""), &t.replace('\'', "")) <= 0.34
    };
    let segments: Vec<&[Step]> = steps.split(|s| matches!(s, Step::Jump { .. })).collect();
    if segments.len() < 2 {
        return (Vec::new(), None);
    }
    let first_jump_to = steps.iter().find_map(|s| match *s {
        Step::Jump { to, .. } => Some(to),
        _ => None,
    });
    let mut rows = Vec::new();
    let mut opening = None;
    for (k, segment) in segments.into_iter().enumerate() {
        let mut first_token = usize::MAX;
        let mut reads = 0;
        let mut good = 0;
        let (mut first, mut last) = (usize::MAX, 0);
        for step in segment {
            // The span runs over added words too, so that the row a jump
            // lands on is forbidden even when the pass opens with an aside.
            match *step {
                Step::Read { heard: h, token } => {
                    first_token = first_token.min(token);
                    first = first.min(h);
                    last = last.max(h);
                    if targets[token].wildcard {
                        continue;
                    }
                    reads += 1;
                    if close(heard[h], targets[token].text) {
                        good += 1;
                    }
                }
                Step::Insert { heard: h } => {
                    first = first.min(h);
                    last = last.max(h);
                }
                _ => {}
            }
        }
        if k == 0
            && reads > 0
            && reads < OPENING_PASS
            && let Some(to) = first_jump_to.filter(|&to| to < first_token)
            && !hints.force.iter().any(|r| (first..=last + 1).contains(r))
        {
            opening = Some(to + OPENING_SLACK);
            continue;
        }
        if reads == 0 || good * 2 >= reads {
            continue;
        }
        let span = first..=last + 1;
        if hints.force.iter().any(|r| span.contains(r)) {
            continue;
        }
        rows.extend(span);
    }
    (rows, opening)
}

/// Added words that read again, near enough as written, the words just
/// before where reading carries on, turned into the backward jump they are.
///
/// The jump's fixed cost keeps the router from reading a recording full of
/// stammers as a string of retakes, and so a re-read of two or three words
/// mid-sentence ("I'm a… I'm a very rare sort of bear") comes out of the
/// grid as added words. But a run of added words that is exactly the
/// words just read, picked up where it left off, has only one reading: the
/// reader went back. Any words before the repeat that are not part of it
/// (the "the" of "took the… mister bucket took his hat") stay added, as the
/// false start they are. One word said twice is left as added words: that
/// is a stammer, and a one-word pass would be a cut mid-phrase for nothing.
fn restarts(steps: Vec<Step>, heard: &[&str], targets: &[Target<'_>], hints: &Hints) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::with_capacity(steps.len());
    let mut k = 0;
    while k < steps.len() {
        if !matches!(steps[k], Step::Insert { .. }) {
            out.push(steps[k]);
            k += 1;
            continue;
        }
        let mut end = k;
        while end < steps.len() && matches!(steps[end], Step::Insert { .. }) {
            end += 1;
        }
        let run: Vec<usize> = steps[k..end]
            .iter()
            .map(|s| match *s {
                Step::Insert { heard: h } => h,
                _ => unreachable!("the run holds only insertions"),
            })
            .collect();
        let resumes = match (out.last(), steps.get(end)) {
            (Some(&Step::Read { token: before, .. }), Some(&Step::Read { token: next, .. }))
                if next == before + 1 =>
            {
                Some(next)
            }
            _ => None,
        };
        let repeat = resumes.and_then(|next| {
            (0..run.len().saturating_sub(1)).find_map(|offset| {
                let words = &run[offset..];
                let n = words.len();
                let fits = n <= next
                    && hints.forbid.binary_search(&words[0]).is_err()
                    && words.iter().zip(&targets[next - n..next]).all(|(&h, t)| {
                        !t.wildcard && !is_filler(heard[h]) && same_word(heard[h], t.text)
                    });
                fits.then_some((offset, next))
            })
        });
        // The grid may just as well have put the first reading among the
        // added words and the second on the script: the same repeat, seen
        // from its other end.
        let ahead = || {
            let Some(&Step::Read { token: next, .. }) = steps.get(end) else {
                return None;
            };
            (0..run.len().saturating_sub(1)).find_map(|offset| {
                let words = &run[offset..];
                let n = words.len();
                let reread = steps.get(end..end + n)?;
                let fits = next + n <= targets.len()
                    && hints.forbid.binary_search(&(words[n - 1] + 1)).is_err()
                    && reread
                        .iter()
                        .zip(next..)
                        .all(|(s, token)| matches!(*s, Step::Read { token: t, .. } if t == token))
                    && words.iter().zip(&targets[next..next + n]).all(|(&h, t)| {
                        !t.wildcard && !is_filler(heard[h]) && same_word(heard[h], t.text)
                    });
                fits.then_some((offset, next))
            })
        };
        match (repeat, repeat.is_none().then(ahead).flatten()) {
            (Some((offset, next)), _) => {
                let n = run.len() - offset;
                out.extend(run[..offset].iter().map(|&h| Step::Insert { heard: h }));
                out.push(Step::Jump {
                    from: next,
                    to: next - n,
                });
                out.extend(
                    run[offset..]
                        .iter()
                        .zip(next - n..)
                        .map(|(&h, token)| Step::Read { heard: h, token }),
                );
            }
            (None, Some((offset, next))) => {
                let n = run.len() - offset;
                out.extend(run[..offset].iter().map(|&h| Step::Insert { heard: h }));
                out.extend(
                    run[offset..]
                        .iter()
                        .zip(next..)
                        .map(|(&h, token)| Step::Read { heard: h, token }),
                );
                out.push(Step::Jump {
                    from: next + n,
                    to: next,
                });
            }
            (None, None) => out.extend_from_slice(&steps[k..end]),
        }
        k = end;
    }
    out
}

/// One route through the grid. With `start_by`, the route may begin only at
/// a token up to that one; otherwise anywhere.
fn route_once(heard: &[&str], targets: &[Target<'_>], costs: Costs, hints: &Hints, start_by: Option<usize>) -> Vec<Step> {
    let n = heard.len();
    let m = targets.len();
    if n == 0 {
        return Vec::new();
    }
    if m == 0 {
        return (0..n).map(|heard| Step::Insert { heard }).collect();
    }
    let grid = Grid::new(heard, targets, costs, hints);

    // Forward, keeping checkpoints.
    // Far more than any route costs, but finite, so the running minima in
    // the grid stay ordinary numbers.
    let start: Vec<f32> = (0..=m).map(|j| if start_by.is_some_and(|s| j > s) { 1e9 } else { 0.0 }).collect();
    let mut checkpoints: Vec<Vec<f32>> = vec![start.clone()];
    let mut previous = start;
    let mut current = vec![0.0f32; m + 1];
    for i in 1..=n {
        grid.row(i, &previous, &mut current, None);
        std::mem::swap(&mut previous, &mut current);
        if i % CHECKPOINT == 0 {
            checkpoints.push(previous.clone());
        }
    }
    let mut j = (0..=m)
        .min_by(|&a, &b| previous[a].total_cmp(&previous[b]))
        .unwrap_or(0);

    // Backward, one block at a time.
    let mut steps = Vec::new();
    let mut i = n;
    // After a jump, the cell it came from must be left by its base move.
    let mut base_only = false;
    while i > 0 {
        let block = (i - 1) / CHECKPOINT;
        let first = block * CHECKPOINT;
        let rows = i - first;
        let mut cells = vec![0u8; rows * (m + 1)];
        let mut sources = vec![0u32; rows * (m + 1)];
        let mut row_prev = checkpoints[block].clone();
        let mut row_cur = vec![0.0f32; m + 1];
        for r in 0..rows {
            let span = r * (m + 1)..(r + 1) * (m + 1);
            grid.row(
                first + r + 1,
                &row_prev,
                &mut row_cur,
                Some((&mut cells[span.clone()], &mut sources[span])),
            );
            std::mem::swap(&mut row_prev, &mut row_cur);
        }
        while i > first {
            let r = i - first - 1;
            let cell = cells[r * (m + 1) + j];
            let final_move = if base_only { FINAL_BASE } else { cell & !3 };
            base_only = false;
            match final_move {
                FINAL_DELETE => {
                    j -= 1;
                    steps.push(Step::Delete { token: j });
                }
                FINAL_JUMP => {
                    let from = sources[r * (m + 1) + j] as usize;
                    steps.push(Step::Jump { from, to: j });
                    j = from;
                    base_only = true;
                }
                _ => {
                    if cell & 3 == BASE_READ {
                        j -= 1;
                        steps.push(Step::Read { heard: i - 1, token: j });
                    } else {
                        steps.push(Step::Insert { heard: i - 1 });
                    }
                    i -= 1;
                }
            }
        }
    }
    steps.reverse();
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(words: &[&'static str]) -> Vec<Target<'static>> {
        words
            .iter()
            .enumerate()
            .map(|(k, w)| Target {
                text: w,
                wildcard: false,
                repeated_nearby: false,
                sentence_start: k == 0,
            })
            .collect()
    }

    fn summary(steps: &[Step], heard: &[&str], script: &[&str]) -> String {
        steps
            .iter()
            .map(|s| match *s {
                Step::Read { heard: h, token } if heard[h] == script[token] => script[token].to_string(),
                Step::Read { heard: h, token } => format!("{}>{}", script[token], heard[h]),
                Step::Insert { heard: h } => format!("+{}", heard[h]),
                Step::Delete { token } => format!("-{}", script[token]),
                Step::Jump { from, to } => format!("<{from}:{to}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn distance_is_normalised_edit_distance() {
        assert_eq!(distance("cat", "cat"), 0.0);
        assert!((distance("cat", "cut") - 1.0 / 3.0).abs() < 1e-6);
        assert_eq!(distance("abc", "xyz"), 1.0);
        assert_eq!(distance("", "ab"), 1.0);
    }

    #[test]
    fn a_clean_read_is_one_monotone_route() {
        let script = ["the", "cat", "sat", "on", "the", "mat"];
        let heard = script;
        let steps = route(&heard, &targets(&script), Costs::default());
        assert_eq!(summary(&steps, &heard, &script), "the cat sat on the mat");
    }

    #[test]
    fn misreadings_skips_and_fillers_are_steps_not_jumps() {
        let script = ["the", "cat", "sat", "on", "the", "mat"];
        let heard = ["the", "dog", "um", "sat", "the", "mat"];
        let steps = route(&heard, &targets(&script), Costs::default());
        assert_eq!(summary(&steps, &heard, &script), "the cat>dog +um sat -on the mat");
    }

    #[test]
    fn the_person_can_force_a_retake_or_forbid_one() {
        let script = ["so", "mister", "bucket", "took", "his", "hat", "off"];
        // "so mister bucket took the / mister bucket took his hat off".
        let heard = [
            "so", "mister", "bucket", "took", "the", "mister", "bucket", "took", "his", "hat",
            "off",
        ];
        let t = targets(&script);
        let forced = route_with(
            &heard,
            &t,
            Costs::default(),
            &Hints {
                force: vec![5],
                forbid: vec![],
            },
        );
        assert_eq!(
            summary(&forced, &heard, &script),
            "so mister bucket took +the <4:1 mister bucket took his hat off"
        );
        let kept = route_with(
            &heard,
            &t,
            Costs::default(),
            &Hints {
                force: vec![],
                forbid: vec![4, 5, 6],
            },
        );
        assert!(
            !kept.iter().any(|s| matches!(s, Step::Jump { .. })),
            "{}",
            summary(&kept, &heard, &script)
        );

        let mut long: Vec<&str> = script.to_vec();
        long.extend_from_slice(&script);
        let free = route(&long, &t, Costs::default());
        assert!(free.iter().any(|s| matches!(s, Step::Jump { .. })));
        let kept = route_with(
            &long,
            &t,
            Costs::default(),
            &Hints {
                force: vec![],
                forbid: (0..=long.len()).collect(),
            },
        );
        assert!(
            !kept.iter().any(|s| matches!(s, Step::Jump { .. })),
            "{}",
            summary(&kept, &long, &script)
        );
    }

    #[test]
    fn a_retake_of_a_sentence_half_is_a_backward_jump() {
        let script = [
            "nobody", "has", "ever", "found", "a", "reliable", "way", "to", "notice", "it", "from", "the", "inside",
        ];
        // The whole sentence, then the second half again.
        let mut heard: Vec<&str> = script.to_vec();
        heard.extend_from_slice(&script[6..]);
        let steps = route(&heard, &targets(&script), Costs::default());
        let jumps: Vec<_> = steps.iter().filter(|s| matches!(s, Step::Jump { .. })).collect();
        assert_eq!(jumps, [&Step::Jump { from: 13, to: 6 }]);
        assert_eq!(steps.iter().filter(|s| matches!(s, Step::Read { .. })).count(), heard.len());
    }

    #[test]
    fn a_short_repeat_is_cheaper_as_insertions() {
        let script = ["the", "experiment", "was", "a", "success"];
        let heard = ["the", "exper", "the", "experiment", "was", "a", "success"];
        let steps = route(&heard, &targets(&script), Costs::default());
        assert!(steps.iter().all(|s| !matches!(s, Step::Jump { .. })), "{steps:?}");
    }

    #[test]
    fn repetition_written_in_the_script_is_not_a_retake() {
        let script = ["very", "very", "good", "we", "will", "fight", "we", "will", "fight", "on"];
        let heard = script;
        let mut t = targets(&script);
        for k in [3, 4, 5, 6, 7, 8] {
            t[k].repeated_nearby = true;
        }
        let steps = route(&heard, &t, Costs::default());
        assert!(steps.iter().all(|s| matches!(s, Step::Read { .. })), "{steps:?}");
    }

    #[test]
    fn a_reread_of_the_words_just_read_is_a_retake_however_short() {
        let script = ["chest", "i'm", "a", "very", "rare", "sort", "of", "bear"];
        let heard = [
            "chest", "im", "a", "i'm", "a", "very", "rare", "sort", "of", "bear",
        ];
        let steps = route(&heard, &targets(&script), Costs::default());
        assert_eq!(
            summary(&steps, &heard, &script),
            "chest i'm>im a <3:1 i'm a very rare sort of bear"
        );

        // With a false start before the repeat, which stays added.
        let script = ["so", "mister", "bucket", "took", "his", "hat", "off"];
        let heard = [
            "so", "mister", "bucket", "took", "the", "mister", "bucket", "took", "his", "hat",
            "off",
        ];
        let steps = route(&heard, &targets(&script), Costs::default());
        assert_eq!(
            summary(&steps, &heard, &script),
            "so mister bucket took +the <4:1 mister bucket took his hat off"
        );

        // One word twice is a stammer, not a retake.
        let script = ["the", "cat", "sat", "down"];
        let heard = ["the", "cat", "cat", "sat", "down"];
        let steps = route(&heard, &targets(&script), Costs::default());
        assert!(
            !steps.iter().any(|s| matches!(s, Step::Jump { .. })),
            "{}",
            summary(&steps, &heard, &script)
        );
    }

    #[test]
    fn an_aside_before_the_first_line_stays_before_it() {
        // From a real recording: the reader's remark before the chapter was
        // routed onto its last sentence, which shares "the" and "on" with
        // it, and then jumped back to the start.
        let script = [
            "mister",
            "and",
            "missus",
            "brown",
            "first",
            "met",
            "paddington",
            "on",
            "a",
            "railway",
            "platform",
            "he",
            "looked",
            "at",
            "the",
            "writing",
            "on",
            "the",
            "label",
            "it",
            "said",
            "simply",
            "please",
            "look",
            "after",
            "this",
            "bear",
            "thank",
            "you",
        ];
        let mut heard = vec![
            "this", "is", "gonna", "be", "going", "straight", "down", "the", "tube", "it", "said",
        ];
        heard.extend_from_slice(&script);
        let steps = route(&heard, &targets(&script), Costs::default());
        let text = summary(&steps, &heard, &script);
        assert!(
            !steps.iter().any(|s| matches!(s, Step::Jump { .. })),
            "{text}"
        );
        assert!(text.starts_with("+this +is +gonna"), "{text}");
    }

    #[test]
    fn a_title_said_before_the_chapter_is_not_a_read_of_its_last_line() {
        // From the same recording: the title, said before chapter one,
        // ends with the chapter's last line and was routed onto it, with a
        // jump back to the start.
        let mut script: Vec<&str> = ["mister", "and", "missus", "brown", "first", "met", "paddington", "on", "a", "railway", "platform"]
            .repeat(6);
        script.extend(["please", "look", "after", "this", "bear", "thank", "you"]);
        let mut heard = vec!["a", "bear", "called", "paddington", "chapter", "one", "please", "look", "after", "this", "bear"];
        heard.extend_from_slice(&script);
        let mut t = targets(&script);
        for target in &mut t[..66] {
            target.repeated_nearby = true;
        }
        let steps = route(&heard, &t, Costs::default());
        let text = summary(&steps, &heard, &script);
        assert!(!steps.iter().any(|s| matches!(s, Step::Jump { .. })), "{text}");
        assert!(text.starts_with("+a +bear +called"), "{text}");

        // Nor is one that matches a line near the start.
        let script = [
            "mister", "and", "missus", "brown", "first", "met", "paddington", "on", "a", "railway", "platform", "in",
            "fact", "that", "was", "how", "he", "came", "to", "have", "such", "an", "unusual", "name", "for", "a",
            "bear", "for", "paddington", "was", "the", "name", "of", "the", "station",
        ];
        let mut heard = vec!["a", "bear", "called", "paddington", "chapter", "one"];
        heard.extend_from_slice(&script);
        let steps = route(&heard, &targets(&script), Costs::default());
        let text = summary(&steps, &heard, &script);
        assert!(!steps.iter().any(|s| matches!(s, Step::Jump { .. })), "{text}");

        // A whole take read before a second one keeps its jump.
        let script = ["the", "cat", "sat", "on", "the", "mat"].repeat(12);
        let mut heard: Vec<&str> = script[40..].to_vec();
        heard.extend_from_slice(&script);
        let steps = route(&heard, &targets(&script), Costs::default());
        assert!(steps.iter().any(|s| matches!(s, Step::Jump { .. })));
    }

    #[test]
    fn the_route_starts_and_ends_anywhere_in_the_script() {
        let script = ["one", "two", "three", "four", "five", "six"];
        let heard = ["three", "four"];
        let steps = route(&heard, &targets(&script), Costs::default());
        assert_eq!(summary(&steps, &heard, &script), "three four");
    }

    #[test]
    fn checkpointing_gives_the_same_route_as_a_single_block() {
        // Long enough to cross several checkpoints, with retakes in it.
        let base: Vec<String> = (0..300).map(|k| format!("w{k}x")).collect();
        let script: Vec<&str> = base.iter().map(String::as_str).collect();
        let mut heard: Vec<&str> = Vec::new();
        heard.extend_from_slice(&script[..140]);
        heard.extend_from_slice(&script[120..260]);
        heard.extend_from_slice(&script[250..]);
        let t: Vec<Target> = script
            .iter()
            .map(|w| Target {
                text: w,
                wildcard: false,
                repeated_nearby: false,
                sentence_start: false,
            })
            .collect();
        let steps = route(&heard, &t, Costs::default());
        let jumps: Vec<_> = steps
            .iter()
            .filter_map(|s| match s {
                Step::Jump { from, to } => Some((*from, *to)),
                _ => None,
            })
            .collect();
        assert_eq!(jumps, [(140, 120), (260, 250)]);
        assert_eq!(steps.iter().filter(|s| matches!(s, Step::Read { .. })).count(), heard.len());
    }
}
