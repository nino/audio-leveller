//! The model as the webview sees it, and what the webview can send back.
//!
//! Everything the frontend draws is worked out here, once: which words carry
//! which marks, what the edit took out between two words, where each take of
//! a retake lands in the edit. The frontend keeps only what is fleeting and
//! local to a gesture (the cursor, a selection, the zoom, a drag in progress)
//! and sends the decision when the gesture ends.
//!
//! Times in the view are times in the recording. The view also carries the
//! edit as a map ([`Placed`] pieces), and the frontend places what it draws
//! on whichever timeline is shown with it; a time the frontend sends back is
//! on that timeline, and the model maps it to the recording.

use leveller_io::reader::{PauseSettings, Project, Waveform};
use leveller_reader::analysis::{Analysis, Class, Divergence, Kind};
use leveller_reader::edit::{self, EditMap, GroupStatus, Placed, PunchItem, Resolution, Side};
use leveller_reader::script::ScriptDoc;
use serde::{Deserialize, Serialize};

use crate::{Chapter, TakeStage, ExportStatus, Fetch, Hear, Model, Msg, Screen, Status, Wanted};
use leveller_model::transcriber::{TRANSCRIBERS, WAV2VEC2_READING, transcriber};

/// Script words in a label before it is cut short.
const LABEL_WORDS: usize = 6;
/// Script words shown either side of the ones being recorded.
const TAKE_CONTEXT: usize = 12;
/// Less taken out between two words than this is the edit's own crossfade
/// margin, not something the person would call a cut.
const MARK_MIN_SEC: f64 = 0.05;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub revision: u64,
    pub screen: &'static str,
    pub recording: Option<String>,
    pub recording_name: Option<String>,
    pub script: String,
    /// The models a check needs are installed.
    pub model_installed: bool,
    pub models: Vec<ModelView>,
    /// An analysis is open, so the setup screen can go back to it.
    pub has_project: bool,
    pub status: StatusView,
    pub notice: Option<String>,
    pub export: ExportView,
    pub playing: bool,
    pub window_active: bool,
    pub drag_over: bool,
    pub chapters: Vec<Chapter>,
    pub editor: Option<EditorView>,
    /// How waveforms are drawn, in every window.
    pub waveform: Waveform,
}

/// A speech model, as the settings window lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelView {
    pub id: &'static str,
    pub name: &'static str,
    pub maker: &'static str,
    pub summary: &'static str,
    pub licence: &'static str,
    pub source: &'static str,
    pub bytes: u64,
    /// "installed", "missing", "downloading" or "failed".
    pub state: &'static str,
    pub fraction: f64,
    pub error: Option<String>,
    /// Transcribes the next check.
    pub chosen: bool,
    /// The aligner, which every check needs whichever model transcribes.
    pub aligner: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StatusView {
    Idle,
    Working { label: &'static str, fraction: f64 },
    Failed { message: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ExportView {
    Idle,
    Working,
    Done { edited: String, processed: Option<String> },
    Failed { message: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorView {
    /// The recording's length.
    pub duration: f64,
    /// Where on the timeline after it each take starts.
    pub take_starts: Vec<f64>,
    /// The edit's length.
    pub edit_duration: f64,
    pub hear: Hear,
    /// Where each piece of the recording lands in the edit.
    pub map: Vec<Placed>,
    /// Stretches of the recording the edit leaves out, for drawing on the
    /// original.
    pub removed: Vec<(f64, f64)>,
    /// Of those, the ones the person cut by hand.
    pub cuts: Vec<(f64, f64)>,
    /// Which waveform the shell holds, or none yet; the frontend asks for it
    /// again when this changes.
    pub envelope: usize,
    pub model: String,
    pub word_count: usize,
    pub words: Vec<WordView>,
    pub after: String,
    pub issues: Vec<IssueView>,
    /// Divergences in the classes filtered out of the list. Their words are
    /// still marked, and a right-click on one still offers its decisions.
    pub hidden_issues: Vec<IssueView>,
    pub selected: Option<String>,
    pub filters: Vec<FilterView>,
    pub open: usize,
    pub resolved: usize,
    pub takes: Vec<TakeFolder>,
    pub edits: Vec<EditView>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub punch_list: Vec<PunchItem>,
    pub script_edits: usize,
    pub removed_sec: f64,
    pub unread_words: usize,
    /// How well the model could hear the recording at all, 0 to 1.
    pub clarity: f32,
    pub pause_settings: PauseSettings,
    /// Long pauses not yet tightened.
    pub long_pauses: usize,
    /// A correction of what was said, being written.
    pub said: Option<SaidView>,
    /// What is being recorded.
    pub take: Option<TakeView>,
    /// There is more of the script to read.
    pub unfinished: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeView {
    /// The script from here on is being read for the first time, not some
    /// words of it again: `text` is all of it, and `before` all that was read.
    pub on: bool,
    /// The words, and the script either side of them to read into and out
    /// of.
    pub before: String,
    pub text: String,
    pub after: String,
    /// "waiting", "recording", "finishing" while it is written to the disk,
    /// "placing" while it is listened to and put in the chapter, or
    /// "unplaced" when that could not be done.
    pub stage: &'static str,
    pub microphone: Option<String>,
    pub problem: Option<String>,
    /// The edit has a reading of the words, or of the ones before the rest,
    /// which can be played.
    pub can_play: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaidView {
    /// Seconds of the recording.
    pub start: f64,
    pub end: f64,
    /// What the transcript heard there.
    pub heard: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WordView {
    pub raw: String,
    pub before: String,
    /// "read", "unread" (no pass read it), "cut" (the edit leaves its
    /// reading out), "issue", "resolved", "retake" (in a comp not yet
    /// listened to).
    pub state: &'static str,
    pub class: Option<Class>,
    /// What was heard instead, drawn as a ghost above the word.
    pub heard: Option<String>,
    /// Words added before this one, as heard.
    pub inserted: Option<String>,
    /// And the edit leaves them out.
    pub inserted_cut: bool,
    pub issue: Option<String>,
    pub group: Option<usize>,
    /// The reading the edit keeps, in the recording.
    pub span: Option<(f64, f64)>,
    /// To be recorded again.
    pub pickup: bool,
    /// What the edit takes out between the kept word before this one and
    /// this one.
    pub mark: Option<MarkView>,
    /// The pauses just before this word: a long one, a tightened one, or one
    /// the person added.
    pub pauses: Vec<PauseView>,
    pub wildcard: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseView {
    /// "long" (can be tightened), "shortened", "added".
    pub kind: &'static str,
    /// How long it is in the edit now.
    pub seconds: f64,
    /// How long it was as recorded; for an added pause, nothing.
    pub was: f64,
    /// The silence, in the recording.
    pub start: f64,
    pub end: f64,
    /// The edit in the list that made it, when one did.
    pub edit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkView {
    /// "cut" (by hand), "added" (added words cut), "retake" (earlier takes
    /// cut), "join" (the comp switches takes).
    pub kind: &'static str,
    pub seconds: f64,
    /// The edit in the list that made it, when one did.
    pub edit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueView {
    pub id: String,
    /// "divergence" or "retake".
    pub kind: &'static str,
    pub class: Option<Class>,
    pub label: String,
    pub start: f64,
    pub end: f64,
    pub from: usize,
    pub to: usize,
    pub expected: String,
    pub heard: String,
    pub confidence: f32,
    pub resolution: Resolution,
    pub status: Option<GroupStatus>,
    pub why: String,
    /// Added words, which can be cut.
    pub can_cut: bool,
    /// Added words the person can say were a retake after all.
    pub can_retake: bool,
    /// A retake the chapter's own recording has more than one take of, which
    /// can be a repetition meant to be there, or no retake at all.
    pub repeated: bool,
    pub group: Option<usize>,
    /// Open divergences just like this one, itself included, which one
    /// decision can settle together.
    pub alike: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterView {
    pub class: Class,
    pub label: &'static str,
    pub shown: bool,
    pub count: usize,
}

/// A retake as the timeline shows it: every take of its words, lined up
/// under where the comp puts them in the edit.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeFolder {
    pub group: usize,
    pub id: String,
    pub status: GroupStatus,
    pub label: String,
    /// Script words `from..to`.
    pub from: usize,
    pub to: usize,
    /// Where the group starts in the edit.
    pub at: f64,
    /// Per word, the stretch of the edit it fills, or none where the comp has
    /// no reading of it (or every take is kept, and there is no comp).
    pub columns: Vec<Option<(f64, f64)>>,
    pub lanes: Vec<TakeLane>,
    /// Per word, the lane the comp takes it from.
    pub owner: Vec<Option<usize>>,
    pub suggested: Vec<Option<usize>>,
    /// Script indices of the first word after each change of take.
    pub joins: Vec<usize>,
    /// The comp's runs of words from one take, with their edges in time.
    pub segments: Vec<SegmentView>,
    pub doubtful: bool,
}

/// A run of a comp's words from one take, as its edges can be moved.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentView {
    pub member: usize,
    /// Script words `from..to`.
    pub from: usize,
    pub to: usize,
    /// Where it starts and ends in the recording, and how far either edge
    /// may go.
    pub start: f64,
    pub end: f64,
    pub reach: (f64, f64),
    pub trimmed_start: bool,
    pub trimmed_end: bool,
    /// Where it starts and ends in the edit.
    pub at: f64,
    pub until: f64,
    /// Which stretch of the group it was read in: two segments meet at a
    /// changeover only within one.
    pub stretch: usize,
}

/// The edit and one retake's folder as a trim or a slide being dragged
/// would leave them.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub map: Vec<Placed>,
    pub edit_duration: f64,
    pub folder: TakeFolder,
}

pub(crate) fn preview(a: &Analysis, d: &edit::Decisions, doc: &ScriptDoc, group: usize) -> Preview {
    let map = EditMap::new(&d.pieces(a));
    let owners = d.owners(a, doc.words.len());
    Preview {
        edit_duration: map.duration(),
        folder: take_folder(a, d, doc, &map, &owners, group),
        map: map.placed,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeLane {
    pub member: usize,
    pub number: usize,
    /// Per word, the stretch of the recording this take spent on it, up to
    /// the next word it read; none where it did not read it.
    pub reads: Vec<Option<(f64, f64)>>,
    /// Script indices of words this take misread or skipped.
    pub misread: Vec<usize>,
    pub truncated: bool,
    pub level_offset_db: f32,
}

/// One thing the person decided, as the list of edits shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditView {
    pub id: String,
    /// "cut", "script", "pickup", "takes", "retake", "pause", "heard",
    /// "said", "recorded".
    pub kind: &'static str,
    pub label: String,
    /// In the recording.
    pub at: f64,
}

/// What a person can do in the window. Times are on the timeline shown;
/// word indices are script indices, and `take`'s `to` is the last word
/// taken, not one past it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Input {
    OpenSettings,
    DownloadModel { id: String },
    CancelDownload { id: String },
    RemoveModel { id: String },
    ChooseTranscriber { id: String },
    ShowChapters,
    OpenChapter { path: String },
    ForgetChapter { path: String },
    NewChapter,
    SetScript { text: String },
    Analyse,
    EditScript,
    BackToEditor,
    SelectIssue { id: Option<String> },
    #[serde(rename_all = "camelCase")]
    Step { delta: i32, open_only: bool },
    Resolve { id: String, resolution: Resolution },
    ResolveAlike { id: String, resolution: Resolution },
    MarkRetake { id: String },
    NotRetake { group: usize },
    ToggleFilter { class: Class },
    Take { group: usize, member: usize, from: usize, to: usize },
    TakeAll { group: usize, member: usize },
    Nudge { group: usize, at: usize, direction: i32 },
    Trim { group: usize, member: usize, from: usize, to: usize, side: Side, at: f64 },
    Slide { group: usize, member: usize, from: usize, to: usize, by: f64 },
    SetWaveform { waveform: Waveform },
    AskSaid { from: f64, to: f64 },
    AskSaidAt { id: String },
    Said { text: String },
    CancelSaid,
    PlaySaid,
    ResetGroup { group: usize },
    SetGroupStatus { group: usize, status: GroupStatus },
    Hear { hear: Hear },
    Cut { from: f64, to: f64 },
    Restore { from: f64, to: f64 },
    AskTake { from: usize, to: usize },
    AskTakeAt { id: String },
    AskOn,
    StartTake,
    StopTake,
    CancelTake,
    ListTake,
    PlayTakeWords,
    ShortenPause { start: f64, end: f64, keep: Option<f64> },
    ShortenAllPauses,
    AddPause { at: f64 },
    SetPauseSettings { settings: PauseSettings },
    RemoveEdit { id: String },
    Undo,
    Redo,
    PlayIssue { id: String },
    PlayFrom { seconds: f64 },
    PlayRange { from: f64, to: f64 },
    Stop,
    Export { level: bool },
    DismissNotice,
}

impl From<Input> for Msg {
    fn from(input: Input) -> Self {
        match input {
            Input::OpenSettings => Msg::OpenSettings,
            Input::DownloadModel { id } => Msg::DownloadModel(id),
            Input::CancelDownload { id } => Msg::CancelDownload(id),
            Input::RemoveModel { id } => Msg::RemoveModel(id),
            Input::ChooseTranscriber { id } => Msg::ChooseTranscriber(id),
            Input::ShowChapters => Msg::ShowChapters,
            Input::OpenChapter { path } => Msg::OpenChapter(path.into()),
            Input::ForgetChapter { path } => Msg::ForgetChapter(path.into()),
            Input::NewChapter => Msg::NewChapter,
            Input::SetScript { text } => Msg::SetScript(text),
            Input::Analyse => Msg::Analyse,
            Input::EditScript => Msg::EditScript,
            Input::BackToEditor => Msg::BackToEditor,
            Input::SelectIssue { id } => Msg::SelectIssue(id),
            Input::Step { delta, open_only } => Msg::Step { delta, open_only },
            Input::Resolve { id, resolution } => Msg::Resolve { id, resolution },
            Input::ResolveAlike { id, resolution } => Msg::ResolveAlike { id, resolution },
            Input::MarkRetake { id } => Msg::MarkRetake(id),
            Input::NotRetake { group } => Msg::NotRetake(group),
            Input::ToggleFilter { class } => Msg::ToggleFilter(class),
            Input::Take { group, member, from, to } => Msg::Take { group, member, from, to },
            Input::TakeAll { group, member } => Msg::TakeAll { group, member },
            Input::Nudge { group, at, direction } => Msg::Nudge { group, at, direction },
            Input::Trim { group, member, from, to, side, at } => Msg::Trim { group, member, from, to, side, at },
            Input::Slide { group, member, from, to, by } => Msg::Slide { group, member, from, to, by },
            Input::SetWaveform { waveform } => Msg::SetWaveform(waveform),
            Input::AskSaid { from, to } => Msg::AskSaid { from, to },
            Input::AskSaidAt { id } => Msg::AskSaidAt(id),
            Input::Said { text } => Msg::Said(text),
            Input::CancelSaid => Msg::CancelSaid,
            Input::PlaySaid => Msg::PlaySaid,
            Input::ResetGroup { group } => Msg::ResetGroup(group),
            Input::SetGroupStatus { group, status } => Msg::SetGroupStatus { group, status },
            Input::Hear { hear } => Msg::Hear(hear),
            Input::Cut { from, to } => Msg::Cut { from, to },
            Input::Restore { from, to } => Msg::Restore { from, to },
            Input::AskTake { from, to } => Msg::AskTake { from, to },
            Input::AskTakeAt { id } => Msg::AskTakeAt(id),
            Input::AskOn => Msg::AskOn,
            Input::StartTake => Msg::StartTake,
            Input::StopTake => Msg::StopTake,
            Input::CancelTake => Msg::CancelTake,
            Input::ListTake => Msg::ListTake,
            Input::PlayTakeWords => Msg::PlayTakeWords,
            Input::ShortenPause { start, end, keep } => Msg::ShortenPause { start, end, keep },
            Input::ShortenAllPauses => Msg::ShortenAllPauses,
            Input::AddPause { at } => Msg::AddPause { at },
            Input::SetPauseSettings { settings } => Msg::SetPauseSettings(settings),
            Input::RemoveEdit { id } => Msg::RemoveEdit(id),
            Input::Undo => Msg::Undo,
            Input::Redo => Msg::Redo,
            Input::PlayIssue { id } => Msg::PlayIssue(id),
            Input::PlayFrom { seconds } => Msg::PlayFrom(seconds),
            Input::PlayRange { from, to } => Msg::PlayRange { from, to },
            Input::Stop => Msg::Stop,
            Input::Export { level } => Msg::Export { level },
            Input::DismissNotice => Msg::DismissNotice,
        }
    }
}

fn models(model: &Model) -> Vec<ModelView> {
    let chosen = transcriber(&model.settings.transcriber).unwrap_or(&WAV2VEC2_READING).id;
    TRANSCRIBERS
        .iter()
        .map(|t| {
            let (state, fraction, error) = match model.fetching.get(t.id) {
                Some(Fetch::Running { fraction, .. }) => ("downloading", *fraction, None),
                _ if model.installed.contains(t.id) => ("installed", 1.0, None),
                Some(Fetch::Failed(message)) => ("failed", 0.0, Some(message.clone())),
                None => ("missing", 0.0, None),
            };
            ModelView {
                id: t.id,
                name: t.name,
                maker: t.maker,
                summary: t.summary,
                licence: t.licence,
                source: t.source,
                bytes: t.bytes(),
                state,
                fraction,
                error,
                chosen: t.id == chosen,
                aligner: t.id == WAV2VEC2_READING.id,
            }
        })
        .collect()
}

pub(crate) fn build(model: &Model) -> View {
    // The name of a file there is, or what the chapter is called.
    let name = |p: &std::path::PathBuf| {
        let name = if model.scripted() { p.file_stem() } else { p.file_name() };
        name.map(|n| n.to_string_lossy().into_owned())
    };
    View {
        revision: model.revision,
        screen: match model.screen {
            Screen::Chapters => "chapters",
            Screen::Setup => "setup",
            Screen::Editor => "editor",
        },
        recording: model.recording.as_ref().map(|p| p.to_string_lossy().into_owned()),
        recording_name: model.recording.as_ref().and_then(name),
        script: model.script.clone(),
        model_installed: model.ready_transcriber().is_some(),
        models: models(model),
        waveform: model.settings.waveform,
        has_project: model.project.is_some(),
        status: match &model.status {
            Status::Idle => StatusView::Idle,
            Status::Working { phase, fraction } => StatusView::Working { label: phase.label(), fraction: *fraction },
            Status::Failed(message) => StatusView::Failed { message: message.clone() },
        },
        notice: model.notice.clone(),
        export: match &model.export {
            ExportStatus::Idle => ExportView::Idle,
            ExportStatus::Working => ExportView::Working,
            ExportStatus::Done { edited, processed } => ExportView::Done {
                edited: edited.to_string_lossy().into_owned(),
                processed: processed.as_ref().map(|p| p.to_string_lossy().into_owned()),
            },
            ExportStatus::Failed(message) => ExportView::Failed { message: message.clone() },
        },
        playing: model.playing,
        window_active: model.window_active,
        drag_over: model.drag_over,
        chapters: if model.screen == Screen::Chapters { model.chapters.clone() } else { Vec::new() },
        editor: match (&model.project, &model.doc) {
            (Some(p), Some(doc)) if model.screen == Screen::Editor => Some(editor(model, p, doc)),
            _ => None,
        },
    }
}

fn editor(model: &Model, p: &Project, doc: &ScriptDoc) -> EditorView {
    let a = &p.analysis;
    let d = &p.decisions;
    let map = &model.map;
    let owners = d.owners(a, doc.words.len());
    let live: Vec<&Divergence> = a.divergences.iter().filter(|x| d.live(a, x, &owners)).collect();
    let kept = |s: f64, e: f64| map.to_edit((s + e) / 2.0).is_some();

    let mut words: Vec<WordView> = doc
        .words
        .iter()
        .enumerate()
        .map(|(w, sw)| {
            let span = owners[w].and_then(|k| a.passes[k].read(w)).map(|r| (r.start, r.end));
            WordView {
                raw: sw.raw.clone(),
                before: sw.before.clone(),
                state: match span {
                    None => "unread",
                    Some((s, e)) if !kept(s, e) => "cut",
                    Some(_) => "read",
                },
                class: None,
                heard: None,
                inserted: None,
                inserted_cut: false,
                issue: None,
                group: None,
                span,
                pickup: d.pickups.iter().any(|&(f, t)| (f..t).contains(&w)),
                mark: None,
                pauses: Vec::new(),
                wildcard: sw.wildcard,
            }
        })
        .collect();
    for (k, g) in a.groups.iter().enumerate() {
        for word in &mut words[g.from..g.to] {
            word.group = Some(k);
            if d.status(g) == GroupStatus::Open && word.state == "read" {
                word.state = "retake";
            }
        }
    }
    for x in &live {
        let resolution = d.resolution(&x.id);
        if resolution == Resolution::Misheard {
            // Read as written: the words keep their state and lose the
            // flag, and only the id stays, so a click still finds it.
            if x.kind != Kind::Insertion {
                for word in &mut words[x.from..x.to] {
                    word.issue = Some(x.id.clone());
                }
            }
            continue;
        }
        let state = if resolution == Resolution::Open { "issue" } else { "resolved" };
        match x.kind {
            Kind::Insertion => {
                if let Some(word) = words.get_mut(x.from) {
                    word.inserted = Some(x.heard.clone());
                    word.inserted_cut = !kept(x.start, x.end);
                    word.issue.get_or_insert_with(|| x.id.clone());
                }
            }
            Kind::Substitution | Kind::Deletion => {
                for word in &mut words[x.from..x.to] {
                    if word.state != "cut" {
                        word.state = state;
                    }
                    word.class = Some(x.class);
                    word.issue = Some(x.id.clone());
                    word.pickup |= resolution == Resolution::KeepScript;
                    if x.kind == Kind::Substitution {
                        word.heard = Some(x.heard.clone());
                    }
                }
            }
        }
    }
    marks(&mut words, p, map, &owners);
    pauses(&mut words, p, &model.pauses);
    if model.hear == Hear::Original {
        // The original is the chapter's own recording, and a word the edit
        // takes from a take is on it where the chapter read it, if it did.
        for (w, word) in words.iter_mut().enumerate() {
            if owners[w].is_some_and(|k| a.passes[k].take.is_some()) {
                let own = a.passes.iter().rev().filter(|p| p.take.is_none()).find_map(|p| p.read(w));
                word.span = own.map(|r| (r.start, r.end));
            }
        }
    }

    // How many open divergences share each kind and words, counted once
    // rather than per issue, which on a long chapter would be quadratic.
    let mut open_alike: std::collections::HashMap<(Kind, String, String), usize> = std::collections::HashMap::new();
    for x in &live {
        if d.resolution(&x.id) == Resolution::Open {
            *open_alike.entry(crate::alike_key(doc, x)).or_default() += 1;
        }
    }
    let alike = |x: &Divergence| {
        let open = open_alike.get(&crate::alike_key(doc, x)).copied().unwrap_or(0);
        open + usize::from(d.resolution(&x.id) != Resolution::Open)
    };
    let divergence = |x: &&Divergence| IssueView {
        id: x.id.clone(),
        kind: "divergence",
        class: Some(x.class),
        label: x.class.label().to_string(),
        start: x.start,
        end: x.end,
        from: x.from,
        to: x.to,
        expected: if x.from < x.to { doc.excerpt(x.from, x.to) } else { String::new() },
        heard: x.heard.clone(),
        confidence: x.confidence,
        resolution: d.resolution(&x.id),
        status: None,
        why: x.why.clone(),
        can_cut: x.kind == Kind::Insertion,
        can_retake: x.kind == Kind::Insertion && x.class != Class::Disfluency,
        repeated: false,
        group: None,
        alike: alike(x),
    };
    let (shown, hidden): (Vec<&Divergence>, Vec<&Divergence>) = live.iter().partition(|x| !model.hidden.contains(&x.class));
    let mut issues: Vec<IssueView> = shown.iter().map(divergence).collect();
    let hidden_issues: Vec<IssueView> = hidden.iter().map(divergence).collect();
    for (k, g) in a.groups.iter().enumerate() {
        let (start, end) = edit::group_region(a, g).unwrap_or((0.0, 0.0));
        issues.push(IssueView {
            id: g.id.clone(),
            kind: "retake",
            class: None,
            label: format!("retake · {} takes", g.passes.len()),
            start,
            end,
            from: g.from,
            to: g.to,
            expected: doc.excerpt(g.from, g.to),
            heard: String::new(),
            confidence: g.confidence,
            resolution: Resolution::Open,
            status: Some(d.status(g)),
            why: g.notes.join(" "),
            can_cut: false,
            can_retake: false,
            repeated: g.passes.iter().filter(|&&k| a.passes[k].take.is_none()).count() > 1,
            group: Some(k),
            alike: 1,
        });
    }
    issues.sort_by(|x, y| x.start.total_cmp(&y.start));

    let open = issues
        .iter()
        .filter(|i| match i.status {
            Some(s) => s == GroupStatus::Open,
            None => i.resolution == Resolution::Open,
        })
        .count();
    let filters = Class::ALL
        .iter()
        .map(|&class| FilterView {
            class,
            label: class.label(),
            shown: !model.hidden.contains(&class),
            count: live.iter().filter(|x| x.class == class).count(),
        })
        .collect();
    let script_edits = a
        .divergences
        .iter()
        .filter(|x| d.resolution(&x.id) == Resolution::AcceptRead && d.live(a, x, &owners))
        .count();

    let take = |wanted: &Wanted, stage| {
        let words = doc.words.len();
        let (on, (a, from, to, b)) = match *wanted {
            Wanted::Again { from, to, .. } => (false, (from.saturating_sub(TAKE_CONTEXT), from, to, (to + TAKE_CONTEXT).min(words))),
            Wanted::On { from } => (true, (0, from, words, words)),
        };
        TakeView {
            on,
            // With the line breaks between the two where the script goes on.
            before: match doc.words.get(from) {
                Some(w) if on && from > 0 => format!("{}{}", doc.excerpt(a, from), w.before),
                _ if a < from => doc.excerpt(a, from),
                _ => String::new(),
            },
            text: doc.excerpt(from, to),
            after: if to < b { doc.excerpt(to, b) } else { String::new() },
            stage,
            microphone: None,
            problem: None,
            can_play: model.words_to_play(wanted).and_then(|(from, to)| model.words_in_edit(from, to)).is_some(),
        }
    };
    EditorView {
        duration: a.duration,
        take_starts: a.takes.iter().map(|t| t.start).collect(),
        edit_duration: map.duration(),
        hear: model.hear,
        map: map.placed.clone(),
        removed: removed(map, a.duration),
        cuts: d.cuts.clone(),
        envelope: if model.envelope.is_empty() { 0 } else { model.envelopes },
        model: p.model.clone(),
        word_count: doc.words.len(),
        words,
        after: doc.after.clone(),
        open,
        resolved: issues.len() - open,
        issues,
        hidden_issues,
        selected: model.selected.clone(),
        filters,
        takes: takes(p, doc, map, &owners),
        edits: edits(p, doc),
        can_undo: !model.undo.is_empty(),
        can_redo: !model.redo.is_empty(),
        punch_list: edit::punch_list(doc, a, d),
        script_edits,
        removed_sec: (a.duration - map.duration()).max(0.0),
        unread_words: a.unread.iter().map(|(x, y)| y - x).sum(),
        clarity: a.clarity.exp().clamp(0.0, 1.0),
        pause_settings: model.settings.pauses,
        long_pauses: model.pauses.iter().filter(|x| x.shortened.is_none()).count(),
        take: match &model.take {
            Some(t) => Some(TakeView {
                microphone: t.microphone.clone(),
                problem: t.problem.clone(),
                ..take(&t.wanted, match t.stage {
                    TakeStage::Waiting => "waiting",
                    TakeStage::Recording => "recording",
                    TakeStage::Finishing => "finishing",
                    TakeStage::Unplaced => "unplaced",
                })
            }),
            None => model.placing().map(|wanted| take(wanted, "placing")),
        },
        unfinished: model.resume().is_some(),
        said: model.said.as_ref().map(|s| SaidView { start: s.start, end: s.end, heard: s.heard.clone() }),
    }
}

/// The stretches of `0..duration` no piece of the edit plays. Room tone in
/// an added pause does not count as playing the stretch it came from.
fn removed(map: &EditMap, duration: f64) -> Vec<(f64, f64)> {
    let mut kept: Vec<(f64, f64)> = map.placed.iter().filter(|p| p.fill.is_none()).map(|p| (p.start, p.end)).collect();
    kept.sort_by(|x, y| x.0.total_cmp(&y.0));
    let mut out = Vec::new();
    let mut cursor = 0.0;
    // A take the edit plays lies after the recording, and takes nothing out
    // of it.
    for (s, e) in kept.into_iter().filter(|k| k.0 < duration) {
        if s > cursor + 1e-3 {
            out.push((cursor, s));
        }
        cursor = f64::max(cursor, e);
    }
    if duration > cursor + 1e-3 {
        out.push((cursor, duration));
    }
    out
}

/// Mark each kept word with what the edit took out just before it: a cut in
/// the text is otherwise invisible, and the person needs to see where the
/// edit joins to judge it.
fn marks(words: &mut [WordView], p: &Project, map: &EditMap, owners: &[Option<usize>]) {
    let a = &p.analysis;
    let d = &p.decisions;
    let mut previous: Option<(usize, f64)> = None;
    for w in 0..words.len() {
        let Some((start, end)) = words[w].span else { continue };
        if words[w].state == "cut" {
            continue;
        }
        if let Some((pw, prev_end)) = previous {
            let same_pass = owners[pw] == owners[w];
            let mark = if same_pass && start >= prev_end {
                let in_edit = map.to_edit(start).zip(map.to_edit(prev_end)).map_or(0.0, |(b, a)| b - a);
                // A tightened pause shows as a pause, not as a cut.
                let tightened: f64 = d
                    .shortened
                    .iter()
                    .filter(|s| s.start >= prev_end - 0.05 && s.end <= start + 0.05)
                    .map(|s| (s.end - s.start - s.keep).max(0.0))
                    .sum();
                let taken = (start - prev_end) - in_edit - tightened;
                (taken > MARK_MIN_SEC).then(|| {
                    let between = |x: f64, y: f64| x < start && y > prev_end;
                    let (kind, edit) = if let Some(i) = d.cuts.iter().position(|&(x, y)| between(x, y)) {
                        ("cut", Some(format!("cut:{i}")))
                    } else if let Some(x) = a.divergences.iter().find(|x| {
                        x.kind == Kind::Insertion && d.resolution(&x.id) == Resolution::Cut && between(x.start, x.end)
                    }) {
                        ("added", Some(format!("res:{}", x.id)))
                    } else if let Some(g) = a.groups.iter().find(|g| (g.from..g.to).contains(&w)) {
                        ("retake", Some(format!("group:{}", g.id)))
                    } else {
                        ("cut", None)
                    };
                    MarkView { kind, seconds: taken, edit }
                })
            } else {
                let group = a.groups.iter().find(|g| (g.from..g.to).contains(&w));
                Some(MarkView { kind: "join", seconds: 0.0, edit: group.map(|g| format!("group:{}", g.id)) })
            };
            words[w].mark = mark;
        }
        previous = Some((w, end));
    }
}

/// Put each pause on the word it comes before: the kept word that starts
/// first once the silence is over.
fn pauses(words: &mut [WordView], p: &Project, pauses: &[edit::Pause]) {
    let mut starts: Vec<(f64, usize)> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| w.state != "cut")
        .filter_map(|(i, w)| w.span.map(|s| (s.0, i)))
        .collect();
    starts.sort_by(|x, y| x.0.total_cmp(&y.0));
    // In the same recording: the one after the chapter's last word is not
    // before the first of a take.
    let a = &p.analysis;
    let word_after = |t: f64| {
        let (start, w) = *starts.get(starts.partition_point(|s| s.0 < t))?;
        (a.holds(t) && a.take_at(start) == a.take_at(t)).then_some(w)
    };
    let d = &p.decisions;
    for x in pauses {
        let Some(w) = word_after(x.end - 0.05) else { continue };
        let view = match x.shortened.and_then(|i| d.shortened.get(i).map(|s| (i, s))) {
            Some((i, s)) => PauseView {
                kind: "shortened",
                seconds: s.keep,
                was: s.end - s.start,
                start: s.start,
                end: s.end,
                edit: Some(format!("pause:{i}")),
            },
            None => PauseView { kind: "long", seconds: x.end - x.start, was: x.end - x.start, start: x.start, end: x.end, edit: None },
        };
        words[w].pauses.push(view);
    }
    for (i, x) in d.added.iter().enumerate() {
        let Some(w) = word_after(x.at - 1e-3) else { continue };
        words[w].pauses.push(PauseView {
            kind: "added",
            seconds: x.seconds,
            was: 0.0,
            start: x.at,
            end: x.at,
            edit: Some(format!("added:{i}")),
        });
    }
}

fn takes(p: &Project, doc: &ScriptDoc, map: &EditMap, owners: &[Option<usize>]) -> Vec<TakeFolder> {
    (0..p.analysis.groups.len()).map(|k| take_folder(&p.analysis, &p.decisions, doc, map, owners, k)).collect()
}

/// Retake `k`'s takes, lined up under its comp.
fn take_folder(a: &Analysis, d: &edit::Decisions, doc: &ScriptDoc, map: &EditMap, owners: &[Option<usize>], k: usize) -> TakeFolder {
    let g = &a.groups[k];
    let status = d.status(g);
    let owner = d.owner(g);
    let comped = status != GroupStatus::Rejected;
    // Each comp word fills the edit from where it starts to where
    // the next one does, so the columns tile the comp with its
    // pauses, and a take drawn into them keeps its own pauses too.
    let starts: Vec<Option<f64>> = (g.from..g.to)
        .map(|w| {
            let r = owners[w].and_then(|o| a.passes[o].read(w))?;
            map.to_edit(r.start)
        })
        .collect();
    let columns: Vec<Option<(f64, f64)>> = (g.from..g.to)
        .enumerate()
        .map(|(i, w)| {
            if !comped {
                return None;
            }
            let start = starts[i]?;
            let r = owners[w].and_then(|o| a.passes[o].read(w))?;
            let end = starts.get(i + 1).copied().flatten().filter(|&e| e > start).or_else(|| map.to_edit(r.end))?;
            Some((start, end.max(start + 0.01)))
        })
        .collect();
    let lanes = g
        .passes
        .iter()
        .enumerate()
        .map(|(m, &pk)| {
            let pass = &a.passes[pk];
            TakeLane {
                member: m,
                number: pass.number,
                reads: (g.from..g.to)
                    .map(|w| {
                        let r = pass.read(w)?;
                        let next = pass.read(w + 1).map(|n| n.start).filter(|&n| n > r.end);
                        Some((r.start, next.unwrap_or(r.end + r.gap_after.min(0.3))))
                    })
                    .collect(),
                misread: a
                    .divergences
                    .iter()
                    .filter(|x| x.pass == pk && x.kind != Kind::Insertion && x.from >= g.from && x.from < g.to)
                    .flat_map(|x| x.from..x.to.max(x.from + 1))
                    .collect(),
                truncated: pass.truncated,
                level_offset_db: pass.level_offset_db,
            }
        })
        .collect();
    let segments = if comped {
        d.comp_segments(a, g)
            .into_iter()
            .map(|s| SegmentView {
                member: s.member,
                from: s.from,
                to: s.to,
                start: s.start,
                end: s.end,
                reach: s.reach,
                trimmed_start: s.trimmed_start,
                trimmed_end: s.trimmed_end,
                at: map.near(a, s.start),
                until: map.near(a, s.end),
                stretch: s.stretch,
            })
            .collect()
    } else {
        Vec::new()
    };
    let joins = (1..owner.len())
        .filter(|&i| matches!((owner[i - 1], owner[i]), (Some(x), Some(y)) if x != y))
        .map(|i| g.from + i)
        .collect();
    let at = starts.iter().flatten().copied().fold(f64::INFINITY, f64::min);
    let at = if at.is_finite() {
        at
    } else {
        edit::group_region(a, g).map_or(0.0, |(s, _)| map.near(a, s))
    };
    TakeFolder {
        group: k,
        id: g.id.clone(),
        status,
        label: short(doc, g.from, g.to),
        from: g.from,
        to: g.to,
        at,
        columns,
        lanes,
        owner,
        suggested: g.suggested.clone(),
        joins,
        segments,
        doubtful: g.doubtful,
    }
}

/// Script words as a short quotation.
///
/// The script's own quotation marks are trimmed off the ends, because every
/// label puts the excerpt in quotation marks of its own: Cut ““Slavery,”” is
/// harder to read than Cut “Slavery,”. Single quotation marks stay, because
/// they cannot be told from the apostrophe of “the boys’” or “’Tis”.
fn short(doc: &ScriptDoc, from: usize, to: usize) -> String {
    let quotes: &[char] = &['"', '“', '”'];
    if to - from <= LABEL_WORDS {
        doc.excerpt(from, to).trim_matches(quotes).to_string()
    } else {
        format!("{}…", doc.excerpt(from, from + LABEL_WORDS).trim_start_matches(quotes))
    }
}

/// Every decision the person made that changes the edit or the script, in
/// recording order, each with the id that takes it back.
pub(crate) fn edits(p: &Project, doc: &ScriptDoc) -> Vec<EditView> {
    let a = &p.analysis;
    let d = &p.decisions;
    let owners = d.owners(a, doc.words.len());
    let mut out = Vec::new();
    for (i, &(s, e)) in d.cuts.iter().enumerate() {
        let inside: Vec<usize> = (0..doc.words.len())
            .filter(|&w| {
                owners[w].and_then(|k| a.passes[k].read(w)).is_some_and(|r| (r.start + r.end) / 2.0 > s && (r.start + r.end) / 2.0 < e)
            })
            .collect();
        let label = match (inside.first(), inside.last()) {
            (Some(&f), Some(&l)) => format!("Cut “{}”", short(doc, f, l + 1)),
            _ => format!("Cut {:.1} s", e - s),
        };
        out.push(EditView { id: format!("cut:{i}"), kind: "cut", label, at: s });
    }
    for x in &a.divergences {
        let resolution = d.resolution(&x.id);
        let expected = || short(doc, x.from, x.to.max(x.from));
        // Recorded again since: the take is in the list instead.
        if matches!(resolution, Resolution::KeepScript | Resolution::AcceptRead) && !d.live(a, x, &owners) {
            continue;
        }
        let (kind, label) = match (resolution, x.kind) {
            (Resolution::Cut, _) => ("cut", format!("Cut “{}”", x.heard)),
            (Resolution::AcceptRead, Kind::Deletion) => ("script", format!("Script drops “{}”", expected())),
            (Resolution::AcceptRead, Kind::Insertion) => ("script", format!("Script adds “{}”", x.heard)),
            (Resolution::AcceptRead, Kind::Substitution) => ("script", format!("Script reads “{}”", x.heard)),
            (Resolution::KeepScript, Kind::Insertion) => ("pickup", format!("Re-record around “{}”", x.heard)),
            (Resolution::KeepScript, _) => ("pickup", format!("Re-record “{}”", expected())),
            (Resolution::Misheard, Kind::Insertion) => ("heard", format!("Not said: “{}”", x.heard)),
            (Resolution::Misheard, _) => ("heard", format!("Read right: “{}”", expected())),
            (Resolution::Open | Resolution::Ignore, _) => continue,
        };
        out.push(EditView { id: format!("res:{}", x.id), kind, label, at: x.start });
    }
    for g in &a.groups {
        let Some(decision) = d.groups.get(&g.id) else { continue };
        let changed = d.owner(g) != g.suggested || !d.trims(g).is_empty();
        let label = match (decision.status, changed) {
            (GroupStatus::Rejected, _) => format!("Kept every take of “{}”", short(doc, g.from, g.to)),
            (_, true) => format!("Takes changed in “{}”", short(doc, g.from, g.to)),
            _ => continue,
        };
        let at = edit::group_region(a, g).map_or(0.0, |r| r.0);
        out.push(EditView { id: format!("group:{}", g.id), kind: "takes", label, at });
    }
    for (i, &(f, t)) in d.pickups.iter().enumerate() {
        let at = (f..t).find_map(|w| owners[w].and_then(|k| a.passes[k].read(w))).map_or(0.0, |r| r.start);
        out.push(EditView { id: format!("pickup:{i}"), kind: "pickup", label: format!("Re-record “{}”", short(doc, f, t)), at });
    }
    for (i, r) in p.parts.recordings.iter().enumerate() {
        let (label, at) = match r.words {
            Some((f, t)) => {
                let own = a.passes.iter().filter(|k| k.take.is_none());
                let at = own.filter_map(|k| (f..t).find_map(|w| k.read(w))).map(|r| r.start).fold(f64::INFINITY, f64::min);
                (format!("Recorded “{}”", short(doc, f, t)), if at.is_finite() { at } else { 0.0 })
            }
            None => (format!("Recorded {:.1} s", r.seconds), 0.0),
        };
        out.push(EditView { id: format!("take:{i}"), kind: "recorded", label, at });
    }
    for (i, &t) in d.overrides.retakes.iter().enumerate() {
        out.push(EditView { id: format!("retake:{i}"), kind: "retake", label: "Marked as a retake".into(), at: t });
    }
    for (i, x) in d.shortened.iter().enumerate() {
        let label = format!("Pause {:.1} s → {:.1} s", x.end - x.start, x.keep);
        out.push(EditView { id: format!("pause:{i}"), kind: "pause", label, at: x.start });
    }
    for (i, x) in d.added.iter().enumerate() {
        let label = format!("Added a {:.1} s pause", x.seconds);
        out.push(EditView { id: format!("added:{i}"), kind: "pause", label, at: x.at });
    }
    for (i, x) in d.overrides.said.iter().enumerate() {
        let label = if x.text.is_empty() { "Said nothing".to_string() } else { format!("Said “{}”", x.text) };
        out.push(EditView { id: format!("said:{i}"), kind: "said", label, at: x.start });
    }
    for (i, &(t, _)) in d.overrides.not_retakes.iter().enumerate() {
        out.push(EditView { id: format!("notRetake:{i}"), kind: "retake", label: "Marked as read once".into(), at: t });
    }
    out.sort_by(|x, y| x.at.total_cmp(&y.at));
    out
}
