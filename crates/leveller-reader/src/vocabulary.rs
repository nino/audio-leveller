//! The script's rare words, and hearing them when the audio allows.
//!
//! The acoustic model spells what it hears letter by letter, and what it
//! learned about spelling it learned from LibriSpeech. A common word it spells
//! well; a name it has never seen ("Keerthi") it spells the way English would
//! ("kirthy"), every time. The analysis then compares that spelling with the
//! script and either flags a misreading or files it as a near miss, and the
//! person is shown a word nobody said.
//!
//! The usual remedy is to tell the decoder which words to expect: keyword
//! boosting, or contextual biasing, which adds a bonus to any hypothesis that
//! spells one of them. Here that is done after the greedy reading rather than
//! inside a beam search. For each heard word, or two or three heard words close
//! together (a model that has never seen a name often hears it as two short
//! words), the rare words that are spelled alike are forced onto the same
//! frames, and [`ctc::margin`] says how much worse each explains the audio
//! than what was heard. A join must also be about as long as the word: see
//! [`EXTRA_LETTERS`]. Where the best of them is within [`BOOST`] nats per
//! letter, it replaces what was heard. A beam search with a boosting trie
//! would come to the same answer for one word at a time; this is far less code,
//! reuses the scoring the analysis already trusts, and never touches a word
//! that is not near a rare one.
//!
//! Only rare words, because boosting is a thumb on the scale. The greedy
//! reading is the one witness that has not been told what to expect, and a
//! boost on every script word would talk it into hearing the script wherever
//! the reader came close, which is where misreadings live. A rare word is one
//! that is not among the 43,000 most common English words in SCOWL (sizes 10
//! to 35, American and British spellings; `data/SCOWL-Copyright`), which is
//! mostly names, foreign words and coinages: the words the model cannot spell.

use std::collections::HashSet;
use std::sync::OnceLock;

use crate::analysis::MARGIN_MISREAD;
use crate::ctc::{self, Emissions, Heard};
use crate::route::distance;
use crate::script::ScriptDoc;

/// How much worse, in nats per letter, a rare word may explain the audio than
/// the greedy reading did and still be heard. The same figure the analysis
/// uses to call a reading clearly different from the written word: a rare word
/// that the analysis would not have called a misreading is heard as written,
/// and one that it would have is left for the person to judge.
pub const BOOST: f32 = MARGIN_MISREAD;

/// How far apart two heard words may be and still be one word heard in
/// pieces, in frames: 160 ms, shorter than any pause a reader leaves between
/// words on purpose.
const JOIN_GAP: usize = 8;

/// The most heard words one rare word may be made from.
const MOST_PIECES: usize = 3;

/// How different, as a normalised edit distance, what was heard may be from a
/// rare word and still be worth asking the model about. Loose, because the
/// model's spelling of a name can be wild ("curthy" for "keerthi" is 0.57);
/// the margin is what decides.
const SPELLING_GATE: f32 = 0.6;

/// How many more letters than a rare word a join of heard words may hold.
/// A name heard in pieces is heard with about its own letters ("keer thi"),
/// so a join much longer than the name is words of their own with the
/// name's letters among them. [`ctc::margin`] cannot tell the two apart: it
/// charges a spelling for heard letters around its span, not between its own
/// letters, so "mary" forced onto "small fairy" sat on the m, a, r and y in
/// it at no cost, and a retake of "a small furry object" lost two words.
/// One letter of slack, for a model that hears a letter twice or adds one
/// at a break.
const EXTRA_LETTERS: usize = 1;

/// Shorter than this, a word is too easily found inside other words.
const SHORTEST: usize = 3;

fn common() -> &'static HashSet<&'static str> {
    static WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    WORDS.get_or_init(|| include_str!("../data/common-words.txt").lines().collect())
}

/// Whether a spoken word is among the common ones. Apostrophes are left out on
/// both sides, so "Keerthi's" is as rare as "Keerthi" and "don't" as common
/// as "dont".
pub fn is_common(word: &str) -> bool {
    let bare: String = word.chars().filter(|c| *c != '\'').flat_map(char::to_lowercase).collect();
    common().contains(bare.as_str())
}

/// The script's rare words, as the model would spell them, each once, in the
/// order they first appear.
pub fn rare_words(script: &ScriptDoc) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut words = Vec::new();
    for w in &script.words {
        if w.wildcard {
            continue;
        }
        for token in &w.spoken {
            if token.chars().count() >= SHORTEST
                && ctc::spell(token).is_some()
                && !is_common(token)
                && seen.insert(token.clone())
            {
                words.push(token.clone());
            }
        }
    }
    words
}

/// The greedy reading, with any stretch that one of `vocabulary`'s words
/// explains nearly as well replaced by that word.
pub fn boost(emissions: &Emissions, heard: &[Heard], vocabulary: &[String]) -> Vec<Heard> {
    let spelled: Vec<(&str, Vec<usize>)> = vocabulary
        .iter()
        .filter_map(|w| Some((w.as_str(), ctc::spell(w)?)))
        .collect();
    if spelled.is_empty() {
        return heard.to_vec();
    }
    let mut out = Vec::with_capacity(heard.len());
    let mut i = 0;
    while i < heard.len() {
        let found = best_at(emissions, &heard[i..], &spelled).filter(|&(word, pieces, _)| {
            // A join that a later start makes as well, without this piece,
            // does not need it: "a champoor" is "a shampooer", not
            // "shampooer" alone with the "a" swallowed.
            pieces == 1
                || !best_at(emissions, &heard[i + 1..], &spelled).is_some_and(|(w, p, _)| w == word && p == pieces - 1)
        });
        match found {
            Some((word, pieces, _)) => {
                let (start, end) = (heard[i].start, heard[i + pieces - 1].end);
                out.push(Heard {
                    text: word.to_string(),
                    start,
                    end,
                    score: emissions.clarity(start, end),
                });
                i += pieces;
            }
            None => {
                out.push(heard[i].clone());
                i += 1;
            }
        }
    }
    out
}

/// The rare word that the heard words starting at `heard[0]` should be, how
/// many of them it takes and its margin, or `None` to keep what was heard.
fn best_at<'a>(emissions: &Emissions, heard: &[Heard], spelled: &[(&'a str, Vec<usize>)]) -> Option<(&'a str, usize, f32)> {
    if heard.is_empty() || spelled.iter().any(|(w, _)| *w == heard[0].text) {
        // Already heard as written.
        return None;
    }
    let mut best: Option<(f32, &str, usize)> = None;
    let mut joined = String::new();
    let from = heard[0].start;
    let lo = from.saturating_sub(2);
    let reach = heard.iter().take(MOST_PIECES).map(|h| h.end).max().unwrap_or(from);
    let span = joined_up(emissions, lo, (reach + 2).min(emissions.frames));
    for pieces in 1..=MOST_PIECES.min(heard.len()) {
        let last = &heard[pieces - 1];
        if pieces > 1
            && (last.start.saturating_sub(heard[pieces - 2].end) > JOIN_GAP || spelled.iter().any(|(w, _)| *w == last.text))
        {
            // Too far apart to be one word, or the next piece is already a
            // rare word heard as written ("a shampooer"), which a join would
            // only take a word away from.
            break;
        }
        joined.push_str(&last.text);
        for (word, letters) in spelled {
            if distance(&joined, word) > SPELLING_GATE {
                continue;
            }
            if pieces > 1 && joined.chars().count() > word.chars().count() + EXTRA_LETTERS {
                continue;
            }
            let Some(margin) = ctc::margin(&span, from - lo, (last.end - lo).min(span.frames), std::slice::from_ref(letters)) else {
                continue;
            };
            // Fewer pieces win a tie: the join has to earn its extra words.
            if margin < BOOST && best.is_none_or(|(m, _, _)| margin < m) {
                best = Some((margin, word, pieces));
            }
        }
    }
    best.map(|(margin, word, pieces)| (word, pieces, margin))
}

/// Frames `lo..hi`, with the word separator counted as silence. Whether the
/// model put a word break inside a name it heard in pieces says nothing about
/// which letters were said, so it is not held against the name: the
/// separator's probability goes to the blank, which the forced spelling may
/// use, and the separator itself can no longer be anyone's best reading.
fn joined_up(emissions: &Emissions, lo: usize, hi: usize) -> Emissions {
    let mut logp = Vec::with_capacity((hi - lo) * emissions.symbols);
    for t in lo..hi {
        let mut row = emissions.row(t).to_vec();
        let (blank, gap) = (row[ctc::BLANK], row[ctc::SEPARATOR]);
        let top = blank.max(gap);
        row[ctc::BLANK] = top + ((blank - top).exp() + (gap - top).exp()).ln();
        row[ctc::SEPARATOR] = f32::NEG_INFINITY;
        logp.extend(row);
    }
    Emissions::new(emissions.frame_sec, emissions.symbols, logp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctc::{VOCAB, greedy, symbol};
    use crate::synthetic::emissions_for;

    /// Emissions for a name the model cannot spell: sure of each letter of
    /// `heard`, but giving `meant`'s letter, where it differs, a
    /// log-probability of `doubt` rather than the usual -6.
    fn misspelled(heard: &str, meant: &str, doubt: f32) -> Emissions {
        let mut e = emissions_for(&format!("..{heard}.."), 2);
        // Two frames of silence, then three frames a letter: two of it and
        // a blank.
        for (k, (h, m)) in heard.chars().zip(meant.chars()).enumerate() {
            if h != m {
                let first = 4 + 3 * k;
                for f in first..first + 2 {
                    e.logp[f * VOCAB.len() + symbol(m).expect("a letter")] = doubt;
                }
            }
        }
        e
    }

    #[test]
    fn names_and_coinages_are_rare_and_everyday_words_are_not() {
        let doc = ScriptDoc::parse("Keerthi took the chocolate to Oompa-Loompa land. Keerthi's friend didn't mind.");
        let rare = rare_words(&doc);
        assert!(rare.contains(&"keerthi".to_string()), "{rare:?}");
        assert!(rare.contains(&"keerthi's".to_string()));
        assert!(!rare.iter().any(|w| ["took", "the", "chocolate", "land", "friend", "didn't", "mind"].contains(&w.as_str())));
        assert_eq!(rare.iter().filter(|w| *w == "keerthi").count(), 1, "each once");
    }

    #[test]
    fn a_name_spelled_the_english_way_is_heard_as_written() {
        // "keerthi" heard as "keerthy": the model was nearly as sure of the
        // "i" as of the "y".
        let e = misspelled("keerthy", "keerthi", -0.6);
        let heard = greedy(&e);
        assert_eq!(heard[0].text, "keerthy");
        let boosted = boost(&e, &heard, &["keerthi".to_string()]);
        assert_eq!(boosted.len(), 1);
        assert_eq!(boosted[0].text, "keerthi");
        assert_eq!((boosted[0].start, boosted[0].end), (heard[0].start, heard[0].end));
    }

    #[test]
    fn a_name_heard_in_two_pieces_is_put_back_together() {
        let e = emissions_for("..keer thi..", 2);
        let heard = greedy(&e);
        assert_eq!(heard.len(), 2);
        let boosted = boost(&e, &heard, &["keerthi".to_string()]);
        let texts: Vec<_> = boosted.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, ["keerthi"]);
    }

    #[test]
    fn a_different_word_is_not_talked_into_the_name() {
        // Clearly "kathy": the written spelling's letters are as unlikely as
        // any other letter.
        let e = emissions_for("..kathy..", 2);
        let heard = greedy(&e);
        let boosted = boost(&e, &heard, &["keerthi".to_string()]);
        assert_eq!(boosted, heard);
    }

    #[test]
    fn a_word_before_the_name_is_not_swallowed_by_it() {
        let e = emissions_for("..a keer thi..", 2);
        let heard = greedy(&e);
        let boosted = boost(&e, &heard, &["keerthi".to_string()]);
        let texts: Vec<_> = boosted.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, ["a", "keerthi"]);
    }

    #[test]
    fn words_far_apart_are_not_joined() {
        let e = emissions_for("..keer.......... thi..", 2);
        let heard = greedy(&e);
        let boosted = boost(&e, &heard, &["keerthi".to_string()]);
        assert_eq!(boosted, heard);
    }

    #[test]
    fn two_clear_words_are_not_joined_into_a_short_name_spelled_inside_them() {
        // Nino's "made out a small furry objects": the transcriber heard
        // "small fairy" and put "small" after its "s". "mary" can be spelled
        // from the m, a, r and y in what is left, and the letters between
        // them sit inside its span, where its margin does not look.
        let e = emissions_for("..small fairy..", 2);
        let mut heard = greedy(&e);
        heard[0].start += 3;
        let boosted = boost(&e, &heard, &["mary".to_string()]);
        assert_eq!(boosted, heard);
    }

    #[test]
    fn a_name_whose_second_piece_was_misspelled_is_still_put_together() {
        // "keer fey", with t, h and i nearly as likely as f, e and y.
        let mut e = emissions_for("..keer fey..", 2);
        // Where greedy hears "fey", each letter is two frames and a blank.
        let fey = greedy(&e)[1].start;
        for (k, c) in "thi".chars().enumerate() {
            let first = fey + 3 * k;
            for f in first..first + 2 {
                e.logp[f * VOCAB.len() + symbol(c).expect("a letter")] = -0.6;
            }
        }
        let heard = greedy(&e);
        assert_eq!(heard.len(), 2);
        let boosted = boost(&e, &heard, &["keerthi".to_string()]);
        let texts: Vec<_> = boosted.iter().map(|h| h.text.as_str()).collect();
        assert_eq!(texts, ["keerthi"]);
    }

    #[test]
    fn a_clear_word_between_two_pieces_of_a_name_is_not_swallowed() {
        let e = emissions_for("..mar zz y..", 2);
        let heard = greedy(&e);
        assert_eq!(boost(&e, &heard, &["mary".to_string()]), heard);
    }

    #[test]
    fn nothing_to_expect_changes_nothing() {
        let e = emissions_for("..the cat..", 2);
        let heard = greedy(&e);
        assert_eq!(boost(&e, &heard, &[]), heard);
    }
}
