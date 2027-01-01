//! What is recorded in the Script Reader for a chapter, after its own
//! recording.
//!
//! A take is written to disk as it is spoken, so that a crash or a flat
//! battery costs nothing that was read, and kept as its own file in
//! `<name>.reader/takes/`. The chapter's recording is never written to. In
//! memory the two are one timeline ([`ChapterAudio`]): playback, the edit and
//! the export cut pieces out of one signal and need not know how many files
//! it came from.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use leveller_dsp::Signal;
use leveller_dsp::loudness::{Weighted, loudness_from_mean_square};
use leveller_dsp::signal::to_db;
use leveller_model::wav2vec2;
use leveller_reader::analysis::{Analysis, Take};
use leveller_wav::{Audio, SampleFormat};
use serde::{Deserialize, Serialize};

use crate::reader::{ReaderError, project_dir, read_recording};

/// A recording made in the app for a chapter.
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
    /// How loud the chapter's own recording was then. Another file in its
    /// place may be louder, and the take goes with it.
    pub beside_db: Option<f64>,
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
        // Every pass that reads any of them, from its first to its last.
        let read = |from: usize, to: usize| {
            let own = analysis.passes.iter().filter(|p| p.take.is_none());
            own.filter_map(move |p| {
                let mut words = p.words.iter().filter(|r| (from..to).contains(&r.word));
                let first = words.next()?;
                let last = words.next_back().unwrap_or(first);
                Some(((first.start, last.end), (first.word, last.word + 1) == (from, to)))
            })
        };
        let spans = |from, to| read(from, to).map(|(span, _)| span);
        let words = read(from, to).filter(|(_, whole)| *whole).map(|(span, _)| span).collect();
        let enough = |spans: &Vec<(f64, f64)>| spans.iter().map(|(a, b)| b - a).sum::<f64>() >= AROUND_SEC;
        let near = spans(from.saturating_sub(AROUND_WORDS), from).chain(spans(to, to + AROUND_WORDS)).collect();
        let others = || spans(0, from).chain(spans(to, usize::MAX)).collect();
        let around = Some(near).filter(enough).or_else(|| Some(others()).filter(enough));
        // A chapter that is these words and no more is all there is to go by.
        Self { words, around: around.unwrap_or_else(|| spans(0, usize::MAX).collect()) }
    }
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

impl Recorded {
    /// This beside a chapter's own recording that is `beside_db` loud: as
    /// much louder or quieter as that is than the one it was matched to.
    fn beside(mut self, beside_db: Option<f64>) -> Self {
        if let (Some(then), Some(now)) = (self.level.beside_db, beside_db)
            && (now - then).abs() > SAME_DB
        {
            self.level = Matched { gain_db: self.level.gain_db + now - then, beside_db };
        }
        self
    }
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

/// A chapter's audio: its recording, and after it what was recorded in the
/// app, each where its [`Recorded::at`] says, with silence between. The whole
/// is in the recording's own rate, channels and format, which is what the
/// edit is written in.
#[derive(Clone, Debug)]
pub struct ChapterAudio {
    pub audio: Audio,
    /// How many samples of it are the recording.
    pub(crate) own: usize,
    recordings: Vec<Recorded>,
}

impl ChapterAudio {
    pub fn read(recording: &Path, recordings: &[Recorded]) -> Result<Self, ReaderError> {
        let audio = read_recording(recording)?;
        let own = audio.signal.len();
        let mut chapter = Self { audio, own, recordings: Vec::new() };
        chapter.set_recordings(recording, recordings)?;
        Ok(chapter)
    }

    /// How many samples of it are the chapter's own recording, which comes
    /// first.
    pub fn own(&self) -> usize {
        self.own
    }

    /// The length of the chapter's own recording.
    pub(crate) fn seconds(&self) -> f64 {
        self.own as f64 / f64::from(self.audio.signal.sample_rate())
    }

    /// How loud the speech in the chapter's own recording is, to know it from
    /// another. Not weighted: it is compared only with itself, and filtering
    /// an hour takes seconds.
    pub(crate) fn loudness(&self) -> Option<f64> {
        let signal = &self.audio.signal;
        let frame = frame_samples(signal.sample_rate());
        let energy = |samples: &[f32]| samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / frame as f64;
        let frames: Vec<f64> = (0..self.own / frame)
            .map(|k| signal.channels().iter().map(|c| energy(&c[k * frame..(k + 1) * frame])).sum())
            .collect();
        speech_level(&frames)
    }

    /// These as loud as they are to be beside this recording, which may not be
    /// the one they were matched to.
    pub(crate) fn beside(&self, recordings: Vec<Recorded>) -> Vec<Recorded> {
        if recordings.is_empty() {
            return recordings;
        }
        let loudness = self.loudness();
        recordings.into_iter().map(|r| r.beside(loudness)).collect()
    }

    pub fn recordings(&self) -> &[Recorded] {
        &self.recordings
    }

    /// Whether all of these are in it, each where it says.
    pub fn holds(&self, recordings: &[Recorded]) -> bool {
        recordings.iter().all(|r| self.recordings.iter().any(|h| (&h.file, h.at, h.level) == (&r.file, r.at, r.level)))
    }

    /// Hold these recordings after the chapter's own, reading only the ones
    /// not held already. When one cannot be read nothing changes.
    pub fn set_recordings(&mut self, recording: &Path, recordings: &[Recorded]) -> Result<(), ReaderError> {
        if recordings.iter().any(|r| r.at < self.seconds()) {
            return Err(ReaderError::Longer);
        }
        // The words a take was for say nothing about its audio.
        let same = |a: &Recorded, b: &Recorded| (&a.file, a.at, a.level) == (&b.file, b.at, b.level);
        let kept = self.recordings.iter().zip(recordings).take_while(|(a, b)| same(a, b)).count();
        let added = recordings[kept..]
            .iter()
            .map(|r| read_recording(&takes_dir(recording).join(&r.file)))
            .collect::<Result<Vec<_>, _>>()?;
        let rate = self.audio.signal.sample_rate();
        let sample = |seconds: f64| (seconds * f64::from(rate)).round() as usize;
        let length = self.recordings[..kept].last().map_or(self.own, |r| sample(r.end()).max(self.own));
        let mut channels = std::mem::replace(&mut self.audio.signal, leveller_dsp::Signal::new(rate, Vec::new())).into_channels();
        for channel in &mut channels {
            channel.truncate(length);
        }
        for (r, take) in recordings[kept..].iter().zip(added) {
            // Recorded with whatever microphone was to hand: one voice, which
            // every channel of the chapter gets.
            let mono = leveller_dsp::resample::resample(&[take.signal.to_mono()], take.signal.sample_rate(), rate);
            let gain = leveller_dsp::signal::from_db(r.level.gain_db) as f32;
            let (from, to) = (sample(r.at), sample(r.end()));
            for channel in &mut channels {
                channel.resize(from.max(channel.len()), 0.0);
                // What was not spoken may be past full scale now.
                channel.extend(mono[0].iter().map(|s| (s * gain).clamp(-1.0, 1.0)));
                // To the sample, whatever the conversion rounded to.
                channel.resize(to, 0.0);
            }
        }
        self.audio.signal = leveller_dsp::Signal::new(rate, channels);
        self.recordings = recordings.to_vec();
        Ok(())
    }

    /// What the models are given to listen to, mono at 16 kHz: the chapter's
    /// recording, or one of its takes.
    pub(crate) fn model_input(&self, take: Option<&Recorded>) -> Vec<f32> {
        let rate = self.audio.signal.sample_rate();
        let sample = |seconds: f64| (seconds * f64::from(rate)).round() as usize;
        self.model_input_between(take.map_or(0..self.own, |r| sample(r.at)..sample(r.end())))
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
    /// mono WAV. Returns its file's name and its length in seconds.
    pub fn finish(self) -> Result<(String, f64), ReaderError> {
        let seconds = self.seconds();
        let Self { part, take, file, rate, energy, .. } = self;
        let failed = |source| ReaderError::Write { path: part.clone(), source };
        drop(file.into_inner().map_err(|e| failed(e.into_error()))?);
        let loudest = (0..energy.len()).max_by(|&a, &b| energy[a].total_cmp(&energy[b]).then(b.cmp(&a))).unwrap_or(0);
        let mut raw = BufReader::new(File::open(&part).map_err(failed)?);
        let mut mono = Vec::new();
        let mut frame = vec![0u8; energy.len() * 4];
        while raw.read_exact(&mut frame).is_ok() {
            let bytes = &frame[loudest * 4..loudest * 4 + 4];
            mono.push(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        let audio = Audio { signal: leveller_dsp::Signal::mono(rate, mono), bit_depth: TAKE_BITS, format: SampleFormat::Int };
        let bytes = leveller_wav::encode(&audio).map_err(|e| ReaderError::Project(e.to_string()))?;
        std::fs::write(&take, bytes).map_err(|source| ReaderError::Write { path: take.clone(), source })?;
        // Only once the take is there.
        let _ = std::fs::remove_file(&part);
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
        ChapterAudio { own: signal.len(), audio: Audio { signal, bit_depth: 24, format: SampleFormat::Int }, recordings: Vec::new() }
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
        assert_eq!(quiet.beside(vec![take.clone()]), std::slice::from_ref(&take), "the same recording");
        let loud = chapter(vec![read.iter().map(|s| s * 3.0).collect()]);
        let moved = loud.beside(vec![take.clone()]).remove(0);
        assert!((moved.level.gain_db - take.level.gain_db - to_db(3.0)).abs() < 0.01);
        assert_eq!(loud.beside(vec![moved.clone()]), [moved]);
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

        let mut chapter = ChapterAudio::read(&wav, &[one.clone(), two.clone()]).unwrap();
        let level = |c: &ChapterAudio, channel: usize, seconds: f64| c.audio.signal.channel(channel)[(seconds * 44_100.0) as usize];
        assert_eq!(chapter.audio.signal.len(), 5 * 44_100 + 4_410);
        assert!((level(&chapter, 1, 0.5) - 0.2).abs() < 1e-3, "the recording as it was");
        assert_eq!(level(&chapter, 0, 2.0), 0.0);
        assert!((level(&chapter, 0, 3.25) - 0.5).abs() < 1e-2 && (level(&chapter, 1, 3.25) - 0.5).abs() < 1e-2);
        assert!((level(&chapter, 1, 5.05) - 0.3).abs() < 1e-3);
        assert_eq!(chapter.model_input(Some(&one)).len(), 8_000);

        // Louder, where it was recorded too quietly.
        let louder = Recorded { level: Matched { gain_db: to_db(1.5), beside_db: None }, ..one.clone() };
        let matched = ChapterAudio::read(&wav, &[louder]).unwrap();
        assert!((level(&matched, 0, 3.25) - 0.75).abs() < 1e-2);

        // Without the first, the second stays where it was.
        chapter.set_recordings(&wav, std::slice::from_ref(&two)).unwrap();
        assert_eq!(level(&chapter, 0, 3.25), 0.0);
        assert!((level(&chapter, 1, 5.05) - 0.3).abs() < 1e-3);
        // One whose file is gone changes nothing.
        let gone = Recorded { file: "take-009.wav".into(), at: 7.0, ..two.clone() };
        assert!(chapter.set_recordings(&wav, &[two.clone(), gone]).is_err());
        assert_eq!(chapter.recordings(), std::slice::from_ref(&two));
        chapter.set_recordings(&wav, &[]).unwrap();
        assert_eq!(chapter.audio.signal.len(), 44_100);

        // Nor are they held where a longer recording now is.
        write(&wav, 44_100, vec![vec![0.1; 4 * 44_100]]);
        assert!(matches!(ChapterAudio::read(&wav, &[one, two]), Err(ReaderError::Longer)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
