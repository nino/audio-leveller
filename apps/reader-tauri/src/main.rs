//! The Script Reader, as a Tauri app.
//!
//! Built the same way as the leveller window: `leveller-reader-ui`'s `Model`
//! holds the state and decides what every message means, the webview in
//! `ui/script-reader` draws the `View` it produces, and this shell does only
//! what neither of them can. Here that is more than for the leveller, because
//! the reader keeps a recording open: it reads the audio once and holds it for
//! playback and export, runs the analysis on a worker thread, and owns an
//! audio thread that plays excerpts and reports the playhead.

// No console window behind the app on Windows, in a release build.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use leveller_audio::{Clip, Player};
use leveller_io::reader::{self, Kept, Phase};
use leveller_io::takes::{self, ChapterAudio, Matched, Parts};
use leveller_io::models;
use leveller_model::transcriber::{self, TRANSCRIBERS, TranscriberSpec, WAV2VEC2_READING};
use leveller_reader::edit::PunchItem;
use leveller_reader::render;
use leveller_reader_ui::{Chapter, ENVELOPE_SEC, Effect, Input, Microphone, Model, Msg, Playback, View, Wanted};
use leveller_stages::{ChainOptions, build_chain};
use leveller_wav::Audio;
use serde::Serialize;
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_dialog::DialogExt;

#[cfg(target_os = "macos")]
mod chrome;
mod microphone;

/// How often progress and the playhead are sent to the webview. Both arrive
/// far faster than anyone can see, and a view is kilobytes of JSON.
const REPAINT_INTERVAL: Duration = Duration::from_millis(50);

/// The chapter's audio, read once: its recording and what was recorded for it
/// here. An hour of stereo at 48 kHz is about 1.4 GB as `f32`, which is why it
/// is shared rather than copied for every excerpt that is played.
struct Open {
    path: PathBuf,
    audio: Arc<ChapterAudio>,
    /// The waveform the webview draws, worked out again when a take is added.
    wave: Arc<Vec<u8>>,
}

struct Shell {
    model: Mutex<Model>,
    audio: Mutex<Option<Open>>,
    /// What the open chapter's analysis is worked out from, kept so that a
    /// correction to the retakes runs the alignment alone instead of reading
    /// the recording and its caches again, which is what made it slow.
    inputs: Mutex<Option<Arc<reader::Inputs>>>,
    player: Sender<Sound>,
    /// What the microphone was last told to do, and the thread that does it.
    microphone: Mutex<(Microphone, Sender<Microphone>)>,
    /// The downloads running, by model id, and the switch that stops each.
    downloads: Mutex<Vec<Job>>,
    /// Counts the plays and stops asked for. A play is rendered on a thread
    /// of its own and only sent to the player if nothing was asked for since,
    /// so a stop, or a later play, is never overtaken by an earlier play that
    /// took longer to render.
    asked: Mutex<u64>,
}

impl Shell {
    fn stop(&self) {
        let mut asked = self.asked.lock().expect("the play lock");
        *asked += 1;
        let _ = self.player.send(Sound::Stop);
    }
}

/// What the audio thread is asked to do.
enum Sound {
    /// Play this, which maps back onto the recording through `spans`.
    Play { clip: Clip, spans: Vec<Span> },
    Stop,
}

/// A stretch of what is playing and where it came from in the recording, so
/// the playhead can be drawn on the recording's own timeline even when the
/// audio is an edit stitched from several places.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    at: f64,
    source: f64,
    length: f64,
    /// Room tone for a pause added at `source`: it has no time of its own
    /// in the recording, so the playhead counts the seconds into it instead.
    fill: bool,
}

/// Apply a message, start whatever it asks for, and return what to draw.
fn dispatch(app: &AppHandle, msg: Msg) -> View {
    let shell = app.state::<Shell>();
    let (view, effect) = {
        let mut model = shell.model.lock().expect("the model lock");
        let effect = model.update(msg);
        // Told with the model still held, so that two messages at once
        // cannot tell it in the wrong order.
        let wanted = model.microphone();
        let mut microphone = shell.microphone.lock().expect("the microphone lock");
        if microphone.0 != wanted {
            let _ = microphone.1.send(wanted.clone());
            microphone.0 = wanted;
        }
        (model.view(), effect)
    };
    if let Some(effect) = effect {
        run(app, effect);
    }
    view
}

/// [`dispatch`] for messages that do not come from the webview, which then has
/// to be told.
fn publish(app: &AppHandle, msg: Msg) {
    let view = dispatch(app, msg);
    let _ = app.emit("view", view);
}

fn is_working(app: &AppHandle) -> bool {
    app.state::<Shell>().model.lock().expect("the model lock").is_working()
}

fn run(app: &AppHandle, effect: Effect) {
    match effect {
        Effect::Analyse { recording, script, kept, transcriber, correction } => {
            analyse(app.clone(), recording, script, kept.map(|k| *k), transcriber, correction)
        }
        Effect::Save(project) => {
            // Written here, before the click is answered: a save of a long
            // chapter takes a millisecond or two, and writing in order with
            // every read of the project is worth more than that.
            let recording = app.state::<Shell>().model.lock().expect("the model lock").recording().cloned();
            if let Some(recording) = recording
                && let Err(e) = reader::save_project(&recording, &project)
            {
                // From a thread, so the notice arrives as a view of its own
                // after the one this `dispatch` is about to return.
                let app = app.clone();
                std::thread::spawn(move || publish(&app, Msg::SaveFailed(e.to_string())));
            }
        }
        Effect::Play(playback) => play(app, playback),
        Effect::Stop => app.state::<Shell>().stop(),
        Effect::Export { project, level } => export(app.clone(), *project, level),
        Effect::Open(path) => {
            // From a thread: opening publishes views of its own, and this
            // runs inside a `dispatch` that has one to return first.
            let app = app.clone();
            std::thread::spawn(move || open(&app, path));
        }
        Effect::ListChapters => list_chapters(app.clone()),
        Effect::Forget(path) => {
            if let Err(e) = reader::forget(&reader::recents_file(), &path) {
                eprintln!("reader: {e}");
            }
        }
        Effect::SaveSettings(settings) => {
            if let Err(e) = reader::save_settings(&reader::settings_file(), &settings) {
                let app = app.clone();
                std::thread::spawn(move || publish(&app, Msg::Notice(format!("Could not save the settings: {e}"))));
            }
        }
        Effect::Download { spec, generation } => download(app.clone(), spec, generation),
        Effect::CancelDownload { spec, generation } => {
            let downloads = app.state::<Shell>().downloads.lock().expect("the downloads lock").clone();
            for job in downloads.iter().filter(|j| j.id == spec.id && j.generation == generation) {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
        Effect::RemoveModel(spec) => {
            let app = app.clone();
            std::thread::spawn(move || {
                if let Err(e) = models::remove(spec) {
                    publish(&app, Msg::Notice(format!("Could not remove {}: {e}", spec.name)));
                }
                publish(&app, Msg::ModelsInstalled(installed_models()));
            });
        }
        // From a thread: this runs inside a command, and a window built inside
        // a synchronous command deadlocks on Windows.
        Effect::OpenSettings => {
            let app = app.clone();
            std::thread::spawn(move || open_settings(&app));
        }
    }
}

/// The ids of the speech models whose files are all present. Sizes only, so
/// it is cheap enough to ask whenever a window comes forward.
fn installed_models() -> Vec<String> {
    TRANSCRIBERS.iter().filter(|t| transcriber::installed(t)).map(|t| t.id.to_string()).collect()
}

/// A download the shell is running, and the switch that stops it.
#[derive(Clone)]
struct Job {
    id: &'static str,
    generation: u64,
    cancel: Arc<AtomicBool>,
}

/// Takes a download off the list however its thread ends, a panic included,
/// so a later download of the same model is never left waiting for it.
struct Listed<'a> {
    shell: &'a Shell,
    generation: u64,
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        if let Ok(mut downloads) = self.shell.downloads.lock() {
            downloads.retain(|j| j.generation != self.generation);
        }
    }
}

/// Fetch a model on a thread of its own, reporting progress at most 20 times
/// a second, as the analysis does.
///
/// A download stopped and started again quickly can find the stopped one's
/// thread still finishing (curl is told at once, but a file may be mid-hash),
/// and two curls appending to one `.part` file would corrupt it. So the new
/// one is listed at once, where a Stop can reach it, and waits for any earlier
/// download of the same model to finish before it starts.
fn download(app: AppHandle, spec: &'static TranscriberSpec, generation: u64) {
    std::thread::spawn(move || {
        let shell = app.state::<Shell>();
        let cancel = Arc::new(AtomicBool::new(false));
        shell.downloads.lock().expect("the downloads lock").push(Job { id: spec.id, generation, cancel: cancel.clone() });
        let _listed = Listed { shell: &shell, generation };
        let earlier = || {
            shell
                .downloads
                .lock()
                .expect("the downloads lock")
                .iter()
                .any(|j| j.id == spec.id && j.generation < generation)
        };
        while earlier() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let last: Mutex<Option<Instant>> = Mutex::new(None);
        let progress = |done: u64, total: u64| {
            let mut last = last.lock().expect("the progress lock");
            if last.is_some_and(|at| at.elapsed() < REPAINT_INTERVAL) {
                return;
            }
            *last = Some(Instant::now());
            let fraction = done as f64 / total.max(1) as f64;
            publish(&app, Msg::DownloadProgress { id: spec.id.to_string(), generation, fraction });
        };
        let result = models::download(spec, &progress, &cancel).map_err(|e| e.to_string());
        // Reported whatever happened: the model knows which download it still
        // wants, and drops what any other says.
        publish(&app, Msg::Downloaded { id: spec.id.to_string(), generation, result });
        publish(&app, Msg::ModelsInstalled(installed_models()));
    });
}

/// The settings window: one of it, brought forward if it is open already.
/// It draws the same view as the main window, from the same model, so a
/// download started there shows in both.
fn open_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(SETTINGS) {
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }
    let builder = tauri::WebviewWindowBuilder::new(app, SETTINGS, tauri::WebviewUrl::App("index.html?window=settings".into()))
        .title("Settings")
        .inner_size(620.0, 380.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .background_color(tauri::window::Color(0xc3, 0xc3, 0xc3, 0xff));
    // The same frame as the main window's: the page draws the title strip.
    #[cfg(target_os = "macos")]
    let builder = builder.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
    let built = builder.build();
    match built {
        #[cfg(target_os = "macos")]
        Ok(window) => chrome::hide_system_buttons(&window),
        #[cfg(not(target_os = "macos"))]
        Ok(_) => {}
        Err(e) => publish(app, Msg::Notice(format!("Could not open the settings: {e}"))),
    }
}

const SETTINGS: &str = "settings";
const QUIT: &str = "quit";

/// Whether the app may close. Not with a recording that is not in its chapter
/// yet, which would be lost to it; that is said.
fn may_close(app: &AppHandle) -> bool {
    let holds = app.state::<Shell>().model.lock().expect("the model lock").holds_a_recording();
    if holds {
        publish(app, Msg::Notice("What was recorded is not in the chapter yet.".into()));
    }
    !holds
}

/// The platform's standard menus, with Settings… in the application menu
/// where every Mac app has it, on ⌘,.
fn menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem};
    let menu = Menu::default(app)?;
    let settings = MenuItem::with_id(app, SETTINGS, "Settings…", true, Some("CmdOrCtrl+,"))?;
    if let Some(MenuItemKind::Submenu(application)) = menu.items()?.first() {
        // After About and before Services, as AppKit lays it out.
        application.insert(&PredefinedMenuItem::separator(app)?, 1)?;
        application.insert(&settings, 2)?;
        // The system's own Quit ends the app without asking it, in the middle
        // of a recording too.
        #[cfg(target_os = "macos")]
        if let Some(MenuItemKind::Predefined(_)) = application.items()?.last() {
            application.remove_at(application.items()?.len() - 1)?;
            application.append(&MenuItem::with_id(app, QUIT, format!("Quit {}", app.package_info().name), true, Some("CmdOrCtrl+Q"))?)?;
        }
    }
    Ok(menu)
}

/// Open what was dropped or named, recordings before scripts: a recording
/// and its script can come together in any order, and opening a recording
/// sets aside the script of the chapter open before it.
fn open_all(app: &AppHandle, mut paths: Vec<PathBuf>) {
    paths.retain(|p| is_wav(p) || is_script(p) || is_reader_folder(p));
    paths.sort_by_key(|p| is_script(p));
    for path in paths {
        open(app, path);
    }
}

fn extension_is(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn is_wav(path: &Path) -> bool {
    extension_is(path, &["wav"])
}

/// A script can be dropped as well as pasted.
fn is_script(path: &Path) -> bool {
    extension_is(path, &["txt", "md", "markdown"])
}

/// A chapter's `.reader` folder, which opens as the recording it belongs to.
fn is_reader_folder(path: &Path) -> bool {
    extension_is(path, &["reader"]) && path.is_dir()
}

/// The chapters opened before, each summarised from its project. Read on a
/// thread: a project holds the whole analysis, and there may be dozens.
fn list_chapters(app: AppHandle) {
    std::thread::spawn(move || {
        let chapters = reader::load_recents(&reader::recents_file())
            .iter()
            .map(|recent| {
                let project = reader::load_project(&recent.recording).ok().flatten();
                // One that began as a script is its project, and is there when
                // that is.
                let exists = recent.recording.is_file() || project.as_ref().is_some_and(|p| p.parts.scripted);
                Chapter::new(recent, project.as_ref().filter(|_| exists), exists)
            })
            .collect();
        publish(&app, Msg::Chapters(chapters));
    });
}

/// A recording to open, with its project if it has one, or a script to use.
fn open(app: &AppHandle, path: PathBuf) {
    let path = if is_reader_folder(&path) {
        match reader::recording_for(&path) {
            Some(recording) => recording,
            None => {
                publish(app, Msg::Notice(format!("{} has no project in it.", path.display())));
                return;
            }
        }
    } else {
        path
    };
    if is_script(&path) {
        match std::fs::read_to_string(&path) {
            Ok(text) => publish(app, Msg::SetScript(text)),
            Err(e) => publish(app, Msg::Notice(format!("Could not read {}: {e}", path.display()))),
        }
        return;
    }
    if !is_wav(&path) || is_working(app) {
        publish(app, Msg::DragOver(false));
        return;
    }
    // A project that cannot be read is said out loud, and the recording
    // opens as new; analysing it again moves the old file aside before it
    // writes a fresh one.
    let (project, unreadable) = match reader::load_project(&path) {
        Ok(project) => (project.map(Box::new), None),
        // Without a recording there is nothing for it to open as.
        Err(e) if !path.is_file() => {
            publish(app, Msg::Notice(format!("{} could not be opened: {e}", reader::project_dir(&path).display())));
            return;
        }
        Err(e) => (None, Some(e)),
    };
    *app.state::<Shell>().audio.lock().expect("the audio lock") = None;
    *app.state::<Shell>().inputs.lock().expect("the inputs lock") = None;
    app.state::<Shell>().stop();
    // A project from another version of the analysis opens as its script.
    let (project, stale_script) = match project {
        Some(p) if !p.is_current() => (None, Some(p.script)),
        other => (other, None),
    };
    let parts = project.as_ref().map(|p| p.parts.clone()).unwrap_or_default();
    let was_silent = project.as_ref().is_some_and(|p| !p.analysis.silent.is_empty());
    publish(app, Msg::Opened { recording: path.clone(), project });
    remember(&path);
    if let Some(script) = stale_script {
        publish(app, Msg::SetScript(script));
    }
    if let Some(e) = unreadable {
        publish(app, Msg::Notice(format!("The saved project could not be read ({e}), so this opens as a new chapter.")));
    }
    publish(app, Msg::ModelsInstalled(installed_models()));

    // The audio is read off the main thread: an hour takes a few seconds.
    let app = app.clone();
    std::thread::spawn(move || match ChapterAudio::read(&path, &parts) {
        Ok(audio) => {
            let missing: Vec<&str> = audio.missing().map(|(file, ..)| file).collect();
            let notice = if !missing.is_empty() {
                Some(format!("{} could not be read. What was read in it is silent.", missing.join(", ")))
            } else {
                was_silent.then(|| "A recording that was missing can be read now. Check the reading again to put it back in.".into())
            };
            hold(&app, path.clone(), audio);
            if let Some(notice) = notice {
                publish(&app, Msg::Notice(notice));
            }
            get_ready(&app, &path);
        }
        // A take that is gone is not played as silence: the chapter stays
        // quiet until it is put back, or taken off the list of edits.
        Err(e) => publish(&app, Msg::Notice(format!("This chapter cannot be played: {e}"))),
    });
}

/// Put a chapter at the top of the list.
fn remember(path: &Path) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    if let Err(e) = reader::remember(&reader::recents_file(), path, now) {
        eprintln!("reader: {e}");
    }
}

/// Work out the open project's analysis inputs from what is cached beside
/// it, so the first correction to its retakes is as quick as the rest. Only
/// from the caches: a project whose caches are gone gets its models run when
/// a correction asks for them, with the progress shown, not unasked here.
fn get_ready(app: &AppHandle, path: &Path) {
    let Some(audio) = audio(app) else { return };
    let wanted = {
        let shell = app.state::<Shell>();
        let model = shell.model.lock().expect("the model lock");
        model
            .project()
            .filter(|_| model.recording().map(PathBuf::as_path) == Some(path))
            .map(|p| (p.script.clone(), transcriber::transcriber(&p.model).unwrap_or(&WAV2VEC2_READING)))
    };
    let Some((script, spec)) = wanted else { return };
    if inputs_for(app, path, &script, spec.id).is_some() {
        return;
    }
    match reader::prepare(path, &audio, &script, spec, &|_, _| {}, false) {
        Ok(Some(inputs)) => keep_inputs(app, inputs, false),
        Ok(None) => {}
        Err(e) => eprintln!("reader: {e}"),
    }
}

/// The kept inputs, if an analysis of `script` in `recording` with `model`
/// starts from them, whatever takes it has.
fn inputs_for(app: &AppHandle, recording: &Path, script: &str, model: &str) -> Option<Arc<reader::Inputs>> {
    app.state::<Shell>()
        .inputs
        .lock()
        .expect("the inputs lock")
        .as_ref()
        .filter(|i| i.reads(recording, script, model))
        .cloned()
}

/// Keep inputs, unless another recording was opened while they were worked
/// out. An analysis's inputs are always the newest. Those got ready after
/// opening are not, when an analysis finished first (the script was checked
/// again meanwhile): then they only fill a gap.
fn keep_inputs(app: &AppHandle, inputs: reader::Inputs, from_analysis: bool) {
    let shell = app.state::<Shell>();
    let open = shell.model.lock().expect("the model lock").recording() == Some(&inputs.recording);
    let mut kept = shell.inputs.lock().expect("the inputs lock");
    let newer = kept.as_ref().is_some_and(|k| k.recording == inputs.recording);
    if open && (from_analysis || !newer) {
        *kept = Some(Arc::new(inputs));
    }
}

/// Keep the recording for playback and draw its waveform, unless another one
/// was opened while it was being read.
fn hold(app: &AppHandle, path: PathBuf, audio: ChapterAudio) {
    let current = app.state::<Shell>().model.lock().expect("the model lock").recording().cloned();
    if current.as_deref() != Some(path.as_path()) {
        return;
    }
    let envelope = envelope(&audio.audio);
    let wave = Arc::new(wave(&audio.audio));
    *app.state::<Shell>().audio.lock().expect("the audio lock") = Some(Open { path, audio: Arc::new(audio), wave });
    publish(app, Msg::Envelope(envelope));
}

/// The peak of every [`ENVELOPE_SEC`] across all channels: enough to draw an
/// hour as a waveform at any zoom the editor offers, at 360 000 numbers.
fn envelope(audio: &Audio) -> Vec<f32> {
    let channels = audio.signal.channels();
    let step = ((f64::from(audio.signal.sample_rate()) * ENVELOPE_SEC).round() as usize).max(1);
    let len = channels.first().map_or(0, Vec::len);
    (0..len.div_ceil(step))
        .map(|k| {
            let range = k * step..((k + 1) * step).min(len);
            channels
                .iter()
                .flat_map(|c| c[range.clone()].iter())
                .fold(0.0f32, |peak, s| peak.max(s.abs()))
        })
        .collect()
}

/// Seconds of audio per peak of the waveform the webview draws. The
/// envelope the model reads is ten times coarser, which is plenty to find
/// pauses in but drew a word at the closest zoom as a row of boxes.
const WAVE_SEC: f64 = 0.001;
/// The quietest level the waveform tells apart from silence.
const WAVE_FLOOR_DB: f32 = -96.0;

/// The peak of every [`WAVE_SEC`] across all channels, each a byte on a
/// decibel scale from [`WAVE_FLOOR_DB`] (0, and silence) to the
/// recording's loudest peak (255). In decibels, not as a fraction of the
/// peak, so a breath twenty or forty decibels down still has a shape when
/// the waveform is drawn on a logarithmic scale; as a fraction it would be
/// a byte or two, or nothing. An hour is 3.6 MB, fetched once.
fn wave(audio: &Audio) -> Vec<u8> {
    let channels = audio.signal.channels();
    let step = ((f64::from(audio.signal.sample_rate()) * WAVE_SEC).round() as usize).max(1);
    let len = channels.first().map_or(0, Vec::len);
    let peaks: Vec<f32> = (0..len.div_ceil(step))
        .map(|k| {
            let range = k * step..((k + 1) * step).min(len);
            channels.iter().flat_map(|c| c[range.clone()].iter()).fold(0.0f32, |peak, s| peak.max(s.abs()))
        })
        .collect();
    decibel_bytes(&peaks)
}

fn decibel_bytes(peaks: &[f32]) -> Vec<u8> {
    let loudest = peaks.iter().copied().fold(0.0f32, f32::max);
    if loudest <= 0.0 {
        return vec![0; peaks.len()];
    }
    peaks
        .iter()
        .map(|&x| {
            let db = 20.0 * (x / loudest).max(1e-9).log10();
            ((db - WAVE_FLOOR_DB) / -WAVE_FLOOR_DB * 255.0).round().clamp(0.0, 255.0) as u8
        })
        .collect()
}

/// Put what was recorded in the app, and an analysis needs, in the chapter's
/// audio, if that is held.
///
/// Takes that are no longer in the chapter are left where they are: until the
/// analysis is done the window still plays the edit they are in. Their place
/// on the timeline may be given to a later take, which then replaces them.
fn hold_parts(app: &AppHandle, recording: &Path, parts: &Parts) -> Result<Option<Arc<ChapterAudio>>, String> {
    let (audio, wave, envelope) = {
        let shell = app.state::<Shell>();
        let mut held = shell.audio.lock().expect("the audio lock");
        let Some(open) = held.as_mut().filter(|o| o.path == recording) else { return Ok(None) };
        if open.audio.holds(parts) {
            return Ok(Some(open.audio.clone()));
        }
        // In place, unless a play is being rendered from it this moment.
        Arc::make_mut(&mut open.audio).set_parts(recording, parts).map_err(|e| e.to_string())?;
        (open.audio.clone(), wave(&open.audio.audio), envelope(&open.audio.audio))
    };
    if let Some(open) = app.state::<Shell>().audio.lock().expect("the audio lock").as_mut().filter(|o| o.path == recording) {
        open.wave = Arc::new(wave);
    }
    publish(app, Msg::Envelope(envelope));
    Ok(Some(audio))
}

/// Make the audio that of the project there now is. An analysis that failed,
/// or whose session had nothing of the script in it, left the project as it
/// was, and its audio with the session in it and every take moved.
fn settle(app: &AppHandle, recording: &Path) {
    let parts = {
        let shell = app.state::<Shell>();
        let model = shell.model.lock().expect("the model lock");
        model.project().filter(|_| model.recording().map(PathBuf::as_path) == Some(recording)).map(|p| p.parts.clone())
    };
    if let Some(Err(e)) = parts.map(|parts| hold_parts(app, recording, &parts)) {
        eprintln!("reader: {e}");
    }
}

/// What was just recorded, as the model is to have it: where in it somebody is
/// reading, and what makes it as loud as the chapter, which is nothing when
/// that cannot be told.
fn heard_in(app: &AppHandle, file: &str) -> Option<((f64, f64), Matched)> {
    let shell = app.state::<Shell>();
    let (reading, recording, own) = {
        let model = shell.model.lock().expect("the model lock");
        let project = model.project()?;
        let reading = match model.wanted()? {
            Wanted::Again { from, to, .. } => takes::Reading::of(&project.analysis, (*from, *to)),
            Wanted::On { .. } => takes::Reading::before(&project.analysis),
        };
        (reading, model.recording().cloned()?, Parts { recordings: Vec::new(), ..project.parts.clone() })
    };
    let recorded = reader::read_recording(&takes::takes_dir(&recording).join(file)).ok()?.signal;
    let held = shell.audio.lock().expect("the audio lock").as_ref().filter(|o| o.path == recording).map(|o| o.audio.clone());
    // A chapter only just opened is still being read, and what is chosen here
    // is kept: better a moment later than without it.
    let chapter = held.or_else(|| ChapterAudio::read(&recording, &own).ok().map(Arc::new));
    let level = chapter.map_or_else(Matched::default, |chapter| takes::matched(&chapter, &reading, &recorded));
    Some((takes::spoken(&recorded), level))
}

fn audio(app: &AppHandle) -> Option<Arc<ChapterAudio>> {
    app.state::<Shell>().audio.lock().expect("the audio lock").as_ref().map(|o| o.audio.clone())
}

fn analyse(
    app: AppHandle,
    recording: PathBuf,
    script: String,
    kept: Option<Kept>,
    transcriber: &'static TranscriberSpec,
    correction: bool,
) {
    std::thread::spawn(move || {
        let last: Mutex<Option<Instant>> = Mutex::new(None);
        let progress = |phase: Phase, fraction: f64| {
            {
                let mut last = last.lock().expect("the progress lock");
                // Phase changes always show; within a phase, at most 20 Hz.
                if fraction > 0.0 && fraction < 1.0 && last.is_some_and(|at| at.elapsed() < REPAINT_INTERVAL) {
                    return;
                }
                *last = Some(Instant::now());
            }
            publish(&app, Msg::Progress { phase, fraction });
        };
        // A correction to the retakes changes only the decisions, so it
        // starts from the kept inputs when there are any. A fresh check of
        // the script reads everything again: the caches may have been
        // replaced, and the time is lost in the listening anyway.
        let inputs = if correction { inputs_for(&app, &recording, &script, transcriber.id) } else { None };
        let run = || -> Result<(reader::Project, Option<ChapterAudio>), String> {
            if let (Some(inputs), Some(kept)) = (&inputs, &kept) {
                if inputs.parts == kept.parts {
                    return Ok((reader::analyse_inputs(inputs, kept.decisions.clone()).map_err(|e| e.to_string())?, None));
                }
                // Only what was recorded in the app changed: only what is new
                // is listened to.
                if let Some(audio) = hold_parts(&app, &recording, &kept.parts)?
                    && let Some(inputs) = inputs
                        .with_parts(&audio, &kept.parts, transcriber, &progress, true)
                        .map_err(|e| e.to_string())?
                {
                    let project = reader::analyse_inputs(&inputs, kept.decisions.clone()).map_err(|e| e.to_string())?;
                    keep_inputs(&app, inputs, true);
                    return Ok((project, None));
                }
            }
            let (project, audio, inputs) = reader::analyse_recording(&recording, &script, kept.clone(), transcriber, &progress)
                .map_err(|e| e.to_string())?;
            keep_inputs(&app, inputs, true);
            Ok((project, Some(audio)))
        };
        // A panic must still end the run, or the window would show it
        // working for good and refuse every file after it.
        let result = std::panic::catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|panic| Err(panic_message(panic.as_ref())));
        match result {
            Ok((project, audio)) => {
                // Always what was analysed: the file may have been replaced
                // since the chapter was opened.
                if let Some(audio) = audio {
                    hold(&app, recording.clone(), audio);
                }
                // One that began as a script was not opened, and is a chapter
                // from now on.
                if !correction {
                    remember(&recording);
                }
                publish(&app, Msg::Analysed(Ok(Box::new(project))));
            }
            Err(message) => publish(&app, Msg::Analysed(Err(message))),
        }
        settle(&app, &recording);
    });
}

/// Render what to play and hand it to the player. The rendering runs on a
/// thread of its own: playing from early in a long chapter renders the rest
/// of it, which is too slow to do inside the call that answered the click.
fn play(app: &AppHandle, playback: Playback) {
    let Some(audio) = audio(app) else {
        return;
    };
    let ticket = {
        let shell = app.state::<Shell>();
        let mut asked = shell.asked.lock().expect("the play lock");
        *asked += 1;
        *asked
    };
    let app = app.clone();
    std::thread::spawn(move || {
        let rate = audio.audio.signal.sample_rate();
        let channels = audio.audio.signal.channels();
        let (samples, spans) = match playback {
            Playback::Range { start, end } => (
                render::excerpt(channels, rate, start, end),
                // A range that starts at or past the end of the recording is
                // empty, never negative: the playhead clamps to its length.
                vec![Span { at: 0.0, source: start, length: (end - start).max(0.0), fill: false }],
            ),
            Playback::Pieces(pieces) => {
                let (samples, placed) = render::render_placed(channels, rate, audio.own(), &pieces);
                // Room tone plays where its pause was added, not where the
                // tone came from.
                let spans = placed
                    .iter()
                    .map(|p| Span { at: p.at, source: p.fill.unwrap_or(p.start), length: p.length, fill: p.fill.is_some() })
                    .collect();
                (samples, spans)
            }
        };
        let clip = Clip { channels: samples, sample_rate: rate };
        let shell = app.state::<Shell>();
        let asked = shell.asked.lock().expect("the play lock");
        if *asked == ticket {
            let _ = shell.player.send(Sound::Play { clip, spans });
        }
    });
}

/// A position in what is playing, as a time in the recording and the
/// seconds into an added pause there (zero outside one). The webview draws
/// the pair on whichever timeline it shows: the edit has room for the pause,
/// the recording does not.
fn source_time(spans: &[Span], position: f64) -> Option<(f64, f64)> {
    let span = spans.iter().rev().find(|s| s.at <= position).or(spans.first())?;
    let into = (position - span.at).clamp(0.0, span.length);
    Some(if span.fill { (span.source, into) } else { (span.source + into, 0.0) })
}

/// The audio thread. It owns the player because the device stream is not
/// `Send` on every platform, and it is the one place that knows when
/// playback ran off the end.
fn audio_thread(app: AppHandle, commands: mpsc::Receiver<Sound>) {
    let mut playing: Option<(Player, Vec<Span>)> = None;
    let stop = |app: &AppHandle, playing: &mut Option<(Player, Vec<Span>)>| {
        if playing.take().is_some() {
            let _ = app.emit("playhead", None::<(f64, f64)>);
            publish(app, Msg::Playing(false));
        }
    };
    loop {
        match commands.recv_timeout(REPAINT_INTERVAL) {
            Ok(Sound::Play { clip, spans }) => {
                playing = None;
                match Player::new(vec![clip]) {
                    Ok(player) => {
                        // Play runs to the end and stops: a player loops by
                        // default, for the listening test, and left looping
                        // here the edit would start over with the button
                        // still showing Playing.
                        player.set_looping(false);
                        player.play();
                        playing = Some((player, spans));
                        publish(&app, Msg::Playing(true));
                    }
                    Err(e) => {
                        eprintln!("audio: {e}");
                        publish(&app, Msg::Playing(false));
                    }
                }
            }
            Ok(Sound::Stop) => stop(&app, &mut playing),
            Err(RecvTimeoutError::Timeout) => {
                let ended = playing.as_ref().is_some_and(|(p, _)| p.finished() || !p.is_playing());
                if ended {
                    stop(&app, &mut playing);
                } else if let Some((player, spans)) = &playing {
                    let _ = app.emit("playhead", source_time(spans, player.position_secs()));
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn export(app: AppHandle, project: leveller_io::reader::Project, level: bool) {
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(AssertUnwindSafe(|| write_outputs(&app, &project, level)))
            .unwrap_or_else(|panic| Err(panic_message(panic.as_ref())));
        publish(&app, Msg::Exported(result));
    });
}

/// `<name>_edited.wav`, and if asked, that run through the leveller's default
/// chain as `<name>_edited_processed.wav`: the edit first, because the
/// leveller's loudness and dynamics decisions should be made on the audio
/// that ships, not on retakes that are cut away.
fn write_outputs(
    app: &AppHandle,
    project: &leveller_io::reader::Project,
    level: bool,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let recording = app
        .state::<Shell>()
        .model
        .lock()
        .expect("the model lock")
        .recording()
        .cloned()
        .ok_or("no recording is open")?;
    let audio = match audio(app).filter(|a| a.holds(&project.parts)) {
        Some(audio) => audio,
        None => Arc::new(ChapterAudio::read(&recording, &project.parts).map_err(|e| e.to_string())?),
    };
    // Silence in the middle of a chapter is not something to find out from a
    // listener.
    if let Some(file) = audio.missing_from(&project.decisions.pieces(&project.analysis)) {
        return Err(format!("{file} could not be read. Check the reading again, and record what was in it."));
    }
    let edited = reader::write_edit(&recording, &audio.audio, project).map_err(|e| e.to_string())?;
    if !level {
        return Ok((edited, None));
    }
    let chain = build_chain(&ChainOptions::default()).map_err(|e| e.to_string())?;
    let registry = leveller_model::registry();
    let result = leveller_io::process_file(&edited, &chain, &registry, |_| {}).map_err(|e| e.to_string())?;
    Ok((edited, Some(result.output_path)))
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    let detail = panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned());
    match detail {
        Some(detail) => format!("the run stopped unexpectedly: {detail}"),
        None => "the run stopped unexpectedly".to_string(),
    }
}

#[tauri::command]
fn view(app: AppHandle) -> View {
    app.state::<Shell>().model.lock().expect("the model lock").view()
}

#[tauri::command]
fn send(app: AppHandle, input: Input) -> View {
    dispatch(&app, input.into())
}

/// The open panel, for a recording or a script. Async, so it runs off the
/// main thread, which the blocking panel needs to stay free.
#[tauri::command]
async fn choose_file(app: AppHandle, script: bool) -> View {
    let dialog = app.dialog().file();
    let dialog = if script {
        dialog.set_title("Choose the script").add_filter("Text", &["txt", "md", "markdown"])
    } else {
        dialog.set_title("Choose the recording").add_filter("WAV audio", &["wav", "WAV"])
    };
    if let Some(path) = dialog.blocking_pick_file().and_then(|file| file.into_path().ok()) {
        open(&app, path);
    }
    view(app)
}

/// The save panel, for where a chapter that begins as a script is to be, and
/// the chapter begun there. What is saved is its `.reader` folder; the name
/// without it is what its edit will be called.
#[tauri::command]
async fn begin_chapter(app: AppHandle) -> View {
    let name = {
        let shell = app.state::<Shell>();
        let model = shell.model.lock().expect("the model lock");
        chapter_name(model.script())
    };
    let dialog = app.dialog().file().set_title("Record a new chapter").set_file_name(format!("{name}.reader")).add_filter("Chapter", &["reader"]);
    if let Some(path) = dialog.blocking_save_file().and_then(|file| file.into_path().ok()) {
        begin(&app, &path);
    }
    view(app)
}

/// Begin a chapter from the script in the window.
fn begin(app: &AppHandle, path: &Path) {
    if is_working(app) {
        return;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = name.strip_suffix(".reader").unwrap_or(&name);
    let recording = path.with_file_name(format!("{name}.wav"));
    // The panel asks about the folder, but what it would replace is a chapter
    // somebody recorded, and one opened from a recording has that beside it.
    if recording.exists() || reader::project_dir(&recording).exists() {
        publish(app, Msg::Notice(format!("There is a chapter called “{name}” there already. Choose another name.")));
        return;
    }
    let shell = app.state::<Shell>();
    shell.stop();
    *shell.audio.lock().expect("the audio lock") = None;
    *shell.inputs.lock().expect("the inputs lock") = None;
    publish(app, Msg::Begin(recording));
}

/// A name for a chapter with this script: its heading, when it has one.
fn chapter_name(script: &str) -> String {
    let heading = script.lines().map(|line| line.trim().trim_start_matches('#').trim()).find(|line| !line.is_empty());
    let name: String = heading.unwrap_or_default().chars().filter(|c| !matches!(c, '/' | ':' | '\\') && !c.is_control()).collect();
    let name = name.trim_matches(|c: char| c == '.' || c.is_whitespace());
    // Longer, it is the first line of the chapter and not its name.
    if name.is_empty() || name.chars().count() > 50 { "Chapter".into() } else { name.into() }
}

/// What is not drawn on every repaint: the script as it was read, and what
/// to record again. Asked for when the export panel opens.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Notes {
    revised_script: Option<String>,
    punch_list: Vec<PunchItem>,
}

#[tauri::command]
fn notes(app: AppHandle) -> Notes {
    let shell = app.state::<Shell>();
    let model = shell.model.lock().expect("the model lock");
    Notes {
        revised_script: model.revised_script(),
        punch_list: model.punch_list(),
    }
}

/// The recording's waveform (see [`wave`]): the webview draws it at any
/// zoom, and asks once per recording rather than receiving it with every
/// view. As raw bytes rather than JSON numbers, which would be several times
/// the size.
#[tauri::command]
fn envelope_bytes(app: AppHandle) -> tauri::ipc::Response {
    let wave = app.state::<Shell>().audio.lock().expect("the audio lock").as_ref().map(|o| o.wave.clone());
    tauri::ipc::Response::new(wave.map(|w| w.to_vec()).unwrap_or_default())
}

/// The edit as a comp edge being dragged would leave it, made on a copy:
/// nothing is decided until the edge is let go.
#[tauri::command]
fn preview(app: AppHandle, input: Input) -> Option<leveller_reader_ui::Preview> {
    app.state::<Shell>().model.lock().expect("the model lock").preview(input.into())
}

/// Show a written file in Finder.
#[tauri::command]
fn reveal(path: String) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg("-R").arg(&path).spawn();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
}

fn main() {
    let (player, commands) = mpsc::channel();
    let (microphone, microphone_commands) = mpsc::channel();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Shell {
            model: Mutex::new(Model::new()),
            audio: Mutex::new(None),
            inputs: Mutex::new(None),
            player,
            microphone: Mutex::new((Microphone::Off, microphone)),
            downloads: Mutex::new(Vec::new()),
            asked: Mutex::new(0),
        })
        .invoke_handler(tauri::generate_handler![view, send, choose_file, begin_chapter, notes, reveal, envelope_bytes, preview])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            if let Some(window) = app.get_webview_window("main") {
                chrome::hide_system_buttons(&window);
            }
            app.set_menu(menu(app.handle())?)?;
            let handle = app.handle().clone();
            std::thread::spawn(move || audio_thread(handle, commands));
            let handle = app.handle().clone();
            std::thread::spawn(move || microphone::thread(handle, microphone_commands));
            publish(app.handle(), Msg::Settings(reader::load_settings(&reader::settings_file())));
            publish(app.handle(), Msg::ModelsInstalled(installed_models()));
            publish(app.handle(), Msg::ShowChapters);
            // A file named on the command line, which is also how Windows and
            // Linux hand over a file opened from the file manager.
            open_all(app.handle(), std::env::args_os().skip(1).map(PathBuf::from).collect());
            Ok(())
        })
        .on_menu_event(|app, event| {
            if event.id() == SETTINGS {
                open_settings(app);
            } else if event.id() == QUIT && may_close(app) {
                app.exit(0);
            }
        })
        .on_window_event(|window, event| {
            let app = window.app_handle();
            if window.label() == SETTINGS {
                // Downloads are what it is for; a file dropped on it, or its
                // focus, says nothing about the chapter.
                if let WindowEvent::Focused(true) = event {
                    publish(app, Msg::ModelsInstalled(installed_models()));
                }
                return;
            }
            match event {
                // The settings belong to the main window: closing that ends
                // the app, as it did when it was the only window.
                WindowEvent::Destroyed => {
                    if let Some(settings) = app.get_webview_window(SETTINGS) {
                        let _ = settings.close();
                    }
                }
                WindowEvent::DragDrop(DragDropEvent::Enter { paths, .. }) => {
                    let useful = paths.iter().any(|p| is_wav(p) || is_script(p) || is_reader_folder(p));
                    publish(app, Msg::DragOver(useful && !is_working(app)));
                }
                WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
                    publish(app, Msg::DragOver(false));
                    open_all(app, paths.clone());
                }
                WindowEvent::DragDrop(DragDropEvent::Leave) => publish(app, Msg::DragOver(false)),
                WindowEvent::CloseRequested { api, .. } => {
                    if !may_close(app) {
                        api.prevent_close();
                    }
                }
                WindowEvent::Focused(active) => {
                    publish(app, Msg::WindowActive(*active));
                    // Cheap, and weights may have been fetched from a
                    // terminal while the window waited.
                    if *active {
                        publish(app, Msg::ModelsInstalled(installed_models()));
                    }
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .expect("building the app");

    app.run(on_run_event);
}

/// Finder's Open With, and a file dropped on the Dock icon.
#[cfg(target_os = "macos")]
fn on_run_event(app: &AppHandle, event: RunEvent) {
    if let RunEvent::Opened { urls } = event {
        for path in urls.iter().filter_map(|url| url.to_file_path().ok()) {
            open(app, path);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn on_run_event(_app: &AppHandle, _event: RunEvent) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recordings_and_scripts_are_told_apart() {
        assert!(is_wav(Path::new("/tmp/chapter.WAV")));
        assert!(is_script(Path::new("/tmp/chapter.md")));
        assert!(!is_wav(Path::new("/tmp/chapter.txt")));
        assert!(!is_script(Path::new("/tmp/chapter")));
    }

    #[test]
    fn a_chapter_is_called_what_its_script_is() {
        assert_eq!(chapter_name("\n# Chapter 3: The Lodger\n\nIt was late."), "Chapter 3 The Lodger");
        assert_eq!(chapter_name("I.\n\nIt was late."), "I");
        assert_eq!(chapter_name("It was late, and the old cat sat down by the fire, as it did every night."), "Chapter");
        assert_eq!(chapter_name("  \n"), "Chapter");
    }

    #[test]
    fn the_waveform_is_sent_as_decibels_below_its_peak() {
        // The peak, 24 dB down (a quarter of the range), and silence.
        assert_eq!(decibel_bytes(&[0.5, 0.5 * 10f32.powf(-24.0 / 20.0), 0.0]), [255, 191, 0]);
        assert_eq!(decibel_bytes(&[0.0, 0.0]), [0, 0]);
    }

    #[test]
    fn the_playhead_follows_an_edit_back_to_the_recording() {
        let span = |at, source, length, fill| Span { at, source, length, fill };
        let spans = [span(0.0, 10.0, 2.0, false), span(1.75, 30.0, 1.0, false)];
        assert_eq!(source_time(&spans, 0.5), Some((10.5, 0.0)));
        assert_eq!(source_time(&spans, 2.0), Some((30.25, 0.0)));
        assert_eq!(source_time(&spans, 99.0), Some((31.0, 0.0)), "held at the end");
        assert_eq!(source_time(&[], 1.0), None);
        let empty = [span(0.0, 40.0, 0.0, false)];
        assert_eq!(source_time(&empty, 0.1), Some((40.0, 0.0)), "a range past the end is empty, not a panic");
        let paused = [span(0.0, 10.0, 1.0, false), span(1.0, 11.0, 2.0, true), span(3.0, 11.0, 1.0, false)];
        assert_eq!(source_time(&paused, 2.5), Some((11.0, 1.5)), "counted into the added pause");
        assert_eq!(source_time(&paused, 3.5), Some((11.5, 0.0)));
    }
}
