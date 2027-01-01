//! What the Script Reader app *is*, with no window in sight.
//!
//! The same shape as `leveller-ui`: state, the messages that change it, and
//! the effects that fall out, which the shell runs (an analysis on a worker
//! thread, a save, something to play). The frontend draws the [`View`] and
//! sends [`Input`]s back; everything that decides what an input means — which
//! suggestion comes next, whether a pass read the words being taken from it,
//! where in the recording a stretch of the edit came from — is here, where it
//! is tested.
//!
//! The editor works on the edit, not on the recording. Retakes are comped
//! from the start, so what plays and what the timeline draws is the chapter
//! as it would be exported; the recording as it was is one switch away
//! ([`Hear::Original`]). Times that cross the boundary are in the axis the
//! person is looking at, and the model maps them back to the recording.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use leveller_io::reader::{Kept, PauseSettings, Phase, Project, Recent, Settings, Waveform, takes_moved};
use leveller_io::takes::{Matched, Parts, Recorded, Session};
use leveller_model::transcriber::{TranscriberSpec, WAV2VEC2_READING, transcriber};
use leveller_reader::analysis::{Class, Kind, Overrides, RetakeGroup, Said};
use leveller_reader::edit::{self, Decisions, EditMap, GroupStatus, Pause, Piece, Resolution, Side};
use leveller_reader::script::ScriptDoc;
use serde::Serialize;

mod view;
pub use view::{Input, Preview, View};

/// The open divergences like `id`, itself among them: the same kind, and the
/// same words in the script and heard once case and punctuation are set
/// aside. Only open ones, so a decision made by hand is never overwritten,
/// and only live ones (not in a take the comp drops), so the count shown is
/// the count the person can see.
pub(crate) fn alike(p: &Project, doc: &ScriptDoc, id: &str) -> Vec<String> {
    let a = &p.analysis;
    let Some(x) = a.divergences.iter().find(|x| x.id == id) else {
        return Vec::new();
    };
    let want = alike_key(doc, x);
    let owners = p.decisions.owners(a, doc.words.len());
    a.divergences
        .iter()
        .filter(|y| {
            y.id == x.id
                || (p.decisions.resolution(&y.id) == Resolution::Open
                    && p.decisions.live(a, y, &owners)
                    && alike_key(doc, y) == want)
        })
        .map(|y| y.id.clone())
        .collect()
}

/// What makes two divergences alike: the kind, and the words in the script
/// and heard, plain.
pub(crate) fn alike_key(doc: &ScriptDoc, x: &leveller_reader::analysis::Divergence) -> (Kind, String, String) {
    (x.kind, plain(&doc.excerpt(x.from, x.to)), plain(&x.heard))
}

/// What the transcript heard over `start..end` of the recording, every take
/// and every added word, in the order they were said: the words a
/// correction of that stretch replaces. A word read as written is given as
/// the script writes it, so the person corrects their own text, not the
/// model's spelling of it.
pub(crate) fn heard_between(p: &Project, doc: &ScriptDoc, start: f64, end: f64) -> String {
    // Chosen as the correction will choose them, so what the field shows
    // is exactly what pressing Correct replaces.
    let stretch = Said { start, end, text: String::new() };
    let mut words: Vec<(f64, String)> = Vec::new();
    for pass in &p.analysis.passes {
        for r in &pass.words {
            let a = r.heard_span.0;
            if stretch.covers(a) {
                let text = r.heard.clone().unwrap_or_else(|| {
                    // Typed on its own, a word may not say what it says in
                    // the script ("No." before a number); then it is given
                    // as it is read.
                    let word = &doc.words[r.word];
                    let typed = as_typed(&word.raw);
                    match Said::words(&typed) {
                        Ok(spoken) if spoken == word.spoken || word.spoken.is_empty() => typed,
                        _ => word.spoken.join(" "),
                    }
                });
                if !text.is_empty() {
                    words.push((a, text));
                }
            }
        }
        for ins in &pass.inserted {
            let texts: Vec<&str> = ins.text.split_whitespace().collect();
            for (k, text) in texts.iter().enumerate() {
                let a = ins.starts.get(k).copied().unwrap_or(ins.start);
                if stretch.covers(a) {
                    words.push((a, (*text).to_string()));
                }
            }
        }
    }
    words.sort_by(|x, y| x.0.total_cmp(&y.0));
    words.into_iter().map(|w| w.1).collect::<Vec<_>>().join(" ")
}

/// A script word as a person would type it: its quotation marks and phrase
/// punctuation off, its capital and any full stop kept, because those are
/// what make "Mrs" and "Dr." read as titles.
fn as_typed(raw: &str) -> String {
    // Only what is never read aloud: "£5", "50%" and "&" keep their symbols.
    raw.trim_start_matches(['"', '“', '”', '‘', '(', '[', '—', '–'])
        .trim_end_matches(['"', '“', '”', ')', ']', ',', ';', ':', '!', '?', '—', '–'])
        .to_string()
}

fn plain(text: &str) -> String {
    text.split_whitespace()
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric() || *c == '\'')
                .flat_map(char::to_lowercase)
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The chapters opened before, and a way to start a new one.
    Chapters,
    /// Paste a script, choose a recording.
    Setup,
    /// The script, the edit, and what the analysis suggests.
    Editor,
}

/// Which timeline the editor shows and plays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Hear {
    /// The chapter as it would be exported.
    #[default]
    Edit,
    /// The recording as it was, with what the edit removes marked on it.
    Original,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Working { phase: Phase, fraction: f64 },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExportStatus {
    Idle,
    Working,
    Done { edited: PathBuf, processed: Option<PathBuf> },
    Failed(String),
}

/// What to play.
#[derive(Clone, Debug, PartialEq)]
pub enum Playback {
    /// A stretch of the recording as it is.
    Range { start: f64, end: f64 },
    /// Pieces of the recording, cut and joined as the edit would.
    Pieces(Vec<Piece>),
}

/// A correction of what was said, being written.
#[derive(Clone, Debug, PartialEq)]
pub struct SaidDraft {
    /// Seconds of the recording.
    pub start: f64,
    pub end: f64,
    pub heard: String,
}

/// What is to be read into the microphone.
#[derive(Clone, Debug, PartialEq)]
pub enum Wanted {
    /// Script words `from..to` again, as a take.
    Again {
        from: usize,
        to: usize,
        /// The suggestion they were asked for from, when they were.
        issue: Option<String>,
    },
    /// The script from word `from` on, for as long as the person reads: a
    /// session, which the chapter goes on with.
    On { from: usize },
}

/// A recording being made, from the sheet's opening to its file.
#[derive(Clone, Debug, PartialEq)]
pub struct TakeDraft {
    pub wanted: Wanted,
    pub stage: TakeStage,
    /// The microphone's name, once it is open.
    pub microphone: Option<String>,
    /// Why nothing can be recorded, or that nothing is heard.
    pub problem: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeStage {
    /// The microphone is listened to, for the meter, and nothing is kept.
    Waiting,
    Recording,
    /// Stopped, and being written.
    Finishing,
    /// It could not be written, or not be put in the chapter once it was.
    /// That can be tried again, and minutes of reading are not to be done
    /// again for want of it.
    Unplaced,
}

/// What the shell's microphone should be doing. A state rather than an
/// effect, so that whatever closes the sheet closes the microphone: one left
/// open is an orange light the person cannot explain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Microphone {
    #[default]
    Off,
    Listening,
    /// Write a take for this chapter.
    Recording(PathBuf),
    /// Finish the take and answer with [`Msg::Taken`], or with
    /// [`Msg::Unwritten`].
    Finishing,
    /// Off, with a take it could not finish, which it may be asked to again.
    Keeping,
}

/// A recording as the shell wrote it.
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    /// Its file's name, in the chapter's folder of takes.
    pub file: String,
    pub seconds: f64,
    /// From when to when somebody is reading in it.
    pub spoken: (f64, f64),
    /// What makes it as loud as the chapter around it.
    pub level: Matched,
    /// Why it ended before the person stopped it, if it did.
    pub cut_short: Option<String>,
}

/// What a microphone the system keeps the app from hearing looks like: open,
/// and giving exact zeros, which no real one does.
const NO_SOUND: &str = "No sound is coming from the microphone. Check that Script Reader is allowed to use it in System Settings › Privacy & Security › Microphone.";
/// Shorter than this, Record was pressed by mistake.
const SHORTEST_TAKE_SEC: f64 = 0.3;

/// What an analysis with other recordings is for, and so what to do when it
/// is done.
#[derive(Clone, Debug, PartialEq)]
enum Pending {
    /// A chapter was begun from its script, to be recorded.
    Begun,
    /// Something was recorded or taken away: `before` is what undo goes back
    /// to, and `taken` what was just recorded.
    Changed { before: Kept, taken: Option<Wanted> },
    /// A step of undo (`back`) or redo to `to`, which goes back where it
    /// came from if the analysis fails.
    History { back: bool, before: Kept, to: Box<Kept> },
}

/// The longest stretch whose words can be corrected at once. Longer, a
/// selection made by mistake would replace a page of transcript with what
/// fits in a text field.
const SAID_MAX_SEC: f64 = 30.0;
/// The most of the recording the edit leaves out that a selection made in
/// the edit may take in: a retake's restart and the pause round it.
const SAID_GAP_SEC: f64 = 5.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `kept`, when given, is the work to keep: the model's own, which may
    /// be newer than the saved project's, with any new corrections to the
    /// retakes and anything newly recorded in it. None keeps the saved
    /// project's.
    ///
    /// `correction` says that only the corrections to the retakes or what was
    /// recorded in the app changed, so the shell may start from what it kept
    /// of the last analysis rather than reading the recording again. A check
    /// of the script reads it again, in case the file changed.
    Analyse {
        recording: PathBuf,
        script: String,
        kept: Option<Box<Kept>>,
        transcriber: &'static TranscriberSpec,
        correction: bool,
    },
    /// Write the project (the person's decisions changed).
    Save(Box<Project>),
    Play(Playback),
    Stop,
    Export { project: Box<Project>, level: bool },
    /// Open a recording, or the `.reader` folder of one.
    Open(PathBuf),
    /// Read the list of chapters and what each one's project says.
    ListChapters,
    /// Take a chapter off the list (the files stay where they are).
    Forget(PathBuf),
    /// Write the person's settings.
    SaveSettings(Settings),
    /// Fetch a model's files, reporting [`Msg::DownloadProgress`] and then
    /// [`Msg::Downloaded`].
    /// Each download has its own number, so that what a stopped one reports
    /// late is never taken for news of the one that replaced it.
    Download { spec: &'static TranscriberSpec, generation: u64 },
    CancelDownload { spec: &'static TranscriberSpec, generation: u64 },
    /// Delete a model's files, then report what is installed.
    RemoveModel(&'static TranscriberSpec),
    /// Show the settings window, or bring it forward.
    OpenSettings,
}

/// A model being fetched, or the reason the last try failed.
#[derive(Clone, Debug, PartialEq)]
pub enum Fetch {
    Running { fraction: f64, generation: u64 },
    Failed(String),
}

/// A chapter on the chapters screen, summarised from its project.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Chapter {
    pub recording: String,
    pub name: String,
    pub folder: String,
    /// Seconds since 1970.
    pub opened: u64,
    /// The chapter's files are still where they were.
    pub exists: bool,
    /// It has been checked against its script.
    pub checked: bool,
    pub duration: f64,
    /// Suggestions not yet looked at, of `total`.
    pub left: usize,
    pub total: usize,
    pub edits: usize,
    /// How many words its script has, and how many are still to be read.
    pub words: usize,
    pub to_read: usize,
}

impl Chapter {
    pub fn new(recent: &Recent, project: Option<&Project>, exists: bool) -> Self {
        let path = &recent.recording;
        let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let folder = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let project = project.filter(|p| p.is_current());
        let (left, total, edits, words, to_read) = project.map_or((0, 0, 0, 0, 0), |p| {
            let doc = p.script_doc();
            let order = suggestion_order(p, doc.words.len(), &default_hidden());
            let left = order.iter().filter(|o| o.2).count();
            let words = doc.words.len();
            let to_read = p.decisions.read_until(&p.analysis, &doc).map_or(0, |from| words - from);
            (left, order.len(), view::edits(p, &doc).len(), words, to_read)
        });
        Self {
            recording: path.to_string_lossy().into_owned(),
            name,
            folder,
            opened: recent.opened,
            exists,
            checked: project.is_some(),
            duration: project.map_or(0.0, |p| p.analysis.duration),
            left,
            total,
            edits,
            words,
            to_read,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    // From the shell.
    /// A recording was chosen or dropped, with the project already saved for
    /// it, if there is one.
    Opened { recording: PathBuf, project: Option<Box<Project>> },
    /// The recording's level envelope, once it has been read: the peak of
    /// every [`ENVELOPE_SEC`] of audio, for drawing waveforms.
    Envelope(Vec<f32>),
    Chapters(Vec<Chapter>),
    /// The ids of the models whose files are all present.
    ModelsInstalled(Vec<String>),
    DownloadProgress { id: String, generation: u64, fraction: f64 },
    /// A download ended: done, stopped, or failed with a reason.
    Downloaded { id: String, generation: u64, result: Result<(), String> },
    Progress { phase: Phase, fraction: f64 },
    /// The microphone is open, by name, or why it is not.
    Microphone(Result<String, String>),
    /// Whether the microphone gives nothing at all, not even noise.
    MicrophoneSilent(bool),
    /// The take is written, or could not be.
    Taken(Result<Taken, String>),
    /// What was recorded could not be made a take, and the microphone has it
    /// still.
    Unwritten(String),
    Analysed(Result<Box<Project>, String>),
    Exported(Result<(PathBuf, Option<PathBuf>), String>),
    /// A save failed. Said out loud, because what failed to save is the
    /// person's decisions.
    SaveFailed(String),
    /// Something the shell could not do that the person should hear about,
    /// such as a file it could not read; shown as it is.
    Notice(String),
    Playing(bool),
    WindowActive(bool),
    DragOver(bool),
    /// The settings, as saved.
    Settings(Settings),

    // From the person.
    OpenSettings,
    DownloadModel(String),
    CancelDownload(String),
    RemoveModel(String),
    /// Transcribe with this model from the next check on.
    ChooseTranscriber(String),
    ShowChapters,
    OpenChapter(PathBuf),
    ForgetChapter(PathBuf),
    NewChapter,
    SetScript(String),
    Analyse,
    /// Begin a chapter from the script alone, by the name of the recording it
    /// would have been, and record it.
    Begin(PathBuf),
    EditScript,
    BackToEditor,
    SelectIssue(Option<String>),
    /// Next or previous suggestion; `open_only` skips what is decided.
    Step { delta: i32, open_only: bool },
    Resolve { id: String, resolution: Resolution },
    /// The same resolution for every open divergence like `id`: the same
    /// kind, the same words in the script and the same words heard. A name
    /// the aligner mishears once it mishears all chapter long.
    ResolveAlike { id: String, resolution: Resolution },
    /// Added words were a retake: go back where they start reading the
    /// script again.
    MarkRetake(String),
    /// A retake group was read once: the later passes are added words.
    NotRetake(usize),
    /// Ask what was really said over `from..to` of the timeline shown.
    AskSaid { from: f64, to: f64 },
    /// Ask what was really said where a suggestion is: a divergence's
    /// words, or every take of a retake.
    AskSaidAt(String),
    /// What was said, for the stretch asked about. The analysis runs again
    /// with it in place of what the transcript heard.
    Said(String),
    CancelSaid,
    /// Play the stretch being corrected, as recorded.
    PlaySaid,
    ToggleFilter(Class),
    Take { group: usize, member: usize, from: usize, to: usize },
    TakeAll { group: usize, member: usize },
    Nudge { group: usize, at: usize, direction: i32 },
    /// Move one edge of a comp's segment (member `member`'s words
    /// `from..to`) to `at` seconds of the recording.
    Trim { group: usize, member: usize, from: usize, to: usize, side: Side, at: f64 },
    /// Slide the changeover after member `member`'s segment of words
    /// `from..to` by `by` seconds.
    Slide { group: usize, member: usize, from: usize, to: usize, by: f64 },
    SetWaveform(Waveform),
    ResetGroup(usize),
    SetGroupStatus { group: usize, status: GroupStatus },
    Hear(Hear),
    /// Cut `from..to` of the timeline shown.
    Cut { from: f64, to: f64 },
    /// Put back the hand cuts in `from..to` of the recording.
    Restore { from: f64, to: f64 },
    /// Script words `from..to` to record again, later.
    Pickup { from: usize, to: usize },
    /// Record script words `from..to` again, now.
    AskTake { from: usize, to: usize },
    /// Record the sentence a suggestion is in again.
    AskTakeAt(String),
    /// Record the script from where the reading of it stopped.
    AskOn,
    StartTake,
    StopTake,
    CancelTake,
    /// Not now: put the words on the list of what to record again.
    ListTake,
    /// Play how the edit reads the words being recorded, or the sentence
    /// before the ones that are to be read on from.
    PlayTakeWords,
    /// Tighten the silence `start..end` of the recording to `keep` seconds,
    /// or to the length set. A `keep` as long as the silence puts it back.
    ShortenPause { start: f64, end: f64, keep: Option<f64> },
    /// Tighten every long pause the edit plays whole.
    ShortenAllPauses,
    /// Add a pause of the length set at `at` on the timeline shown.
    AddPause { at: f64 },
    SetPauseSettings(PauseSettings),
    /// Take back one of the edits the list shows, by its id.
    RemoveEdit(String),
    Undo,
    Redo,
    PlayIssue(String),
    /// Play the timeline shown from `seconds` on.
    PlayFrom(f64),
    /// Play `from..to` of the timeline shown.
    PlayRange { from: f64, to: f64 },
    Stop,
    Export { level: bool },
    DismissNotice,
}

/// Resolution of the level envelope the shell sends.
pub const ENVELOPE_SEC: f64 = 0.01;
/// Context either side of a suggestion when it is played.
const PRE_ROLL: f64 = 1.5;
/// How many steps of undo are kept: a session's worth.
const UNDO_LIMIT: usize = 200;

/// Minor differences are the noise of any reading; the default view is the
/// work list.
fn default_hidden() -> BTreeSet<Class> {
    [Class::Minor].into_iter().collect()
}

pub struct Model {
    revision: u64,
    screen: Screen,
    chapters: Vec<Chapter>,
    recording: Option<PathBuf>,
    script: String,
    /// Ids of the models whose files are all present.
    installed: BTreeSet<String>,
    fetching: BTreeMap<String, Fetch>,
    downloads_started: u64,
    status: Status,
    project: Option<Project>,
    doc: Option<ScriptDoc>,
    /// The edit as it stands, kept beside the decisions it comes from.
    pieces: Vec<Piece>,
    map: EditMap,
    /// The pauses the text offers to tighten, and the ones tightened.
    pauses: Vec<Pause>,
    envelope: Vec<f32>,
    /// Counts the envelopes, so the webview knows to draw a new one.
    envelopes: usize,
    settings: Settings,
    hear: Hear,
    selected: Option<String>,
    /// Where a correction was made, to select what it became.
    focus_at: Option<f64>,
    /// The stretch of the recording the person is saying the words of, and
    /// what the transcript heard there, to start from.
    said: Option<SaidDraft>,
    take: Option<TakeDraft>,
    /// The session last recorded, once it is written and until it is in the
    /// chapter.
    unplaced: Option<Taken>,
    hidden: BTreeSet<Class>,
    undo: Vec<Kept>,
    redo: Vec<Kept>,
    pending: Option<Pending>,
    notice: Option<String>,
    export: ExportStatus,
    playing: bool,
    window_active: bool,
    drag_over: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

impl Model {
    pub fn new() -> Self {
        Self {
            revision: 0,
            screen: Screen::Chapters,
            chapters: Vec::new(),
            recording: None,
            script: String::new(),
            installed: BTreeSet::new(),
            fetching: BTreeMap::new(),
            downloads_started: 0,
            status: Status::Idle,
            project: None,
            doc: None,
            pieces: Vec::new(),
            map: EditMap::default(),
            pauses: Vec::new(),
            envelope: Vec::new(),
            envelopes: 0,
            settings: Settings::default(),
            hear: Hear::Edit,
            selected: None,
            focus_at: None,
            said: None,
            take: None,
            unplaced: None,
            hidden: default_hidden(),
            undo: Vec::new(),
            redo: Vec::new(),
            pending: None,
            notice: None,
            export: ExportStatus::Idle,
            playing: false,
            window_active: true,
            drag_over: false,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_working(&self) -> bool {
        self.analysing() || self.export == ExportStatus::Working || self.recording_take()
    }

    /// A take is being recorded or written: nothing may play into it, and no
    /// other chapter may open under it.
    fn recording_take(&self) -> bool {
        self.take.as_ref().is_some_and(|t| t.stage != TakeStage::Waiting)
    }

    /// What the microphone should be doing now.
    pub fn microphone(&self) -> Microphone {
        match (&self.take, &self.recording) {
            (Some(t), Some(recording)) => match t.stage {
                TakeStage::Waiting => Microphone::Listening,
                TakeStage::Recording => Microphone::Recording(recording.clone()),
                TakeStage::Finishing => Microphone::Finishing,
                TakeStage::Unplaced if self.unplaced.is_none() => Microphone::Keeping,
                TakeStage::Unplaced => Microphone::Off,
            },
            _ => Microphone::Off,
        }
    }

    /// The chapter began as a script: there is no recording of its name.
    fn scripted(&self) -> bool {
        matches!(self.pending, Some(Pending::Begun)) || self.project.as_ref().is_some_and(|p| p.parts.scripted)
    }

    /// What was recorded is not in the saved chapter yet, and would be lost
    /// with the window.
    pub fn holds_a_recording(&self) -> bool {
        self.recording_take() || self.placing().is_some()
    }

    /// What is being recorded.
    pub fn wanted(&self) -> Option<&Wanted> {
        self.take.as_ref().map(|t| &t.wanted)
    }

    /// What was recorded and is being put in the chapter: it has to be
    /// listened to first, which takes seconds, or longer for a long one.
    fn placing(&self) -> Option<&Wanted> {
        match &self.pending {
            Some(Pending::Changed { taken, .. }) if self.analysing() => taken.as_ref(),
            _ => None,
        }
    }

    /// The first word of the script that is still to be read, if the reading
    /// has not come to its end.
    fn resume(&self) -> Option<usize> {
        let project = self.project.as_ref()?;
        project.decisions.read_until(&project.analysis, self.doc.as_ref()?)
    }

    /// The analysis is running. An export may run alongside decisions, since
    /// it works from a copy of them; an analysis replaces them when it ends.
    fn analysing(&self) -> bool {
        matches!(self.status, Status::Working { .. })
    }

    pub fn project(&self) -> Option<&Project> {
        self.project.as_ref()
    }

    /// The recording's peaks, for the webview to draw at any zoom.
    pub fn envelope(&self) -> &[f32] {
        &self.envelope
    }

    /// The script as it was actually read, where the person accepted the
    /// reading: what to send back to an author or publisher.
    pub fn revised_script(&self) -> Option<String> {
        let (project, doc) = (self.project.as_ref()?, self.doc.as_ref()?);
        Some(project.decisions.revised_script(doc, &project.analysis))
    }

    /// What has to be recorded again, as text to read from.
    pub fn punch_list(&self) -> Vec<edit::PunchItem> {
        match (self.project.as_ref(), self.doc.as_ref()) {
            (Some(p), Some(doc)) => edit::punch_list(doc, &p.analysis, &p.decisions),
            _ => Vec::new(),
        }
    }

    /// The script in the window, which may not have been checked yet.
    pub fn script(&self) -> &str {
        &self.script
    }

    pub fn recording(&self) -> Option<&PathBuf> {
        self.recording.as_ref()
    }

    /// The number of the download of `id` that is running, if one is.
    fn running(&self, id: &str) -> Option<u64> {
        match self.fetching.get(id) {
            Some(Fetch::Running { generation, .. }) => Some(*generation),
            _ => None,
        }
    }

    /// The model chosen to transcribe with, when it and the aligner are
    /// both installed: what a check needs. A choice saved by a version that
    /// knew a model this one does not falls back to the aligner's reading.
    pub(crate) fn ready_transcriber(&self) -> Option<&'static TranscriberSpec> {
        let spec = transcriber(&self.settings.transcriber).unwrap_or(&WAV2VEC2_READING);
        (self.installed.contains(WAV2VEC2_READING.id) && self.installed.contains(spec.id)).then_some(spec)
    }

    pub fn update(&mut self, msg: Msg) -> Option<Effect> {
        self.revision += 1;
        let effect = self.apply(msg);
        // The sheet is the editor's, and goes with it.
        if self.screen != Screen::Editor {
            self.take = None;
        }
        // Nothing plays into a take.
        effect.filter(|e| !(matches!(e, Effect::Play(_)) && (self.recording_take() || self.moving())))
    }

    /// The chapter is being analysed with other sessions than it has, and so
    /// with its takes elsewhere: the shell has the audio that will go with
    /// that, and not the one the edit still shows.
    fn moving(&self) -> bool {
        let sessions = self.project.as_ref().map(|p| &p.parts.sessions);
        self.analysing()
            && match &self.pending {
                Some(Pending::History { to, .. }) => sessions != Some(&to.parts.sessions),
                Some(Pending::Changed { taken, .. }) => matches!(taken, Some(Wanted::On { .. })),
                _ => false,
            }
    }

    fn apply(&mut self, msg: Msg) -> Option<Effect> {
        match msg {
            Msg::Opened { recording, project } => {
                if self.is_working() {
                    return None;
                }
                // A correction being written belongs to the chapter it was
                // asked of; one checked again keeps it.
                self.said = None;
                self.take = None;
                self.pending = None;
                let another = self.recording.as_ref() != Some(&recording);
                if another {
                    self.envelope.clear();
                }
                // The script of the chapter open until now is that chapter's,
                // not a start on this one's. A script dropped or pasted
                // before any chapter was open is kept for the recording.
                if another && self.project.is_some() {
                    self.script.clear();
                }
                self.recording = Some(recording);
                self.export = ExportStatus::Idle;
                self.status = Status::Idle;
                self.selected = None;
                self.hear = Hear::Edit;
                self.undo.clear();
                self.redo.clear();
                match project {
                    Some(p) => {
                        self.script = p.script.clone();
                        self.set_project(*p);
                        self.screen = Screen::Editor;
                    }
                    None => {
                        self.project = None;
                        self.doc = None;
                        self.refresh_edit();
                        self.screen = Screen::Setup;
                    }
                }
                None
            }
            Msg::Envelope(envelope) => {
                self.envelope = envelope;
                self.envelopes += 1;
                self.refresh_pauses();
                None
            }
            Msg::Chapters(chapters) => {
                self.chapters = chapters;
                None
            }
            Msg::ModelsInstalled(ids) => {
                self.installed = ids.into_iter().collect();
                // A failure is stale once the files are there, fetched from a
                // terminal or by a later try.
                let installed = &self.installed;
                self.fetching.retain(|id, f| matches!(f, Fetch::Running { .. }) || !installed.contains(id));
                None
            }
            Msg::DownloadProgress { id, generation, fraction } => {
                if self.running(&id) == Some(generation) {
                    self.fetching.insert(id, Fetch::Running { fraction, generation });
                }
                None
            }
            Msg::Downloaded { id, generation, result } => {
                // Only the download still wanted: one the person stopped ends
                // too, maybe with an error, and that is not news.
                if self.running(&id) != Some(generation) {
                    return None;
                }
                match result {
                    Ok(()) => {
                        self.fetching.remove(&id);
                        self.installed.insert(id);
                    }
                    Err(message) => {
                        self.fetching.insert(id, Fetch::Failed(message));
                    }
                }
                None
            }
            Msg::Progress { phase, fraction } => {
                if matches!(self.status, Status::Working { .. }) {
                    self.status = Status::Working { phase, fraction };
                }
                None
            }
            Msg::Microphone(result) => {
                let take = self.take.as_mut()?;
                match result {
                    Ok(name) => {
                        take.microphone = Some(name);
                        take.problem = None;
                    }
                    Err(message) => {
                        take.microphone = None;
                        take.problem = Some(message);
                    }
                }
                None
            }
            Msg::MicrophoneSilent(silent) => {
                let take = self.take.as_mut().filter(|t| t.microphone.is_some())?;
                take.problem = silent.then(|| NO_SOUND.to_string());
                None
            }
            Msg::Taken(result) => self.taken(result),
            Msg::Unwritten(message) => {
                let take = self.take.as_mut().filter(|t| matches!(t.stage, TakeStage::Recording | TakeStage::Finishing))?;
                (take.stage, take.problem) = (TakeStage::Unplaced, Some(format!("The recording could not be written: {message}")));
                None
            }
            Msg::Analysed(result) => {
                if !self.analysing() {
                    return None;
                }
                let pending = self.pending.take();
                match result {
                    Ok(project) => {
                        self.unplaced = None;
                        self.analysed(*project, pending)
                    }
                    Err(message) => {
                        self.focus_at = None;
                        if self.screen == Screen::Editor {
                            // Only the setup screen draws the status.
                            self.notice = Some(match pending {
                                Some(Pending::Changed { taken: Some(Wanted::Again { .. }), .. }) => format!("The take could not be put in: {message}"),
                                _ => format!("That could not be done: {message}"),
                            });
                        }
                        match pending {
                            Some(Pending::History { back, to, .. }) => {
                                if back { &mut self.undo } else { &mut self.redo }.push(*to);
                            }
                            // The take is on the disk, but not in the
                            // chapter: its words are still to be recorded.
                            Some(Pending::Changed { taken: Some(Wanted::Again { from, to, .. }), .. }) => {
                                self.status = Status::Failed(message);
                                return self.keep_to_record(from, to);
                            }
                            Some(Pending::Changed { taken: Some(wanted @ Wanted::On { .. }), .. }) => {
                                self.notice = None;
                                let problem = Some(format!("The recording could not be put in: {message}"));
                                self.take = Some(TakeDraft { wanted, stage: TakeStage::Unplaced, microphone: None, problem });
                            }
                            // There is no chapter of that name.
                            Some(Pending::Begun) => self.recording = None,
                            _ => {}
                        }
                        self.status = Status::Failed(message);
                        None
                    }
                }
            }
            Msg::Exported(result) => {
                self.export = match result {
                    Ok((edited, processed)) => ExportStatus::Done { edited, processed },
                    Err(message) => ExportStatus::Failed(message),
                };
                None
            }
            Msg::Notice(message) => {
                self.notice = Some(message);
                None
            }
            Msg::SaveFailed(message) => {
                self.notice = Some(format!("Could not save the project: {message}"));
                None
            }
            Msg::Playing(playing) => {
                self.playing = playing;
                None
            }
            Msg::WindowActive(active) => {
                self.window_active = active;
                None
            }
            Msg::DragOver(over) => {
                self.drag_over = over;
                None
            }
            Msg::Settings(settings) => {
                self.settings = settings;
                self.refresh_pauses();
                None
            }

            Msg::OpenSettings => Some(Effect::OpenSettings),
            Msg::DownloadModel(id) => {
                let spec = transcriber(&id)?;
                if self.installed.contains(&id) || self.running(&id).is_some() {
                    return None;
                }
                self.downloads_started += 1;
                let generation = self.downloads_started;
                self.fetching.insert(id, Fetch::Running { fraction: 0.0, generation });
                Some(Effect::Download { spec, generation })
            }
            Msg::CancelDownload(id) => {
                let spec = transcriber(&id)?;
                // Forgotten now, not when the shell confirms: a stopped
                // download is not a failure to report.
                let generation = self.running(&id)?;
                self.fetching.remove(&id);
                Some(Effect::CancelDownload { spec, generation })
            }
            Msg::RemoveModel(id) => {
                let spec = transcriber(&id)?;
                // The aligner times every word whichever model transcribes,
                // and the chosen model is in use; neither can go.
                // Nor can the one that is about to hear a take.
                let hears_the_take = self.take.is_some() && self.project.as_ref().is_some_and(|p| p.model == id);
                if id == WAV2VEC2_READING.id || id == self.settings.transcriber || self.analysing() || hears_the_take {
                    return None;
                }
                self.installed.remove(&id);
                self.fetching.remove(&id);
                Some(Effect::RemoveModel(spec))
            }
            Msg::ChooseTranscriber(id) => {
                if transcriber(&id).is_none() || !self.installed.contains(&id) || self.settings.transcriber == id {
                    return None;
                }
                self.settings.transcriber = id;
                Some(Effect::SaveSettings(self.settings.clone()))
            }
            Msg::ShowChapters => {
                if self.is_working() {
                    return None;
                }
                self.screen = Screen::Chapters;
                Some(Effect::ListChapters)
            }
            Msg::OpenChapter(path) => (!self.is_working()).then_some(Effect::Open(path)),
            Msg::ForgetChapter(path) => {
                let name = path.to_string_lossy().into_owned();
                self.chapters.retain(|c| c.recording != name);
                Some(Effect::Forget(path))
            }
            Msg::NewChapter => {
                if self.is_working() {
                    return None;
                }
                self.recording = None;
                self.project = None;
                self.doc = None;
                self.script.clear();
                self.envelope.clear();
                self.status = Status::Idle;
                self.refresh_edit();
                self.screen = Screen::Setup;
                Some(Effect::Stop)
            }
            Msg::SetScript(text) => {
                self.script = text;
                None
            }
            Msg::Analyse => {
                if self.is_working() {
                    return None;
                }
                let Some(recording) = self.recording.clone() else {
                    self.notice = Some("Choose the recording first.".into());
                    return None;
                };
                if self.script.trim().is_empty() {
                    self.notice = Some("Paste the script the recording was read from.".into());
                    return None;
                }
                let Some(spec) = self.ready_transcriber() else {
                    self.notice = Some("Download the speech models in Settings first.".into());
                    return None;
                };
                self.status = Status::Working { phase: Phase::Reading, fraction: 0.0 };
                // Checking the same script again keeps what was decided;
                // another script sets it aside, as the saved project would.
                let kept = self
                    .project
                    .as_ref()
                    .filter(|p| p.script == self.script)
                    .map(|p| Box::new(Kept::of(p)));
                Some(Effect::Analyse { recording, script: self.script.clone(), kept, transcriber: spec, correction: false })
            }
            Msg::Begin(recording) => {
                if self.is_working() {
                    return None;
                }
                if self.script.trim().is_empty() {
                    self.notice = Some("Paste the script first.".into());
                    return None;
                }
                let Some(transcriber) = self.ready_transcriber() else {
                    self.notice = Some("Download the speech models in Settings first.".into());
                    return None;
                };
                let script = self.script.clone();
                // Another chapter, whatever was open.
                self.apply(Msg::NewChapter);
                self.script.clone_from(&script);
                self.recording = Some(recording.clone());
                self.undo.clear();
                self.redo.clear();
                self.export = ExportStatus::Idle;
                self.hear = Hear::Edit;
                self.status = Status::Working { phase: Phase::Reading, fraction: 0.0 };
                self.pending = Some(Pending::Begun);
                let kept = Kept { parts: Parts { scripted: true, ..Parts::default() }, ..Kept::default() };
                Some(Effect::Analyse { recording, script, kept: Some(Box::new(kept)), transcriber, correction: false })
            }
            Msg::EditScript => {
                // While an analysis runs it stays the one thing happening:
                // leaving it for the setup screen would let another start, or
                // another chapter open, under it.
                if self.is_working() {
                    return None;
                }
                self.screen = Screen::Setup;
                self.status = Status::Idle;
                None
            }
            Msg::BackToEditor => {
                if self.project.is_some() {
                    self.screen = Screen::Editor;
                }
                None
            }
            Msg::SelectIssue(id) => {
                self.selected = id;
                None
            }
            Msg::Step { delta, open_only } => {
                self.step(delta, open_only);
                None
            }
            Msg::Resolve { id, resolution } => self.resolve(&id, resolution),
            Msg::ResolveAlike { id, resolution } => {
                let ids = alike(self.project.as_ref()?, self.doc.as_ref()?, &id);
                if ids.len() < 2 || resolution == Resolution::Cut {
                    return self.resolve(&id, resolution);
                }
                let effect = self.change(|p, _| {
                    for id in &ids {
                        p.decisions.resolutions.insert(id.clone(), resolution);
                    }
                    true
                });
                if effect.is_some() && self.selected.as_ref().is_some_and(|s| ids.contains(s)) {
                    self.step(1, true);
                }
                effect
            }
            Msg::MarkRetake(id) => {
                let project = self.project.as_ref()?;
                let d = project.analysis.divergences.iter().find(|d| d.id == id && d.kind == Kind::Insertion)?;
                let at = d.retake_at.unwrap_or(d.start);
                let mut overrides = project.decisions.overrides.clone();
                overrides.mark_retake(at);
                self.reanalyse(overrides, at)
            }
            Msg::NotRetake(group) => {
                let project = self.project.as_ref()?;
                let a = &project.analysis;
                let g = a.groups.get(group)?;
                // A take was asked for, and is no restart to be denied.
                let own: Vec<usize> = g.passes.iter().copied().filter(|&k| a.passes[k].take.is_none()).collect();
                if own.len() < 2 {
                    return None;
                }
                let mut overrides = project.decisions.overrides.clone();
                let mut first = f64::INFINITY;
                // Every later pass's reading of the group, from the words it
                // added before its first script word to its last word in it.
                for &k in own.iter().skip(1) {
                    let p = &a.passes[k];
                    let lead = p.inserted.iter().filter(|i| i.before <= p.from).map(|i| i.start).fold(p.start, f64::min);
                    let last = (g.from..g.to).rev().find_map(|w| p.read(w)).map_or(p.end, |r| r.end);
                    overrides.mark_not_retake(lead, last);
                    first = first.min(lead);
                }
                self.reanalyse(overrides, first)
            }
            Msg::AskSaid { from, to } => {
                let (from, to) = (from.min(to), from.max(to));
                let (start, end) = match self.hear {
                    Hear::Original => (from, to),
                    Hear::Edit => {
                        let sources = self.map.sources(from, to);
                        let start = sources.iter().map(|s| s.0).fold(f64::INFINITY, f64::min);
                        let end = sources.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
                        if start >= end {
                            return None;
                        }
                        // Across a join the edit plays stretches of the
                        // recording that need not be near each other, and a
                        // correction covers all that lies between them. A
                        // retake's own restart is worth taking in; a take
                        // recorded minutes later, with the reading between,
                        // is not.
                        let played: f64 = sources.iter().map(|s| s.1 - s.0).sum();
                        if end - start - played > SAID_GAP_SEC {
                            self.notice = Some(
                                "That selection joins takes recorded far apart. Select it on the original to say what was read."
                                    .into(),
                            );
                            return None;
                        }
                        (start, end)
                    }
                };
                self.ask_said(start, end)
            }
            Msg::AskSaidAt(id) => {
                let a = &self.project.as_ref()?.analysis;
                let (start, end) = match a.divergences.iter().find(|d| d.id == id) {
                    Some(d) => (d.start, d.end),
                    None => edit::group_region(a, a.groups.iter().find(|g| g.id == id)?)?,
                };
                self.ask_said(start, end)
            }
            Msg::Said(text) => {
                let normal = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
                if self.said.as_ref().is_some_and(|d| normal(&text) == normal(&d.heard)) {
                    self.said = None;
                    return None;
                }
                // Kept open, with what was typed, until the correction can
                // be made.
                if self.is_working() {
                    self.notice = Some("The chapter is being checked again; correct it once that is done.".into());
                    return None;
                }
                if let Err(word) = Said::words(&text) {
                    self.notice = Some(format!("“{word}” cannot be spelled for the transcript. Write it as it sounds."));
                    return None;
                }
                let draft = self.said.take()?;
                let project = self.project.as_ref()?;
                let mut overrides = project.decisions.overrides.clone();
                overrides.mark_said(draft.start, draft.end, &text);
                self.reanalyse(overrides, draft.start)
            }
            Msg::CancelSaid => {
                self.said = None;
                None
            }
            Msg::PlaySaid => {
                let s = self.said.as_ref()?;
                Some(Effect::Play(Playback::Range { start: s.start, end: s.end }))
            }
            Msg::ToggleFilter(class) => {
                if !self.hidden.remove(&class) {
                    self.hidden.insert(class);
                }
                None
            }
            Msg::Take { group, member, from, to } => self.with_group(group, |p, g, notice| {
                *notice = p.decisions.take(&p.analysis.passes, &p.analysis.groups[g], member, from, to);
                true
            }),
            Msg::TakeAll { group, member } => self.with_group(group, |p, g, notice| {
                let grp = &p.analysis.groups[g];
                let Some(&k) = grp.passes.get(member) else { return false };
                let (from, to) = (p.analysis.passes[k].from, p.analysis.passes[k].to.saturating_sub(1));
                *notice = p.decisions.take(&p.analysis.passes, grp, member, from, to);
                true
            }),
            Msg::Nudge { group, at, direction } => self.with_group(group, |p, g, notice| {
                match p.decisions.nudge(&p.analysis.passes, &p.analysis.groups[g], at, direction) {
                    Ok(_) => true,
                    Err(why) => {
                        *notice = Some(why);
                        false
                    }
                }
            }),
            Msg::Trim { group, .. } | Msg::Slide { group, .. } => {
                self.with_group(group, |p, g, notice| match comp_edit(&mut p.decisions, &p.analysis, g, &msg) {
                    Ok(()) => true,
                    Err(why) => {
                        *notice = Some(why);
                        false
                    }
                })
            }
            Msg::SetWaveform(waveform) => {
                if self.settings.waveform == waveform {
                    return None;
                }
                self.settings.waveform = waveform;
                Some(Effect::SaveSettings(self.settings.clone()))
            }
            Msg::ResetGroup(group) => self.with_group(group, |p, g, _| {
                p.decisions.reset(&p.analysis.groups[g]);
                true
            }),
            Msg::SetGroupStatus { group, status } => {
                let id = self.project.as_ref()?.analysis.groups.get(group)?.id.clone();
                let effect = self.with_group(group, |p, g, _| {
                    let grp = &p.analysis.groups[g];
                    // Pressing the status it already has takes it back.
                    let next = if p.decisions.status(grp) == status { GroupStatus::Open } else { status };
                    p.decisions.set_status(grp, next);
                    true
                });
                if effect.is_some() && self.selected.as_deref() == Some(id.as_str()) {
                    self.step(1, true);
                }
                effect
            }
            Msg::Hear(hear) => {
                self.hear = hear;
                self.playing.then_some(Effect::Stop)
            }
            Msg::Cut { from, to } => {
                let spans = match self.hear {
                    Hear::Edit => self.map.sources(from.min(to), from.max(to)),
                    Hear::Original => vec![(from.min(to), from.max(to))],
                };
                if spans.is_empty() {
                    return None;
                }
                self.change(|p, _| {
                    for &(a, b) in &spans {
                        p.decisions.cut(a, b);
                    }
                    true
                })
            }
            Msg::Restore { from, to } => self.change(|p, notice| {
                let restored = p.decisions.restore(from.min(to), from.max(to));
                if !restored {
                    *notice = Some("Nothing there was cut by hand.".into());
                }
                restored
            }),
            Msg::Pickup { from, to } => self.change(|p, _| {
                p.decisions.pickup(from, to);
                to > from
            }),
            Msg::AskTake { from, to } => self.ask_take(from, to, None),
            Msg::AskTakeAt(id) => {
                let a = &self.project.as_ref()?.analysis;
                let doc = self.doc.as_ref()?;
                let (from, to) = match a.divergences.iter().find(|d| d.id == id) {
                    Some(d) => doc.sentences_around(d.from, d.to),
                    None => a.groups.iter().find(|g| g.id == id).map(|g| (g.from, g.to))?,
                };
                self.ask_take(from, to, Some(id))
            }
            Msg::AskOn => {
                let from = self.resume()?;
                self.ask(Wanted::On { from })
            }
            Msg::StartTake => {
                if self.take.as_ref().is_some_and(|t| t.stage == TakeStage::Unplaced) {
                    if let Some(taken) = self.unplaced.take() {
                        return self.taken(Ok(taken));
                    }
                    let take = self.take.as_mut()?;
                    (take.stage, take.problem) = (TakeStage::Finishing, None);
                    return None;
                }
                // An export still writing holds the analysis the take will need.
                if self.is_working() {
                    return None;
                }
                let take = self.take.as_mut().filter(|t| t.stage == TakeStage::Waiting && t.microphone.is_some())?;
                take.stage = TakeStage::Recording;
                Some(Effect::Stop)
            }
            Msg::StopTake => {
                let take = self.take.as_mut().filter(|t| t.stage == TakeStage::Recording)?;
                take.stage = TakeStage::Finishing;
                None
            }
            Msg::CancelTake => {
                let take = self.take.as_ref()?;
                match take.stage {
                    // Minutes of reading are not thrown away by one key: they
                    // can be undone once they are in the chapter.
                    TakeStage::Recording if matches!(take.wanted, Wanted::On { .. }) => return self.apply(Msg::StopTake),
                    // It is being written, and arrives in a moment.
                    TakeStage::Finishing => {}
                    _ => (self.take, self.unplaced) = (None, None),
                }
                None
            }
            Msg::ListTake => {
                // Nothing can be listed under an analysis, so the sheet stays.
                if self.analysing() {
                    return None;
                }
                let again = |t: &mut TakeDraft| t.stage == TakeStage::Waiting && matches!(t.wanted, Wanted::Again { .. });
                let Wanted::Again { from, to, issue } = self.take.take_if(again)?.wanted else { return None };
                let divergence = |id: &String| self.project.as_ref().is_some_and(|p| p.analysis.divergences.iter().any(|d| &d.id == id));
                match issue.filter(divergence) {
                    Some(id) if self.project.as_ref()?.decisions.resolution(&id) == Resolution::KeepScript => None,
                    Some(id) => self.resolve(&id, Resolution::KeepScript),
                    None => self.keep_to_record(from, to),
                }
            }
            Msg::PlayTakeWords => {
                let (from, to) = self.words_to_play(&self.take.as_ref()?.wanted)?;
                let (a, b) = self.words_in_edit(from, to)?;
                Some(Effect::Play(self.edit_between(a, b)))
            }
            Msg::ShortenPause { start, end, keep } => {
                let asked = keep.is_some();
                let keep = keep.unwrap_or(self.settings.pauses.shorten_to);
                // Longer than it was: filled with room tone, chosen once.
                let tone = if asked && keep > end - start {
                    edit::room_tone(&self.project.as_ref()?.analysis, &self.envelope, ENVELOPE_SEC)
                } else {
                    None
                };
                self.change(|p, notice| {
                    if p.decisions.shorten(start, end, keep) || tone.is_some_and(|tone| p.decisions.lengthen(start, end, keep, tone)) {
                        return true;
                    }
                    // Dragged out to its whole length: as it was recorded.
                    let before = p.decisions.shortened.len();
                    if asked && tone.is_none() && keep > end - start + 0.05 {
                        *notice = Some("The recording has no silence long enough to take room tone from.".into());
                        return false;
                    }
                    if asked {
                        p.decisions.shortened.retain(|s| (s.start - start).abs() > 1e-9 || (s.end - end).abs() > 1e-9);
                    } else {
                        *notice = Some(format!("That pause is {:.1} s already.", end - start));
                    }
                    p.decisions.shortened.len() != before
                })
            }
            Msg::ShortenAllPauses => {
                let keep = self.settings.pauses.shorten_to;
                let long: Vec<(f64, f64)> =
                    self.pauses.iter().filter(|p| p.shortened.is_none()).map(|p| (p.start, p.end)).collect();
                self.change(|p, _| {
                    let mut any = false;
                    for &(a, b) in &long {
                        any |= p.decisions.shorten(a, b, keep);
                    }
                    any
                })
            }
            Msg::AddPause { at } => {
                let source = match self.hear {
                    Hear::Edit => self.map.to_source(at),
                    Hear::Original => at,
                };
                let seconds = self.settings.pauses.add;
                let project = self.project.as_ref()?;
                let Some(tone) = edit::room_tone(&project.analysis, &self.envelope, ENVELOPE_SEC) else {
                    self.notice = Some("The recording has no silence long enough to take room tone from.".into());
                    return None;
                };
                let point = edit::pause_point(&project.analysis, source);
                self.change(|p, _| p.decisions.add_pause(point, seconds, tone))
            }
            Msg::SetPauseSettings(pauses) => {
                // Lengths a person can hear the point of, whatever is typed.
                let pauses = PauseSettings {
                    longer_than: pauses.longer_than.clamp(0.2, 30.0),
                    shorten_to: pauses.shorten_to.clamp(0.1, 10.0),
                    add: pauses.add.clamp(0.1, 30.0),
                };
                if pauses == self.settings.pauses {
                    return None;
                }
                self.settings.pauses = pauses;
                self.refresh_pauses();
                Some(Effect::SaveSettings(self.settings.clone()))
            }
            Msg::RemoveEdit(id) => self.remove_edit(&id),
            Msg::Undo => self.step_history(true),
            Msg::Redo => self.step_history(false),
            Msg::PlayIssue(id) => self.play_issue(&id),
            Msg::PlayFrom(t) => {
                self.project.as_ref().filter(|p| p.analysis.duration > 0.0)?;
                Some(Effect::Play(self.playback(t.max(0.0), f64::INFINITY)))
            }
            Msg::PlayRange { from, to } => {
                self.project.as_ref().filter(|p| p.analysis.duration > 0.0)?;
                Some(Effect::Play(self.playback(from.min(to).max(0.0), from.max(to))))
            }
            Msg::Stop => Some(Effect::Stop),
            Msg::Export { level } => {
                if self.is_working() || self.take.is_some() {
                    return None;
                }
                let project = self.project.clone().filter(|p| p.analysis.duration > 0.0)?;
                self.export = ExportStatus::Working;
                Some(Effect::Export { project: Box::new(project), level })
            }
            Msg::DismissNotice => {
                self.notice = None;
                None
            }
        }
    }

    /// An analysis came back.
    fn analysed(&mut self, mut project: Project, pending: Option<Pending>) -> Option<Effect> {
        self.status = Status::Idle;
        let mut save = false;
        let mut select = None;
        match pending {
            Some(Pending::Begun) => {
                self.set_project(project);
                self.screen = Screen::Editor;
                return self.apply(Msg::AskOn);
            }
            Some(Pending::Changed { before, taken }) => {
                let old = self.project.as_ref()?;
                let take = project.analysis.takes.len().checked_sub(1);
                // What was just recorded, of all there is.
                let on = matches!(taken, Some(Wanted::On { .. }));
                let recorded = |p: &Project, k: usize| {
                    let pass = &p.analysis.passes[k];
                    if on { pass.take.is_none() } else { pass.take.is_some() && pass.take == take }
                };
                let since = if on { old.analysis.duration } else { f64::NEG_INFINITY };
                let read = |p: &Project, w: usize| {
                    (0..p.analysis.passes.len()).any(|k| recorded(p, k) && p.analysis.passes[k].words.iter().any(|r| r.word == w && r.start >= since))
                };
                let (from, to) = match taken {
                    Some(Wanted::Again { from, to, .. }) => (from, to),
                    Some(Wanted::On { .. }) => (0, project.script_doc().words.len()),
                    None => (0, 0),
                };
                let heard: Vec<usize> = (from..to).filter(|&w| read(&project, w)).collect();
                if taken.is_some() && heard.is_empty() {
                    // Not one of its words: a cough, a door, the wrong
                    // page. The project is left as it was.
                    self.focus_at = None;
                    self.notice = Some(if on { "None of the script was heard in the recording." } else { "None of those words were heard in the recording." }.into());
                    let listed = if on { None } else { self.keep_to_record(from, to) };
                    return listed.or_else(|| self.project.clone().map(|p| Effect::Save(Box::new(p))));
                }
                if let (false, missing @ 1.., None) = (on, to - from - heard.len(), &self.notice) {
                    self.notice = Some(match missing {
                        1 => "One of those words was not heard in the recording.".into(),
                        n => format!("{n} of those words were not heard in the recording."),
                    });
                }
                let by = takes_moved(old.analysis.duration, project.analysis.duration);
                project.decisions = project.decisions.carried(&old.analysis, &project.analysis, by);
                for w in heard {
                    project.decisions.picked_up(w, w + 1);
                }
                if let Some(Wanted::Again { from, to, .. }) = taken {
                    // The comp it went into, wherever in the take the words
                    // begin.
                    let joined = |g: &&RetakeGroup| g.from < to && g.to > from && g.passes.iter().any(|&k| recorded(&project, k));
                    select = project.analysis.groups.iter().find(joined).map(|g| g.id.clone());
                }
                self.remember(before);
                save = true;
            }
            Some(Pending::History { back, before, .. }) => {
                if back { &mut self.redo } else { &mut self.undo }.push(before);
            }
            None => {
                let had = self.project.as_ref().is_some_and(|p| !p.decisions.is_empty());
                if had && project.decisions.is_empty() && self.project.as_ref().is_some_and(|p| p.script != project.script) {
                    self.notice = Some("The script changed, so the earlier decisions were set aside.".into());
                }
                // Decisions name words by their place in the script, so
                // earlier ones undone onto another script would land on other
                // words; and where the recording was replaced, on other audio.
                let same = |p: &Project| {
                    p.script == project.script
                        && p.parts == project.parts
                        && (p.analysis.duration - project.analysis.duration).abs() < 1e-6
                };
                if !self.project.as_ref().is_some_and(same) {
                    self.undo.clear();
                    self.redo.clear();
                }
            }
        }
        self.set_project(project);
        self.screen = Screen::Editor;
        if let Some(at) = self.focus_at.take() {
            self.selected = select.or_else(|| self.issue_at(at));
        }
        if save { self.project.clone().map(|p| Effect::Save(Box::new(p))) } else { None }
    }

    /// Ask to record words `from..to` again.
    fn ask_take(&mut self, from: usize, to: usize, issue: Option<String>) -> Option<Effect> {
        let words = self.doc.as_ref()?.words.len();
        let (from, to) = (from.min(to), from.max(to).min(words));
        if from >= to {
            return None;
        }
        // There is nothing yet for a take of it to go in.
        if self.project.as_ref()?.analysis.duration <= 0.0 {
            return self.apply(Msg::AskOn);
        }
        self.ask(Wanted::Again { from, to, issue })
    }

    /// Open the sheet to record something, with the microphone listening.
    fn ask(&mut self, wanted: Wanted) -> Option<Effect> {
        if self.is_working() {
            return None;
        }
        // Asked now, not after the reading: the take is listened to by the
        // models the chapter was checked with.
        let model = transcriber(&self.project.as_ref()?.model).unwrap_or(&WAV2VEC2_READING);
        if ![model.id, WAV2VEC2_READING.id].iter().all(|id| self.installed.contains(*id)) {
            self.notice = Some("Download the speech models in Settings first.".into());
            return None;
        }
        self.said = None;
        // Other words, with the sheet open: the microphone is listening
        // already, and will not say so again.
        let (microphone, problem) = match self.take.take() {
            Some(open) if open.stage != TakeStage::Waiting => {
                self.take = Some(open);
                return None;
            }
            Some(open) => (open.microphone, open.problem),
            None => (None, None),
        };
        self.take = Some(TakeDraft { wanted, stage: TakeStage::Waiting, microphone, problem });
        self.playing.then_some(Effect::Stop)
    }

    /// The recording is written: put it in the chapter.
    fn taken(&mut self, result: Result<Taken, String>) -> Option<Effect> {
        let draft = self.take.take_if(|t| t.stage != TakeStage::Waiting)?;
        let taken = match result {
            Ok(taken) => taken,
            Err(message) => {
                self.notice = Some(format!("The recording could not be kept: {message}"));
                return None;
            }
        };
        self.notice = taken.cut_short.as_ref().map(|why| format!("The recording stopped early: {why}"));
        if taken.seconds < SHORTEST_TAKE_SEC || taken.spoken.1 - taken.spoken.0 < SHORTEST_TAKE_SEC {
            self.notice.get_or_insert("That was too short to hear anything in.".into());
            return None;
        }
        let project = self.project.as_ref()?;
        let before = Kept::of(project);
        let mut kept = before.clone();
        if matches!(draft.wanted, Wanted::On { .. }) {
            self.unplaced = Some(taken.clone());
        }
        let Taken { file, seconds, level, .. } = taken;
        // A session begins with no suggestion: it is the rest of the chapter,
        // not the answer to something.
        let mut at = None;
        match draft.wanted {
            Wanted::Again { from, to, .. } => {
                let start = project.next_position();
                kept.parts.recordings.push(Recorded { file, at: start, seconds, words: Some((from, to)), level });
                at = Some(start);
            }
            Wanted::On { .. } => {
                let (from, to) = taken.spoken;
                kept = kept.carried_on(Session { file, from, to, level });
            }
        }
        self.analyse_with(kept, at, Some(Pending::Changed { before, taken: Some(draft.wanted) }))
    }

    /// Put words on the list of what to record again, unless they are on it.
    fn keep_to_record(&mut self, from: usize, to: usize) -> Option<Effect> {
        let notice = self.notice.take();
        let effect = self.change(|p, _| {
            p.decisions.pickup(from, to);
            true
        });
        self.notice = notice;
        effect
    }

    /// Where the edit plays its reading of words `from..to`, from the first
    /// it has to the last.
    fn words_in_edit(&self, from: usize, to: usize) -> Option<(f64, f64)> {
        let p = self.project.as_ref()?;
        let owners = p.decisions.owners(&p.analysis, self.doc.as_ref()?.words.len());
        let placed = |w: usize| {
            let r = owners[w].and_then(|k| p.analysis.passes[k].read(w))?;
            Some((self.map.to_edit(r.start)?, self.map.to_edit(r.end)?))
        };
        let a = (from..to).find_map(placed)?.0;
        let b = (from..to).rev().find_map(placed)?.1;
        (a < b).then_some((a, b))
    }

    /// The words to hear before reading: the same ones, or the sentence that
    /// is read on from.
    fn words_to_play(&self, wanted: &Wanted) -> Option<(usize, usize)> {
        match *wanted {
            Wanted::Again { from, to, .. } => Some((from, to)),
            Wanted::On { from } => {
                let last = from.checked_sub(1)?;
                Some((self.doc.as_ref()?.sentences_around(last, from).0, from))
            }
        }
    }

    fn edit_between(&self, from: f64, to: f64) -> Playback {
        let pieces = self.map.from(&self.pieces, from);
        Playback::Pieces(if to.is_finite() { until(&pieces, to - from) } else { pieces })
    }

    fn remember(&mut self, before: Kept) {
        self.undo.push(before);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn set_project(&mut self, project: Project) {
        self.doc = Some(project.script_doc());
        self.project = Some(project);
        self.selected = None;
        self.refresh_edit();
    }

    /// The edit, and the retake's take folder, as they would be after a
    /// trim or a slide, without making it: what the timeline draws while an
    /// edge is dragged, so it moves with the pointer and is already where
    /// it lands when let go.
    pub fn preview(&self, msg: Msg) -> Option<view::Preview> {
        let (Msg::Trim { group, .. } | Msg::Slide { group, .. }) = msg else { return None };
        // Refused while the analysis runs, as `change` refuses the edit
        // itself then: a preview of an edit that cannot be made would show
        // the person something that will not happen.
        if self.analysing() {
            return None;
        }
        let project = self.project.as_ref()?;
        let doc = self.doc.as_ref()?;
        project.analysis.groups.get(group)?;
        let mut decisions = project.decisions.clone();
        comp_edit(&mut decisions, &project.analysis, group, &msg).ok()?;
        Some(view::preview(&project.analysis, &decisions, doc, group))
    }

    /// Work the edit out again from the decisions.
    fn refresh_edit(&mut self) {
        self.pieces = self.project.as_ref().map(|p| p.decisions.pieces(&p.analysis)).unwrap_or_default();
        self.map = EditMap::new(&self.pieces);
        self.refresh_pauses();
    }

    /// Find the long pauses again. A pause must be longer than the length
    /// it would be shortened to, whatever the threshold says, or shortening
    /// it would do nothing.
    fn refresh_pauses(&mut self) {
        let Some(p) = self.project.as_ref() else {
            self.pauses.clear();
            return;
        };
        let rule = self.settings.pauses;
        let longer_than = rule.longer_than.max(rule.shorten_to + 0.1);
        let mut pauses = p.decisions.pauses(&p.analysis, longer_than);
        let loud = speech_level(&p.analysis, &self.envelope) * LOUD_IN_PAUSE;
        pauses.retain(|x| x.shortened.is_some() || sounds_silent(&self.envelope, loud, x.start, x.end));
        self.pauses = pauses;
    }

    /// Change the decisions, keeping what they were for undo, and save if
    /// anything changed. Corrections to the retakes are not undone this way:
    /// they run the analysis again, and are taken back from the list of
    /// edits instead.
    ///
    /// Nothing changes while the analysis runs again: it starts from the
    /// decisions saved when it began, and the project it brings back replaces
    /// this one, so a decision made meanwhile would be lost without a word.
    fn change(&mut self, apply: impl FnOnce(&mut Project, &mut Option<String>) -> bool) -> Option<Effect> {
        if self.analysing() {
            return None;
        }
        let project = self.project.as_mut()?;
        let before = Kept::of(project);
        let mut notice = None;
        let changed = apply(project, &mut notice);
        self.notice = notice;
        if !changed || project.decisions == before.decisions {
            return None;
        }
        let effect = Effect::Save(Box::new(project.clone()));
        self.remember(before);
        self.refresh_edit();
        Some(effect)
    }

    /// [`Self::change`] for one group's decision.
    fn with_group(
        &mut self,
        group: usize,
        apply: impl FnOnce(&mut Project, usize, &mut Option<String>) -> bool,
    ) -> Option<Effect> {
        if group >= self.project.as_ref()?.analysis.groups.len() {
            return None;
        }
        self.change(|p, notice| apply(p, group, notice))
    }

    fn step_history(&mut self, back: bool) -> Option<Effect> {
        if self.analysing() || self.recording_take() {
            return None;
        }
        let project = self.project.as_mut()?;
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some(next) = from.last() else {
            self.notice = Some(if back { "Nothing to undo." } else { "Nothing to redo." }.into());
            return None;
        };
        // Across a recording, the chapter is analysed again with what it had
        // then; an export reads what it has now, so that waits for it.
        if next.parts != project.parts {
            if self.export == ExportStatus::Working {
                return None;
            }
            let next = from.pop()?;
            let before = Kept::of(project);
            let mut kept = next.clone();
            let mine = &project.decisions.overrides;
            kept.decisions.overrides = if before.parts.sessions == next.parts.sessions {
                mine.clone()
            } else {
                // What both have is as it is corrected now. After it, the
                // takes are somewhere else, or other reading is.
                mine.up_to(before.duration.min(next.duration), &next.decisions.overrides)
            };
            // Where the take is, or was: its words are what changed.
            let (was, will) = (&before.parts.recordings, &next.parts.recordings);
            let same = |a: &Recorded, b: &Recorded| (&a.file, a.words) == (&b.file, b.words);
            let has = |list: &[Recorded], r: &Recorded| list.iter().any(|x| same(x, r));
            let words = was.iter().chain(will).filter(|r| !(has(was, r) && has(will, r))).find_map(|r| r.words);
            let at = words.map(|w| self.recorded_at(w));
            return self.analyse_with(kept, at, Some(Pending::History { back, before, to: Box::new(next) }));
        }
        let before = Kept::of(project);
        let Kept { decisions, .. } = from.pop()?;
        project.decisions = Decisions { overrides: project.decisions.overrides.clone(), ..decisions };
        to.push(before);
        let effect = Effect::Save(Box::new(project.clone()));
        self.refresh_edit();
        Some(effect)
    }

    /// Where the chapter's own recording reads the first of some words it
    /// reads.
    fn recorded_at(&self, (from, to): (usize, usize)) -> f64 {
        let Some(p) = &self.project else { return 0.0 };
        let own = || p.analysis.passes.iter().filter(|k| k.take.is_none());
        (from..to).find_map(|w| own().find_map(|k| k.read(w))).map_or(0.0, |r| r.start)
    }

    fn remove_edit(&mut self, id: &str) -> Option<Effect> {
        let (kind, rest) = id.split_once(':')?;
        let index = rest.parse::<usize>().ok();
        match kind {
            "cut" => self.change(|p, _| {
                let Some(i) = index.filter(|&i| i < p.decisions.cuts.len()) else { return false };
                p.decisions.cuts.remove(i);
                true
            }),
            "pickup" => self.change(|p, _| {
                let Some(i) = index.filter(|&i| i < p.decisions.pickups.len()) else { return false };
                p.decisions.pickups.remove(i);
                true
            }),
            "pause" => self.change(|p, _| {
                let Some(i) = index.filter(|&i| i < p.decisions.shortened.len()) else { return false };
                p.decisions.shortened.remove(i);
                true
            }),
            "added" => self.change(|p, _| {
                let Some(i) = index.filter(|&i| i < p.decisions.added.len()) else { return false };
                p.decisions.added.remove(i);
                true
            }),
            "res" => self.change(|p, _| p.decisions.resolutions.remove(rest).is_some()),
            "group" => self.change(|p, _| p.decisions.groups.remove(rest).is_some()),
            "take" => {
                let project = self.project.as_ref()?;
                let before = Kept::of(project);
                let mut kept = before.clone();
                let i = index.filter(|&i| i < kept.parts.recordings.len())?;
                let words = kept.parts.recordings.remove(i).words;
                let at = words.map(|w| self.recorded_at(w));
                self.analyse_with(kept, at, Some(Pending::Changed { before, taken: None }))
            }
            "retake" | "notRetake" | "said" => {
                let project = self.project.as_ref()?;
                let mut overrides = project.decisions.overrides.clone();
                let i = index?;
                let at = match kind {
                    "retake" => (i < overrides.retakes.len()).then(|| overrides.retakes.remove(i))?,
                    "notRetake" => (i < overrides.not_retakes.len()).then(|| overrides.not_retakes.remove(i).0)?,
                    _ => (i < overrides.said.len()).then(|| overrides.said.remove(i).start)?,
                };
                self.reanalyse(overrides, at)
            }
            _ => None,
        }
    }

    /// Start correcting what was said over `start..end` of the recording,
    /// with what the transcript heard there written out to start from.
    fn ask_said(&mut self, start: f64, end: f64) -> Option<Effect> {
        if self.is_working() {
            return None;
        }
        let project = self.project.as_ref()?;
        let doc = self.doc.as_ref()?;
        let (start, end) = project.decisions.overrides.said_around(start, end);
        if end - start > SAID_MAX_SEC {
            self.notice = Some(format!("Choose a shorter stretch to say what was read: at most {SAID_MAX_SEC:.0} seconds."));
            return None;
        }
        self.said = Some(SaidDraft { start, end, heard: heard_between(project, doc, start, end) });
        None
    }

    /// Run the analysis again with new corrections, and select what is at
    /// `at` once it is back, so the person sees what their correction made.
    fn reanalyse(&mut self, overrides: Overrides, at: f64) -> Option<Effect> {
        let project = self.project.as_ref()?;
        let mut kept = Kept::of(project);
        kept.decisions.overrides = overrides;
        self.analyse_with(kept, Some(at), None)
    }

    /// Run the analysis of the open script again with this to keep, and then
    /// select what is at `at`.
    fn analyse_with(&mut self, kept: Kept, at: Option<f64>, pending: Option<Pending>) -> Option<Effect> {
        if self.is_working() {
            return None;
        }
        let recording = self.recording.clone()?;
        // The open project's script, not the text box: that may hold edits
        // not checked yet, and checking a correction against them would set
        // every decision aside.
        let project = self.project.as_ref()?;
        let script = project.script.clone();
        // The model the project was checked with, whatever is chosen now or
        // installed: its reading is cached beside the project, so a correction
        // needs no model at all, and another model would quietly change what
        // was heard. Where the cache is gone too, the analysis says so.
        let spec = transcriber(&project.model).unwrap_or(&WAV2VEC2_READING);
        self.focus_at = at;
        self.pending = pending;
        self.status = Status::Working { phase: Phase::Aligning, fraction: 0.0 };
        Some(Effect::Analyse { recording, script, kept: Some(Box::new(kept)), transcriber: spec, correction: true })
    }

    fn resolve(&mut self, id: &str, resolution: Resolution) -> Option<Effect> {
        let d = self.project.as_ref()?.analysis.divergences.iter().find(|d| d.id == id)?;
        if resolution == Resolution::Cut && d.kind != Kind::Insertion {
            self.notice = Some("Only added words can be cut; a misreading needs a new recording.".into());
            return None;
        }
        let effect = self.change(|p, _| {
            if p.decisions.resolution(id) == resolution {
                p.decisions.resolutions.remove(id);
            } else {
                p.decisions.resolutions.insert(id.to_string(), resolution);
            }
            true
        });
        if effect.is_some() && self.selected.as_deref() == Some(id) {
            self.step(1, true);
        }
        effect
    }

    /// The suggestion nearest `at`: the retake group around it if there is
    /// one, otherwise the divergence starting closest to it.
    fn issue_at(&self, at: f64) -> Option<String> {
        let a = &self.project.as_ref()?.analysis;
        let group = a.groups.iter().find(|g| {
            g.passes.iter().any(|&k| (a.passes[k].start - 1.0..=a.passes[k].end).contains(&at))
                && g.passes.iter().skip(1).any(|&k| (a.passes[k].start - at).abs() < 1.5)
        });
        if let Some(g) = group {
            return Some(g.id.clone());
        }
        a.divergences
            .iter()
            .min_by(|x, y| (x.start - at).abs().total_cmp(&(y.start - at).abs()))
            .filter(|d| (d.start - at).abs() < 2.0)
            .map(|d| d.id.clone())
    }

    fn step(&mut self, delta: i32, open_only: bool) {
        let Some(p) = &self.project else { return };
        let words = self.doc.as_ref().map_or(0, |d| d.words.len());
        let order = suggestion_order(p, words, &self.hidden);
        if order.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected.as_ref().and_then(|id| order.iter().position(|o| &o.0 == id));
        let n = order.len() as i64;
        let mut k = current.map_or(if delta > 0 { -1 } else { n }, |c| c as i64);
        for _ in 0..n {
            k += i64::from(delta.signum());
            if k < 0 || k >= n {
                break;
            }
            if !open_only || order[k as usize].2 {
                self.selected = Some(order[k as usize].0.clone());
                return;
            }
        }
        // Nothing further that way: the selection stays where it is.
    }

    /// What plays for `from..to` of the timeline shown.
    fn playback(&self, from: f64, to: f64) -> Playback {
        match self.hear {
            Hear::Original => {
                let end = self.project.as_ref().map_or(to, |p| {
                    // To the end of the recording it starts in.
                    let a = &p.analysis;
                    to.min(a.take_at(from).map_or(a.duration, |t| a.takes[t].end))
                });
                Playback::Range { start: from, end }
            }
            Hear::Edit => self.edit_between(from, to),
        }
    }

    /// A suggestion with a little either side of it, as it sounds in the
    /// timeline shown: in the edit, a retake plays as its comp.
    fn play_issue(&self, id: &str) -> Option<Effect> {
        let p = self.project.as_ref()?;
        let (start, end) = if let Some(d) = p.analysis.divergences.iter().find(|d| d.id == id) {
            (d.start, d.end)
        } else {
            let g = p.analysis.groups.iter().find(|g| g.id == id)?;
            match self.hear {
                Hear::Original => edit::group_region(&p.analysis, g)?,
                // The comp, from where its first word lands to its last.
                Hear::Edit => {
                    let (a, b) = self.words_in_edit(g.from, g.to)?;
                    let (a, b) = ((a - PRE_ROLL).max(0.0), b + PRE_ROLL);
                    return Some(Effect::Play(self.playback(a, b)));
                }
            }
        };
        let (a, b) = match self.hear {
            Hear::Original => (start, end),
            // Something the edit removed plays as the place it was removed.
            Hear::Edit => {
                let a = self.map.near(&p.analysis, start);
                (a, self.map.to_edit(end).unwrap_or(a).max(a))
            }
        };
        // Not from the silence before a take, which is in no recording.
        let first = match self.hear {
            Hear::Original => p.analysis.take_at(start).map_or(0.0, |t| p.analysis.takes[t].start),
            Hear::Edit => 0.0,
        };
        let (a, b) = ((a - PRE_ROLL).max(first), b + PRE_ROLL);
        Some(Effect::Play(self.playback(a, b)))
    }

    pub fn view(&self) -> View {
        view::build(self)
    }
}

/// A peak this far below the reader's typical one, in a silence, is a breath
/// or the room. Speech the model did not follow is as loud as the rest.
const LOUD_IN_PAUSE: f32 = 0.3;
/// The share of a silence that may be that loud and still be a pause: a
/// breath, a page turn, a click.
const LOUD_SHARE: f64 = 0.2;

/// The reader's typical peak: the median of the envelope over every word
/// heard. Zero without an envelope, which lets every silence through.
fn speech_level(analysis: &leveller_reader::analysis::Analysis, envelope: &[f32]) -> f32 {
    if envelope.is_empty() {
        return 0.0;
    }
    let mut peaks: Vec<f32> = analysis
        .passes
        .iter()
        .flat_map(|p| &p.words)
        .flat_map(|r| {
            let (a, b) = ((r.start / ENVELOPE_SEC) as usize, ((r.end / ENVELOPE_SEC) as usize).min(envelope.len()));
            envelope.get(a..b).unwrap_or_default().iter().copied()
        })
        .collect();
    if peaks.is_empty() {
        return 0.0;
    }
    let middle = peaks.len() / 2;
    *peaks.select_nth_unstable_by(middle, f32::total_cmp).1
}

/// Whether `start..end` of the recording is quiet enough to be a pause and
/// not speech the analysis missed, so tightening it cannot cut a word.
fn sounds_silent(envelope: &[f32], loud: f32, start: f64, end: f64) -> bool {
    if loud <= 0.0 {
        return true;
    }
    let (a, b) = ((start / ENVELOPE_SEC) as usize, ((end / ENVELOPE_SEC) as usize).min(envelope.len()));
    let Some(peaks) = envelope.get(a..b).filter(|p| !p.is_empty()) else { return true };
    let over = peaks.iter().filter(|&&x| x > loud).count();
    (over as f64) < LOUD_SHARE * peaks.len() as f64
}

/// The first `length` seconds of a run of pieces.
fn until(pieces: &[Piece], length: f64) -> Vec<Piece> {
    let mut left = length;
    let mut out = Vec::new();
    for p in pieces {
        if left <= 0.0 {
            break;
        }
        let len = p.end - p.start;
        if len <= left {
            out.push(*p);
        } else {
            out.push(Piece { end: p.start + left, tail: 0.0, ..*p });
        }
        left -= len;
    }
    out
}

/// The suggestions as the list shows them: live divergences in the classes
/// shown, and retake groups, in recording order. `(id, start, open)`.
pub(crate) fn suggestion_order(p: &Project, words: usize, hidden: &BTreeSet<Class>) -> Vec<(String, f64, bool)> {
    let owners = p.decisions.owners(&p.analysis, words);
    let mut out: Vec<(String, f64, bool)> = p
        .analysis
        .divergences
        .iter()
        .filter(|d| p.decisions.live(&p.analysis, d, &owners) && !hidden.contains(&d.class))
        .map(|d| (d.id.clone(), d.start, p.decisions.resolution(&d.id) == Resolution::Open))
        .collect();
    for g in &p.analysis.groups {
        let start = edit::group_region(&p.analysis, g).map_or(0.0, |r| r.0);
        out.push((g.id.clone(), start, p.decisions.status(g) == GroupStatus::Open));
    }
    out.sort_by(|a, b| a.1.total_cmp(&b.1));
    out
}

#[cfg(test)]
mod tests;

/// Make a trim or a slide of a comp, the same way for the edit and for its
/// preview.
fn comp_edit(decisions: &mut Decisions, analysis: &leveller_reader::analysis::Analysis, g: usize, msg: &Msg) -> Result<(), String> {
    let group = &analysis.groups[g];
    match *msg {
        Msg::Trim { member, from, to, side, at, .. } => decisions.trim(analysis, group, member, from, to, side, at),
        Msg::Slide { member, from, to, by, .. } => decisions.slide(analysis, group, member, from, to, by),
        _ => Ok(()),
    }
}
