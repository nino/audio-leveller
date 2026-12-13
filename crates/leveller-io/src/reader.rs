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

use std::path::{Path, PathBuf};

use leveller_model::tdt::Tdt;
use leveller_model::transcriber::{self, Kind, TranscriberSpec};
use leveller_model::wav2vec2::{self, FRAME_SAMPLES, FRAME_SEC, SYMBOLS, WAV2VEC2, Wav2Vec2};
use leveller_reader::analysis::{Analysis, Levels, Memo, analyse_remembering};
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
}

/// `<dir>/<name>.reader/` for `<dir>/<name>.wav`.
pub fn project_dir(recording: &Path) -> PathBuf {
    let stem = recording.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "recording".into());
    recording.with_file_name(format!("{stem}.reader"))
}

fn project_file(recording: &Path) -> PathBuf {
    project_dir(recording).join("project.json")
}

fn emissions_file(recording: &Path) -> PathBuf {
    project_dir(recording).join(format!("{}.emissions", WAV2VEC2.id))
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
    }
    let named: Named = serde_json::from_str(&text).ok()?;
    Some(dir.parent()?.join(named.recording))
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

/// The recording as the model wants it: mono, 16 kHz.
pub fn model_input(audio: &Audio) -> Vec<f32> {
    let mono = audio.signal.to_mono();
    leveller_dsp::resample::resample(&[mono], audio.signal.sample_rate(), wav2vec2::SAMPLE_RATE)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Level of each model frame in dB: where the speech is loud, quiet or
/// absent, at the model's own time grid.
pub fn frame_levels(input: &[f32]) -> Vec<f32> {
    input
        .chunks(FRAME_SAMPLES)
        .map(|c| {
            let ms = c.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / c.len().max(1) as f64;
            (10.0 * ms.max(1e-12).log10()) as f32
        })
        .collect()
}

/// What the model heard, from the cache when the cache is for this
/// recording, otherwise by running it.
pub fn emissions(
    recording: &Path,
    input: &[f32],
    progress: &(dyn Fn(Phase, f64) + Sync),
) -> Result<Emissions, ReaderError> {
    let fingerprint = fingerprint(input);
    let frames = input.len().div_ceil(FRAME_SAMPLES);
    if let Some(cached) = read_emissions(&emissions_file(recording), fingerprint, frames * SYMBOLS) {
        return Ok(cached);
    }
    if !wav2vec2::installed(&WAV2VEC2) {
        return Err(ReaderError::NoModel);
    }
    progress(Phase::LoadingModel, 0.0);
    let model = Wav2Vec2::load().map_err(|e| ReaderError::Model(e.to_string()))?;
    progress(Phase::Listening, 0.0);
    let logp = model
        .emissions(input, &|f| progress(Phase::Listening, f))
        .map_err(|e| ReaderError::Model(e.to_string()))?;
    let e = Emissions::new(FRAME_SEC, SYMBOLS, logp);
    // A cache that cannot be written only costs time next run.
    let _ = write_emissions(&emissions_file(recording), fingerprint, &e);
    Ok(e)
}

/// What a transducer heard, from the cache when the cache is for this
/// recording and this model, otherwise by running it.
fn transcribed(
    recording: &Path,
    input: &[f32],
    spec: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
) -> Result<Vec<Written>, ReaderError> {
    let fingerprint = fingerprint(input);
    if let Some(words) = cached_words(recording, fingerprint, spec) {
        return Ok(words);
    }
    if !transcriber::installed(spec) {
        return Err(ReaderError::NoTranscriber { name: spec.name, id: spec.id });
    }
    let path = words_file(recording, spec);
    progress(Phase::LoadingModel, 0.0);
    let model = Tdt::load(spec).map_err(|e| ReaderError::Model(e.to_string()))?;
    progress(Phase::Transcribing, 0.0);
    let words: Vec<(String, f64, f64)> = model
        .transcribe(input, &|f| progress(Phase::Transcribing, f))
        .map_err(|e| ReaderError::Model(e.to_string()))?
        .into_iter()
        .map(|w| (w.text, w.start, w.end))
        .collect();
    // A cache that cannot be written only costs time next run.
    if let Ok(text) = serde_json::to_string(&WordsCache {
        fingerprint,
        words: words.clone(),
    }) && std::fs::create_dir_all(project_dir(recording)).is_ok()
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

fn words_file(recording: &Path, spec: &TranscriberSpec) -> PathBuf {
    project_dir(recording).join(format!("{}.words.json", spec.id))
}

fn written(words: Vec<(String, f64, f64)>) -> Vec<Written> {
    words.into_iter().map(|(text, start, end)| Written { text, start, end }).collect()
}

/// The cached words, when the cache is for this recording.
fn cached_words(recording: &Path, fingerprint: u64, spec: &TranscriberSpec) -> Option<Vec<Written>> {
    let text = std::fs::read_to_string(words_file(recording, spec)).ok()?;
    let cache: WordsCache = serde_json::from_str(&text).ok()?;
    (cache.fingerprint == fingerprint).then(|| written(cache.words))
}

/// Analyse a recording against a script, keeping the person's decisions.
///
/// `decisions`, when given, are the ones to keep: the app passes what it
/// holds, which is newer than the saved project whenever a save is still on
/// its way to the disk, and a correction to the retakes is passed in them.
/// The caller vouches that they were made against this script and this
/// version of the analysis. Without them, the saved project's are kept when
/// they were.
pub fn analyse_recording(
    recording: &Path,
    script: &str,
    decisions: Option<Decisions>,
    transcriber: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
) -> Result<(Project, Audio, Inputs), ReaderError> {
    if script.trim().is_empty() {
        return Err(ReaderError::NoScript);
    }
    // Asked before anything is read, so a missing download is said at once
    // rather than after minutes of listening. Not when its transcript is
    // cached, which is all a correction to the retakes needs; whether the
    // cache is this recording's is known once the recording is read, and
    // [`transcribed`] asks again then.
    if transcriber.kind == Kind::Tdt && !transcriber::installed(transcriber) && !words_file(recording, transcriber).is_file() {
        return Err(ReaderError::NoTranscriber { name: transcriber.name, id: transcriber.id });
    }
    progress(Phase::Reading, 0.0);
    let audio = read_recording(recording)?;
    let inputs = prepare(recording, &audio, script, transcriber, progress, true)?.ok_or(ReaderError::NoModel)?;
    let project = analyse_inputs(&inputs, decisions)?;
    Ok((project, audio, inputs))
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
    emissions: Emissions,
    /// What was heard, with the script's rare words already listened for.
    heard: Vec<Heard>,
    levels: Vec<f32>,
    /// The recording's length to the sample.
    duration: f64,
    /// The alignments worked out so far, so a correction aligns only the
    /// words it moved.
    memo: Memo,
}

impl Inputs {
    /// Whether these are what an analysis of `script` in `recording` with
    /// `model` would start from.
    pub fn are_for(&self, recording: &Path, script: &str, model: &str) -> bool {
        self.recording == recording && self.script == script && self.model == model
    }
}

/// The [`Inputs`] for analysing `recording` (already read as `audio`)
/// against `script`. With `run_models` false, only what is cached beside the
/// project is used, and `None` comes back when a model would have to run:
/// that is how the app gets ready for a correction after opening a chapter,
/// without starting minutes of listening nobody asked for.
pub fn prepare(
    recording: &Path,
    audio: &Audio,
    script: &str,
    transcriber: &TranscriberSpec,
    progress: &(dyn Fn(Phase, f64) + Sync),
    run_models: bool,
) -> Result<Option<Inputs>, ReaderError> {
    let input = model_input(audio);
    let e = if run_models {
        emissions(recording, &input, progress)?
    } else {
        let frames = input.len().div_ceil(FRAME_SAMPLES);
        match read_emissions(&emissions_file(recording), fingerprint(&input), frames * SYMBOLS) {
            Some(e) => e,
            None => return Ok(None),
        }
    };
    let doc = ScriptDoc::parse(script);
    let heard = match transcriber.kind {
        Kind::Ctc => ctc::greedy(&e),
        Kind::Tdt if run_models => transcript::heard(&e, &transcribed(recording, &input, transcriber, progress)?),
        Kind::Tdt => match cached_words(recording, fingerprint(&input), transcriber) {
            Some(words) => transcript::heard(&e, &words),
            None => return Ok(None),
        },
    };
    progress(Phase::Aligning, 0.0);
    let heard = vocabulary::boost(&e, &heard, &vocabulary::rare_words(&doc));
    let levels = frame_levels(&input);
    // The analysis is a timeline, so it ends where the recording does, to
    // the sample: the model's frames round it, and an edit that cut nothing
    // must still be the whole recording.
    let duration = audio.signal.channels().first().map_or(0, Vec::len) as f64 / f64::from(audio.signal.sample_rate());
    Ok(Some(Inputs {
        recording: recording.to_path_buf(),
        script: script.to_string(),
        model: transcriber.id.to_string(),
        emissions: e,
        heard,
        levels,
        duration,
        memo: Memo::default(),
    }))
}

/// Analyse from [`Inputs`] and save the project; see [`analyse_recording`]
/// for what happens to `decisions`.
pub fn analyse_inputs(inputs: &Inputs, decisions: Option<Decisions>) -> Result<Project, ReaderError> {
    let recording = inputs.recording.as_path();
    let script = inputs.script.as_str();
    // Decisions are kept by id, and the ids name groups and words by their
    // place in the script, so they only mean the same thing against the same
    // script and the same kind of analysis. Otherwise they start again.
    let decisions = match decisions {
        Some(decisions) => {
            // Read only to know that it can be: a damaged project is moved
            // aside, not written over, whoever's decisions are kept. A file
            // that could not be read at all is left where it is, and the
            // save that follows says why. Parsing costs a few milliseconds
            // on a long chapter, which is worth not losing decisions for.
            if let Err(ReaderError::Project(_)) = load_project(recording) {
                set_aside(recording)?;
            }
            decisions
        }
        None => match load_project(recording) {
            Ok(old) => old
                .filter(|old| old.version == PROJECT_VERSION && old.script == script)
                .map(|p| p.decisions)
                .unwrap_or_default(),
            Err(_) => {
                set_aside(recording)?;
                Decisions::default()
            }
        },
    };
    let doc = ScriptDoc::parse(script);
    let levels = Levels { frame_db: &inputs.levels };
    let mut analysis = analyse_remembering(&doc, &inputs.emissions, &inputs.heard, &levels, &decisions.overrides, &inputs.memo);
    analysis.duration = inputs.duration;
    let project = Project {
        version: PROJECT_VERSION,
        script: script.to_string(),
        recording: recording.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        model: inputs.model.clone(),
        heard: inputs.heard.clone(),
        analysis,
        decisions,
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

/// `<name>_edited.wav`: the recording cut to the project's decisions, in the
/// recording's own format.
pub fn write_edit(recording: &Path, audio: &Audio, project: &Project) -> Result<PathBuf, ReaderError> {
    let pieces = project.decisions.pieces(&project.analysis);
    let channels = render::render(audio.signal.channels(), audio.signal.sample_rate(), &pieces);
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
        let input = model_input(&read_recording(&wav).unwrap());
        assert_eq!(input.len().div_ceil(FRAME_SAMPLES), e.frames);
        write_emissions(&emissions_file(&wav), fingerprint(&input), &e).unwrap();
        wav
    }

    #[test]
    fn a_correction_from_the_kept_inputs_is_the_analysis_from_the_disk() {
        let script = "The cat sat on the mat. The dog lay on the rug.";
        let wav = cached_recording("kept", "the cat sat on the mat the dog lay the dog lay on the rug");
        let (first, audio, kept) = analyse_recording(&wav, script, None, &WAV2VEC2_READING, &|_, _| {}).unwrap();
        assert!(kept.are_for(&wav, script, WAV2VEC2_READING.id));
        assert!(!kept.are_for(&wav, "Another script.", WAV2VEC2_READING.id));

        // Ready from the caches alone, as after opening the chapter.
        let ready = prepare(&wav, &audio, script, &WAV2VEC2_READING, &|_, _| {}, false).unwrap().unwrap();
        let mut decisions = first.decisions.clone();
        let insertion = first.analysis.divergences.iter().find(|d| d.kind == leveller_reader::analysis::Kind::Insertion);
        let at = insertion.map_or(1.0, |d| d.retake_at.unwrap_or(d.start));
        decisions.overrides.mark_not_retake(at, at + 1.0);
        let from_disk = analyse_recording(&wav, script, Some(decisions.clone()), &WAV2VEC2_READING, &|_, _| {}).unwrap().0;
        // Twice, so the second reuses the first's alignments.
        for _ in 0..2 {
            assert_eq!(analyse_inputs(&ready, Some(decisions.clone())).unwrap(), from_disk);
            assert_eq!(analyse_inputs(&kept, Some(decisions.clone())).unwrap(), from_disk);
        }
        // Its decisions, that is: a float can come back from JSON a bit
        // away from what was written.
        let saved = load_project(&wav).unwrap().unwrap();
        assert_eq!(saved.decisions, from_disk.decisions, "the correction was saved");
    }

    #[test]
    fn inputs_are_not_made_ready_by_running_a_model_unasked() {
        let wav = cached_recording("uncached", "hello there");
        std::fs::remove_file(emissions_file(&wav)).unwrap();
        let audio = read_recording(&wav).unwrap();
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
        let input = model_input(&read_recording(&wav).unwrap());
        let cache = WordsCache { fingerprint: fingerprint(&input), words: vec![("Hello".into(), 0.1, 0.4)] };
        std::fs::create_dir_all(project_dir(&wav)).unwrap();
        std::fs::write(words_file(&wav, &PARAKEET_V3), serde_json::to_string(&cache).unwrap()).unwrap();
        let result = analyse_recording(&wav, "Hello there.", None, &PARAKEET_V3, &|_, _| {});
        assert!(!matches!(result, Err(ReaderError::NoTranscriber { .. })));
    }
}
