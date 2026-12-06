//! Words from a transcriber other than the aligner, as heard words.
//!
//! A transducer such as Parakeet writes what it heard the way a person would
//! write it: capitals, punctuation, "1984", "Mr". Everything downstream
//! compares heard words with the script's *spoken* forms, letter by letter in
//! the aligner's alphabet, so each written word is put through the same
//! expansion the script is, and its time is turned into the aligner's frames.

use crate::ctc::{self, Emissions, Heard};
use crate::script::spoken_form;

/// Titles a transcriber writes without their full stop, the British way,
/// which the script's expansion only reads as titles with one.
const TITLES: [&str; 4] = ["mr", "mrs", "ms", "dr"];

/// A word as a transcriber wrote it, with its time in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Written {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

/// How far either side of a transcriber's time for a word its letters are
/// looked for, in aligner frames: 100 ms, more than a transducer's 80 ms step.
const SLACK: usize = 5;

/// Below this mean log-probability the aligner did not hear the word's letters
/// where the transcriber put it (a whisper, noise, or the two disagreeing), and
/// a forced placement would be anywhere.
const PLACEABLE: f32 = -4.0;

/// The transcriber's words as heard words on `emissions`' frames.
///
/// A transducer's times are coarse: one step every 80 ms, and a word "ends"
/// when the duration of its last piece runs out, which can be well into the
/// pause after it. Every later step measures spans in 20 ms frames (the
/// vocabulary boost counts letters outside the span as unexplained), so each
/// word is placed again by forcing its own spelling onto the aligner's frames
/// near where the transcriber put it. Where that fails, a word whose expansion
/// is several spoken words ("1984") shares its time among them in proportion
/// to their length. A word with nothing the aligner can spell is left out, as
/// the greedy reading would never have produced it either.
pub fn heard(emissions: &Emissions, words: &[Written]) -> Vec<Heard> {
    let mut out: Vec<Heard> = Vec::new();
    for (k, w) in words.iter().enumerate() {
        let bare = w.text.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
        let text = if TITLES.contains(&bare.as_str()) { format!("{bare}.") } else { w.text.clone() };
        let (spoken, _) = spoken_form(&text);
        let spoken: Vec<String> = spoken.into_iter().filter(|t| ctc::spell(t).is_some()).collect();
        let letters: usize = spoken.iter().map(|t| t.chars().count()).sum();
        if letters == 0 {
            continue;
        }
        let (from, to) = (emissions.frame_at(w.start), emissions.frame_at(w.end));
        let spelled: Option<Vec<Vec<usize>>> = spoken.iter().map(|t| ctc::spell(t)).collect();
        // Never into the frames of the word before, nor past the start of the
        // next: a short word looked for with slack either side would
        // otherwise be found inside its neighbour ("as a" with both on "as").
        let floor = out.last().map_or(0, |h| h.end);
        let ceiling = words.get(k + 1).map_or(emissions.frames, |n| emissions.frame_at(n.start));
        let (lo, hi) = (from.saturating_sub(SLACK).max(floor), (to + SLACK).min(ceiling.max(to)));
        let placed = spelled
            .and_then(|s| ctc::force_align(emissions, lo, hi, &s))
            .filter(|placed| placed.iter().all(|p| p.score > PLACEABLE));
        if let Some(placed) = placed {
            for (token, p) in spoken.into_iter().zip(placed) {
                out.push(Heard {
                    text: token,
                    start: p.start,
                    end: p.end,
                    score: emissions.clarity(p.start, p.end),
                });
            }
            continue;
        }
        // Shared out from after the word before, and only within the
        // recording: a transducer can put a word at its very last step.
        let from = from.max(floor);
        if from >= emissions.frames {
            continue;
        }
        let span = to.min(emissions.frames).saturating_sub(from) as f64;
        let mut done = 0;
        for token in spoken {
            let n = token.chars().count();
            // Never before the token before it, which a span shorter than
            // the tokens would otherwise put them on top of.
            let start = (from + (span * done as f64 / letters as f64).round() as usize).max(out.last().map_or(0, |h| h.end));
            done += n;
            let end = (from + (span * done as f64 / letters as f64).round() as usize).max(start + 1).min(emissions.frames);
            if start >= end {
                break;
            }
            out.push(Heard {
                text: token,
                start,
                end,
                score: emissions.clarity(start, end),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic::emissions_for;

    fn written(text: &str, start: f64, end: f64) -> Written {
        Written {
            text: text.to_string(),
            start,
            end,
        }
    }

    #[test]
    fn written_words_become_spoken_ones_on_the_aligners_frames() {
        // Silence: nothing to place the words on, so they share their times.
        let e = emissions_for(&".".repeat(200), 1);
        let h = heard(&e, &[written("Mr", 0.1, 0.3), written("Quilter's", 0.3, 0.8), written("1984.", 1.0, 2.0), written("—", 2.0, 2.1)]);
        let texts: Vec<_> = h.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["mister", "quilter's", "nineteen", "eighty", "four"]);
        assert_eq!((h[0].start, h[0].end), (5, 15));
        assert_eq!(h[2].start, 50);
        assert_eq!(h[4].end, 100);
        assert!(h.windows(2).all(|p| p[0].end <= p[1].start), "{h:?}");
    }

    #[test]
    fn words_with_no_room_left_are_not_stacked() {
        // Silence, so nothing is placed by its letters; "1984." has less time
        // than its three spoken words and starts before "so" ends.
        let e = emissions_for(&".".repeat(100), 1);
        let h = heard(&e, &[written("so", 0.2, 0.8), written("1984.", 0.6, 0.66)]);
        assert!(h.windows(2).all(|p| p[0].end <= p[1].start), "{h:?}");
        assert!(h.iter().all(|w| w.start < w.end));
    }

    #[test]
    fn a_word_at_the_very_end_stays_inside_the_recording() {
        let e = emissions_for(&".".repeat(50), 1);
        let h = heard(&e, &[written("so", 0.9, 1.0), written("Keerthi", 1.0, 1.08)]);
        assert!(h.iter().all(|w| w.start < w.end && w.end <= e.frames), "{h:?}");
    }

    #[test]
    fn a_word_is_placed_on_its_letters_not_on_the_transducers_coarse_time() {
        // "cat" is said at frames 10..19; the transducer says 0.16 to 0.56 s,
        // frames 8 to 28.
        let e = emissions_for("..........cat.........", 1);
        let h = heard(&e, &[written("Cat.", 0.16, 0.56)]);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].text, "cat");
        assert!(h[0].start >= 10 && h[0].end <= 17, "{h:?}");
    }
}
