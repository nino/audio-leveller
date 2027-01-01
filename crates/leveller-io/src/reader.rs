//! The script reader's files: the recording, what the model heard in it, the
//! project, and the edit.
//!
//! A project is a folder of plain files next to the recording,
//! `<name>.reader/`, the same shape as a listening session: `project.json`
//! (the pasted script, the analysis and every decision) and the model's
//! output for the recording, cached because computing it is the one expensive
//! step and every later pass (a re-align after the script changes) reads the
//! same matrix. The recording itself is never copied or rewritten; the edit is
//! written beside it as `<name>_edited.wav`.
//!
//! What is recorded in the app for a chapter goes in `<name>.reader/takes/`, a
//! file to a recording, with its own caches beside it. The chapter's audio is
//! then all of them on one timeline ([`ChapterAudio`]), which is put together in
//! memory when the chapter is opened. A chapter that began as a script goes by
//! the name of the recording it would have been, `<name>.wav`, though there is
//! no such file.

use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::takes::{ChapterAudio, Parts, Recorded, Session, TAKE_GAP, laid, takes_dir};
use leveller_model::tdt::Tdt;
use leveller_model::transcriber::{self, Kind, TranscriberSpec};
use leveller_model::wav2vec2::{self, FRAME_SAMPLES, FRAME_SEC, SYMBOLS, WAV2VEC2, Wav2Vec2};
use leveller_reader::analysis::{Analysis, Levels, Memo, Take, Timeline, analyse_remembering};
use leveller_reader::ctc::{self, Emissions, Heard};
use leveller_reader::edit::Decisions;
use leveller_reader::render;
use leveller_reader::script::ScriptDoc;
use leveller_reader::transcript::{self, Written};
use leveller_reader::vocabulary;
use leveller_wav::Audio;
use serde::{Deserialize, Serialize};

/// Bumped when the stored analysis would mean something different, so an old
/// project is re-analysed rather than misread. Its script is kept, but its
/// decisions are not: they name groups and words of the old analysis, and
/// carried over they would land on different ones.
pub const PROJECT_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ReaderError {
    #[error("could not read {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("could not write {path}: {source}")]
    Write { path: PathBuf, source: std::io::Error },
    #[error("{path} is not audio this can read: {source}")]
    Decode { path: PathBuf, source: leveller_wav::WavError },
    #[error("the speech model is not downloaded: get it in the Script Reader's Settings, or with `cargo xtask fetch-model {}`.", WAV2VEC2.id)]
    NoModel,
    #[error("{name} is not downloaded: get it in the Script Reader's Settings, or with `cargo xtask fetch-model {id}`.")]
    NoTranscriber { name: &'static str, id: &'static str },
    #[error("the speech model failed: {0}")]
    Model(String),
    #[error("the project file is damaged: {0}")]
    Project(String),
    #[error("the script is empty")]
    NoScript,
    #[error("its recording is longer than when its takes were recorded. Check the script again.")]
    Longer,
}

/// A step of an analysis, for the progress line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Reading,
    LoadingModel,
    Listening,
    Transcribing,
    Aligning,
}

impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Reading => "Reading the recording",
            Self::LoadingModel => "Loading the speech model",
            Self::Listening => "Listening",
            Self::Transcribing => "Transcribing",
            Self::Aligning => "Following the script",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub version: u32,
    /// The script exactly as pasted.
    pub script: String,
    /// The recording's file name, relative to the folder the project sits in.
    pub recording: String,
    pub model: String,
    pub heard: Vec<Heard>,
    pub analysis: Analysis,
    pub decisions: Decisions,
    /// What was recorded in the app. Apart from the decisions, because those
    /// are set aside when the script changes and a recording is not something
    /// to lose that way.
    #[serde(flatten)]
    pub parts: Parts,
}

impl Project {
    /// Whether this project was written by this version of the analysis.
    /// One from another is reopened as its script, to be checked again.
    pub fn is_current(&self) -> bool {
        self.version == PROJECT_VERSION
    }

    pub fn script_doc(&self) -> ScriptDoc {
        ScriptDoc::parse(&self.script)
    }

    /// Where the next recording goes on the timeline: after all there is, and
    /// after every moment a decision names, so that a cut made in a take that
    /// was since taken out does not land in the one recorded after it.
    pub fn next_position(&self) -> f64 {
        let d = &self.decisions;
        let named = d
            .cuts
            .iter()
            .map(|c| c.1)
            .chain(d.shortened.iter().map(|s| s.end))
            .chain(d.added.iter().map(|a| a.at.max(a.tone.1)))
            .chain(d.overrides.retakes.iter().copied())
            .chain(d.overrides.not_retakes.iter().map(|r| r.1))
            .chain(d.overrides.said.iter().map(|s| s.end));
        let end = self.parts.recordings.iter().map(Recorded::end).chain(named).fold(self.analysis.duration, f64::max);
        first_take(end)
    }
}

/// Where a take can go at the earliest, after something that ends at `end`.
fn first_take(end: f64) -> f64 {
    (end + TAKE_GAP).ceil()
}

/// How much later the takes are, and all that is decided in them, when the
/// chapter's own recording goes from `before` seconds to `now`.
pub fn takes_moved(before: f64, now: f64) -> f64 {
    (first_take(now) - first_take(before)).max(0.0)
}

/// `<dir>/<name>.reader/` for `<dir>/<name>.wav`.
pub fn project_dir(recording: &Path) -> PathBuf {
    let stem = recording.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "recording".into());
    recording.with_file_name(format!("{stem}.reader"))
}

fn project_file(recording: &Path) -> PathBuf {
    project_dir(recording).join("project.json")
}

/// Where the models' output for a recording is cached: in the project folder,
/// by the model's name, and for a take beside it, by the take's as well.
#[derive(Clone, Debug)]
struct Cache {
    dir: PathBuf,
    prefix: String,
}

impl Cache {
    fn of_recording(recording: &Path) -> Self {
        Self { dir: project_dir(recording), prefix: String::new() }
    }

    fn of_take(recording: &Path, file: &str) -> Self {
        let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        Self { dir: takes_dir(recording), prefix: format!("{stem}.") }
    }

    fn emissions(&self) -> PathBuf {
        self.dir.join(format!("{}{}.emissions", self.prefix, WAV2VEC2.id))
    }

    fn words(&self, spec: &TranscriberSpec) -> PathBuf {
        self.dir.join(format!("{}{}.words.json", self.prefix, spec.id))
    }
}

pub fn read_recording(path: &Path) -> Result<Audio, ReaderError> {
    let bytes = std::fs::read(path).map_err(|source| ReaderError::Read { path: path.to_path_buf(), source })?;
    leveller_wav::decode(&bytes).map_err(|source| ReaderError::Decode { path: path.to_path_buf(), source })
}

/// The saved project for a recording, if there is one.
pub fn load_project(recording: &Path) -> Result<Option<Project>, ReaderError> {
    let path = project_file(recording);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|source| ReaderError::Read { path: path.clone(), source })?;
    let project: Project = serde_json::from_str(&text).map_err(|e| ReaderError::Project(e.to_string()))?;
    Ok(Some(project))
}

pub fn save_project(recording: &Path, project: &Project) -> Result<(), ReaderError> {
    let dir = project_dir(recording);
    std::fs::create_dir_all(&dir).map_err(|source| ReaderError::Write { path: dir.clone(), source })?;
    let path = project_file(recording);
    let text = serde_json::to_string_pretty(project).map_err(|e| ReaderError::Project(e.to_string()))?;
    // Written beside and renamed over, so a crash mid-write cannot leave a
    // half a project where the person's decisions were.
    let partial = path.with_extension("json.part");
    std::fs::write(&partial, text).map_err(|source| ReaderError::Write { path: partial.clone(), source })?;
    std::fs::rename(&partial, &path).map_err(|source| ReaderError::Write { path, source })
}

/// The recording a `.reader` folder belongs to, so the folder can be opened
/// as readily as the recording beside it.
pub fn recording_for(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join("project.json")).ok()?;
    #[derive(Deserialize)]
    struct Named {
        recording: String,
        #[serde(default)]
        scripted: bool,
    }
    let named: Named = serde_json::from_str(&text).ok()?;
    // One that began as a script is the folder and nothing else, which can be
    // called something else since.
    let name = if named.scripted { format!("{}.wav", dir.file_stem()?.to_string_lossy()) } else { named.recording };
    Some(dir.parent()?.join(name))
}

/// A chapter opened before, newest first in the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub recording: PathBuf,
    /// Seconds since 1970.
    pub opened: u64,
}

/// How many chapters the list remembers: a book, and then some.
const RECENT_LIMIT: usize = 40;

/// Where the list of chapters lives: beside the model weights, because it
/// belongs to this machine rather than to any one book.
pub fn recents_file() -> PathBuf {
    leveller_model::registry::model_directory()
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        .join("script-reader-recent.json")
}

pub fn load_recents(file: &Path) -> Vec<Recent> {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Put a recording at the top of the list, and write the list.
pub fn remember(file: &Path, recording: &Path, now: u64) -> Result<Vec<Recent>, ReaderError> {
    let mut list = load_recents(file);
    list.retain(|r| r.recording != recording);
    list.insert(0, Recent { recording: recording.to_path_buf(), opened: now });
    list.truncate(RECENT_LIMIT);
    save_recents(file, &list)?;
    Ok(list)
}

/// Take a recording off the list, and write the list.
pub fn forget(file: &Path, recording: &Path) -> Result<Vec<Recent>, ReaderError> {
    let mut list = load_recents(file);
    list.retain(|r| r.recording != recording);
    save_recents(file, &list)?;
    Ok(list)
}

fn save_recents(file: &Path, list: &[Recent]) -> Result<(), ReaderError> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|source| ReaderError::Write { path: dir.to_path_buf(), source })?;
    }
    let text = serde_json::to_string_pretty(list).map_err(|e| ReaderError::Project(e.to_string()))?;
    std::fs::write(file, text).map_err(|source| ReaderError::Write { path: file.to_path_buf(), source })
}

/// The person's settings, the same for every chapter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub pauses: PauseSettings,
    /// The id of the model that says which words were heard.
    pub transcriber: String,
    /// How loud a waveform is drawn.
    pub waveform: Waveform,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            pauses: PauseSettings::default(),
            transcriber: WAV2VEC2.id.to_string(),
            waveform: Waveform::default(),
        }
    }
}

/// How a waveform's height follows the level, as audio editors offer it.
/// Linear shows peaks as they are, so a quiet breath is a hairline; the
/// others lift quiet sound so a breath or a page turn can be seen to trim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Waveform {
    #[default]
    Linear,
    SquareRoot,
    Decibels,
}

/// What a long pause is, what to shorten one to, and how long a pause to add.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PauseSettings {
    pub longer_than: f64,
    pub shorten_to: f64,
    pub add: f64,
}

impl Default for PauseSettings {
    /// A second is longer than any pause inside a paragraph of a steady
    /// read, and two thirds of one is about a paragraph's own; two seconds
    /// is a section break.
    fn default() -> Self {
        Self { longer_than: 1.0, shorten_to: 0.7, add: 2.0 }
    }
}

/// Where the settings live: beside the list of chapters.
pub fn settings_file() -> PathBuf {
    recents_file().with_file_name("script-reader-settings.json")
}

/// The settings, or the defaults where the file is missing or unreadable:
/// a lost preference is not worth stopping the app over.
pub fn load_settings(file: &Path) -> Settings {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_settings(file: &Path, settings: &Settings) -> Result<(), ReaderError> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|source| ReaderError::Write { path: dir.to_path_buf(), source })?;
    }
    let text = serde_json::to_string_pretty(settings).map_err(|e| ReaderError::Project(e.to_string()))?;
    std::fs::write(file, text).map_err(|source| ReaderError::Write { path: file.to_path_buf(), source })
}

/// Level of each model frame in dB: where the speech is loud, quiet or
/// absent, at the model's own time grid.
fn frame_levels(input: &[f32]) -> Vec<f32> {
    input
        .chunks(FRAME_SAMPLES)
        .map(|c| {
            let ms = c.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / c.len().max(1) as f64;
            (10.0 * ms.max(1e-12).log10()) as f32
        })
        .collect()
}

/// What the models are given of one recording.
struct Sound {
    /// Mono at 16 kHz.
    samples: Vec<f32>,
    /// Which of them are the recording; the rest is company for it, and what
    /// is heard there is thrown away.
    own: Range<usize>,
}

/// How much of the chapter a take is given for company either side, and the
/// silence between them.
const COMPANY_FRAMES: usize = 400;
const COMPANY_GAP: usize = 25 * FRAME_SAMPLES;
/// Speech is what comes within this of the loud parts of a recording.
const SPEECH_RANGE_DB: f32 = 25.0;

impl Sound {
    fn alone(samples: Vec<f32>) -> Self {
        Self { own: 0..samples.len(), samples }
    }

    /// A take, heard after some of the chapter and before it again.
    ///
    /// The models were trained on utterances of many seconds, and a word or
    /// two on their own are lost on them: of a clip of a single word the
    /// aligner spells nothing at all, and the same clip with eight seconds of
    /// reading round it is heard nearly every time.
    fn in_company(take: Vec<f32>, company: &[f32]) -> Self {
        let company = &company[..company.len() / FRAME_SAMPLES * FRAME_SAMPLES];
        if company.is_empty() {
            return Self::alone(take);
        }
        // As loud as the take, which has its own distance from its own
        // microphone: the quieter of two would be the one not listened to.
        let gain = 10.0f32.powf(((loud_level(&frame_levels(&take)) - loud_level(&frame_levels(company))) / 20.0).clamp(-2.0, 2.0));
        let (gap, company) = (vec![0.0; COMPANY_GAP], company.iter().map(|s| s * gain).collect::<Vec<_>>());
        let from = company.len() + gap.len();
        let own = from..from + take.len();
        Self { samples: [&company[..], &gap, &take, &gap, &company].concat(), own }
    }

    fn take(&self) -> &[f32] {
        &self.samples[self.own.clone()]
    }

    fn frames(&self) -> usize {
        self.own.len().div_ceil(FRAME_SAMPLES)
    }
}

/// The level of a recording's loud parts: what is exceeded a twentieth of the
/// time.
fn loud_level(levels: &[f32]) -> f32 {
    let mut sorted = levels.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted.get(sorted.len() * 19 / 20).copied().unwrap_or(SILENT_DB)
}

/// The frames with the most speech in them, of a recording with these levels.
fn most_speech(levels: &[f32]) -> Range<usize> {
    let count = COMPANY_FRAMES.min(levels.len());
    let speech = loud_level(levels) - SPEECH_RANGE_DB;
    let spoken = |f: &usize| levels[*f] > speech;
    let mut inside = (0..count).filter(spoken).count();
    let (mut best, mut from) = (inside, 0);
    for end in count..levels.len() {
        inside = inside + usize::from(spoken(&end)) - usize::from(spoken(&(end - count)));
        if inside > best {
            (best, from) = (inside, end + 1 - count);
        }
    }
    from..from + count
}

/// What the model heard, from the cache when the cache is for this
/// recording, otherwise by running it.
fn emissions(cache: &Cache, sound: &Sound, progress: &(dyn Fn(Phase, f64) + Sync)) -> Result<Emissions, ReaderError> {
    let fingerprint = fingerprint(&sound.samples);
    let frames = sound.frames();
    if let Some(cached) = read_emissions(&cache.emissions(), fingerprint, frames * SYMBOLS) {
        return Ok(cached);
    }
    if !wav2vec2::installed(&WAV2VEC2) {
        return Err(ReaderError::NoModel);
    }
    progress(Phase::LoadingModel, 0.0);
    let model = Wav2Vec2::load().map_err(|e| ReaderError::Model(e.to_string()))?;
    progress(Phase::Listening, 0.0);
    let logp = model
        .emissions(&sound.samples, &|f| progress(Phase::Listening, f))
        .map_err(|e| ReaderError::Model(e.to_string()))?;
    let from = sound.own.start / FRAME_SAMPLES;
    let e = Emissions::new(FRAME_SEC, SYMBOLS, logp[from * SYMBOLS..(from + frames) * SYMBOLS].to_vec());
    // A cache that cannot be written only costs time next run.
    let _ = write_emissions(&cache.emissions(), fingerprint, &e);
    Ok(e)
}

/// What a transducer heard, from the cache when the cache is for this
/// recording and this model, otherwise by running it.
fn transcribed(
    cache: &Cache,
    sound: &Sound,
    spec: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
) -> Result<Vec<Written>, ReaderError> {
    let fingerprint = fingerprint(&sound.samples);
    if let Some(words) = cached_words(cache, fingerprint, spec) {
        return Ok(words);
    }
    if !transcriber::installed(spec) {
        return Err(ReaderError::NoTranscriber { name: spec.name, id: spec.id });
    }
    let path = cache.words(spec);
    progress(Phase::LoadingModel, 0.0);
    let model = Tdt::load(spec).map_err(|e| ReaderError::Model(e.to_string()))?;
    progress(Phase::Transcribing, 0.0);
    let seconds = |samples: usize| samples as f64 / f64::from(wav2vec2::SAMPLE_RATE);
    let (from, length) = (seconds(sound.own.start), seconds(sound.own.len()));
    let company = sound.own.len() < sound.samples.len();
    let words: Vec<(String, f64, f64)> = model
        .transcribe(&sound.samples, &|f| progress(Phase::Transcribing, f))
        .map_err(|e| ReaderError::Model(e.to_string()))?
        .into_iter()
        .map(|w| (w.text, w.start - from, w.end - from))
        // A word is placed a little early as often as not, into the silence
        // before it.
        .filter(|w| !company || (-0.3..length).contains(&w.1))
        .map(|(text, start, end)| if company { (text, start.max(0.0), end.min(length)) } else { (text, start, end) })
        .collect();
    // A cache that cannot be written only costs time next run.
    if let Ok(text) = serde_json::to_string(&WordsCache {
        fingerprint,
        words: words.clone(),
    }) && std::fs::create_dir_all(&cache.dir).is_ok()
    {
        let partial = path.with_extension("json.part");
        if std::fs::write(&partial, text).is_ok() {
            let _ = std::fs::rename(&partial, &path);
        }
    }
    Ok(written(words))
}

/// A transducer's words for one recording, as cached beside its project.
#[derive(Serialize, Deserialize)]
struct WordsCache {
    fingerprint: u64,
    words: Vec<(String, f64, f64)>,
}

fn written(words: Vec<(String, f64, f64)>) -> Vec<Written> {
    words.into_iter().map(|(text, start, end)| Written { text, start, end }).collect()
}

/// The cached words, when the cache is for this recording.
fn cached_words(cache: &Cache, fingerprint: u64, spec: &TranscriberSpec) -> Option<Vec<Written>> {
    let text = std::fs::read_to_string(cache.words(spec)).ok()?;
    let cache: WordsCache = serde_json::from_str(&text).ok()?;
    (cache.fingerprint == fingerprint).then(|| written(cache.words))
}

/// The person's work on a chapter: what an analysis must not lose.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    pub decisions: Decisions,
    pub parts: Parts,
    /// How long the chapter's own recording was when it was done.
    pub duration: f64,
}

impl Kept {
    pub fn of(project: &Project) -> Self {
        Self {
            decisions: project.decisions.clone(),
            parts: project.parts.clone(),
            duration: project.analysis.duration,
        }
    }

    /// This with the reading carried on in `session`.
    #[must_use]
    pub fn carried_on(self, session: Session) -> Self {
        let end = laid(self.duration, std::slice::from_ref(&session))[0].end as f64 * FRAME_SEC;
        let mut on = self.clear_of(end);
        on.parts.sessions.push(session);
        on
    }

    /// This for a chapter that is `seconds` long now because the recording it
    /// was opened from is another one: its sessions are somewhere else, and
    /// what was done in them goes with them.
    fn reopened(self, seconds: f64) -> Self {
        let length = laid(0.0, &self.parts.sessions).last().map_or(0.0, |span| span.end as f64 * FRAME_SEC);
        let (ended, by) = (self.duration, seconds - self.duration);
        let mut now = self.clear_of(seconds);
        if length > 0.0 && by.abs() > 1e-6 {
            // The takes are past these by now, if they were not before.
            now.decisions = now.decisions.moved(&(ended - length - 1e-6..first_take(ended)), by);
        }
        now
    }

    /// This for a recording of the chapter's own that is `seconds` long now.
    ///
    /// A longer one may reach over its takes, and over where takes were that
    /// have since been taken out. All of that is moved past its end, by as
    /// much, so that takes stay in order and as far apart, and a cut made in
    /// one stays in it and out of the chapter's new audio.
    fn clear_of(mut self, seconds: f64) -> Self {
        let by = takes_moved(self.duration, seconds);
        if by > 0.0 {
            self.decisions = self.decisions.moved(&(first_take(self.duration)..f64::INFINITY), by);
            self.parts.recordings.iter_mut().for_each(|r| r.at += by);
        }
        Self { duration: seconds, ..self }
    }
}

/// Analyse a recording against a script, keeping the person's decisions.
///
/// `kept`, when given, is what to keep: the app passes what it holds, which
/// is newer than the saved project whenever a save is still on its way to the
/// disk, and a correction to the retakes is passed in it. The caller vouches
/// that the decisions were made against this script and this version of the
/// analysis. Without it, the saved project's are kept when they were, and its
/// recordings whatever they were made against.
pub fn analyse_recording(
    recording: &Path,
    script: &str,
    kept: Option<Kept>,
    transcriber: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
) -> Result<(Project, ChapterAudio, Inputs), ReaderError> {
    if script.trim().is_empty() {
        return Err(ReaderError::NoScript);
    }
    // Asked before anything is read, so a missing download is said at once
    // rather than after minutes of listening. Not when its transcript is
    // cached, which is all a correction to the retakes needs; whether the
    // cache is this recording's is known once the recording is read, and
    // [`transcribed`] asks again then. It asks, too, for a chapter with no
    // recording but its sessions, which is as soon as it takes to read those.
    let cached = || Cache::of_recording(recording).words(transcriber).is_file() || !recording.is_file();
    if transcriber.kind == Kind::Tdt && !transcriber::installed(transcriber) && !cached() {
        return Err(ReaderError::NoTranscriber { name: transcriber.name, id: transcriber.id });
    }
    let kept = match kept {
        Some(kept) => kept,
        None => saved(recording, script)?,
    };
    progress(Phase::Reading, 0.0);
    let mut audio = ChapterAudio::read(recording, &Parts { recordings: Vec::new(), ..kept.parts.clone() })?;
    let kept = kept.reopened(audio.seconds());
    audio.put(recording, &audio.beside(kept.parts), true)?;
    let inputs = prepare(recording, &audio, script, transcriber, progress, true)?.ok_or(ReaderError::NoModel)?;
    let project = analyse_inputs(&inputs, kept.decisions)?;
    Ok((project, audio, inputs))
}

/// What to keep of the saved project in an analysis of `script`.
fn saved(recording: &Path, script: &str) -> Result<Kept, ReaderError> {
    let old = match load_project(recording) {
        Ok(Some(old)) => old,
        Ok(None) => return Ok(Kept::default()),
        // It is all that says what its sessions are: without it they would be
        // files nobody can open.
        Err(e @ ReaderError::Project(_)) if !recording.is_file() => return Err(e),
        Err(ReaderError::Project(_)) => {
            set_aside(recording)?;
            return Ok(Kept::default());
        }
        // Left where it is; the save that follows says why.
        Err(_) => return Ok(Kept::default()),
    };
    if old.script == script {
        // Decisions are kept by id, and the ids name groups and words by
        // their place in the script, so they only mean the same thing against
        // the same script and the same kind of analysis. Otherwise they start
        // again.
        let decisions = if old.version == PROJECT_VERSION { old.decisions } else { Decisions::default() };
        return Ok(Kept { decisions, parts: old.parts, duration: old.analysis.duration });
    }
    let (before, now) = (old.script_doc(), ScriptDoc::parse(script));
    let found = |r: Recorded| Recorded { words: r.words.and_then(|(from, to)| before.locate(&now, from, to)), ..r };
    let recordings = old.parts.recordings.into_iter().map(found).collect();
    Ok(Kept { decisions: Decisions::default(), parts: Parts { recordings, ..old.parts }, duration: old.analysis.duration })
}

/// Everything an analysis is worked out from except the person's
/// decisions: what the models heard in the recording, its levels, and the
/// script. Reading the recording and its caches to get these takes a second
/// or more on a long chapter, and a correction to the retakes changes none of
/// them, so the app keeps them and runs [`analyse_inputs`] alone. That is
/// what makes marking a retake, or taking the mark back, immediate.
#[derive(Debug)]
pub struct Inputs {
    pub recording: PathBuf,
    pub script: String,
    /// The transcriber's id.
    pub model: String,
    /// What was recorded in the app.
    pub parts: Parts,
    /// Over the whole timeline, as are the heard words and the levels.
    emissions: Emissions,
    /// What was heard, with the script's rare words already listened for.
    heard: Vec<Heard>,
    levels: Vec<f32>,
    /// Where the frames end of the recording the chapter was opened from, then
    /// of each session, then of each take.
    ends: Vec<usize>,
    /// The length of the chapter's own recording, to the sample.
    duration: f64,
    /// Where it is silent: see [`Analysis::silent`].
    silent: Vec<(f64, f64)>,
    /// The alignments worked out so far, so a correction aligns only the
    /// words it moved.
    memo: Memo,
}

/// The level given to the silence between recordings.
const SILENT_DB: f32 = -120.0;

impl Inputs {
    /// Whether these are what an analysis of `script` in `recording` and
    /// what was recorded in the app with `model` would start from.
    pub fn are_for(&self, recording: &Path, script: &str, model: &str, parts: &Parts) -> bool {
        self.reads(recording, script, model) && &self.parts == parts
    }

    /// Whether these start an analysis of `script` in `recording` with
    /// `model`, whatever was recorded in the app: then [`Self::with_parts`]
    /// makes the right ones of them.
    pub fn reads(&self, recording: &Path, script: &str, model: &str) -> bool {
        self.recording == recording && self.script == script && self.model == model
    }

    /// These with `parts`, which `audio` holds, in place of what was recorded
    /// before, so that the models listen only to what they have not heard.
    /// None when that needs a model and `run_models` is false.
    pub fn with_parts(
        &self,
        audio: &ChapterAudio,
        parts: &Parts,
        transcriber: &TranscriberSpec,
        progress: &(dyn Fn(Phase, f64) + Sync),
        run_models: bool,
    ) -> Result<Option<Self>, ReaderError> {
        let sessions = common(&self.parts.sessions, &parts.sessions, |a, b| a == b);
        // Another session moves every take, and each is heard again, from its
        // cache.
        let takes = if sessions == self.parts.sessions.len().max(parts.sessions.len()) {
            common(&self.parts.recordings, &parts.recordings, |a, b| (&a.file, a.at, a.seconds) == (&b.file, b.at, b.seconds))
        } else {
            0
        };
        let kept = sessions + takes;
        let frames = self.ends[kept];
        let mut out = Self {
            recording: self.recording.clone(),
            script: self.script.clone(),
            model: self.model.clone(),
            parts: parts.clone(),
            emissions: Emissions::new(FRAME_SEC, SYMBOLS, self.emissions.logp[..frames * SYMBOLS].to_vec()),
            heard: self.heard.iter().filter(|h| h.start < frames).cloned().collect(),
            levels: self.levels[..frames].to_vec(),
            ends: self.ends[..=kept].to_vec(),
            duration: audio.seconds(),
            silent: audio.missing().map(|(_, from, to)| (from, to)).collect(),
            memo: self.memo.up_to(frames),
        };
        let doc = ScriptDoc::parse(&self.script);
        let listen = |file: &str, sound: &Sound| {
            let heard = listen(&Cache::of_take(&self.recording, file), sound, &doc, transcriber, progress, run_models)?;
            // A transcriber writes sentences, and can make nothing of a word
            // said on its own. The aligner spells whatever it hears.
            Ok::<_, ReaderError>(heard.map(|mut h| {
                if h.heard.is_empty() {
                    h.heard = ctc::greedy(&h.emissions);
                }
                h
            }))
        };
        for (session, span) in parts.sessions.iter().zip(laid(audio.opened_seconds(), &parts.sessions)).skip(out.ends.len() - 1) {
            // There is nothing to hear in one whose file is gone, and what was
            // heard in it is kept for when it is back.
            if audio.missing().any(|(file, ..)| file == session.file) {
                let nothing = Emissions::new(FRAME_SEC, SYMBOLS, Vec::new());
                out.put_at(span.end, Listened { emissions: nothing, heard: Vec::new(), levels: Vec::new() });
                continue;
            }
            let input = audio.model_input_of(&span);
            // A short one is as lost on the models as a take is.
            let sound = if span.len() < COMPANY_FRAMES { Sound::in_company(input, &out.company(audio)) } else { Sound::alone(input) };
            let Some(heard) = listen(&session.file, &sound)? else { return Ok(None) };
            out.put_at(span.start, heard);
        }
        let company = out.company(audio);
        for r in &parts.recordings[takes..] {
            let sound = Sound::in_company(audio.model_input(Some(r)), &company);
            let Some(heard) = listen(&r.file, &sound)? else { return Ok(None) };
            out.put_at((r.at / FRAME_SEC).round() as usize, heard);
        }
        Ok(Some(out))
    }

    /// Put what was heard in another recording at `frame`.
    fn put_at(&mut self, frame: usize, heard: Listened) {
        self.emissions.extend_at(frame, &heard.emissions);
        self.heard.extend(heard.heard.into_iter().map(|h| Heard { start: h.start + frame, end: h.end + frame, ..h }));
        self.levels.resize(frame, SILENT_DB);
        self.levels.extend(heard.levels);
        self.ends.push(self.emissions.frames);
    }

    /// Where the chapter's own recording ends.
    fn own_end(&self) -> usize {
        self.ends[self.parts.sessions.len().min(self.ends.len() - 1)]
    }

    /// Some of the chapter's own recording, for a take to be heard in the
    /// company of. From no more of its beginning than it takes: what a take was
    /// heard with would otherwise change with every session, and it would have
    /// to be listened to again.
    fn company(&self, audio: &ChapterAudio) -> Vec<f32> {
        let end = self.ends.iter().copied().find(|&end| end >= COMPANY_FRAMES).unwrap_or(usize::MAX).min(self.own_end());
        audio.company(&self.levels[..end])
    }
}

/// How many of the first of two lists are the same.
fn common<T>(a: &[T], b: &[T], same: impl Fn(&T, &T) -> bool) -> usize {
    a.iter().zip(b).take_while(|(a, b)| same(a, b)).count()
}

impl ChapterAudio {
    /// Some of the chapter's own recording, which starts at these levels.
    fn company(&self, levels: &[f32]) -> Vec<f32> {
        let rate = f64::from(self.audio.signal.sample_rate());
        let frames = most_speech(levels);
        let sample = |frame: usize| ((frame as f64 * FRAME_SEC * rate).round() as usize).min(self.own());
        self.model_input_between(sample(frames.start)..sample(frames.end))
    }
}

/// What one recording sounds like to the models.
struct Listened {
    emissions: Emissions,
    heard: Vec<Heard>,
    levels: Vec<f32>,
}

/// Listen to one recording for the script's words. With `run_models` false,
/// only what is cached is used, and `None` comes back when a model would have
/// to run.
fn listen(
    cache: &Cache,
    sound: &Sound,
    doc: &ScriptDoc,
    transcriber: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
    run_models: bool,
) -> Result<Option<Listened>, ReaderError> {
    let e = if run_models {
        emissions(cache, sound, progress)?
    } else {
        match read_emissions(&cache.emissions(), fingerprint(&sound.samples), sound.frames() * SYMBOLS) {
            Some(e) => e,
            None => return Ok(None),
        }
    };
    let heard = match transcriber.kind {
        Kind::Ctc => ctc::greedy(&e),
        Kind::Tdt if run_models => transcript::heard(&e, &transcribed(cache, sound, transcriber, progress)?),
        Kind::Tdt => match cached_words(cache, fingerprint(&sound.samples), transcriber) {
            Some(words) => transcript::heard(&e, &words),
            None => return Ok(None),
        },
    };
    progress(Phase::Aligning, 0.0);
    let heard = vocabulary::boost(&e, &heard, &vocabulary::rare_words(doc));
    Ok(Some(Listened { heard, levels: frame_levels(sound.take()), emissions: e }))
}

/// The [`Inputs`] for analysing `recording` (already read as `audio`)
/// against `script`. With `run_models` false, only what is cached beside the
/// project is used, and `None` comes back when a model would have to run:
/// that is how the app gets ready for a correction after opening a chapter,
/// without starting minutes of listening nobody asked for.
pub fn prepare(
    recording: &Path,
    audio: &ChapterAudio,
    script: &str,
    transcriber: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
    run_models: bool,
) -> Result<Option<Inputs>, ReaderError> {
    let parts = audio.parts();
    let own = if parts.scripted {
        Listened { emissions: Emissions::new(FRAME_SEC, SYMBOLS, Vec::new()), heard: Vec::new(), levels: Vec::new() }
    } else {
        let sound = Sound::alone(audio.model_input(None));
        let cache = Cache::of_recording(recording);
        match listen(&cache, &sound, &ScriptDoc::parse(script), transcriber, progress, run_models)? {
            Some(own) => own,
            None => return Ok(None),
        }
    };
    let inputs = Inputs {
        recording: recording.to_path_buf(),
        script: script.to_string(),
        model: transcriber.id.to_string(),
        parts: Parts { scripted: parts.scripted, ..Parts::default() },
        ends: vec![own.emissions.frames],
        emissions: own.emissions,
        heard: own.heard,
        levels: own.levels,
        // The analysis is a timeline, so it ends where the recording does, to
        // the sample: the model's frames round it, and an edit that cut
        // nothing must still be the whole recording.
        duration: audio.seconds(),
        silent: audio.missing().map(|(_, from, to)| (from, to)).collect(),
        memo: Memo::default(),
    };
    if &inputs.parts == parts {
        return Ok(Some(inputs));
    }
    inputs.with_parts(audio, parts, transcriber, progress, run_models)
}

/// Analyse from [`Inputs`] and save the project with `decisions`, which the
/// caller vouches were made against their script: see [`analyse_recording`].
pub fn analyse_inputs(inputs: &Inputs, decisions: Decisions) -> Result<Project, ReaderError> {
    let recording = inputs.recording.as_path();
    // Read only to know that it can be: a damaged project is moved aside, not
    // written over, whoever's decisions are kept. A file that could not be
    // read at all is left where it is, and the save that follows says why.
    // Parsing costs a few milliseconds on a long chapter, which is worth not
    // losing decisions for.
    if let Err(ReaderError::Project(_)) = load_project(recording) {
        set_aside(recording)?;
    }
    let doc = ScriptDoc::parse(&inputs.script);
    let takes: Vec<Take> = inputs.parts.recordings.iter().map(Recorded::take).collect();
    let mut analysis = analyse_remembering(
        &doc,
        &inputs.emissions,
        &inputs.heard,
        &Levels { frame_db: &inputs.levels },
        Timeline { recording: inputs.emissions.seconds(inputs.own_end()), takes: &takes },
        &decisions.overrides,
        &inputs.memo,
    );
    analysis.duration = inputs.duration;
    analysis.silent = inputs.silent.clone();
    let project = Project {
        version: PROJECT_VERSION,
        script: inputs.script.clone(),
        recording: recording.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        model: inputs.model.clone(),
        heard: inputs.heard.clone(),
        analysis,
        decisions,
        parts: inputs.parts.clone(),
    };
    save_project(recording, &project)?;
    Ok(project)
}

/// Move a project that cannot be read aside: it may still hold decisions
/// worth recovering by hand, so it is not written over. Named for when it
/// was set aside, so a second damaged project does not replace the first.
fn set_aside(recording: &Path) -> Result<(), ReaderError> {
    let path = project_file(recording);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let aside = path.with_extension(format!("unreadable-{now}.json"));
    std::fs::rename(&path, &aside).map_err(|source| ReaderError::Write { path: aside, source })
}

/// `<name>_edited.wav`: the chapter's audio (its [`ChapterAudio`]) cut to the
/// project's decisions, in the recording's own format.
pub fn write_edit(recording: &Path, audio: &Audio, project: &Project) -> Result<PathBuf, ReaderError> {
    let pieces = project.decisions.pieces(&project.analysis);
    let rate = audio.signal.sample_rate();
    let own = (project.analysis.duration * f64::from(rate)).round() as usize;
    let channels = render::render(audio.signal.channels(), rate, own, &pieces);
    let signal = leveller_dsp::Signal::new(audio.signal.sample_rate(), channels);
    let path = crate::sibling_path(recording, "edited");
    let bytes = leveller_wav::encode(&Audio::like(signal, audio)).map_err(|e| ReaderError::Project(e.to_string()))?;
    std::fs::write(&path, bytes).map_err(|source| ReaderError::Write { path: path.clone(), source })?;
    Ok(path)
}

/// A cheap identity for the model input: its length and a hash of a sparse
/// sample of it. Hashing every sample of an hour would cost more than the
/// check is worth; a different recording of the same length that agrees on
/// four thousand evenly spaced samples is not a case worth defending.
fn fingerprint(input: &[f32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ input.len() as u64;
    let step = (input.len() / 4096).max(1);
    for s in input.iter().step_by(step) {
        h ^= u64::from(s.to_bits());
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

const MAGIC: &[u8; 8] = b"RDREMIT1";

fn write_emissions(path: &Path, fingerprint: u64, e: &Emissions) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut bytes = Vec::with_capacity(32 + e.logp.len() * 4);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&fingerprint.to_le_bytes());
    bytes.extend_from_slice(&(e.symbols as u64).to_le_bytes());
    bytes.extend_from_slice(&e.frame_sec.to_le_bytes());
    for v in &e.logp {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    // Written beside and renamed over, as the project is: an hour's matrix is
    // tens of megabytes, and a cache cut short by a quit would otherwise
    // pass for this recording's and lose the end of the chapter.
    let partial = path.with_extension("emissions.part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)
}

/// The cached matrix, when it was made from this input and is all there:
/// `values` is how many numbers the model gives for an input this long.
fn read_emissions(path: &Path, fingerprint: u64, values: usize) -> Option<Emissions> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() < 32 || &bytes[..8] != MAGIC {
        return None;
    }
    let word = |k: usize| <[u8; 8]>::try_from(&bytes[k..k + 8]).ok();
    if u64::from_le_bytes(word(8)?) != fingerprint {
        return None;
    }
    let symbols = u64::from_le_bytes(word(16)?) as usize;
    let frame_sec = f64::from_le_bytes(word(24)?);
    let logp: Vec<f32> = bytes[32..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    (symbols == SYMBOLS && logp.len() == values).then(|| Emissions::new(frame_sec, symbols, logp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::takes::TakeWriter;
    use leveller_model::transcriber::WAV2VEC2_READING;

    #[test]
    fn the_chapter_list_keeps_the_newest_first_and_each_once() {
        let dir = std::env::temp_dir().join(format!("reader-recents-{}", std::process::id()));
        let file = dir.join("recent.json");
        let _ = std::fs::remove_file(&file);
        remember(&file, Path::new("/a/one.wav"), 1).unwrap();
        remember(&file, Path::new("/a/two.wav"), 2).unwrap();
        let list = remember(&file, Path::new("/a/one.wav"), 3).unwrap();
        assert_eq!(list.iter().map(|r| r.opened).collect::<Vec<_>>(), [3, 2]);
        assert_eq!(load_recents(&file), list);
        assert_eq!(forget(&file, Path::new("/a/one.wav")).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leveller-reader-io-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_round_trip_and_a_missing_one_takes_its_default() {
        let dir = scratch("settings");
        let file = dir.join("settings.json");
        assert_eq!(load_settings(&file), Settings::default());
        let settings = Settings { pauses: PauseSettings { longer_than: 1.5, ..PauseSettings::default() }, transcriber: "parakeet-tdt-0.6b-v3".into(), waveform: Waveform::Decibels };
        save_settings(&file, &settings).unwrap();
        assert_eq!(load_settings(&file), settings);
        std::fs::write(&file, r#"{"pauses":{"shortenTo":0.4}}"#).unwrap();
        let read = load_settings(&file);
        assert_eq!((read.pauses.longer_than, read.pauses.shorten_to), (1.0, 0.4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_project_folder_sits_beside_the_recording() {
        assert_eq!(project_dir(Path::new("/a/ch03.wav")), PathBuf::from("/a/ch03.reader"));
    }

    #[test]
    fn emissions_survive_the_cache_and_a_different_recording_misses_it() {
        let dir = scratch("cache");
        let path = dir.join("x.emissions");
        let values = 2 * SYMBOLS;
        let e = Emissions::new(0.02, SYMBOLS, (0..values).map(|i| -(i as f32) * 0.1).collect());
        write_emissions(&path, 7, &e).unwrap();
        assert_eq!(read_emissions(&path, 7, values), Some(e));
        assert_eq!(read_emissions(&path, 8, values), None);
    }

    #[test]
    fn a_cache_cut_short_is_not_taken_for_the_whole_recording() {
        let dir = scratch("short-cache");
        let path = dir.join("x.emissions");
        let values = 3 * SYMBOLS;
        let e = Emissions::new(0.02, SYMBOLS, vec![-1.0; values]);
        write_emissions(&path, 7, &e).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 4 * SYMBOLS]).unwrap();
        assert_eq!(read_emissions(&path, 7, values), None);
        assert!(!path.with_extension("emissions.part").exists(), "the partial file was renamed into place");
    }

    #[test]
    fn the_fingerprint_sees_a_changed_recording() {
        let a: Vec<f32> = (0..100_000).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut b = a.clone();
        assert_eq!(fingerprint(&a), fingerprint(&b));
        b[0] = 1.0;
        assert_ne!(fingerprint(&a), fingerprint(&b));
        assert_ne!(fingerprint(&a), fingerprint(&a[..99_999]));
    }

    #[test]
    fn analysing_without_the_model_says_what_is_missing() {
        // Only meaningful where the weights are absent; with them installed
        // this would run the model on a second of silence, which is fine too.
        if wav2vec2::installed(&WAV2VEC2) {
            eprintln!("skipping: the model is installed");
            return;
        }
        let dir = scratch("nomodel");
        let wav = dir.join("take.wav");
        let audio = Audio {
            signal: leveller_dsp::Signal::mono(16_000, vec![0.0; 16_000]),
            bit_depth: 16,
            format: leveller_wav::SampleFormat::Int,
        };
        std::fs::write(&wav, leveller_wav::encode(&audio).unwrap()).unwrap();
        let err = analyse_recording(&wav, "Hello there.", None, &WAV2VEC2_READING, &|_, _| {}).unwrap_err();
        assert!(matches!(err, ReaderError::NoModel), "{err}");
    }

    /// A recording of nothing in particular whose emissions are cached as
    /// saying `said`, so the whole analysis runs without the model.
    fn cached_recording(name: &str, said: &str) -> PathBuf {
        let dir = scratch(name);
        let wav = dir.join("take.wav");
        let e = leveller_reader::synthetic::emissions_for(&format!("..{said}.."), 2);
        let audio = Audio {
            signal: leveller_dsp::Signal::mono(16_000, vec![0.0; e.frames * FRAME_SAMPLES]),
            bit_depth: 16,
            format: leveller_wav::SampleFormat::Int,
        };
        std::fs::write(&wav, leveller_wav::encode(&audio).unwrap()).unwrap();
        let input = ChapterAudio::read(&wav, &Parts::default()).unwrap().model_input(None);
        assert_eq!(input.len().div_ceil(FRAME_SAMPLES), e.frames);
        write_emissions(&Cache::of_recording(&wav).emissions(), fingerprint(&input), &e).unwrap();
        wav
    }

    fn taken(recordings: &[Recorded]) -> Parts {
        Parts { recordings: recordings.to_vec(), ..Parts::default() }
    }

    #[test]
    fn what_follows_a_recording_moves_past_the_end_of_a_longer_one() {
        let take = Recorded { file: "take-002.wav".into(), at: 15.0, seconds: 1.0, words: None, level: Default::default() };
        let mut decisions = Decisions::default();
        decisions.cut(5.0, 5.5);
        // In a take at 12 s that is no longer there.
        decisions.cut(13.0, 13.5);
        let kept = Kept { decisions, parts: taken(&[take]), duration: 10.5 };
        assert_eq!(kept.clone().clear_of(9.0), Kept { duration: 9.0, ..kept.clone() });
        assert_eq!(kept.clone().clear_of(10.5), kept);
        let moved = kept.clear_of(20.0);
        assert_eq!(moved.parts.recordings[0].at, 24.0);
        assert_eq!(moved.decisions.cuts, [(5.0, 5.5), (22.0, 22.5)]);
    }

    #[test]
    fn a_correction_from_the_kept_inputs_is_the_analysis_from_the_disk() {
        let script = "The cat sat on the mat. The dog lay on the rug.";
        let wav = cached_recording("kept", "the cat sat on the mat the dog lay the dog lay on the rug");
        let (first, audio, kept) = analyse_recording(&wav, script, None, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        assert!(kept.are_for(&wav, script, WAV2VEC2_READING.id, &Parts::default()));
        assert!(!kept.are_for(&wav, "Another script.", WAV2VEC2_READING.id, &Parts::default()));

        // Ready from the caches alone, as after opening the chapter.
        let ready = prepare(&wav, &audio, script, &WAV2VEC2_READING, &|_, _| {}, false).unwrap().unwrap();
        let mut decisions = first.decisions.clone();
        let insertion = first.analysis.divergences.iter().find(|d| d.kind == leveller_reader::analysis::Kind::Insertion);
        let at = insertion.map_or(1.0, |d| d.retake_at.unwrap_or(d.start));
        decisions.overrides.mark_not_retake(at, at + 1.0);
        let keep = Kept { decisions: decisions.clone(), ..Kept::of(&first) };
        let from_disk = analyse_recording(&wav, script, Some(keep), &WAV2VEC2_READING, &|_, _| {}).unwrap().0;
        // Twice, so the second reuses the first's alignments.
        for _ in 0..2 {
            assert_eq!(analyse_inputs(&ready, decisions.clone()).unwrap(), from_disk);
            assert_eq!(analyse_inputs(&kept, decisions.clone()).unwrap(), from_disk);
        }
        // Its decisions, that is: a float can come back from JSON a bit
        // away from what was written.
        let saved = load_project(&wav).unwrap().unwrap();
        assert_eq!(saved.decisions, from_disk.decisions, "the correction was saved");
    }

    /// A take for a chapter, its emissions cached as saying `said`.
    fn cached_take(wav: &Path, said: &str, at: f64, words: (usize, usize)) -> Recorded {
        let audio = ChapterAudio::read(wav, &Parts::default()).unwrap();
        let company = audio.company(&frame_levels(&audio.model_input(None)));
        cached_in(wav, &audio, &company, said, at, words)
    }

    fn cached_take_of(inputs: &Inputs, audio: &ChapterAudio, said: &str, at: f64, words: (usize, usize)) -> Recorded {
        cached_in(&inputs.recording, audio, &inputs.company(audio), said, at, words)
    }

    fn cached_in(wav: &Path, audio: &ChapterAudio, company: &[f32], said: &str, at: f64, words: (usize, usize)) -> Recorded {
        let e = leveller_reader::synthetic::emissions_for(&format!("..{said}.."), 2);
        let mut writer = TakeWriter::create(wav, 1, 16_000).unwrap();
        writer.append(&vec![0.25; e.frames * FRAME_SAMPLES]).unwrap();
        let (file, seconds) = writer.finish().unwrap();
        let take = Recorded { file, at, seconds, words: Some(words), level: Default::default() };
        let mut audio = audio.clone();
        audio.set_parts(wav, &Parts { recordings: vec![take.clone()], ..audio.parts().clone() }).unwrap();
        let sound = Sound::in_company(audio.model_input(Some(&take)), company);
        write_emissions(&Cache::of_take(wav, &take.file).emissions(), fingerprint(&sound.samples), &e).unwrap();
        take
    }

    #[test]
    fn takes_are_listened_to_once_and_make_the_same_analysis_however_they_came() {
        let script = "The cat sat on the mat. The dog lay on the rug.";
        let wav = cached_recording("takes", "the cat sat on the hat the dog lay on the rug");
        let (first, mut audio, kept) = analyse_recording(&wav, script, None, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        let at = first.next_position();
        assert!(at >= first.analysis.duration + 1.0 && at.fract() == 0.0);
        let take = cached_take(&wav, "sat on the mat", at, (5, 6));
        let parts = taken(std::slice::from_ref(&take));
        audio.set_parts(&wav, &parts).unwrap();
        let inputs = kept.with_parts(&audio, &parts, &WAV2VEC2_READING, &|_, _| {}, false).unwrap().unwrap();
        assert!(inputs.are_for(&wav, script, WAV2VEC2_READING.id, &parts));
        let project = analyse_inputs(&inputs, Decisions::default()).unwrap();
        assert_eq!(project.parts, parts);
        assert_eq!(project.analysis.duration, first.analysis.duration);
        assert_eq!(project.analysis.passes[0], first.analysis.passes[0]);
        let edit = project.decisions.pieces(&project.analysis);
        assert!(edit.iter().any(|p| p.start >= at), "the take is in the edit: {edit:?}");
        assert!(project.next_position() > take.end());

        // The same from the disk, with nothing kept: the recordings are the
        // saved project's.
        let (from_disk, _, _) = analyse_recording(&wav, script, None, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        assert_eq!(from_disk.analysis, project.analysis);

        // And taken away again, it is as it was.
        let without = inputs.with_parts(&audio, &Parts::default(), &WAV2VEC2_READING, &|_, _| {}, false).unwrap().unwrap();
        assert_eq!(analyse_inputs(&without, Decisions::default()).unwrap(), first);
    }

    /// A session for a chapter, its emissions cached as saying `said` in the
    /// company the chapter has for it.
    fn cached_session(inputs: &Inputs, audio: &ChapterAudio, said: &str) -> Session {
        let wav = &inputs.recording;
        let e = leveller_reader::synthetic::emissions_for(&format!("..{said}.."), 2);
        let mut writer = TakeWriter::create(wav, 1, 44_100).unwrap();
        writer.append(&vec![0.25; e.frames * 882 + 4_410]).unwrap();
        let (file, _) = writer.finish().unwrap();
        let session = Session { file, from: 0.1, to: 0.1 + e.frames as f64 * FRAME_SEC, level: Default::default() };
        let kept = Kept { parts: audio.parts().clone(), duration: audio.seconds(), ..Kept::default() }.carried_on(session.clone());
        let mut with = audio.clone();
        with.set_parts(wav, &kept.parts).unwrap();
        assert!((with.seconds() - kept.duration).abs() < 1e-4, "{} {}", with.seconds(), kept.duration);
        let span = laid(with.opened_seconds(), &kept.parts.sessions).pop().unwrap();
        let input = with.model_input_of(&span);
        let sound = if span.len() < COMPANY_FRAMES { Sound::in_company(input, &inputs.company(audio)) } else { Sound::alone(input) };
        write_emissions(&Cache::of_take(wav, &session.file).emissions(), fingerprint(&sound.samples), &e).unwrap();
        session
    }

    #[test]
    fn a_chapter_is_read_from_its_script_a_session_at_a_time() {
        let script = "The cat sat on the mat. The dog lay on the rug.";
        let wav = scratch("sessions").join("chapter.wav");
        let scripted = Kept { parts: Parts { scripted: true, ..Parts::default() }, ..Kept::default() };
        let analysed = |kept: Option<Kept>| analyse_recording(&wav, script, kept, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        let (empty, audio, inputs) = analysed(Some(scripted));
        assert!(!wav.exists() && recording_for(&project_dir(&wav)) == Some(wav.clone()));
        // The folder is all there is of it, whatever it is called now.
        let renamed = wav.with_file_name("Chapter 3.reader");
        std::fs::rename(project_dir(&wav), &renamed).unwrap();
        assert_eq!(recording_for(&renamed), Some(wav.with_file_name("Chapter 3.wav")));
        std::fs::rename(&renamed, project_dir(&wav)).unwrap();
        assert_eq!((empty.analysis.duration, empty.analysis.unread.as_slice()), (0.0, &[(0, 12)][..]));
        assert!(empty.decisions.pieces(&empty.analysis).iter().all(|p| p.end <= p.start), "nothing to play");

        // Long enough to be all the company a take is given.
        let one = cached_session(&inputs, &audio, &format!("the cat sat on the mat{}", ".".repeat(COMPANY_FRAMES / 2)));
        let (first, audio, inputs) = analysed(Some(Kept::of(&empty).carried_on(one.clone())));
        assert_eq!(audio.audio.signal.sample_rate(), 44_100);
        assert_eq!(first.analysis.unread, [(6, 12)]);
        assert!(first.analysis.divergences.is_empty(), "what is not read yet was not skipped: {:?}", first.analysis.divergences);

        // A take of the first half, and then the second: the take, and what
        // was cut in it, are still what they were.
        let at = first.next_position();
        let take = cached_take_of(&inputs, &audio, "sat on the mat", at, (2, 6));
        let mut decisions = Decisions::default();
        decisions.cut(at + 0.1, at + 0.2);
        let kept = Kept { decisions, parts: Parts { recordings: vec![take], ..first.parts.clone() }, ..Kept::of(&first) };
        let (with, audio, inputs) = analysed(Some(kept));
        let two = cached_session(&inputs, &audio, "sat on the mat the dog lay on the rug");
        let kept = Kept::of(&with).carried_on(two.clone());
        let (both, whole, _) = analysed(Some(kept.clone()));
        assert!(both.analysis.unread.is_empty());
        assert_eq!(both.parts.sessions, [one.clone(), two.clone()]);
        assert!((both.analysis.duration - one.to - two.to + 0.2).abs() < 1e-6);
        let moved = both.parts.recordings[0].at - at;
        assert!(moved > 0.0 && both.parts.recordings[0].at >= both.analysis.duration + 1.0);
        assert!((both.decisions.cuts[0].0 - at - moved - 0.1).abs() < 1e-6, "{:?}", both.decisions.cuts);
        assert!(both.analysis.passes.iter().any(|p| p.take.is_some()), "the take is heard where it is now");
        assert!(both.analysis.groups.iter().any(|g| g.passes.len() == 3), "begun from a few words back: {:?}", both.analysis.groups);

        // The same from what was kept of the chapter without it, and that
        // again from the one with it.
        let on = inputs.with_parts(&whole, &kept.parts, &WAV2VEC2_READING, &|_, _| {}, false).unwrap().unwrap();
        assert_eq!(analyse_inputs(&on, kept.decisions.clone()).unwrap(), both);
        let mut back = whole.clone();
        back.set_parts(&wav, &with.parts).unwrap();
        let without = on.with_parts(&back, &with.parts, &WAV2VEC2_READING, &|_, _| {}, false).unwrap().unwrap();
        assert_eq!(analyse_inputs(&without, with.decisions.clone()).unwrap(), with);

        // And from the disk.
        save_project(&wav, &both).unwrap();
        assert_eq!(analysed(None).0.analysis, both.analysis);
        let saved = std::fs::read_to_string(project_file(&wav)).unwrap();
        assert!(saved.contains("\"scripted\": true") && saved.contains("\"sessions\""));

        // Without the file of one, what was read in it is to be read again,
        // and its silence is not in the edit.
        let file = crate::takes::takes_dir(&wav).join(&two.file);
        let moved = file.with_extension("away");
        std::fs::rename(&file, &moved).unwrap();
        let all = ChapterAudio::read(&wav, &both.parts).unwrap();
        assert_eq!(all.missing_from(&both.decisions.pieces(&both.analysis)), Some(two.file.as_str()));
        let (gone, audio, _) = analysed(None);
        assert_eq!(audio.missing().count(), 1);
        assert!(gone.analysis.unread.contains(&(6, 12)), "{:?}", gone.analysis.unread);
        let saved = load_project(&wav).unwrap().unwrap();
        for p in [&gone, &saved] {
            assert_eq!(audio.missing_from(&p.decisions.pieces(&p.analysis)), None);
        }
        // With the file there again, so is everything.
        std::fs::rename(&moved, &file).unwrap();
        let (again, audio, _) = analysed(None);
        assert_eq!(audio.missing().count(), 0);
        assert_eq!((&again.analysis, &again.decisions), (&both.analysis, &saved.decisions));

        // And without a project that can be read it is left as it was, since
        // there is no recording to begin again from.
        std::fs::write(project_file(&wav), "{").unwrap();
        let failed = analyse_recording(&wav, script, None, &WAV2VEC2_READING, &|_, _| {});
        assert!(matches!(failed, Err(ReaderError::Project(_))));
        assert_eq!(std::fs::read_to_string(project_file(&wav)).unwrap(), "{");
    }

    #[test]
    fn a_recording_is_carried_on_where_it_stopped() {
        let script = "The cat sat on the mat. The dog lay on the rug.";
        let wav = cached_recording("carried-on", "the cat sat on the mat");
        let analysed = |kept: Option<Kept>| analyse_recording(&wav, script, kept, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        let (first, audio, inputs) = analysed(None);
        let before = std::fs::read(&wav).unwrap();
        let on = cached_session(&inputs, &audio, "the dog lay on the rug");
        let (both, whole, _) = analysed(Some(Kept::of(&first).carried_on(on)));
        assert!(both.analysis.unread.is_empty() && both.analysis.divergences.is_empty());
        assert_eq!(both.analysis.passes.len(), 1, "read on, without going back");
        assert_eq!(whole.own(), whole.audio.signal.len());
        assert_eq!(std::fs::read(&wav).unwrap(), before);
    }

    #[test]
    fn what_was_done_in_a_session_goes_with_it_when_another_recording_is_opened() {
        let session = Session { file: "take-001.wav".into(), from: 0.0, to: 10.0, level: Default::default() };
        let decisions = Decisions { cuts: vec![(5.0, 5.5), (62.0, 62.5), (73.0, 73.5)], ..Decisions::default() };
        let parts = Parts { sessions: vec![session], ..Parts::default() };
        let kept = Kept { decisions, parts, duration: 70.0 };
        let cuts = |seconds: f64| kept.clone().reopened(seconds).decisions.cuts;
        assert_eq!(cuts(70.0), kept.decisions.cuts);
        // The chapter's own stays where it was, and a take is after it all.
        assert_eq!(cuts(75.0), [(5.0, 5.5), (67.0, 67.5), (78.0, 78.5)]);
        assert_eq!(cuts(150.0), [(5.0, 5.5), (142.0, 142.5), (153.0, 153.5)]);
        assert_eq!(cuts(65.0), [(5.0, 5.5), (57.0, 57.5), (73.0, 73.5)]);
    }

    #[test]
    fn a_take_is_heard_in_company_as_loud_as_itself() {
        // Ten quiet seconds, then ten of speech, as the levels have it.
        let levels: Vec<f32> = (0..1000).map(|f| if f < 500 { -70.0 } else { -20.0 }).collect();
        assert_eq!(most_speech(&levels), 500..900);
        assert_eq!(most_speech(&levels[..100]), 0..100, "all of a short one");

        let sound = Sound::in_company(vec![0.01; 5_000], &vec![0.1; 128_100]);
        assert_eq!(sound.own.start % FRAME_SAMPLES, 0, "the take starts on a frame");
        assert_eq!(sound.take(), [0.01; 5_000]);
        assert!((sound.samples[0] - 0.01).abs() < 1e-4, "{}", sound.samples[0]);
        assert_eq!(sound.samples.len(), 2 * (128_000 + COMPANY_GAP) + 5_000);
        assert_eq!(Sound::in_company(vec![0.01; 5_000], &[]).own, 0..5_000);
    }

    #[test]
    fn a_changed_script_keeps_the_recordings_and_finds_their_words_again() {
        let wav = cached_recording("changed-script", "the cat sat on the hat the dog lay on the rug");
        let (first, _, _) =
            analyse_recording(&wav, "The cat sat on the mat. The dog lay on the rug.", None, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        let take = cached_take(&wav, "sat on the mat", first.next_position(), (2, 6));
        let with = Project { parts: taken(&[take]), ..first };
        save_project(&wav, &with).unwrap();
        let recordings = |script: &str| analyse_recording(&wav, script, None, &WAV2VEC2_READING, &|_, _| {}).unwrap().0.parts.recordings;
        assert_eq!(recordings("Then the cat sat on the mat. The dog lay on the rug.")[0].words, Some((3, 7)));
        assert_eq!(recordings("The cat sat on a mat. The dog lay on the rug.")[0].words, None);
    }

    #[test]
    fn inputs_are_not_made_ready_by_running_a_model_unasked() {
        let wav = cached_recording("uncached", "hello there");
        std::fs::remove_file(Cache::of_recording(&wav).emissions()).unwrap();
        let audio = ChapterAudio::read(&wav, &Parts::default()).unwrap();
        assert!(prepare(&wav, &audio, "Hello there.", &WAV2VEC2_READING, &|_, _| {}, false).unwrap().is_none());
    }

    #[test]
    fn a_missing_transcriber_is_said_at_once_unless_its_words_are_cached() {
        use leveller_model::transcriber::PARAKEET_V3;
        if transcriber::installed(&PARAKEET_V3) {
            eprintln!("skipping: the model is installed");
            return;
        }
        let dir = scratch("notranscriber");
        let wav = dir.join("take.wav");
        let audio = Audio {
            signal: leveller_dsp::Signal::mono(16_000, vec![0.0; 16_000]),
            bit_depth: 16,
            format: leveller_wav::SampleFormat::Int,
        };
        std::fs::write(&wav, leveller_wav::encode(&audio).unwrap()).unwrap();
        let err = analyse_recording(&wav, "Hello there.", None, &PARAKEET_V3, &|_, _| {}).unwrap_err();
        assert!(matches!(err, ReaderError::NoTranscriber { .. }), "{err}");

        // With this recording's words cached, the transducer is not needed;
        // what is missing now, if anything, is the aligner.
        let input = ChapterAudio::read(&wav, &Parts::default()).unwrap().model_input(None);
        let cache = WordsCache { fingerprint: fingerprint(&input), words: vec![("Hello".into(), 0.1, 0.4)] };
        std::fs::create_dir_all(project_dir(&wav)).unwrap();
        std::fs::write(Cache::of_recording(&wav).words(&PARAKEET_V3), serde_json::to_string(&cache).unwrap()).unwrap();
        let result = analyse_recording(&wav, "Hello there.", None, &PARAKEET_V3, &|_, _| {});
        assert!(!matches!(result, Err(ReaderError::NoTranscriber { .. })));
    }
}
