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
use std::path::{Path, PathBuf};

use leveller_model::wav2vec2;
use leveller_reader::analysis::Take;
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

    /// The chapter as an analysis starts from it: its takes moved past the
    /// end of its recording, if that was replaced by a longer one since they
    /// were made. All by as much, so they stay in order and as far apart:
    /// that many seconds is returned too, for what was done in them.
    pub(crate) fn read_clear(recording: &Path, recordings: &[Recorded]) -> Result<(Self, f64), ReaderError> {
        let mut chapter = Self::read(recording, &[])?;
        let own = chapter.seconds();
        let by = recordings.first().filter(|r| r.at < own).map_or(0.0, |r| (own + TAKE_GAP).ceil() - r.at);
        let moved: Vec<Recorded> = recordings.iter().map(|r| Recorded { at: r.at + by, ..r.clone() }).collect();
        chapter.set_recordings(recording, &moved)?;
        Ok((chapter, by))
    }

    /// The length of the chapter's own recording.
    pub(crate) fn seconds(&self) -> f64 {
        self.own as f64 / f64::from(self.audio.signal.sample_rate())
    }

    pub fn recordings(&self) -> &[Recorded] {
        &self.recordings
    }

    /// Whether all of these are in it, each where it says.
    pub fn holds(&self, recordings: &[Recorded]) -> bool {
        recordings.iter().all(|r| self.recordings.iter().any(|h| (&h.file, h.at) == (&r.file, r.at)))
    }

    /// Hold these recordings after the chapter's own, reading only the ones
    /// not held already. When one cannot be read nothing changes.
    pub fn set_recordings(&mut self, recording: &Path, recordings: &[Recorded]) -> Result<(), ReaderError> {
        if recordings.iter().any(|r| r.at < self.seconds()) {
            return Err(ReaderError::Longer);
        }
        // The words a take was for say nothing about its audio.
        let same = |a: &Recorded, b: &Recorded| (&a.file, a.at) == (&b.file, b.at);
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
            let (from, to) = (sample(r.at), sample(r.end()));
            for channel in &mut channels {
                channel.resize(from.max(channel.len()), 0.0);
                channel.extend_from_slice(&mono[0]);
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

    pub(crate) fn model_input_between(&self, samples: std::ops::Range<usize>) -> Vec<f32> {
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
        let one = Recorded { file: "take-001.wav".into(), at: 3.0, seconds: 0.5, words: Some((0, 1)) };
        let two = Recorded { file: "take-002.wav".into(), at: 5.0, seconds: 0.1, words: Some((0, 1)) };

        let mut chapter = ChapterAudio::read(&wav, &[one.clone(), two.clone()]).unwrap();
        let level = |c: &ChapterAudio, channel: usize, seconds: f64| c.audio.signal.channel(channel)[(seconds * 44_100.0) as usize];
        assert_eq!(chapter.audio.signal.len(), 5 * 44_100 + 4_410);
        assert!((level(&chapter, 1, 0.5) - 0.2).abs() < 1e-3, "the recording as it was");
        assert_eq!(level(&chapter, 0, 2.0), 0.0);
        assert!((level(&chapter, 0, 3.25) - 0.5).abs() < 1e-2 && (level(&chapter, 1, 3.25) - 0.5).abs() < 1e-2);
        assert!((level(&chapter, 1, 5.05) - 0.3).abs() < 1e-3);
        assert_eq!(chapter.model_input(Some(&one)).len(), 8_000);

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

        // The recording replaced by one that reaches past them: refused, or
        // moved after it for a new analysis.
        write(&wav, 44_100, vec![vec![0.1; 4 * 44_100]]);
        assert!(matches!(ChapterAudio::read(&wav, &[one.clone(), two.clone()]), Err(ReaderError::Longer)));
        let (moved, by) = ChapterAudio::read_clear(&wav, &[one, two]).unwrap();
        assert_eq!(by, 2.0);
        assert_eq!(moved.recordings().iter().map(|r| r.at).collect::<Vec<_>>(), [5.0, 7.0]);
        assert_eq!(moved.model_input(None).len(), 4 * 16_000);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
