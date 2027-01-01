//! Cutting the recording to an edit.
//!
//! A pure function of the samples and the [`Piece`] list, so nothing is ever
//! destroyed: changing a decision six edits later is a list operation, and the
//! source file is only ever read.
//!
//! The word boundaries routing found are seeds, not cut points. At each join:
//!
//! 1. **Silence search.** Within the room the piece allows (the pause beside
//!    the word, at most 0.4 s), move the edge to the quietest 20 ms. Inter-word
//!    gaps are 50–200 ms, so this is the silence scan of `leveller-dsp`'s
//!    segmenter at a much finer grain and with no minimum duration; at the
//!    segmenter's defaults it would find nothing here.
//! 2. **Zero crossing.** Within 2 ms, snap to a crossing, which removes most of
//!    the step a crossfade would otherwise have to hide. Every cut gets this,
//!    including the edges with no room to search: the far side of a comp,
//!    where an added pause opens the recording, and each loop of its tone.
//! 3. **Crossfade.** Equal-power, 10 ms: short enough not to smear a
//!    consonant, long enough to kill the click.
//!
//! Not done yet, and named so it is not forgotten: gain matching between two
//! passes recorded at different distances, a room-tone patch where the two
//! sides' noise floors differ, and setting the gap at a join to the reader's
//! own pause for that kind of boundary. The listening tests are what will say
//! which of those matter most.

use crate::edit::Piece;

const SEARCH_WINDOW_SEC: f64 = 0.02;
const SEARCH_HOP_SEC: f64 = 0.005;
const ZERO_CROSSING_SEC: f64 = 0.002;
const CROSSFADE_SEC: f64 = 0.010;

/// Where a piece of the recording landed in a render.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    /// Seconds into the render.
    pub at: f64,
    /// Seconds into the recording.
    pub start: f64,
    pub length: f64,
    /// The piece's [`Piece::fill`]: room tone for a pause added there.
    pub fill: Option<f64>,
}

/// The edit, rendered. The first `own` samples are the chapter's own
/// recording, and any after them what was recorded since: where it ends is
/// its end, not a cut, whether there are takes behind it or not.
pub fn render(channels: &[Vec<f32>], sample_rate: u32, own: usize, pieces: &[Piece]) -> Vec<Vec<f32>> {
    render_placed(channels, sample_rate, own, pieces).0
}

/// The edit, rendered, and where each piece landed in it. The places are
/// the ones the render made, not the pieces' own: every crossfade overlaps
/// two pieces and each settled edge moves, and over a chapter of joins the
/// difference is seconds, which a playhead drawn from the pieces would drift
/// by.
pub fn render_placed(channels: &[Vec<f32>], sample_rate: u32, own: usize, pieces: &[Piece]) -> (Vec<Vec<f32>>, Vec<Placed>) {
    let rate = f64::from(sample_rate);
    let length = channels.first().map_or(0, Vec::len);
    let at = |seconds: f64| ((seconds * rate).round().max(0.0) as usize).min(length);

    // An edge that carries straight on from its neighbour is not a cut, and
    // neither are the recording's own ends; every other edge is, window or
    // not, and lands on a zero crossing.
    let continues = |a: &Piece, b: &Piece| (a.end - b.start).abs() < 1e-9;
    let spans: Vec<(usize, usize, Option<f64>)> = pieces
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut start = at(p.start);
            let mut end = at(p.end);
            let cut_before = start > 0 && !(i > 0 && continues(&pieces[i - 1], p));
            let cut_after = end < length && end != own && !pieces.get(i + 1).is_some_and(|next| continues(p, next));
            if p.lead > 0.0 {
                start = settle(channels, at(p.start - p.lead), start, rate);
            } else if cut_before {
                start = settle(channels, start, start, rate);
            }
            if p.tail > 0.0 {
                end = settle(channels, end, at(p.end + p.tail), rate);
            } else if cut_after {
                end = settle(channels, end, end, rate);
            }
            (start, end.max(start), p.fill)
        })
        .filter(|(s, e, _)| e > s)
        .collect();

    // Where each span goes in the output, and how many samples it fades in
    // over the end of the one before. A span that carries straight on from
    // the one before is butted, since there is no join to hide.
    let fade = (CROSSFADE_SEC * rate) as usize;
    let mut layout: Vec<(usize, usize, usize, usize, Option<f64>)> = Vec::with_capacity(spans.len());
    let mut written = 0;
    let mut previous_end = None;
    for &(start, end, fill) in &spans {
        let len = end - start;
        let f = if written == 0 || previous_end == Some(start) { 0 } else { fade.min(len / 2).min(written / 2) };
        let place = written - f;
        layout.push((start, end, place, f, fill));
        written = place + len;
        previous_end = Some(end);
    }

    let rendered = channels
        .iter()
        .map(|channel| {
            let mut out: Vec<f32> = Vec::with_capacity(written);
            for &(start, end, place, f, _) in &layout {
                let piece = &channel[start..end];
                for k in 0..f {
                    let theta = (k as f64 + 0.5) / f as f64 * std::f64::consts::FRAC_PI_2;
                    let (fade_out, fade_in) = (theta.cos() as f32, theta.sin() as f32);
                    out[place + k] = out[place + k] * fade_out + piece[k] * fade_in;
                }
                out.extend_from_slice(&piece[f..]);
            }
            out
        })
        .collect();
    let placed = layout
        .iter()
        .map(|&(start, end, place, _, fill)| Placed {
            at: place as f64 / rate,
            start: start as f64 / rate,
            length: (end - start) as f64 / rate,
            fill,
        })
        .collect();
    (rendered, placed)
}

/// A stretch of the recording as it is, for playing back.
pub fn excerpt(channels: &[Vec<f32>], sample_rate: u32, start: f64, end: f64) -> Vec<Vec<f32>> {
    let rate = f64::from(sample_rate);
    channels
        .iter()
        .map(|c| {
            let a = ((start * rate).max(0.0) as usize).min(c.len());
            let b = ((end * rate).max(0.0) as usize).min(c.len()).max(a);
            c[a..b].to_vec()
        })
        .collect()
}

/// Where to cut between `from` and `to`: the quietest window, then the
/// nearest zero crossing.
///
/// Only the stretch the search can reach is mixed to mono. Mixing the whole
/// recording first was simpler, but every press of play renders the edit,
/// and for an hour of stereo that is hundreds of megabytes summed to look at
/// a few hundred milliseconds around each join.
fn settle(channels: &[Vec<f32>], from: usize, to: usize, rate: f64) -> usize {
    let length = channels.first().map_or(0, Vec::len);
    // One sample more than the crossing search reaches, so it looks at the
    // same samples it would in the whole recording.
    let reach = (ZERO_CROSSING_SEC * rate) as usize + 1;
    let lo = from.min(to).saturating_sub(reach);
    let hi = (from.max(to) + reach).min(length);
    let n = channels.len().max(1) as f32;
    let mono: Vec<f32> = (lo..hi).map(|i| channels.iter().map(|c| c[i]).sum::<f32>() / n).collect();
    let quiet = quietest(&mono, from - lo, to - lo, rate);
    lo + zero_crossing(&mono, quiet, rate)
}

/// The centre of the quietest short window between `from` and `to`.
fn quietest(mono: &[f32], from: usize, to: usize, rate: f64) -> usize {
    let window = ((SEARCH_WINDOW_SEC * rate) as usize).max(1);
    let hop = ((SEARCH_HOP_SEC * rate) as usize).max(1);
    let (from, to) = (from.min(to), to.max(from));
    if to - from < window {
        return (from + to) / 2;
    }
    let mut best = (f64::INFINITY, (from + to) / 2);
    let mut start = from;
    while start + window <= to {
        let energy: f64 = mono[start..start + window].iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
        if energy < best.0 {
            best = (energy, start + window / 2);
        }
        start += hop;
    }
    best.1
}

fn zero_crossing(mono: &[f32], around: usize, rate: f64) -> usize {
    let reach = (ZERO_CROSSING_SEC * rate) as usize;
    let lo = around.saturating_sub(reach).max(1);
    let hi = (around + reach).min(mono.len().saturating_sub(1));
    (lo..=hi)
        .filter(|&i| (mono[i - 1] <= 0.0) != (mono[i] <= 0.0))
        .min_by_key(|&i| i.abs_diff(around))
        .unwrap_or(around)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000;

    fn piece(start: f64, end: f64, lead: f64, tail: f64) -> Piece {
        Piece { start, end, lead, tail, fill: None }
    }

    #[test]
    fn the_whole_recording_as_one_piece_comes_back_unchanged() {
        let signal: Vec<f32> = (0..2000).map(|i| ((i as f32) * 0.37).sin()).collect();
        let out = render(std::slice::from_ref(&signal), RATE, usize::MAX, &[piece(0.0, 2.0, 0.0, 0.0)]);
        assert_eq!(out[0], signal, "a bypassed edit must be bit-identical");
        // With a take after it, too.
        let longer = [signal.clone(), vec![0.0; 1000], vec![0.3; 500]].concat();
        let out = render(&[longer], RATE, signal.len(), &[piece(0.0, 2.0, 0.0, 0.0)]);
        assert_eq!(out[0], signal);
    }

    #[test]
    fn a_cut_lands_in_the_silence_beside_the_word() {
        // Loud, then silent from 1.0 s to 1.2 s, then loud.
        let signal: Vec<f32> = (0..3000)
            .map(|i| if (1000..1200).contains(&i) { 0.0 } else { 0.5 * ((i as f32) * 0.9).sin() })
            .collect();
        // Keep up to the word ending at 0.98 s, with room to move into the
        // gap; then from 2.0 s.
        let out = render(&[signal], RATE, usize::MAX, &[piece(0.0, 0.98, 0.0, 0.3), piece(2.0, 3.0, 0.0, 0.0)]);
        let kept_first = out[0].len() - 1000 + 10;
        assert!(kept_first > 1000 && kept_first < 1200, "the cut moved into the silence: {kept_first}");
    }

    #[test]
    fn joins_are_crossfaded_not_butted() {
        let a = vec![1.0f32; 1000];
        let b = vec![-1.0f32; 1000];
        let signal: Vec<f32> = a.into_iter().chain(b).collect();
        let out = render(&[signal], RATE, usize::MAX, &[piece(0.0, 0.5, 0.0, 0.0), piece(1.5, 2.0, 0.0, 0.0)]);
        let steps = out[0].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(steps < 0.5, "no sample-to-sample jump of a full step: {steps}");
        assert_eq!(out[0].len(), 1000 - 10);
    }

    #[test]
    fn a_cut_with_no_room_to_move_still_lands_on_a_zero_crossing() {
        // Crossings a sample or two from where each cut is asked for.
        let signal: Vec<f32> = (0..3000)
            .map(|i| {
                let centre = if i < 1000 { 501.5 } else { 1498.5 };
                ((i as f32 - centre) * 0.02).sin()
            })
            .collect();
        let (_, placed) = render_placed(std::slice::from_ref(&signal), RATE, usize::MAX, &[piece(0.0, 0.5, 0.0, 0.0), piece(1.5, 3.0, 0.0, 0.0)]);
        let end = ((placed[0].start + placed[0].length) * f64::from(RATE)).round() as usize;
        let start = (placed[1].start * f64::from(RATE)).round() as usize;
        assert_eq!((end, start), (502, 1499), "both edges moved onto their crossings");
        // Its ends are the recording's own, and are left alone.
        assert_eq!(placed[0].start, 0.0);
        assert!((placed[1].start + placed[1].length - 3.0).abs() < 1e-9);
    }

    #[test]
    fn the_places_are_where_the_pieces_landed() {
        // No crossings, so the edges stay where they were asked to be.
        let signal: Vec<f32> = (0..3000).map(|i| if i % 2 == 0 { 0.5 } else { 0.25 }).collect();
        let (out, placed) = render_placed(&[signal], RATE, usize::MAX, &[piece(0.0, 0.5, 0.0, 0.0), piece(1.5, 2.0, 0.0, 0.0)]);
        assert_eq!(placed[0], Placed { at: 0.0, start: 0.0, length: 0.5, fill: None });
        // The second fades in over the last 10 ms of the first.
        assert_eq!(placed[1], Placed { at: 0.49, start: 1.5, length: 0.5, fill: None });
        assert_eq!(out[0].len(), 990);
    }
}
