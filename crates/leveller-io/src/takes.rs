//! What is recorded in the Script Reader for a chapter.
//!
//! Each recording is written to disk as it is spoken, so that a crash or a
//! flat battery costs nothing that was read, and kept as its own file in
//! `<name>.reader/takes/`. The recording a chapter was opened from is never
//! written to, and a chapter that began as a script has none. In memory they
//! are all one timeline ([`ChapterAudio`]): playback, the edit and the export
//! cut pieces out of one signal and need not know how many files it came from.
//!
//! What was recorded is one of two things. A *session* carries the reading of
//! the chapter on from where it stopped, so the sessions follow the opened
//! recording without a gap and are one recording with it: the chapter's own.
//! A *take* reads some words again, and stands apart after all of that.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use leveller_dsp::Signal;
use leveller_dsp::loudness::{Weighted, loudness_from_mean_square};
use leveller_dsp::signal::to_db;
use leveller_model::wav2vec2::{self, FRAME_SAMPLES, FRAME_SEC};
use leveller_reader::analysis::{Analysis, Take};
use leveller_reader::edit::Piece;
use leveller_wav::{Audio, SampleFormat};
use serde::{Deserialize, Serialize};

use crate::reader::{ReaderError, project_dir, read_recording};

/// What of a chapter was recorded in the app.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Parts {
    /// The chapter began as a script, and there is no recording beside its
    /// project: its sessions are all there is of it. Kept rather than asked of
    /// the disk, where a recording that has been moved looks the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub scripted: bool,
    /// In the order they were read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<Session>,
    /// The takes, in the order of the timeline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<Recorded>,
}

/// A sitting in which the reading of a chapter was carried on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// Its file's name in [`takes_dir`].
    pub file: String,
    /// The seconds of the file that are in the chapter: see [`spoken`].
    pub from: f64,
    pub to: f64,
    #[serde(default)]
    pub level: Matched,
}

impl Session {
    fn frames(&self) -> usize {
        ((self.to - self.from) / FRAME_SEC).round().max(0.0) as usize
    }
}

/// The frames of the model each session fills, after an opened recording of
/// so many seconds. On whole frames, so that what the model heard in each can
/// be joined up as the audio is.
pub(crate) fn laid(opened: f64, sessions: &[Session]) -> Vec<Range<usize>> {
    let mut at = (opened / FRAME_SEC - 1e-6).ceil().max(0.0) as usize;
    sessions
        .iter()
        .map(|s| {
            let from = at;
            at += s.frames();
            from..at
        })
        .collect()
}

/// A recording made in the app of some of a chapter's words, read again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recorded {
    /// Its file's name in [`takes_dir`].
    pub file: String,
    /// Where on the chapter's timeline it starts. Whole seconds, so that it
    /// starts on a sample at any rate and on a frame of the model.
    pub at: f64,
    pub seconds: f64,
    /// Script words `from..to` it was recorded for; none when the script
    /// changed and no longer has them.
    pub words: Option<(usize, usize)>,
    #[serde(default)]
    pub level: Matched,
}

/// How a take is made as loud as the reading it goes in: see [`matched`].
/// Chosen once, when it is recorded, so that it sounds the same however the
/// chapter is analysed after that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Matched {
    /// What the take is played louder by.
    pub gain_db: f64,
    /// How loud the recording the chapter was opened from was then. Another
    /// file in its place may be louder, and the take goes with it.
    pub beside_db: Option<f64>,
}

impl Matched {
    /// This beside an opened recording that is `beside_db` loud: as much
    /// louder or quieter as that is than the one it was matched to.
    fn beside(self, beside_db: Option<f64>) -> Self {
        match (self.beside_db, beside_db) {
            (Some(then), Some(now)) if (now - then).abs() > SAME_DB => Self { gain_db: self.gain_db + now - then, beside_db },
            _ => self,
        }
    }
}

impl Recorded {
    pub fn end(&self) -> f64 {
        self.at + self.seconds
    }

    pub(crate) fn take(&self) -> Take {
        Take { start: self.at, end: self.end(), words: self.words }
    }
}

/// The silence left on the timeline before a recording, so that no search for
/// a quiet place to cut, and no word's pause, reaches from one into the next.
pub(crate) const TAKE_GAP: f64 = 1.0;

/// How many script words either side of a take's own are the reading around
/// it, and how much of that there has to be to say how loud it is.
const AROUND_WORDS: usize = 20;
const AROUND_SEC: f64 = 2.0;
/// Speech is what comes within this of the loud parts of a recording.
const SPEECH_RANGE_DB: f64 = 20.0;
/// A single frame counts for no more than this over the loud parts: a key
/// pressed by the microphone is not how loud somebody spoke.
const LOUDEST_DB: f64 = 3.0;
const LEVEL_FRAME_SEC: f64 = 0.02;
/// A tenth of a second: what is that long is a syllable, and what is shorter
/// can be a click.
const SYLLABLE_FRAMES: usize = 5;
/// The most a take is turned up or down. Further apart, it is not the same
/// voice at another distance, and what would come up is noise.
const MOST_GAIN_DB: f64 = 24.0;
/// How loud the loudest sample spoken in a take may be made.
const PEAK_DB: f64 = -1.0;
/// How far from the reading around them words may be because the chapter read
/// them so: "her" at the end of a sentence is quieter than the sentence. Not
/// further, since being too quiet can be why they are read again.
const WORDS_OWN_DB: f64 = 3.0;
/// Further than this from how loud the chapter was, it is another recording.
const SAME_DB: f64 = 0.1;
/// How far over the quiet of the room something is when it is not the room,
/// and how far under the loud parts a whisper can be.
const OVER_ROOM_DB: f64 = 10.0;
const WHISPER_RANGE_DB: f64 = 45.0;
/// How far from the rest of the reading a whisper still belongs to it: more
/// than the pause between two paragraphs.
const NEAR_SEC: f64 = 2.0;
/// What is kept of a session before its first syllable, for the breath, and
/// after its last, for the pause there would have been had it gone on. The
/// rest is somebody settling down to read, and getting up again.
const LEAD_SEC: f64 = 0.3;
const TAIL_SEC: f64 = 0.5;
/// How many of the last words read are what a session goes on from.
const LAST_WORDS: usize = 300;
/// How long a session takes to come up out of silence and go back into it.
const SEAM_SEC: f64 = 0.01;

/// Where the chapter's own recording reads what a take is to sound like.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    /// The words it is of, when the chapter has them all.
    pub words: Vec<(f64, f64)>,
    /// The words near them, or all the others when those are too little to go
    /// by. Not the words themselves: a page read again because it was mumbled
    /// would be matched to the mumbling.
    pub around: Vec<(f64, f64)>,
}

impl Reading {
    pub fn of(analysis: &Analysis, (from, to): (usize, usize)) -> Self {
        let spans = |from, to| own_reads(analysis, from, to).map(|(span, _)| span);
        let words = own_reads(analysis, from, to).filter(|(_, read)| *read == (from, to)).map(|(span, _)| span).collect();
        let enough = |spans: &Vec<(f64, f64)>| spans.iter().map(|(a, b)| b - a).sum::<f64>() >= AROUND_SEC;
        let near = spans(from.saturating_sub(AROUND_WORDS), from).chain(spans(to, to + AROUND_WORDS)).collect();
        let others = || spans(0, from).chain(spans(to, usize::MAX)).collect();
        let around = Some(near).filter(enough).or_else(|| Some(others()).filter(enough));
        // A chapter that is these words and no more is all there is to go by.
        Self { words, around: around.unwrap_or_else(|| spans(0, usize::MAX).collect()) }
    }

    /// What a session is to sound like: the end of what has been read, which
    /// it goes on from. Nothing, of a chapter with nothing read.
    pub fn before(analysis: &Analysis) -> Self {
        let words = own_reads(analysis, 0, usize::MAX).map(|(_, words)| words.1).max().unwrap_or(0);
        let last = analysis.read_until(words).unwrap_or(words);
        let around = own_reads(analysis, last.saturating_sub(LAST_WORDS), last).map(|(span, _)| span).collect();
        Self { words: Vec::new(), around }
    }
}

/// Every pass of the chapter's own recording that reads any of words
/// `from..to`: from the first of them it reads to the last, in seconds and in
/// words.
fn own_reads(analysis: &Analysis, from: usize, to: usize) -> impl Iterator<Item = ((f64, f64), (usize, usize))> {
    analysis.passes.iter().filter(|p| p.take.is_none()).filter_map(move |p| {
        let mut words = p.words.iter().filter(|r| (from..to).contains(&r.word));
        let first = words.next()?;
        let last = words.next_back().unwrap_or(first);
        Some(((first.start, last.end), (first.word, last.word + 1)))
    })
}

/// What makes `take` as loud as the chapter's reading.
///
/// A take is read on another day, at another distance, and a few words
/// quieter than the sentence they are in are heard as a patch. The leveller
/// does not mend that: it gives each stretch of speech one gain, and the
/// words are in the middle of one. One gain for the whole take, so nothing in
/// how it was read changes.
pub fn matched(chapter: &ChapterAudio, reading: &Reading, take: &Signal) -> Matched {
    let signal = &chapter.audio.signal;
    let sample = |seconds: f64| ((seconds * f64::from(signal.sample_rate())).round() as usize).min(chapter.own);
    let level = |spans: &[(f64, f64)]| {
        let frames = spans.iter().flat_map(|&(a, b)| {
            let (a, b) = (sample(a), sample(b));
            let channels: Vec<_> = signal.channels().iter().map(|c| c[a..b.max(a)].to_vec()).collect();
            loudness_frames(&channels, signal.sample_rate())
        });
        speech_level(&frames.collect::<Vec<_>>())
    };
    // As it is put in the chapter, the same in every channel: a voice in one
    // channel of two is as loud as half of it in both.
    let mono = take.to_mono();
    let frames = loudness_frames(&vec![mono.clone(); signal.channel_count()], take.sample_rate());
    let spoken = spoken_frames(&frames);
    let gain_db = match (level(&reading.around), speech_level(&frames[spoken.clone()])) {
        (Some(around), Some(take_level)) => {
            let words = level(&reading.words).unwrap_or(around);
            let wanted = words.clamp(around - WORDS_OWN_DB, around + WORDS_OWN_DB);
            let frame = frame_samples(take.sample_rate());
            let peak = mono[spoken.start * frame..spoken.end * frame].iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            let room = (PEAK_DB - to_db(f64::from(peak))).max(0.0);
            (wanted - take_level).clamp(-MOST_GAIN_DB, MOST_GAIN_DB).min(room)
        }
        _ => 0.0,
    };
    Matched { gain_db, beside_db: chapter.loudness() }
}

/// The seconds of a recording somebody is reading in, with room for a breath
/// before and a pause after: what of it a session puts in the chapter.
///
/// What is left out here is not in the chapter at all, and a last line can be
/// a whisper, so it goes on from what is surely speech with anything over the
/// room that is near it. Not with what is further off: that is the chair, and
/// the seconds of settling down between it and the first word.
pub fn spoken(recording: &Signal) -> (f64, f64) {
    let frames = loudness_frames(&[recording.to_mono()], recording.sample_rate());
    let frame = |seconds: f64| (seconds / LEVEL_FRAME_SEC).round() as usize;
    let mut spoken = spoken_frames(&frames);
    if let Some(loud) = loud(&frames) {
        let mut sorted = frames.clone();
        sorted.sort_by(f64::total_cmp);
        let room = sorted[sorted.len() / 10] * ratio(OVER_ROOM_DB);
        let quiet = room.clamp(loud / ratio(WHISPER_RANGE_DB), loud / ratio(SPEECH_RANGE_DB));
        let syllable = |f: &usize| frames.get(*f..*f + SYLLABLE_FRAMES).is_some_and(|s| s.iter().all(|&z| z >= quiet));
        while let Some(f) = (spoken.end..spoken.end + frame(NEAR_SEC)).rev().find(syllable) {
            spoken.end = f + SYLLABLE_FRAMES;
        }
        while let Some(f) = (spoken.start.saturating_sub(frame(NEAR_SEC))..spoken.start).find(syllable) {
            spoken.start = f;
        }
    }
    let from = spoken.start.saturating_sub(frame(LEAD_SEC));
    let to = (spoken.end + frame(TAIL_SEC)).min(frames.len());
    (from as f64 * LEVEL_FRAME_SEC, to as f64 * LEVEL_FRAME_SEC)
}

fn frame_samples(rate: u32) -> usize {
    ((f64::from(rate) * LEVEL_FRAME_SEC) as usize).max(1)
}

/// The energy of each frame, weighted as loudness is.
fn loudness_frames(channels: &[Vec<f32>], rate: u32) -> Vec<f64> {
    let frame = frame_samples(rate);
    let weighted = Weighted::new(channels, rate);
    (0..weighted.len() / frame).map(|k| weighted.mean_square(k * frame, (k + 1) * frame)).collect()
}

fn ratio(db: f64) -> f64 {
    10.0f64.powf(db / 10.0)
}

/// The energy of the loud parts of what was spoken, or none in silence.
///
/// Counted from the loudest frame down and not as a share of them all: one
/// word can be all there is in ten seconds.
fn loud(frames: &[f64]) -> Option<f64> {
    let mut sorted = frames.to_vec();
    sorted.sort_by(|a, b| b.total_cmp(a));
    let nth = |n: usize| sorted.get(n.min(sorted.len().saturating_sub(1))).copied();
    let loudest = nth(SYLLABLE_FRAMES - 1).filter(|&z| z > 1e-10)?;
    let spoken = sorted.partition_point(|&z| z >= loudest / ratio(SPEECH_RANGE_DB));
    nth((spoken / 20).max(SYLLABLE_FRAMES - 1))
}

/// From the first syllable to the last, without the wait before them and the
/// click of the key after.
fn spoken_frames(frames: &[f64]) -> Range<usize> {
    let all = 0..frames.len();
    let Some(loud) = loud(frames) else { return all };
    let quiet = loud / ratio(SPEECH_RANGE_DB);
    let syllable = |f: &usize| frames[*f..*f + SYLLABLE_FRAMES].iter().all(|&z| z >= quiet);
    let mut starts = (0..(frames.len() + 1).saturating_sub(SYLLABLE_FRAMES)).filter(syllable);
    let Some(first) = starts.next() else { return all };
    first..starts.next_back().unwrap_or(first) + SYLLABLE_FRAMES
}

/// How loud the speech in some frames is, leaving out the pauses. Not the
/// integrated loudness: its blocks are as long as a word, so a word on its own
/// would be measured with the silence around it. None when there is nothing
/// but silence.
fn speech_level(frames: &[f64]) -> Option<f64> {
    let loud = loud(frames)?;
    let spoken: Vec<f64> = frames.iter().copied().filter(|&z| z >= loud / ratio(SPEECH_RANGE_DB)).collect();
    let energy = spoken.iter().map(|z| z.min(loud * ratio(LOUDEST_DB))).sum::<f64>() / spoken.len() as f64;
    Some(loudness_from_mean_square(energy))
}

/// Where what is recorded in the app for a chapter is kept.
pub fn takes_dir(recording: &Path) -> PathBuf {
    project_dir(recording).join("takes")
}

/// A file name for the next recording: numbered after every one there has
/// been, whether the project still uses it or not, so none is written over.
pub fn next_take(recording: &Path) -> String {
    let last = std::fs::read_dir(takes_dir(recording))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_prefix("take-")?.split('.').next()?.parse::<u32>().ok()
        })
        .max()
        .unwrap_or(0);
    format!("take-{:03}.wav", last + 1)
}

/// A chapter's audio: the recording it was opened from, the sessions that
/// carried it on, and after those its takes, each where its [`Recorded::at`]
/// says, with silence between. The whole is in the opened recording's own rate,
/// channels and format, which is what the edit is written in; a chapter without
/// one is in its first session's.
#[derive(Clone, Debug)]
pub struct ChapterAudio {
    pub audio: Audio,
    /// How many samples of it are the recording the chapter was opened from.
    opened: usize,
    /// And how many are the chapter's own: that and the sessions.
    own: usize,
    parts: Parts,
    /// The sessions whose files could not be read, which are silent in it.
    missing: Vec<Session>,
}

/// A stretch of a file of its own, where the chapter's audio has it.
#[derive(Clone, Debug, PartialEq)]
struct Clip {
    file: String,
    /// Seconds of the chapter.
    at: f64,
    end: f64,
    /// Seconds into the file.
    from: f64,
    gain_db: f64,
    /// It runs on from other reading, where a take stands in silence.
    joined: bool,
}

/// A rate for a chapter with nothing in it yet.
const EMPTY_RATE: u32 = 48_000;

impl ChapterAudio {
    /// A chapter as it is on the disk. A session whose file is gone is silent
    /// in it, so that the rest can still be worked on and what was read in it
    /// read again: a take can be taken out of the chapter, but a session is
    /// what the ones after it follow.
    pub fn read(recording: &Path, parts: &Parts) -> Result<Self, ReaderError> {
        let audio = if parts.scripted {
            Audio { signal: Signal::mono(EMPTY_RATE, Vec::new()), bit_depth: TAKE_BITS, format: SampleFormat::Int }
        } else {
            read_recording(recording)?
        };
        let opened = audio.signal.len();
        let mut chapter = Self { audio, opened, own: opened, parts: Parts { scripted: parts.scripted, ..Parts::default() }, missing: Vec::new() };
        chapter.put(recording, parts, true)?;
        Ok(chapter)
    }

    /// The sessions that are silent in it, and the seconds of the chapter
    /// each has.
    pub fn missing(&self) -> impl Iterator<Item = (&str, f64, f64)> {
        let spans = laid(self.opened_seconds(), &self.parts.sessions);
        let silent = self.parts.sessions.iter().zip(spans).filter(|(s, _)| self.missing.contains(s));
        silent.map(|(s, span)| (s.file.as_str(), span.start as f64 * FRAME_SEC, span.end as f64 * FRAME_SEC))
    }

    /// The first of those that `pieces` of the chapter play from, by more than
    /// a time is off by once it has been written down and read back.
    pub fn missing_from(&self, pieces: &[Piece]) -> Option<&str> {
        const OFF: f64 = 1e-3;
        let plays = |from: f64, to: f64| pieces.iter().any(|p| p.start < to - OFF && p.end > from + OFF);
        self.missing().find(|&(_, from, to)| plays(from, to)).map(|(file, ..)| file)
    }

    /// How many samples of it are the chapter's own recording, which comes
    /// first.
    pub fn own(&self) -> usize {
        self.own
    }

    /// The length of the chapter's own recording.
    pub(crate) fn seconds(&self) -> f64 {
        self.own as f64 / self.rate()
    }

    fn rate(&self) -> f64 {
        f64::from(self.audio.signal.sample_rate())
    }

    /// The length of the recording the chapter was opened from.
    pub(crate) fn opened_seconds(&self) -> f64 {
        self.opened as f64 / self.rate()
    }

    /// How loud the speech in the recording the chapter was opened from is, to
    /// know it from another. Not weighted: it is compared only with itself,
    /// and filtering an hour takes seconds.
    pub(crate) fn loudness(&self) -> Option<f64> {
        let signal = &self.audio.signal;
        let frame = frame_samples(signal.sample_rate());
        let energy = |samples: &[f32]| samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / frame as f64;
        let frames: Vec<f64> = (0..self.opened / frame)
            .map(|k| signal.channels().iter().map(|c| energy(&c[k * frame..(k + 1) * frame])).sum())
            .collect();
        speech_level(&frames)
    }

    /// These as loud as they are to be beside this recording, which may not be
    /// the one they were matched to.
    pub(crate) fn beside(&self, mut parts: Parts) -> Parts {
        let sessions = parts.sessions.iter_mut().map(|s| &mut s.level);
        let mut levels: Vec<_> = sessions.chain(parts.recordings.iter_mut().map(|r| &mut r.level)).collect();
        if !levels.is_empty() {
            let loudness = self.loudness();
            levels.iter_mut().for_each(|level| **level = level.beside(loudness));
        }
        parts
    }

    pub fn parts(&self) -> &Parts {
        &self.parts
    }

    /// Whether all of these are in it, each where it says. It may hold takes
    /// besides, which are in nothing's way.
    pub fn holds(&self, parts: &Parts) -> bool {
        let held = |r: &Recorded| self.parts.recordings.iter().any(|h| (&h.file, h.at, h.level) == (&r.file, r.at, r.level));
        self.parts.sessions == parts.sessions && parts.recordings.iter().all(held)
    }

    /// Where each of these goes, and how.
    fn clips(&self, parts: &Parts) -> Vec<Clip> {
        let spans = laid(self.opened_seconds(), &parts.sessions);
        let sessions = parts.sessions.iter().zip(spans).map(|(s, span)| Clip {
            file: s.file.clone(),
            at: span.start as f64 * FRAME_SEC,
            end: span.end as f64 * FRAME_SEC,
            from: s.from,
            gain_db: s.level.gain_db,
            joined: true,
        });
        let takes = parts.recordings.iter().map(|r| Clip {
            file: r.file.clone(),
            at: r.at,
            end: r.end(),
            from: 0.0,
            gain_db: r.level.gain_db,
            joined: false,
        });
        sessions.chain(takes).collect()
    }

    /// Hold these after the opened recording, reading only what is not held
    /// already. When one cannot be read nothing changes.
    pub fn set_parts(&mut self, recording: &Path, parts: &Parts) -> Result<(), ReaderError> {
        self.put(recording, parts, false)
    }

    /// [`Self::set_parts`], where a session may be `silent` if it cannot be
    /// read and another can.
    pub(crate) fn put(&mut self, recording: &Path, parts: &Parts, silent: bool) -> Result<(), ReaderError> {
        let (held, clips) = (self.clips(&self.parts), self.clips(parts));
        let sessions = parts.sessions.len();
        let own_seconds = clips[..sessions].last().map_or(self.opened_seconds(), |c| c.end);
        if clips[sessions..].iter().any(|c| c.at < own_seconds) {
            return Err(ReaderError::Longer);
        }
        let kept = held.iter().zip(&clips).take_while(|(a, b)| a == b).count();
        let mut added = Vec::new();
        let mut unread = None;
        for (i, clip) in clips.iter().enumerate().skip(kept) {
            match read_recording(&takes_dir(recording).join(&clip.file)) {
                Ok(audio) => added.push(Some(audio.signal)),
                Err(e) if silent && i < sessions => {
                    added.push(None);
                    unread.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        }
        // With nothing at all to hear it is not a chapter with a gap in it.
        if let Some(e) = unread
            && self.opened == 0
            && added.iter().all(Option::is_none)
        {
            return Err(e);
        }
        let mut missing: Vec<Session> = self.missing.iter().filter(|s| parts.sessions[..kept.min(sessions)].contains(s)).cloned().collect();
        missing.extend(added.iter().zip(&parts.sessions[kept.min(sessions)..]).filter(|(file, _)| file.is_none()).map(|(_, s)| s.clone()));
        let signal = std::mem::replace(&mut self.audio.signal, Signal::new(EMPTY_RATE, Vec::new()));
        // Nothing is in the chapter to say what it is in but the first of
        // these.
        let rate = match added.iter().flatten().next() {
            Some(first) if self.opened == 0 && kept == 0 => first.sample_rate(),
            _ => signal.sample_rate(),
        };
        let sample = |seconds: f64| (seconds * f64::from(rate)).round() as usize;
        let mut channels = signal.into_channels();
        for channel in &mut channels {
            channel.truncate(clips[..kept].last().map_or(self.opened, |c| sample(c.end)));
        }
        for (clip, file) in clips[kept..].iter().zip(added) {
            // Recorded with whatever microphone was to hand: one voice, which
            // every channel of the chapter gets.
            let file = file.unwrap_or_else(|| Signal::mono(rate, Vec::new()));
            let mut mono = file.to_mono();
            let from = ((clip.from * f64::from(file.sample_rate())).round() as usize).min(mono.len());
            mono.drain(..from);
            let mut mono = leveller_dsp::resample::resample(&[mono], file.sample_rate(), rate).remove(0);
            let gain = leveller_dsp::signal::from_db(clip.gain_db) as f32;
            let (from, to) = (sample(clip.at), sample(clip.end));
            // To the sample, whatever the conversion rounded to.
            mono.resize(to - from, 0.0);
            // What was not spoken may be past full scale now.
            mono.iter_mut().for_each(|s| *s = (*s * gain).clamp(-1.0, 1.0));
            if clip.joined {
                // One room ends and another begins, and where they meet would
                // be a click.
                let seam = sample(SEAM_SEC).min(mono.len() / 2);
                let end = mono.len();
                for i in 0..seam {
                    let up = (i as f32 + 0.5) / seam as f32;
                    mono[i] *= up;
                    mono[end - 1 - i] *= up;
                }
            }
            for channel in &mut channels {
                channel.resize(from.max(channel.len()), 0.0);
                channel.extend(&mono);
            }
        }
        self.own = if sessions == 0 { self.opened } else { sample(own_seconds) };
        self.audio.signal = Signal::new(rate, channels);
        self.parts = parts.clone();
        self.missing = missing;
        Ok(())
    }

    /// What the models are given to listen to, mono at 16 kHz: the recording
    /// the chapter was opened from, or one of its takes.
    pub(crate) fn model_input(&self, take: Option<&Recorded>) -> Vec<f32> {
        let sample = |seconds: f64| (seconds * self.rate()).round() as usize;
        self.model_input_between(take.map_or(0..self.opened, |r| sample(r.at)..sample(r.end())))
    }

    /// The same of some frames of the model, and exactly that many.
    pub(crate) fn model_input_of(&self, frames: &Range<usize>) -> Vec<f32> {
        let sample = |frame: usize| ((frame as f64 * FRAME_SEC * self.rate()).round() as usize).min(self.own);
        let mut input = self.model_input_between(sample(frames.start)..sample(frames.end));
        input.resize(frames.len() * FRAME_SAMPLES, 0.0);
        input
    }

    pub(crate) fn model_input_between(&self, samples: Range<usize>) -> Vec<f32> {
        let rate = self.audio.signal.sample_rate();
        let mono = self.audio.signal.to_mono_between(samples);
        leveller_dsp::resample::resample(&[mono], rate, wav2vec2::SAMPLE_RATE).into_iter().next().unwrap_or_default()
    }
}

/// A take being recorded.
///
/// What the microphone gives is written as it comes, every channel of it, and
/// only made a take at the end: an interface has as many inputs as it has,
/// the microphone is in one of them, and which one is not known until
/// somebody has spoken.
pub struct TakeWriter {
    part: PathBuf,
    take: PathBuf,
    file: BufWriter<File>,
    rate: u32,
    frames: u64,
    /// The sum of squares in each channel.
    energy: Vec<f64>,
}

/// Recorded at the depth voice recordings are made in.
const TAKE_BITS: u16 = 24;

impl TakeWriter {
    /// Start the next take of `recording`, from a microphone with this many
    /// channels at this rate.
    pub fn create(recording: &Path, channels: usize, rate: u32) -> Result<Self, ReaderError> {
        let dir = takes_dir(recording);
        std::fs::create_dir_all(&dir).map_err(|source| ReaderError::Write { path: dir.clone(), source })?;
        let take = dir.join(next_take(recording));
        let part = take.with_extension("part");
        let file = File::create(&part).map_err(|source| ReaderError::Write { path: part.clone(), source })?;
        Ok(Self { part, take, file: BufWriter::new(file), rate, frames: 0, energy: vec![0.0; channels.max(1)] })
    }

    pub fn seconds(&self) -> f64 {
        self.frames as f64 / f64::from(self.rate.max(1))
    }

    /// Add what was heard since, its channels interleaved.
    pub fn append(&mut self, samples: &[f32]) -> Result<(), ReaderError> {
        for frame in samples.chunks_exact(self.energy.len()) {
            for (sample, energy) in frame.iter().zip(&mut self.energy) {
                *energy += f64::from(*sample) * f64::from(*sample);
                self.file.write_all(&sample.to_le_bytes()).map_err(|source| ReaderError::Write { path: self.part.clone(), source })?;
            }
            self.frames += 1;
        }
        Ok(())
    }

    /// Make what was recorded a take: the channel somebody spoke into, as a
    /// mono WAV. Returns its file's name and its length in seconds. Where that
    /// fails, for want of room on the disk, it can be done again.
    pub fn finish(&mut self) -> Result<(String, f64), ReaderError> {
        let seconds = self.seconds();
        let Self { part, take, file, rate, energy, .. } = self;
        let failed = |source| ReaderError::Write { path: part.clone(), source };
        file.flush().map_err(failed)?;
        let loudest = (0..energy.len()).max_by(|&a, &b| energy[a].total_cmp(&energy[b]).then(b.cmp(&a))).unwrap_or(0);
        let mut raw = BufReader::new(File::open(&*part).map_err(failed)?);
        let mut mono = Vec::new();
        let mut frame = vec![0u8; energy.len() * 4];
        while raw.read_exact(&mut frame).is_ok() {
            let bytes = &frame[loudest * 4..loudest * 4 + 4];
            mono.push(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        let audio = Audio { signal: leveller_dsp::Signal::mono(*rate, mono), bit_depth: TAKE_BITS, format: SampleFormat::Int };
        let bytes = leveller_wav::encode(&audio).map_err(|e| ReaderError::Project(e.to_string()))?;
        if let Err(source) = std::fs::write(&*take, bytes) {
            // Half of one is not a recording.
            let _ = std::fs::remove_file(&*take);
            return Err(ReaderError::Write { path: take.clone(), source });
        }
        // Only once the take is there.
        let _ = std::fs::remove_file(&*part);
        Ok((take.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), seconds))
    }

    /// Stop, and keep nothing of it.
    pub fn discard(self) {
        drop(self.file);
        let _ = std::fs::remove_file(&self.part);
    }
}

#[cfg(test)]
mod tests {
    use leveller_reader::synthetic::analyse_said;

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leveller-takes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, rate: u32, channels: Vec<Vec<f32>>) {
        let audio = Audio { signal: leveller_dsp::Signal::new(rate, channels), bit_depth: 24, format: SampleFormat::Int };
        std::fs::write(path, leveller_wav::encode(&audio).unwrap()).unwrap();
    }

    #[test]
    fn a_take_is_the_channel_that_was_spoken_into() {
        let dir = scratch("channel");
        let wav = dir.join("chapter.wav");
        let mut writer = TakeWriter::create(&wav, 2, 48_000).unwrap();
        // In two goes, the second input live.
        for block in 0..2 {
            let samples: Vec<f32> = (0..4_800).flat_map(|i| [0.0001, if (i + block) % 2 == 0 { 0.5 } else { -0.5 }]).collect();
            writer.append(&samples).unwrap();
        }
        assert!((writer.seconds() - 0.2).abs() < 1e-9);
        let (file, seconds) = writer.finish().unwrap();
        assert_eq!((file.as_str(), seconds), ("take-001.wav", 0.2));
        let take = read_recording(&takes_dir(&wav).join(&file)).unwrap();
        assert_eq!((take.signal.channel_count(), take.signal.len(), take.signal.sample_rate()), (1, 9_600, 48_000));
        assert!((take.signal.peak() - 0.5).abs() < 1e-3);
        assert!(!takes_dir(&wav).join("take-001.part").exists());
        assert_eq!(next_take(&wav), "take-002.wav");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Syllables a fifth of a second long, a pause after each.
    fn voice(rate: u32, seconds: f64, level: f32) -> Vec<f32> {
        (0..(seconds * f64::from(rate)) as usize)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                let on = if t % 0.3 < 0.2 { 1.0 } else { 0.001 };
                level * on * (t * 300.0 * std::f64::consts::TAU).sin() as f32
            })
            .collect()
    }

    fn chapter(channels: Vec<Vec<f32>>) -> ChapterAudio {
        let signal = Signal::new(44_100, channels);
        let own = signal.len();
        ChapterAudio { opened: own, own, audio: Audio { signal, bit_depth: 24, format: SampleFormat::Int }, parts: Parts::default(), missing: Vec::new() }
    }

    fn taken(recordings: &[Recorded]) -> Parts {
        Parts { recordings: recordings.to_vec(), ..Parts::default() }
    }

    /// One syllable in ten seconds of room, at another rate than the chapter.
    fn one_word() -> Vec<f32> {
        let mut take: Vec<f32> = (0..480_000).map(|i| if i % 2 == 0 { 0.0005 } else { -0.0005 }).collect();
        take[240_000..249_600].copy_from_slice(&voice(48_000, 0.2, 0.1));
        take
    }

    fn gain(chapter: &ChapterAudio, around: (f64, f64), words: &[(f64, f64)], take: &[f32]) -> f64 {
        matched(chapter, &Reading { around: vec![around], words: words.to_vec() }, &Signal::mono(48_000, take.to_vec())).gain_db
    }

    #[test]
    fn a_take_is_matched_to_the_reading_around_it() {
        let read = [voice(44_100, 5.0, 0.2), voice(44_100, 5.0, 0.02)].concat();
        let both = chapter(vec![read.clone(); 2]);
        let take = one_word();
        let plain = gain(&both, (0.0, 5.0), &[], &take);
        assert!((plain - 6.0).abs() < 0.5, "{plain}");
        assert!((gain(&both, (5.0, 10.0), &[], &take) + 14.0).abs() < 0.5);
        assert_eq!(gain(&both, (0.0, 5.0), &[], &[0.0; 9_600]), 0.0);
        assert_eq!(gain(&both, (0.0, 0.0), &[], &take), 0.0);

        // The key that stops it is not the voice, and does not hold it down.
        let mut clicked = take.clone();
        clicked[470_000..470_100].fill(0.8);
        assert!((gain(&both, (0.0, 5.0), &[], &clicked) - plain).abs() < 0.1);
        // What was spoken does, rather than clip.
        let mut burst = take.clone();
        burst[244_800] = 0.8;
        assert!((gain(&both, (0.0, 5.0), &[], &burst) - 0.94).abs() < 0.01);

        // Words the chapter read more quietly than the rest stay so, within
        // reason: these it read 20 dB down.
        assert!((gain(&both, (0.0, 5.0), &[(6.0, 7.0)], &take) - (plain - 3.0)).abs() < 0.1);

        // A voice in one channel, where the take goes in both.
        let silent = vec![0.0; read.len()];
        let one = gain(&chapter(vec![read, silent]), (0.0, 5.0), &[], &take);
        assert!((one - (plain - 3.0)).abs() < 0.1, "{one}");
    }

    #[test]
    fn the_reading_around_a_take_is_of_the_other_words() {
        let words: Vec<String> = (0..90).map(|i| format!("{}{}", ["ba", "do", "ki", "lu", "me"][i % 5], ["n", "st", "r"][i / 5 % 3])).collect();
        let script = words.join(" ");
        let (_, analysis) = analyse_said(&script, &script);
        let start = |word: usize| analysis.passes.iter().flat_map(|p| &p.words).find(|r| r.word == word).unwrap().start;
        let clear = |reading: &Reading, from: usize, to: usize| {
            assert!(!reading.around.is_empty());
            assert!(reading.around.iter().all(|&(a, b)| b <= start(from) || a >= start(to)), "{reading:?}");
        };
        // However many they are, and when there is nothing else near them.
        let long = Reading::of(&analysis, (25, 65));
        assert_eq!(long.words.len(), 1);
        clear(&long, 25, 65);
        clear(&Reading::of(&analysis, (40, 41)), 40, 41);
        // The whole chapter read again has only itself to go by.
        let all = Reading::of(&analysis, (0, 90));
        assert_eq!(all.around, all.words);
    }

    #[test]
    fn a_take_goes_with_the_chapter_when_that_is_replaced_by_a_louder_one() {
        let read = voice(44_100, 5.0, 0.1);
        let quiet = chapter(vec![read.clone()]);
        let level = matched(&quiet, &Reading { around: vec![(0.0, 5.0)], words: Vec::new() }, &Signal::mono(48_000, one_word()));
        let take = Recorded { file: "take-001.wav".into(), at: 7.0, seconds: 10.0, words: None, level };
        let parts = taken(std::slice::from_ref(&take));
        assert_eq!(quiet.beside(parts.clone()), parts, "the same recording");
        let loud = chapter(vec![read.iter().map(|s| s * 3.0).collect()]);
        let session = Session { file: "take-002.wav".into(), from: 0.0, to: 1.0, level };
        let moved = loud.beside(Parts { sessions: vec![session], ..parts });
        assert!((moved.recordings[0].level.gain_db - level.gain_db - to_db(3.0)).abs() < 0.01);
        assert_eq!(moved.sessions[0].level, moved.recordings[0].level);
        assert_eq!(loud.beside(moved.clone()), moved);
    }

    #[test]
    fn a_take_given_up_on_leaves_nothing_and_one_cut_short_keeps_its_number() {
        let dir = scratch("discard");
        let wav = dir.join("chapter.wav");
        TakeWriter::create(&wav, 1, 48_000).unwrap().discard();
        assert_eq!(next_take(&wav), "take-001.wav");
        // As a crash leaves it: what was spoken is there to be rescued, and
        // the next take does not write over it.
        let mut writer = TakeWriter::create(&wav, 1, 48_000).unwrap();
        writer.append(&[0.1; 480]).unwrap();
        drop(writer);
        assert_eq!(next_take(&wav), "take-002.wav");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chapters_audio_is_its_recording_and_its_takes_where_they_belong() {
        let dir = scratch("timeline");
        let wav = dir.join("chapter.wav");
        write(&wav, 44_100, vec![vec![0.1; 44_100], vec![0.2; 44_100]]);
        std::fs::create_dir_all(takes_dir(&wav)).unwrap();
        // Another rate, and one channel.
        write(&takes_dir(&wav).join("take-001.wav"), 48_000, vec![vec![0.5; 24_000]]);
        write(&takes_dir(&wav).join("take-002.wav"), 44_100, vec![vec![0.3; 4_410]]);
        let one = Recorded { file: "take-001.wav".into(), at: 3.0, seconds: 0.5, words: Some((0, 1)), level: Matched::default() };
        let two = Recorded { file: "take-002.wav".into(), at: 5.0, seconds: 0.1, words: Some((0, 1)), level: Matched::default() };

        let mut chapter = ChapterAudio::read(&wav, &taken(&[one.clone(), two.clone()])).unwrap();
        let level = |c: &ChapterAudio, channel: usize, seconds: f64| c.audio.signal.channel(channel)[(seconds * 44_100.0) as usize];
        assert_eq!(chapter.audio.signal.len(), 5 * 44_100 + 4_410);
        assert!((level(&chapter, 1, 0.5) - 0.2).abs() < 1e-3, "the recording as it was");
        assert_eq!(level(&chapter, 0, 2.0), 0.0);
        assert!((level(&chapter, 0, 3.25) - 0.5).abs() < 1e-2 && (level(&chapter, 1, 3.25) - 0.5).abs() < 1e-2);
        assert!((level(&chapter, 1, 5.05) - 0.3).abs() < 1e-3);
        assert_eq!(chapter.model_input(Some(&one)).len(), 8_000);

        // Louder, where it was recorded too quietly.
        let louder = Recorded { level: Matched { gain_db: to_db(1.5), beside_db: None }, ..one.clone() };
        let matched = ChapterAudio::read(&wav, &taken(&[louder])).unwrap();
        assert!((level(&matched, 0, 3.25) - 0.75).abs() < 1e-2);

        // Without the first, the second stays where it was.
        chapter.set_parts(&wav, &taken(std::slice::from_ref(&two))).unwrap();
        assert_eq!(level(&chapter, 0, 3.25), 0.0);
        assert!((level(&chapter, 1, 5.05) - 0.3).abs() < 1e-3);
        // One whose file is gone changes nothing.
        let gone = Recorded { file: "take-009.wav".into(), at: 7.0, ..two.clone() };
        assert!(chapter.set_parts(&wav, &taken(&[two.clone(), gone])).is_err());
        assert_eq!(chapter.parts(), &taken(std::slice::from_ref(&two)));
        chapter.set_parts(&wav, &Parts::default()).unwrap();
        assert_eq!(chapter.audio.signal.len(), 44_100);

        // Nor are they held where a longer recording now is.
        write(&wav, 44_100, vec![vec![0.1; 4 * 44_100]]);
        assert!(matches!(ChapterAudio::read(&wav, &taken(&[one, two])), Err(ReaderError::Longer)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sessions_follow_each_other_and_the_takes_follow_them() {
        let dir = scratch("sessions");
        let wav = dir.join("chapter.wav");
        std::fs::create_dir_all(takes_dir(&wav)).unwrap();
        write(&takes_dir(&wav).join("take-001.wav"), 44_100, vec![vec![0.5; 88_200]]);
        write(&takes_dir(&wav).join("take-002.wav"), 48_000, vec![vec![0.1; 96_000]]);
        write(&takes_dir(&wav).join("take-003.wav"), 44_100, vec![vec![0.3; 44_100]]);
        let one = Session { file: "take-001.wav".into(), from: 0.5, to: 1.5, level: Matched::default() };
        let two = Session { file: "take-002.wav".into(), level: Matched { gain_db: to_db(2.0), beside_db: None }, ..one.clone() };
        let take = Recorded { file: "take-003.wav".into(), at: 4.0, seconds: 1.0, words: None, level: Matched::default() };
        let parts = Parts { scripted: true, sessions: vec![one.clone(), two.clone()], recordings: vec![take.clone()] };
        let level = |c: &ChapterAudio, seconds: f64| c.audio.signal.channel(0)[(seconds * 44_100.0) as usize];

        // There is nothing until the first, and then the rate is its.
        let none = Parts { scripted: true, ..Parts::default() };
        let mut chapter = ChapterAudio::read(&wav, &none).unwrap();
        assert_eq!((chapter.own(), chapter.seconds(), chapter.loudness()), (0, 0.0, None));
        chapter.set_parts(&wav, &parts).unwrap();
        assert_eq!((chapter.audio.signal.sample_rate(), chapter.own(), chapter.audio.signal.len()), (44_100, 88_200, 5 * 44_100));
        assert!((level(&chapter, 0.5) - 0.5).abs() < 1e-3 && (level(&chapter, 1.5) - 0.2).abs() < 1e-2);
        assert!((level(&chapter, 4.5) - 0.3).abs() < 1e-3 && level(&chapter, 3.0) == 0.0);
        assert!(level(&chapter, 0.0) < 0.01 && level(&chapter, 0.9999) < 0.01 && level(&chapter, 1.00001).abs() < 0.01, "no click between them");
        assert!(chapter.holds(&parts) && !chapter.holds(&Parts { sessions: vec![one.clone()], ..parts.clone() }));
        assert_eq!(ChapterAudio::read(&wav, &parts).unwrap().audio.signal, chapter.audio.signal);

        // Without the second the take is where that puts it, and without
        // either the chapter is empty again, whatever is read into it next.
        let fewer = Parts { sessions: vec![one], recordings: vec![Recorded { at: 3.0, ..take }], ..parts.clone() };
        chapter.set_parts(&wav, &fewer).unwrap();
        assert_eq!((chapter.own(), chapter.audio.signal.len()), (44_100, 4 * 44_100));
        assert!((level(&chapter, 3.5) - 0.3).abs() < 1e-3);
        chapter.set_parts(&wav, &none).unwrap();
        assert!(chapter.audio.signal.is_empty());
        chapter.set_parts(&wav, &Parts { sessions: vec![two], ..none }).unwrap();
        assert_eq!((chapter.audio.signal.sample_rate(), chapter.own()), (48_000, 48_000));

        // After an opened recording that ends within a frame of the model,
        // the next one begins on a frame.
        write(&wav, 44_100, vec![vec![0.1; 44_200]; 2]);
        let on = Parts { scripted: false, recordings: Vec::new(), ..parts };
        let chapter = ChapterAudio::read(&wav, &on).unwrap();
        assert_eq!(chapter.own(), 51 * 882 + 2 * 44_100);
        assert_eq!(laid(chapter.opened_seconds(), &on.sessions), [51..101, 101..151]);
        assert_eq!(chapter.model_input_of(&(51..101)).len(), 50 * FRAME_SAMPLES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_whose_file_is_gone_is_silent_and_the_rest_is_there() {
        let dir = scratch("gone");
        let wav = dir.join("chapter.wav");
        std::fs::create_dir_all(takes_dir(&wav)).unwrap();
        let session = |k: usize| Session { file: format!("take-{k:03}.wav"), from: 0.0, to: 1.0, level: Matched::default() };
        for k in 1..4 {
            write(&takes_dir(&wav).join(format!("take-{k:03}.wav")), 44_100, vec![vec![0.5; 44_100]]);
        }
        let parts = Parts { scripted: true, sessions: vec![session(1), session(2)], recordings: Vec::new() };
        let gone = |k: usize| std::fs::remove_file(takes_dir(&wav).join(format!("take-{k:03}.wav"))).unwrap();
        let level = |c: &ChapterAudio, seconds: f64| c.audio.signal.channel(0)[(seconds * 44_100.0) as usize];
        assert_eq!(ChapterAudio::read(&wav, &parts).unwrap().missing().count(), 0);

        gone(1);
        let mut chapter = ChapterAudio::read(&wav, &parts).unwrap();
        assert_eq!(chapter.missing().collect::<Vec<_>>(), [("take-001.wav", 0.0, 1.0)]);
        assert_eq!((chapter.audio.signal.sample_rate(), chapter.own()), (44_100, 88_200));
        assert!(level(&chapter, 0.5) == 0.0 && level(&chapter, 1.5) > 0.4);
        // It can be read on from, and is as silent then.
        let on = Parts { sessions: vec![session(1), session(2), session(3)], ..parts.clone() };
        chapter.set_parts(&wav, &on).unwrap();
        assert_eq!((chapter.missing().count(), chapter.own()), (1, 3 * 44_100));
        assert!(level(&chapter, 2.5) > 0.4);
        // One that was only just recorded is not to be silent unsaid.
        assert!(chapter.set_parts(&wav, &Parts { sessions: vec![session(4)], ..parts.clone() }).is_err());
        assert!(chapter.holds(&on));
        gone(2);
        assert!(ChapterAudio::read(&wav, &parts).is_err(), "there is nothing left of it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_is_what_was_read_and_not_the_settling_down() {
        let room = |seconds: f64| vec![0.0002; (seconds * 48_000.0) as usize];
        let (from, to) = spoken(&Signal::mono(48_000, [room(4.0), voice(48_000, 6.2, 0.1), room(3.0)].concat()));
        assert!((from - 3.7).abs() < 0.03 && (to - 10.7).abs() < 0.03, "{from} {to}");
        assert!((to / LEVEL_FRAME_SEC).fract().min(1.0 - (to / LEVEL_FRAME_SEC).fract()) < 1e-6);
        // Begun and ended on a word, there is no more to keep.
        let (from, to) = spoken(&Signal::mono(48_000, voice(48_000, 6.2, 0.1)));
        assert!(from == 0.0 && (to - 6.2).abs() < 0.03, "{from} {to}");
        assert_eq!(spoken(&Signal::mono(48_000, vec![0.0; 48_010])), (0.0, 1.0));
        // In a room that can be heard, a last line in a whisper.
        let still = |seconds: f64| vec![0.0; (seconds * 48_000.0) as usize];
        let mut read = [still(4.0), voice(48_000, 6.2, 0.1), still(1.0), voice(48_000, 2.0, 0.006), still(3.0)].concat();
        read.iter_mut().enumerate().for_each(|(i, s)| *s += ((i * 7919) % 101) as f32 * 1e-5 - 5e-4);
        let (from, to) = spoken(&Signal::mono(48_000, read));
        assert!((from - 3.7).abs() < 0.03 && (to - 13.7).abs() < 0.15, "{from} {to}");
        // But not the chair, as loud as that, well before the first word.
        let read = [room(0.5), voice(48_000, 0.2, 0.006), room(3.3), voice(48_000, 6.2, 0.1), room(3.0)].concat();
        let (from, to) = spoken(&Signal::mono(48_000, read));
        assert!((from - 3.7).abs() < 0.03 && (to - 10.7).abs() < 0.03, "{from} {to}");
    }

    #[test]
    fn a_session_is_matched_to_the_end_of_what_was_read() {
        let words: Vec<String> = (0..400).map(|i| format!("{}{}{}", ["ba", "do", "ki", "lu", "me"][i % 5], ["n", "st", "r"][i / 5 % 3], ["", "a", "o"][i / 15 % 3])).collect();
        let script = words.join(" ");
        let (_, analysis) = analyse_said(&script, &words[..350].join(" "));
        let reading = Reading::before(&analysis);
        let reads = |word: usize| analysis.passes.iter().flat_map(|p| &p.words).find(|r| r.word == word).unwrap();
        assert_eq!((reading.around[0].0, reading.around.last().unwrap().1), (reads(50).start, reads(349).end));
        let (_, unread) = analyse_said(&script, "");
        assert_eq!(Reading::before(&unread), Reading::default());
    }
}
