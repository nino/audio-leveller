//! The script: the author's text, cut into words, with how each one should
//! sound.
//!
//! A script word keeps two forms. `raw` is what the author wrote, punctuation
//! and capitals included, because the editor shows the user's own document and
//! not a transcript of it. `spoken` is what the acoustic model can be asked to
//! find: lowercase, letters and apostrophes only, with numbers, currency and
//! common abbreviations written out. The model's vocabulary is A–Z, the
//! apostrophe and a word separator, so "1984" or "£12.50" left as written could
//! not be aligned at all and would break the timing of everything around them.
//!
//! The expansion is hand-written and English only (see the plan's Decisions).
//! Anything it does not cover becomes a *wildcard*: the aligner lets it absorb
//! whatever audio sits between its neighbours, and the report says it was not
//! checked, rather than calling every unfamiliar token a misreading.

use serde::{Deserialize, Serialize};

/// One written word.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptWord {
    /// As authored, with any punctuation attached to it: `"1984,"`, `"Dr."`.
    pub raw: String,
    /// The text between the previous word and this one (spaces, line breaks,
    /// a free-standing dash), so the document can be drawn exactly as written.
    pub before: String,
    /// Byte offsets of `raw` in the script text.
    pub from: usize,
    pub to: usize,
    /// How it should sound, as one or more tokens of the model's alphabet.
    /// Empty for a wildcard.
    pub spoken: Vec<String>,
    /// Other readings that are just as right as `spoken`: "St." is "saint"
    /// or "street", and "2024" is "twenty twenty four" or "two thousand and
    /// twenty four". Heard as any of them, the word was read as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<Vec<String>>,
    /// Nothing the expansion knows produced a spoken form.
    pub wildcard: bool,
    pub para: usize,
    pub sentence: usize,
    /// What follows the word, which decides how long a pause belongs there and
    /// how safe a join is.
    pub boundary: Boundary,
    /// The word sits in a three-word phrase that occurs again close by. A
    /// backward jump landing here is more likely to be the aligner choosing
    /// the wrong copy than a retake, so the router charges extra for it.
    pub repeated_nearby: bool,
}

/// What comes after a word, in the script.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Boundary {
    /// Inside a phrase.
    Word,
    /// A comma, semicolon, colon or dash.
    Phrase,
    /// The end of a sentence.
    Sentence,
    /// The end of a paragraph.
    Paragraph,
}

impl Boundary {
    /// Whether a listener expects a pause here, which is what makes a join
    /// placed here inaudible.
    pub fn is_pause(self) -> bool {
        !matches!(self, Self::Word)
    }
}

/// One rewrite the expansion made, kept so a surprising alignment can be
/// traced back to it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Normalisation {
    pub word: usize,
    pub rule: String,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptDoc {
    /// The text exactly as pasted. Never rewritten; edits are kept beside it.
    pub text: String,
    pub words: Vec<ScriptWord>,
    pub normalisations: Vec<Normalisation>,
    /// What follows the last word.
    pub after: String,
}

/// A spoken token, and the script word it belongs to.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub text: String,
    pub word: usize,
    /// The first token of its word.
    pub first: bool,
    pub wildcard: bool,
    pub repeated_nearby: bool,
    pub sentence_start: bool,
}

/// Phrase length and look-around distance for `repeated_nearby`. Three words
/// is short enough to catch "we will fight" and long enough that "of the"
/// does not mark half the book.
const REPEAT_K: usize = 3;
const REPEAT_WINDOW: usize = 60;

impl ScriptDoc {
    pub fn parse(text: &str) -> Self {
        let mut words: Vec<ScriptWord> = Vec::new();
        let mut normalisations = Vec::new();
        // Where the last word ended: everything between it and the next word
        // (spaces, line breaks, free-standing punctuation) is that word's
        // `before`.
        let mut gap_from = 0;
        let mut para = 0;
        let mut sentence = 0;

        let chunks = chunks(text);
        for (k, &(from, chunk)) in chunks.iter().enumerate() {
            // "&" alone is the word "and", not punctuation.
            if !chunk.chars().any(|c| c.is_alphanumeric() || c == '&') {
                // A dash or an ellipsis on its own is punctuation, not a word:
                // it belongs to the gap, and it marks a phrase boundary.
                if let Some(last) = words.last_mut()
                    && last.boundary == Boundary::Word
                    && chunk.chars().any(|c| matches!(c, '—' | '–' | '-' | ';' | ':' | ','))
                {
                    last.boundary = Boundary::Phrase;
                }
                continue;
            }
            let before = text[gap_from..from].to_string();
            gap_from = from + chunk.len();
            if !words.is_empty() && before.matches('\n').count() >= 2 {
                para += 1;
                if let Some(last) = words.last_mut() {
                    last.boundary = Boundary::Paragraph;
                }
            }
            if let Some(last) = words.last()
                && matches!(last.boundary, Boundary::Sentence | Boundary::Paragraph)
            {
                sentence += 1;
            }
            let index = words.len();
            // "No." is "number" only before one ("No. 7"); anywhere else it
            // is the word, and its full stop ends a sentence.
            let number_sign = fold(chunk).trim_end_matches(TRAILING).eq_ignore_ascii_case("no.")
                && chunks.get(k + 1).is_some_and(|(_, next)| next.starts_with(|c: char| c.is_ascii_digit()));
            let (mut forms, rule) = if number_sign {
                (vec![vec!["number".to_string()]], Some("abbreviation"))
            } else {
                readings(chunk)
            };
            // "St Paul's" and "Dr Watson", but "Baker St" and "Mulholland
            // Dr.": a title comes before a name, and a road after one.
            if rule == Some("abbreviation")
                && TITLE_OR_ROAD.contains(&forms[0].join(" ").as_str())
                && !chunks.get(k + 1).is_some_and(|(_, next)| {
                    next.trim_start_matches(|c: char| !c.is_alphanumeric()).starts_with(|c: char| c.is_uppercase())
                })
            {
                forms.swap(0, 1);
            } else if rule == Some("abbreviation")
                && TITLE_OR_ROAD.contains(&forms[0].join(" ").as_str())
                && !chunk.trim_end_matches(TRAILING).ends_with('.')
            {
                // Before a name and with no full stop that could end a
                // sentence ("St Paul's"), it can only be the title.
                forms.truncate(1);
            }
            let spoken = forms.remove(0);
            let wildcard = spoken.is_empty();
            if let Some(rule) = rule {
                normalisations.push(Normalisation {
                    word: index,
                    rule: rule.to_string(),
                    from: chunk.to_string(),
                    to: spoken.join(" "),
                });
            }
            words.push(ScriptWord {
                raw: chunk.to_string(),
                before,
                from,
                to: from + chunk.len(),
                spoken,
                alternatives: forms,
                wildcard,
                para,
                sentence,
                boundary: if number_sign { Boundary::Word } else { boundary_after(chunk) },
                repeated_nearby: false,
            });
        }
        if let Some(last) = words.last_mut() {
            last.boundary = Boundary::Paragraph;
        }
        mark_repeats(&mut words);
        Self {
            text: text.to_string(),
            words,
            normalisations,
            after: text[gap_from..].to_string(),
        }
    }

    /// The spoken tokens in order, each pointing back at its word.
    pub fn tokens(&self) -> Vec<Token> {
        let mut out = Vec::new();
        for (index, word) in self.words.iter().enumerate() {
            let sentence_start = index == 0 || self.words[index - 1].sentence != word.sentence;
            if word.wildcard {
                out.push(Token {
                    text: String::new(),
                    word: index,
                    first: true,
                    wildcard: true,
                    repeated_nearby: word.repeated_nearby,
                    sentence_start,
                });
                continue;
            }
            for (k, text) in word.spoken.iter().enumerate() {
                out.push(Token {
                    text: text.clone(),
                    word: index,
                    first: k == 0,
                    wildcard: false,
                    repeated_nearby: word.repeated_nearby,
                    sentence_start: sentence_start && k == 0,
                });
            }
        }
        out
    }

    /// Where words `from..to` of this script are in `other`, a later version
    /// of it: the same words said, and of several such places the one whose
    /// surroundings are most alike. None when they are no longer there as
    /// they were.
    pub fn locate(&self, other: &Self, from: usize, to: usize) -> Option<(usize, usize)> {
        let wanted = self.words.get(from..to).filter(|w| !w.is_empty())?;
        let said = |a: &ScriptWord, b: &ScriptWord| a.spoken == b.spoken;
        let alike = |at: usize| {
            let before = self.words[..from].iter().rev().zip(other.words[..at].iter().rev()).take_while(|(a, b)| said(a, b)).count();
            let after = self.words[to..].iter().zip(&other.words[at + wanted.len()..]).take_while(|(a, b)| said(a, b)).count();
            (before + after, std::cmp::Reverse(at.abs_diff(from)))
        };
        (0..(other.words.len() + 1).saturating_sub(wanted.len()))
            .filter(|&at| wanted.iter().zip(&other.words[at..]).all(|(a, b)| said(a, b)))
            .max_by_key(|&at| alike(at))
            .map(|at| (at, at + wanted.len()))
    }

    /// Words `from..to` out to the ends of the sentences they are in.
    pub fn sentences_around(&self, from: usize, to: usize) -> (usize, usize) {
        let Some(last) = self.words.len().checked_sub(1) else { return (0, 0) };
        let (mut a, mut b) = (from.min(last), to.max(from + 1).min(last + 1));
        while a > 0 && self.words[a - 1].sentence == self.words[a].sentence {
            a -= 1;
        }
        while b <= last && self.words[b].sentence == self.words[b - 1].sentence {
            b += 1;
        }
        (a, b)
    }

    /// The text of words `from..to`, as written, without what surrounds them.
    pub fn excerpt(&self, from: usize, to: usize) -> String {
        if from >= to || to > self.words.len() {
            return String::new();
        }
        self.text[self.words[from].from..self.words[to - 1].to].to_string()
    }
}

/// Whitespace-separated chunks with their byte offsets, with a dash between
/// two words ("word—word") splitting them, because those are two words to the
/// ear even when they are one to the typesetter.
fn chunks(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if let Some(s) = start.take() {
                split_dashes(text, s, i, &mut out);
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        split_dashes(text, s, text.len(), &mut out);
    }
    out
}

fn split_dashes<'a>(text: &'a str, from: usize, to: usize, out: &mut Vec<(usize, &'a str)>) {
    let chunk = &text[from..to];
    let mut piece = from;
    let chars: Vec<(usize, char)> = chunk.char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        let letters_both_sides = k > 0
            && chars[k - 1].1.is_alphabetic()
            && chars.get(k + 1).is_some_and(|(_, n)| n.is_alphabetic());
        if matches!(c, '—' | '–') && letters_both_sides {
            let end = from + i + c.len_utf8();
            out.push((piece, &text[piece..end]));
            piece = end;
        }
    }
    if piece < to {
        out.push((piece, &text[piece..to]));
    }
}

const SENTENCE_ABBREVIATIONS: [&str; 8] = ["dr.", "mr.", "mrs.", "ms.", "st.", "e.g.", "i.e.", "vs."];

/// What can follow a word's own last character: closing quotes and brackets.
const TRAILING: [char; 7] = ['"', '\'', '”', '’', ')', ']', '»'];

fn boundary_after(raw: &str) -> Boundary {
    let trimmed = raw.trim_end_matches(TRAILING);
    let lower = trimmed.to_lowercase();
    if SENTENCE_ABBREVIATIONS.contains(&lower.as_str()) {
        return Boundary::Word;
    }
    match trimmed.chars().last() {
        Some('.' | '!' | '?' | '…') => Boundary::Sentence,
        Some(',' | ';' | ':' | '—' | '–') => Boundary::Phrase,
        _ => Boundary::Word,
    }
}

fn mark_repeats(words: &mut [ScriptWord]) {
    let keys: Vec<String> = words.iter().map(|w| w.spoken.join(" ")).collect();
    if keys.len() < REPEAT_K {
        return;
    }
    let grams = keys.len() + 1 - REPEAT_K;
    for i in 0..grams {
        let gram = &keys[i..i + REPEAT_K];
        if gram.iter().any(String::is_empty) {
            continue;
        }
        let window = (i + 1)..grams.min(i + REPEAT_WINDOW);
        if window.into_iter().any(|j| &keys[j..j + REPEAT_K] == gram) {
            for word in &mut words[i..i + REPEAT_K] {
                word.repeated_nearby = true;
            }
            // The later copy is marked when its own turn comes round, from
            // the other side.
        }
    }
    // Mark later copies too: a phrase that repeats an earlier one.
    for i in (0..grams).rev() {
        let gram = &keys[i..i + REPEAT_K];
        if gram.iter().any(String::is_empty) {
            continue;
        }
        let window = i.saturating_sub(REPEAT_WINDOW)..i;
        if window.into_iter().any(|j| &keys[j..j + REPEAT_K] == gram) {
            for word in &mut words[i..i + REPEAT_K] {
                word.repeated_nearby = true;
            }
        }
    }
}

// ------------------------------------------------------------ the expansion --

/// Each abbreviation with the ways it is read, the usual one first. The
/// first is what the aligner looks for; the rest are as right when heard.
const ABBREVIATIONS: [(&str, &[&str]); 18] = [
    ("dr", &["doctor", "drive"]),
    ("mr", &["mister"]),
    // How "missus" is spelled varies, and the model spells it all three ways.
    ("mrs", &["missus", "missis", "misses"]),
    ("ms", &["miz", "mizz"]),
    ("mx", &["mix", "mux"]),
    ("st", &["saint", "street"]),
    ("mt", &["mount"]),
    ("e.g", &["for example", "e g"]),
    ("i.e", &["that is", "i e"]),
    ("etc", &["et cetera", "etcetera"]),
    ("vs", &["versus"]),
    ("&", &["and"]),
    ("approx", &["approximately"]),
    ("jr", &["junior"]),
    ("sr", &["senior"]),
    ("prof", &["professor"]),
    ("km", &["kilometres", "kilometers", "kilometre", "kilometer"]),
    ("kg", &["kilograms", "kilogram", "kilos", "kilo"]),
];

/// Abbreviations that are not also words, so they need no full stop: "Mr
/// Brown", the British way, and "5 km". "No" and "Prof" are words (or a
/// word's clipping) and still need theirs. Written in capitals they are left
/// alone, because "MS" and "ST" are more often initials than titles.
const BARE_ABBREVIATIONS: [&str; 12] = ["dr", "mr", "mrs", "ms", "mx", "st", "mt", "jr", "sr", "vs", "km", "kg"];

/// Titles that are titles in capitals too ("MR AND MRS BROWN"): unlike "MS"
/// or "ST", nobody's initials are written this way.
const SHOUTED_TITLES: [&str; 3] = ["mr", "mrs", "mx"];

/// Titles whose second reading is a road ("Dr." is also "drive"), which
/// `ScriptDoc::parse` prefers when the abbreviation does not come before a
/// name.
const TITLE_OR_ROAD: [&str; 2] = ["doctor", "saint"];

/// The spoken form of one written word, and the rule that produced it when it
/// was more than lowercasing and stripping punctuation.
pub fn spoken_form(raw: &str) -> (Vec<String>, Option<&'static str>) {
    let (mut readings, rule) = readings(raw);
    (readings.swap_remove(0), rule)
}

/// Every way of saying one written word that counts as reading it, the
/// usual one first, and the rule that produced them. Never empty; a wildcard
/// is one empty reading.
pub fn readings(raw: &str) -> (Vec<Vec<String>>, Option<&'static str>) {
    let folded = fold(raw);
    let core = folded.trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '£' | '$' | '€' | '&' | '%')));
    let core_lower = core.to_lowercase();
    let split = |forms: &[&str]| -> Vec<Vec<String>> {
        forms.iter().map(|f| f.split(' ').map(str::to_string).collect()).collect()
    };

    // Abbreviations only when written with their full stop, so "no" stays
    // an ordinary word, unless they could not be one (see
    // `BARE_ABBREVIATIONS`). "&" needs none.
    // Quotes, brackets and phrase punctuation may follow the stop: "i.e.,"
    // and "Mr.”" are still abbreviations.
    let with_stop = folded
        .trim_end_matches(|c: char| TRAILING.contains(&c) || matches!(c, ',' | ';' | ':'))
        .ends_with('.');
    let shouted = core.chars().filter(|c| c.is_alphabetic()).count() > 1 && core == core.to_uppercase();
    for (abbr, forms) in ABBREVIATIONS {
        let hit = if abbr == "&" {
            core_lower == "&"
        } else {
            core_lower == abbr
                && (with_stop || (BARE_ABBREVIATIONS.contains(&abbr) && (!shouted || SHOUTED_TITLES.contains(&abbr))))
        };
        if hit {
            return (split(forms), Some("abbreviation"));
        }
    }

    if core.chars().any(|c| c.is_ascii_digit()) {
        if let Some((readings, rule)) = expand_number(core) {
            return (readings, Some(rule));
        }
        return (vec![Vec::new()], None);
    }

    // Hyphenated words are two words to the model.
    let mut out = Vec::new();
    for part in core_lower.split(['-', '/']) {
        let clean: String = part
            .chars()
            .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
            .collect();
        let clean = clean.trim_matches('\'').to_string();
        if part.chars().any(|c| c.is_alphabetic() && !c.is_ascii_alphabetic()) {
            // Letters the model has no symbol for.
            return (vec![Vec::new()], None);
        }
        if !clean.is_empty() {
            out.push(clean);
        }
    }
    (vec![out], None)
}

/// Curly quotes to straight ones, and accented Latin letters to their base
/// letter, which is how an English reader says "café" anyway.
fn fold(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '’' | '‘' | '`' | '´' => '\'',
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'ç' => 'c',
            'è' | 'é' | 'ê' | 'ë' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' => 'n',
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'À' | 'Á' | 'Â' | 'Ä' => 'A',
            'É' | 'È' | 'Ê' => 'E',
            'Ö' | 'Ó' => 'O',
            'Ü' | 'Ú' => 'U',
            other => other,
        })
        .collect()
}

/// A number's readings, the usual one first. The alternatives are the ways
/// a careful reader also says it: without the British "and" ("one hundred
/// five"), "a hundred", "fifteen hundred", a year read as a count or a count
/// as a year, and "nought point five".
fn expand_number(core: &str) -> Option<(Vec<Vec<String>>, &'static str)> {
    let words = |s: &str| s.split_whitespace().map(str::to_string).collect::<Vec<_>>();
    let all = |forms: Vec<String>| forms.iter().map(|f| words(f)).collect::<Vec<_>>();

    // Ranges: "3–4", "1914-1918".
    for dash in ['–', '-', '—'] {
        if let Some((a, b)) = core.split_once(dash)
            && !a.is_empty()
            && !b.is_empty()
            && a.chars().all(|c| c.is_ascii_digit())
            && b.chars().all(|c| c.is_ascii_digit())
        {
            let (left, _) = expand_number(a)?;
            let (right, _) = expand_number(b)?;
            // Every pairing, but only of the commonest few readings each: a
            // range of two years is already sixteen.
            let mut out = Vec::new();
            for l in left.iter().take(4) {
                for r in right.iter().take(4) {
                    let mut reading = l.clone();
                    reading.push("to".into());
                    reading.extend(r.iter().cloned());
                    out.push(reading);
                }
            }
            return Some((out, "range"));
        }
    }

    // Currency.
    // "$5.50" is read "five dollars fifty", and "$0.50" "fifty cents": a
    // reader names the small unit only when there is nothing bigger to name.
    // "Five dollars and fifty cents" and "five fifty" are as right.
    let currencies = [('£', "pound", "pounds", "pence"), ('$', "dollar", "dollars", "cents"), ('€', "euro", "euros", "cents")];
    for (symbol, one, many, minor) in currencies {
        if let Some(amount) = core.strip_prefix(symbol) {
            let amount = amount.replace(',', "");
            let (whole, cents) = match amount.split_once('.') {
                Some((w, c)) if (1..=2).contains(&c.len()) && c.chars().all(|d| d.is_ascii_digit()) => {
                    let whole = if w.is_empty() { 0 } else { w.parse::<u64>().ok()? };
                    // "£12.5" is twelve pounds fifty, not five.
                    let scale = if c.len() == 1 { 10 } else { 1 };
                    (whole, c.parse::<u64>().ok()? * scale)
                }
                Some(_) => return None,
                None => (amount.parse::<u64>().ok()?, 0),
            };
            if whole == 0 && cents > 0 {
                return Some((all(cardinals(cents).into_iter().map(|c| format!("{c} {minor}")).collect()), "currency"));
            }
            let unit = if whole == 1 { one } else { many };
            let mut forms = Vec::new();
            for w in cardinals(whole).into_iter().take(2) {
                if cents == 0 {
                    forms.push(format!("{w} {unit}"));
                    continue;
                }
                let c = cardinal(cents);
                forms.extend([
                    format!("{w} {unit} {c}"),
                    format!("{w} {unit} and {c}"),
                    format!("{w} {unit} {c} {minor}"),
                    format!("{w} {unit} and {c} {minor}"),
                    format!("{w} {c}"),
                ]);
            }
            return Some((all(forms), "currency"));
        }
    }

    if let Some(n) = core.strip_suffix('%') {
        let (forms, _) = expand_number(n)?;
        let out = forms
            .into_iter()
            .map(|mut f| {
                f.push("percent".into());
                f
            })
            .collect();
        return Some((out, "percent"));
    }

    // Ordinals: 1st, 2nd, 3rd, 21st, 100th.
    let lower = core.to_lowercase();
    for suffix in ["st", "nd", "rd", "th"] {
        if let Some(n) = lower.strip_suffix(suffix)
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
        {
            let n: u64 = n.parse().ok()?;
            let mut out = Vec::new();
            for form in cardinals(n) {
                let mut form = words(&form);
                let last = form.pop()?;
                form.push(ordinal_word(&last));
                out.push(form);
            }
            return Some((out, "ordinal"));
        }
    }

    // Decades: 1960s.
    if let Some(n) = lower.strip_suffix('s')
        && n.len() == 4
        && n.chars().all(|c| c.is_ascii_digit())
    {
        // Only the usual reading: "nineteen sixties" is how decades are said.
        let (mut out, _) = expand_number(n)?;
        out.truncate(1);
        let last = out[0].pop()?;
        out[0].push(if let Some(stem) = last.strip_suffix('y') {
            format!("{stem}ies")
        } else {
            format!("{last}s")
        });
        return Some((out, "decade"));
    }

    let plain = core.replace(',', "");
    if let Some((whole, frac)) = plain.split_once('.') {
        if whole.chars().all(|c| c.is_ascii_digit()) && frac.chars().all(|c| c.is_ascii_digit()) && !frac.is_empty() {
            let digits: Vec<&str> = frac.chars().map(|d| DIGITS[d as usize - '0' as usize]).collect();
            let digits = digits.join(" ");
            let n: u64 = whole.parse().unwrap_or(0);
            let mut forms: Vec<String> = cardinals(n).into_iter().map(|w| format!("{w} point {digits}")).collect();
            if n == 0 {
                // "Point five", with nothing before the point.
                forms.push(format!("point {digits}"));
            }
            return Some((all(forms), "decimal"));
        }
        return None;
    }
    if !plain.chars().all(|c| c.is_ascii_digit()) || plain.is_empty() {
        return None;
    }
    let n: u64 = plain.parse().ok()?;
    // A four-digit number with no thousands separator is read as a year, which
    // is what it nearly always is in prose ("in 1984"); "1,984" stays a count.
    // Either way the other reading is as right: "in two thousand and
    // twenty" and "twenty oh five" are both heard.
    let year_like = plain.len() == 4 && !core.contains(',');
    let as_year = year_like && ((1100..2000).contains(&n) || (2010..2100).contains(&n));
    let mut forms = cardinals(n);
    if as_year {
        forms.retain(|f| *f != year(n));
        forms.insert(0, year(n));
    } else if year_like && !n.is_multiple_of(1000) && n >= 1000 && !forms.contains(&year(n)) {
        forms.push(year(n));
    }
    Some((all(forms), if as_year { "year" } else { "cardinal" }))
}

/// The ways of saying a count, the British one first.
fn cardinals(n: u64) -> Vec<String> {
    let british = cardinal(n);
    let mut out = vec![british.clone()];
    let mut push = |form: String| {
        if !out.contains(&form) {
            out.push(form);
        }
    };
    push(british.replace(" and ", " "));
    match n {
        0 => {
            push("nought".into());
            push("oh".into());
        }
        100 => push("a hundred".into()),
        1000 => push("a thousand".into()),
        // "Fifteen hundred".
        1100..10_000 if n.is_multiple_of(100) && !n.is_multiple_of(1000) => {
            push(format!("{} hundred", under_hundred(n / 100)));
        }
        _ => {}
    }
    out
}

const DIGITS: [&str; 10] = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
const TEENS: [&str; 10] = [
    "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
];
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

fn under_hundred(n: u64) -> String {
    match n {
        0..=9 => DIGITS[n as usize].to_string(),
        10..=19 => TEENS[n as usize - 10].to_string(),
        _ if n.is_multiple_of(10) => TENS[(n / 10) as usize].to_string(),
        _ => format!("{} {}", TENS[(n / 10) as usize], DIGITS[(n % 10) as usize]),
    }
}

/// British style, with "and" after the hundreds: "one hundred and five".
pub fn cardinal(n: u64) -> String {
    if n < 100 {
        return under_hundred(n);
    }
    if n < 1000 {
        let rest = n % 100;
        let head = format!("{} hundred", DIGITS[(n / 100) as usize]);
        return if rest == 0 { head } else { format!("{head} and {}", under_hundred(rest)) };
    }
    for (scale, name) in [(1_000_000_000u64, "billion"), (1_000_000, "million"), (1_000, "thousand")] {
        if n >= scale {
            let head = format!("{} {name}", cardinal(n / scale));
            let rest = n % scale;
            return match rest {
                0 => head,
                1..=99 => format!("{head} and {}", under_hundred(rest)),
                _ => format!("{head} {}", cardinal(rest)),
            };
        }
    }
    unreachable!("every n reaches a scale")
}

fn year(n: u64) -> String {
    let (hi, lo) = (n / 100, n % 100);
    match lo {
        0 => format!("{} hundred", under_hundred(hi)),
        1..=9 => format!("{} oh {}", under_hundred(hi), DIGITS[lo as usize]),
        _ => format!("{} {}", under_hundred(hi), under_hundred(lo)),
    }
}

fn ordinal_word(word: &str) -> String {
    match word {
        "one" => "first".into(),
        "two" => "second".into(),
        "three" => "third".into(),
        "five" => "fifth".into(),
        "eight" => "eighth".into(),
        "nine" => "ninth".into(),
        "twelve" => "twelfth".into(),
        w if w.ends_with('y') => format!("{}ieth", &w[..w.len() - 1]),
        w => format!("{w}th"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spoken(raw: &str) -> String {
        spoken_form(raw).0.join(" ")
    }

    #[test]
    fn words_are_found_again_in_a_changed_script() {
        let old = ScriptDoc::parse("He went home. She sat down. He went home again and slept.");
        let new = ScriptDoc::parse("At last he went home. She sat down then. He went home again, and slept.");
        // The second "He went home", which has "again" after it.
        assert_eq!(old.locate(&new, 6, 9), Some((9, 12)));
        assert_eq!(old.locate(&new, 0, 3), Some((2, 5)));
        assert_eq!(old.locate(&new, 3, 8), None, "a word was put in the middle of them");
        assert_eq!(old.locate(&old, 6, 9), Some((6, 9)));
        assert_eq!(old.locate(&ScriptDoc::parse("Home."), 0, 3), None);
    }

    #[test]
    fn plain_words_lose_punctuation_and_capitals_but_keep_apostrophes() {
        assert_eq!(spoken("Don’t,"), "don't");
        assert_eq!(spoken("“Hello!”"), "hello");
        assert_eq!(spoken("well-known"), "well known");
        assert_eq!(spoken("café"), "cafe");
    }

    #[test]
    fn numbers_are_written_out_the_way_they_are_read() {
        assert_eq!(spoken("1984"), "nineteen eighty four");
        assert_eq!(spoken("1905"), "nineteen oh five");
        assert_eq!(spoken("2004"), "two thousand and four");
        assert_eq!(spoken("2024,"), "twenty twenty four");
        assert_eq!(spoken("1,984"), "one thousand nine hundred and eighty four");
        assert_eq!(spoken("£12.50"), "twelve pounds fifty");
        assert_eq!(spoken("£12.5"), "twelve pounds fifty");
        assert_eq!(spoken("$0.50"), "fifty cents");
        assert_eq!(spoken("£.99"), "ninety nine pence");
        assert_eq!(spoken("$1"), "one dollar");
        assert_eq!(spoken("3rd"), "third");
        assert_eq!(spoken("21st"), "twenty first");
        assert_eq!(spoken("40th"), "fortieth");
        assert_eq!(spoken("3–4"), "three to four");
        assert_eq!(spoken("50%"), "fifty percent");
        assert_eq!(spoken("3.14"), "three point one four");
        assert_eq!(spoken("1960s"), "nineteen sixties");
    }

    #[test]
    fn abbreviations_need_their_full_stop() {
        assert_eq!(spoken("Dr."), "doctor");
        assert_eq!(spoken("e.g."), "for example");
        assert_eq!(spoken("no"), "no");
        // On its own "No." is the word; see `no_is_number_only_before_one`.
        assert_eq!(spoken("No."), "no");
        assert_eq!(spoken("&"), "and");
    }

    #[test]
    fn titles_that_are_not_words_need_no_full_stop() {
        assert_eq!(spoken("Mr"), "mister");
        assert_eq!(spoken("Mrs"), "missus");
        assert_eq!(spoken("Ms"), "miz");
        assert_eq!(spoken("km"), "kilometres");
        assert_eq!(spoken("MS"), "ms", "in capitals, more often initials");
        assert_eq!(spoken("MRS"), "missus", "but not these");
        assert_eq!(spoken("Prof"), "prof", "a clipping, so it needs its stop");
        let doc = ScriptDoc::parse("Mr Brown & Mrs Brown");
        let words: Vec<_> = doc.words.iter().map(|w| w.spoken.join(" ")).collect();
        assert_eq!(
            words,
            ["mister", "brown", "and", "missus", "brown"],
            "“&” alone is a word"
        );
    }

    #[test]
    fn saint_and_doctor_come_before_a_name_and_street_and_drive_after_one() {
        let doc = ScriptDoc::parse("Dr “Watson” went to St Paul's, then Baker St. and Mulholland Dr");
        let spoken: Vec<_> = doc.words.iter().map(|w| w.spoken.join(" ")).collect();
        assert_eq!(
            spoken,
            [
                "doctor",
                "watson",
                "went",
                "to",
                "saint",
                "paul's",
                "then",
                "baker",
                "street",
                "and",
                "mulholland",
                "drive"
            ]
        );
        assert!(doc.words[4].alternatives.is_empty(), "before a name, “St” can only be “saint”");
        assert_eq!(doc.words[8].alternatives, [vec!["saint".to_string()]], "“St.” may end a sentence");
    }

    #[test]
    fn numbers_keep_the_other_ways_they_are_read() {
        let alternatives = |raw: &str| -> Vec<String> {
            readings(raw).0[1..].iter().map(|r| r.join(" ")).collect()
        };
        assert!(alternatives("2024").contains(&"two thousand and twenty four".to_string()));
        assert!(alternatives("2005").contains(&"twenty oh five".to_string()));
        assert!(alternatives("105").contains(&"one hundred five".to_string()));
        assert!(alternatives("100").contains(&"a hundred".to_string()));
        assert!(alternatives("1,500").contains(&"fifteen hundred".to_string()));
        assert!(alternatives("101st").contains(&"one hundred first".to_string()));
        assert!(alternatives("0.5").contains(&"nought point five".to_string()));
        assert!(alternatives("0.5").contains(&"point five".to_string()));
        assert!(alternatives("$5.50").contains(&"five dollars and fifty cents".to_string()));
        assert!(alternatives("$5.50").contains(&"five fifty".to_string()));
        assert!(alternatives("1984").contains(&"one thousand nine hundred and eighty four".to_string()));
        assert_eq!(readings("1900").0.iter().filter(|r| r.join(" ") == "nineteen hundred").count(), 1);
        assert!(alternatives("Dr.").contains(&"drive".to_string()));
        assert!(alternatives("e.g.").contains(&"e g".to_string()));
    }

    #[test]
    fn no_is_number_only_before_one() {
        let spoken_doc = |text: &str| {
            let doc = ScriptDoc::parse(text);
            doc.words.iter().flat_map(|w| w.spoken.clone()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(spoken_doc("Track No. 7"), "track number seven");
        assert_eq!(spoken_doc("He said no. Then left"), "he said no then left");
        let doc = ScriptDoc::parse("He said no. Then left");
        assert_eq!(doc.words[2].boundary, Boundary::Sentence);
    }

    #[test]
    fn an_abbreviation_may_be_followed_by_punctuation() {
        assert_eq!(spoken("i.e.,"), "that is");
        assert_eq!(spoken("Mr.”"), "mister");
    }

    #[test]
    fn a_thousands_comma_is_never_a_year() {
        assert_eq!(spoken("2,020"), "two thousand and twenty");
    }

    #[test]
    fn what_cannot_be_spelled_becomes_a_wildcard() {
        assert!(spoken_form("§4a").0.is_empty());
        assert!(spoken_form("Ελλάδα").0.is_empty());
        let doc = ScriptDoc::parse("See Ελλάδα now.");
        assert!(doc.words[1].wildcard);
        assert!(!doc.words[0].wildcard);
    }

    #[test]
    fn the_document_keeps_its_layout_and_structure() {
        let doc = ScriptDoc::parse("It was cold. Dr. Watson came in — slowly.\n\nNext para");
        let raws: Vec<_> = doc.words.iter().map(|w| w.raw.as_str()).collect();
        assert_eq!(raws, ["It", "was", "cold.", "Dr.", "Watson", "came", "in", "slowly.", "Next", "para"]);
        assert_eq!(doc.words[3].sentence, 1, "a new sentence after 'cold.'");
        assert_eq!(doc.words[4].sentence, 1, "'Dr.' does not end a sentence");
        assert_eq!(doc.words[6].boundary, Boundary::Phrase, "the free-standing dash is a pause");
        assert_eq!(doc.words[7].before, " — ");
        assert_eq!(doc.words[7].boundary, Boundary::Paragraph);
        assert_eq!(doc.words[8].para, 1);
        assert_eq!(doc.excerpt(3, 5), "Dr. Watson");
        // Rebuilding the text from the words gives back what was pasted.
        let rebuilt: String = doc.words.iter().map(|w| format!("{}{}", w.before, w.raw)).collect::<String>() + &doc.after;
        assert_eq!(rebuilt, doc.text);
    }

    #[test]
    fn a_dash_between_words_splits_them() {
        let doc = ScriptDoc::parse("then—suddenly");
        assert_eq!(doc.words.len(), 2);
        assert_eq!(doc.words[0].raw, "then—");
        assert_eq!(doc.words[0].boundary, Boundary::Phrase);
    }

    #[test]
    fn repeated_phrases_are_marked_both_times() {
        let doc = ScriptDoc::parse("we will fight on the beaches, we will fight on the landing grounds");
        assert!(doc.words[0].repeated_nearby);
        assert!(doc.words[6].repeated_nearby);
        assert!(!doc.words[11].repeated_nearby, "'landing' is not part of a repeat");
    }

    #[test]
    fn tokens_point_back_at_their_words() {
        let doc = ScriptDoc::parse("In 1984 we");
        let tokens = doc.tokens();
        let words: Vec<_> = tokens.iter().map(|t| (t.text.as_str(), t.word, t.first)).collect();
        assert_eq!(
            words,
            [("in", 0, true), ("nineteen", 1, true), ("eighty", 1, false), ("four", 1, false), ("we", 2, true)]
        );
    }
}
