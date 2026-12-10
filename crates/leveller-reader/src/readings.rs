//! Other ways of saying the script, found in what was heard.
//!
//! The aligner looks for one spelling of each script word: "2024" is
//! "twenty twenty four", "St." before a name is "saint", "don't" is "don't".
//! A reader may say any of these another way and still have read the script:
//! "two thousand and twenty four", "street" when it is a road, "do not". The
//! script keeps those other readings beside each word
//! ([`crate::script::ScriptWord::alternatives`]), and contractions are made
//! and undone here.
//!
//! A reading with as many words as the script's spelling needs nothing
//! before routing: the router pairs word with word, and the analysis checks
//! each pairing against every reading. One with a different number of words
//! would be routed as added or skipped words ("two thousand and" added, "four"
//! a misreading), so the heard words are rewritten to the script's spelling
//! before routing, spread over the same frames, and [`Said`] remembers what
//! was said for the report.
//!
//! A heard run is rewritten only where the script never has those words in
//! that order itself, the rule [`crate::analysis`] uses for joining a split
//! word: a script that says "do not" somewhere keeps every "do not" heard.
//!
//! Abbreviations and numbers said another way are the script read as written,
//! and nothing is reported. A contraction made or undone is a different
//! wording with the same meaning, so it is reported as minor, like "toward"
//! for "towards".

use std::collections::HashMap;

use crate::ctc::Heard;
use crate::script::{Boundary, ScriptDoc};

/// What was said, where heard words were rewritten to the script's spelling.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    /// As heard, words separated by spaces.
    pub text: String,
    /// The first rewritten word, as an index into the rewritten words, which
    /// names the rewrite.
    pub group: usize,
    /// The script's spelling it was rewritten to. Rewrites are made before
    /// routing, wherever heard words match some script word's other reading,
    /// so one vouches for a read only where the route puts it on words
    /// spelled this way.
    pub written: Vec<String>,
    /// A contraction made or undone, which the report calls minor.
    pub minor: bool,
}

/// Contractions that are other words without their apostrophe.
const WORDS_WITHOUT_APOSTROPHE: [&str; 14] = [
    "were", "well", "its", "ill", "hell", "shell", "wed", "shed", "lets", "cant", "wont", "id", "hed", "whos",
];

/// Contractions with "not" whose first part is not the word before the
/// apostrophe.
const IRREGULAR_NOT: [(&str, &str); 3] = [("won't", "will"), ("can't", "can"), ("shan't", "shall")];

/// Words that take "n't" as they are: "don't", "isn't".
const TAKES_NOT: [&str; 18] = [
    "do", "does", "did", "is", "are", "was", "were", "has", "have", "had", "would", "could",
    "should", "must", "need", "might", "dare", "ought",
];

/// Each other contracted ending, with the word it stands for and the words
/// that take it. Kept to the pronouns and question words that take each in
/// writing, because "John's" is as often possessive as "John is", and "'d"
/// stands for "would" or "had" (both are listed).
const ENDINGS: [(&str, &str, &[&str]); 8] = [
    ("'m", "am", &["i"]),
    ("'re", "are", &["you", "we", "they", "who", "what"]),
    (
        "'ve",
        "have",
        &[
            "i", "you", "we", "they", "who", "could", "would", "should", "might", "must",
        ],
    ),
    (
        "'ll",
        "will",
        &[
            "i", "you", "we", "they", "he", "she", "it", "that", "there", "who", "what",
        ],
    ),
    (
        "'d",
        "would",
        &[
            "i", "you", "we", "they", "he", "she", "it", "that", "there", "who",
        ],
    ),
    (
        "'d",
        "had",
        &[
            "i", "you", "we", "they", "he", "she", "it", "that", "there", "who",
        ],
    ),
    (
        "'s",
        "is",
        &[
            "it", "he", "she", "that", "there", "here", "what", "who", "where", "how", "when",
            "why",
        ],
    ),
    (
        "'s",
        "has",
        &["it", "he", "she", "that", "there", "who", "what"],
    ),
];

/// The two words a contraction stands for: "don't" is "do not", "I'd" is "I
/// would" or "I had". Empty for a word that is not one.
pub fn expansions(word: &str) -> Vec<[String; 2]> {
    let word = word.to_lowercase();
    let mut out = Vec::new();
    if let Some((_, first)) = IRREGULAR_NOT.iter().find(|(c, _)| *c == word) {
        out.push([(*first).to_string(), "not".to_string()]);
    } else if let Some(first) = word.strip_suffix("n't")
        && TAKES_NOT.contains(&first)
    {
        out.push([first.to_string(), "not".to_string()]);
    }
    if word == "let's" {
        out.push(["let".to_string(), "us".to_string()]);
    }
    for (ending, full, takes) in ENDINGS {
        if let Some(first) = word.strip_suffix(ending)
            && takes.contains(&first)
        {
            out.push([first.to_string(), full.to_string()]);
        }
    }
    out
}

/// The contraction of two words, when they have one: "do not" is "don't".
pub fn contraction(first: &str, second: &str) -> Option<String> {
    let (first, second) = (first.to_lowercase(), second.to_lowercase());
    if second == "not" {
        if let Some((c, _)) = IRREGULAR_NOT.iter().find(|(_, f)| *f == first) {
            return Some((*c).to_string());
        }
        return TAKES_NOT
            .contains(&first.as_str())
            .then(|| format!("{first}n't"));
    }
    if first == "let" && second == "us" {
        return Some("let's".into());
    }
    ENDINGS
        .iter()
        .find(|(_, full, takes)| *full == second && takes.contains(&first.as_str()))
        .map(|(ending, _, _)| format!("{first}{ending}"))
}

/// One way of saying some script tokens that the aligner does not look for.
struct Rewrite {
    said: Vec<String>,
    written: Vec<String>,
    minor: bool,
}

/// The heard words with each other reading of the script rewritten to the
/// script's spelling, and, beside each, what was said where it was.
pub fn rewrite(heard: &[Heard], script: &ScriptDoc) -> (Vec<Heard>, Vec<Option<Said>>) {
    // Without apostrophes, because the decoder drops them: a script with
    // "were" in it must not hear "we're" in every "were".
    let bare = |t: &str| t.replace('\'', "");
    let tokens: Vec<String> = script
        .words
        .iter()
        .flat_map(|w| w.spoken.iter().map(|t| bare(t)))
        .collect();
    let mut positions: HashMap<&str, Vec<usize>> = HashMap::new();
    for (k, t) in tokens.iter().enumerate() {
        positions.entry(t).or_default().push(k);
    }
    let in_script = |said: &[String]| {
        positions.get(bare(&said[0]).as_str()).is_some_and(|starts| {
            starts.iter().any(|&k| {
                tokens
                    .get(k..k + said.len())
                    .is_some_and(|run| run.iter().zip(said).all(|(a, b)| *a == bare(b)))
            })
        })
    };

    // Keyed by what is said; a reading that two words would claim with
    // different spellings is nobody's.
    let mut found: HashMap<Vec<String>, Option<Rewrite>> = HashMap::new();
    let mut offer = |r: Rewrite| {
        if r.said.is_empty() || r.said == r.written || in_script(&r.said) {
            return;
        }
        match found.get(&r.said) {
            None => {
                found.insert(r.said.clone(), Some(r));
            }
            Some(Some(existing)) if existing.written != r.written => {
                found.insert(r.said.clone(), None);
            }
            Some(_) => {}
        }
    };
    for (k, word) in script.words.iter().enumerate() {
        if word.wildcard {
            continue;
        }
        for alt in &word.alternatives {
            if alt.len() != word.spoken.len() {
                offer(Rewrite {
                    said: alt.clone(),
                    written: word.spoken.clone(),
                    minor: false,
                });
            }
        }
        if let [only] = word.spoken.as_slice() {
            for pair in expansions(only) {
                offer(Rewrite {
                    said: pair.to_vec(),
                    written: word.spoken.clone(),
                    minor: true,
                });
            }
            // Only within a phrase: "do? Not" said as "don't" drops a
            // question, which is not a contraction.
            if let Some(next) = script.words.get(k + 1)
                && word.boundary == Boundary::Word
                && let [second] = next.spoken.as_slice()
                && let Some(c) = contraction(only, second)
            {
                offer(Rewrite {
                    said: vec![c],
                    written: vec![only.clone(), second.clone()],
                    minor: true,
                });
            }
        }
    }
    let mut by_first: HashMap<String, Vec<Rewrite>> = HashMap::new();
    for r in found.into_values().flatten() {
        by_first
            .entry(r.said[0].replace('\'', ""))
            .or_default()
            .push(r);
    }
    for list in by_first.values_mut() {
        // The longest first, so "two thousand and twenty four" is not taken
        // for "two thousand" and three added words.
        list.sort_by_key(|r| std::cmp::Reverse(r.said.len()));
    }

    let mut out = Vec::with_capacity(heard.len());
    let mut said = Vec::with_capacity(heard.len());
    let mut i = 0;
    while i < heard.len() {
        let key = heard[i].text.replace('\'', "");
        let hit = by_first.get(&key).and_then(|list| {
            list.iter().find(|r| {
                heard.get(i..i + r.said.len()).is_some_and(|run| {
                    run.iter().zip(&r.said).all(|(h, s)| {
                        // The decoder drops apostrophes, so "dont" is "don't";
                        // but "were", "well" and "its" are words of their own,
                        // and a contraction spelled as one needs its
                        // apostrophe.
                        if s.contains('\'') && WORDS_WITHOUT_APOSTROPHE.contains(&s.replace('\'', "").as_str()) {
                            h.text == *s
                        } else {
                            // Otherwise the same word bar apostrophes, and no
                            // looser: "we could" is a letter from "we would",
                            // and so from "we'd".
                            h.text.replace('\'', "") == s.replace('\'', "")
                        }
                    })
                })
            })
        });
        let Some(r) = hit else {
            out.push(heard[i].clone());
            said.push(None);
            i += 1;
            continue;
        };
        let run = &heard[i..i + r.said.len()];
        let (start, end) = (run[0].start, run[run.len() - 1].end);
        let text = run
            .iter()
            .map(|h| h.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let score = run.iter().map(|h| h.score).sum::<f32>() / run.len() as f32;
        // The frames shared out in proportion to the letters of each written
        // word, as `crate::transcript` does for a word it cannot find.
        let letters: usize = r.written.iter().map(String::len).sum::<usize>().max(1);
        let span = end.saturating_sub(start);
        let group = out.len();
        let mut at = start;
        let mut so_far = 0;
        for (k, w) in r.written.iter().enumerate() {
            so_far += w.len();
            let stop = if k + 1 == r.written.len() {
                end
            } else {
                start + span * so_far / letters
            };
            out.push(Heard {
                text: w.clone(),
                start: at,
                end: stop.max(at),
                score,
            });
            said.push(Some(Said {
                text: text.clone(),
                group,
                written: r.written.clone(),
                minor: r.minor,
            }));
            at = stop.max(at);
        }
        i += r.said.len();
    }
    (out, said)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(words: &[&str]) -> Vec<Heard> {
        words
            .iter()
            .enumerate()
            .map(|(k, w)| Heard {
                text: (*w).to_string(),
                start: k * 10,
                end: k * 10 + 8,
                score: -0.1,
            })
            .collect()
    }

    fn texts(h: &[Heard]) -> Vec<&str> {
        h.iter().map(|h| h.text.as_str()).collect()
    }

    #[test]
    fn contractions_are_made_and_undone() {
        assert_eq!(expansions("don't"), [["do".to_string(), "not".to_string()]]);
        assert_eq!(
            expansions("won't"),
            [["will".to_string(), "not".to_string()]]
        );
        assert_eq!(expansions("I'd").len(), 2, "would or had");
        assert!(
            expansions("John's").is_empty(),
            "possessive as often as not"
        );
        assert_eq!(contraction("it", "is").as_deref(), Some("it's"));
        assert_eq!(contraction("can", "not").as_deref(), Some("can't"));
        assert_eq!(contraction("John", "is"), None);
    }

    #[test]
    fn a_number_said_another_way_is_rewritten_to_the_scripts_spelling() {
        let doc = ScriptDoc::parse("It was 2024 then.");
        let (out, said) = rewrite(
            &heard(&[
                "it", "was", "two", "thousand", "and", "twenty", "four", "then",
            ]),
            &doc,
        );
        assert_eq!(
            texts(&out),
            ["it", "was", "twenty", "twenty", "four", "then"]
        );
        let s = said[2].as_ref().expect("said another way");
        assert_eq!(s.text, "two thousand and twenty four");
        assert!(!s.minor);
        assert_eq!((out[2].start, out[4].end), (20, 68), "over the same frames");
    }

    #[test]
    fn contractions_are_rewritten_both_ways_and_are_minor() {
        let doc = ScriptDoc::parse("I do not know. It's fine.");
        let (out, said) = rewrite(&heard(&["i", "don't", "know", "it", "is", "fine"]), &doc);
        assert_eq!(texts(&out), ["i", "do", "not", "know", "it's", "fine"]);
        assert!(
            said[1]
                .as_ref()
                .is_some_and(|s| s.minor && s.text == "don't")
        );
        assert!(
            said[4]
                .as_ref()
                .is_some_and(|s| s.minor && s.text == "it is")
        );
    }

    #[test]
    fn a_word_is_not_taken_for_a_contraction_without_its_apostrophe() {
        let doc = ScriptDoc::parse("We are here. They were there, and it is well.");
        let words = ["we", "are", "here", "they", "were", "there", "and", "its", "well"];
        let (out, said) = rewrite(&heard(&words), &doc);
        assert_eq!(texts(&out), words);
        assert!(said.iter().all(Option::is_none));
    }

    #[test]
    fn each_rewrite_is_named_by_its_place_among_the_rewritten_words() {
        let doc = ScriptDoc::parse("In 2024 I do not know.");
        let words = ["in", "two", "thousand", "and", "twenty", "four", "i", "don't", "know"];
        let (out, said) = rewrite(&heard(&words), &doc);
        assert_eq!(texts(&out), ["in", "twenty", "twenty", "four", "i", "do", "not", "know"]);
        assert_eq!(said[5].as_ref().map(|s| s.group), Some(5));
        assert_eq!(said[6].as_ref().map(|s| s.group), Some(5));
    }

    #[test]
    fn a_rewrite_needs_the_words_themselves_not_near_misses() {
        let doc = ScriptDoc::parse("We'd like that. We were wondering if we could help.");
        let words = ["we", "were", "wondering", "if", "we", "could", "help"];
        let (out, said) = rewrite(&heard(&words), &doc);
        assert_eq!(texts(&out), words, "“we could” is not “we would”");
        assert!(said.iter().all(Option::is_none));
    }

    #[test]
    fn words_the_script_has_as_heard_are_left_alone() {
        let doc = ScriptDoc::parse("I don't know, and I do not care.");
        let (out, said) = rewrite(&heard(&["i", "do", "not", "know"]), &doc);
        assert_eq!(texts(&out), ["i", "do", "not", "know"]);
        assert!(said.iter().all(Option::is_none));
    }
}
