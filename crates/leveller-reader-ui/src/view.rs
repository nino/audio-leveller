//! The model as the webview sees it, and what the webview can send back.
//!
//! Everything the frontend draws is worked out here, once: which words carry
//! which marks, which issues are live, where each comp column starts, why a
//! comp is what it is. The frontend keeps only what is fleeting and local to
//! a gesture (a drag in progress, which ruler words are selected, which join
//! is highlighted) and sends the decision when the gesture ends.

use leveller_io::reader::Project;
use leveller_reader::analysis::{Class, Kind, RetakeGroup};
use leveller_reader::edit::{self, GroupStatus, PunchItem, Resolution, WhyLine};
use leveller_reader::script::ScriptDoc;
use serde::{Deserialize, Serialize};

use crate::{ENVELOPE_SEC, ExportStatus, Model, Msg, Screen, Status};

/// Columns of the overview waveform.
const OVERVIEW_COLUMNS: usize = 1600;
/// Columns of a lane's waveform per word.
const LANE_COLUMNS: usize = 10;
/// Points of the alignment ribbon per pass, at most.
const RIBBON_POINTS: usize = 400;
/// Context words either side of a group's contested words on its card.
const CARD_CONTEXT: usize = 2;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub revision: u64,
    pub screen: &'static str,
    pub recording: Option<String>,
    pub recording_name: Option<String>,
    pub script: String,
    pub model_installed: bool,
    /// An analysis is open, so the setup screen can go back to it.
    pub has_project: bool,
    pub status: StatusView,
    pub notice: Option<String>,
    pub export: ExportView,
    pub playing: bool,
    pub window_active: bool,
    pub drag_over: bool,
    pub editor: Option<EditorView>,
    pub retakes: Option<RetakesView>,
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
    pub duration: f64,
    pub model: String,
    pub word_count: usize,
    pub words: Vec<WordView>,
    pub after: String,
    /// `[min, max]` per column of the whole recording.
    pub overview: Vec<[f32; 2]>,
    /// Per pass, `[seconds, word]` points of script position against time.
    pub ribbon: Vec<Vec<[f64; 2]>>,
    pub issues: Vec<IssueView>,
    pub selected: Option<String>,
    pub filters: Vec<FilterView>,
    pub open: usize,
    pub resolved: usize,
    pub punch_list: Vec<PunchItem>,
    pub script_edits: usize,
    pub removed_sec: f64,
    pub unread_words: usize,
    /// How well the model could hear the recording at all, 0 to 1.
    pub clarity: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WordView {
    pub raw: String,
    pub before: String,
    /// "read", "unread", "issue", "resolved", "retake".
    pub state: &'static str,
    pub class: Option<Class>,
    /// What was heard instead, drawn as a ghost above the word.
    pub heard: Option<String>,
    /// Words added before this one, as heard.
    pub inserted: Option<String>,
    pub issue: Option<String>,
    pub group: Option<usize>,
    /// When the kept reading of the word starts, for clicking to play.
    pub at: Option<f64>,
    pub wildcard: bool,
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
    pub can_cut: bool,
    /// Added words the person can say were a retake after all.
    pub can_retake: bool,
    pub group: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterView {
    pub class: Class,
    pub label: &'static str,
    pub shown: bool,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetakesView {
    pub groups: Vec<GroupSummary>,
    pub active: usize,
    pub card: Option<CardView>,
    pub floor: f32,
    pub open: usize,
    pub joins: usize,
    pub removed_sec: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupSummary {
    pub index: usize,
    pub label: String,
    pub status: GroupStatus,
    pub stitched: bool,
    pub confidence: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CardView {
    pub index: usize,
    pub id: String,
    /// Script words `from..to` shown on the card.
    pub from: usize,
    pub to: usize,
    pub words: Vec<String>,
    /// Column edges in percent, one more than words.
    pub x: Vec<f64>,
    pub lanes: Vec<LaneView>,
    /// For each shown word, the member (lane) the comp takes it from.
    pub owner: Vec<Option<usize>>,
    pub suggested: Vec<Option<usize>>,
    pub segments: Vec<SegmentView>,
    pub joins: Vec<JoinView>,
    pub why: Vec<WhyLine>,
    pub notes: Vec<String>,
    pub status: GroupStatus,
    pub confidence: f32,
    pub doubtful: bool,
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaneView {
    pub member: usize,
    pub number: usize,
    /// Words of the card it read, `from..to`, in card-local indices.
    pub from: usize,
    pub to: usize,
    pub start: f64,
    pub duration: f64,
    pub truncated: bool,
    pub level_offset_db: f32,
    /// Card-local word index, and what was heard.
    pub divergences: Vec<(usize, String)>,
    pub fillers: Vec<(usize, String)>,
    /// Per card-local word: the peaks of its audio, or empty where the pass
    /// did not read it.
    pub peaks: Vec<Vec<f32>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentView {
    pub member: usize,
    pub from: usize,
    pub to: usize,
    pub manual: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinView {
    /// Card-local index of the first word after the join.
    pub at: usize,
    /// It lands on the first word of a mid-sentence restart.
    pub restart: bool,
}

/// What a person can do in the window. Word indices in comp inputs are
/// script indices, not card-local ones.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Input {
    SetScript { text: String },
    Analyse,
    EditScript,
    Show { screen: String },
    SelectIssue { id: Option<String> },
    #[serde(rename_all = "camelCase")]
    Step { delta: i32, open_only: bool },
    Resolve { id: String, resolution: Resolution },
    MarkRetake { id: String },
    NotRetake { group: usize },
    ToggleFilter { class: Class },
    SelectGroup { group: usize },
    StepGroup { delta: i32 },
    Take { group: usize, member: usize, from: usize, to: usize },
    TakeAll { group: usize, member: usize },
    Nudge { group: usize, at: usize, direction: i32 },
    ResetGroup { group: usize },
    SetGroupStatus { group: usize, status: GroupStatus },
    BulkApply,
    SetFloor { floor: f32 },
    PlayIssue { id: String },
    PlayFrom { seconds: f64 },
    PlayComp { group: usize },
    PlayJoin { group: usize, at: usize },
    Stop,
    Export { level: bool },
    DismissNotice,
}

impl From<Input> for Msg {
    fn from(input: Input) -> Self {
        match input {
            Input::SetScript { text } => Msg::SetScript(text),
            Input::Analyse => Msg::Analyse,
            Input::EditScript => Msg::EditScript,
            Input::Show { screen } => Msg::Show(match screen.as_str() {
                "retakes" => Screen::Retakes,
                "setup" => Screen::Setup,
                _ => Screen::Editor,
            }),
            Input::SelectIssue { id } => Msg::SelectIssue(id),
            Input::Step { delta, open_only } => Msg::Step { delta, open_only },
            Input::Resolve { id, resolution } => Msg::Resolve { id, resolution },
            Input::MarkRetake { id } => Msg::MarkRetake(id),
            Input::NotRetake { group } => Msg::NotRetake(group),
            Input::ToggleFilter { class } => Msg::ToggleFilter(class),
            Input::SelectGroup { group } => Msg::SelectGroup(group),
            Input::StepGroup { delta } => Msg::StepGroup(delta),
            Input::Take { group, member, from, to } => Msg::Take { group, member, from, to },
            Input::TakeAll { group, member } => Msg::TakeAll { group, member },
            Input::Nudge { group, at, direction } => Msg::Nudge { group, at, direction },
            Input::ResetGroup { group } => Msg::ResetGroup(group),
            Input::SetGroupStatus { group, status } => Msg::SetGroupStatus { group, status },
            Input::BulkApply => Msg::BulkApply,
            Input::SetFloor { floor } => Msg::SetFloor(floor),
            Input::PlayIssue { id } => Msg::PlayIssue(id),
            Input::PlayFrom { seconds } => Msg::PlayFrom(seconds),
            Input::PlayComp { group } => Msg::PlayComp(group),
            Input::PlayJoin { group, at } => Msg::PlayJoin { group, at },
            Input::Stop => Msg::Stop,
            Input::Export { level } => Msg::Export { level },
            Input::DismissNotice => Msg::DismissNotice,
        }
    }
}

pub(crate) fn build(model: &Model) -> View {
    let name = |p: &std::path::PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned());
    View {
        revision: model.revision,
        screen: match model.screen {
            Screen::Setup => "setup",
            Screen::Editor => "editor",
            Screen::Retakes => "retakes",
        },
        recording: model.recording.as_ref().map(|p| p.to_string_lossy().into_owned()),
        recording_name: model.recording.as_ref().and_then(name),
        script: model.script.clone(),
        model_installed: model.model_installed,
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
        editor: match (&model.project, &model.doc) {
            (Some(p), Some(doc)) if model.screen != Screen::Setup => Some(editor(model, p, doc)),
            _ => None,
        },
        retakes: match (&model.project, &model.doc) {
            (Some(p), Some(doc)) if model.screen == Screen::Retakes => Some(retakes(model, p, doc)),
            _ => None,
        },
    }
}

fn editor(model: &Model, p: &Project, doc: &ScriptDoc) -> EditorView {
    let a = &p.analysis;
    let d = &p.decisions;
    let owners = d.owners(a, doc.words.len());
    let live: Vec<&leveller_reader::analysis::Divergence> =
        a.divergences.iter().filter(|x| d.live(x, &owners)).collect();

    let mut words: Vec<WordView> = doc
        .words
        .iter()
        .enumerate()
        .map(|(w, sw)| {
            let at = owners[w].and_then(|k| a.passes[k].read(w)).map(|r| r.start);
            WordView {
                raw: sw.raw.clone(),
                before: sw.before.clone(),
                state: if owners[w].is_some() { "read" } else { "unread" },
                class: None,
                heard: None,
                inserted: None,
                issue: None,
                group: None,
                at,
                wildcard: sw.wildcard,
            }
        })
        .collect();
    for (k, g) in a.groups.iter().enumerate() {
        for word in &mut words[g.from..g.to] {
            word.group = Some(k);
            if d.status(g) == GroupStatus::Open {
                word.state = "retake";
            }
        }
    }
    for x in &live {
        let resolution = d.resolution(&x.id);
        let state = if resolution == Resolution::Open { "issue" } else { "resolved" };
        match x.kind {
            Kind::Insertion => {
                if let Some(word) = words.get_mut(x.from) {
                    word.inserted = Some(x.heard.clone());
                    word.issue.get_or_insert_with(|| x.id.clone());
                }
            }
            Kind::Substitution | Kind::Deletion => {
                for word in &mut words[x.from..x.to] {
                    word.state = state;
                    word.class = Some(x.class);
                    word.issue = Some(x.id.clone());
                    if x.kind == Kind::Substitution {
                        word.heard = Some(x.heard.clone());
                    }
                }
            }
        }
    }

    let mut issues: Vec<IssueView> = live
        .iter()
        .filter(|x| !model.hidden.contains(&x.class))
        .map(|x| IssueView {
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
            group: None,
        })
        .collect();
    for (k, g) in a.groups.iter().enumerate() {
        let (start, end) = edit::group_region(a, g).unwrap_or((0.0, 0.0));
        issues.push(IssueView {
            id: g.id.clone(),
            kind: "retake",
            class: None,
            label: format!("retake · {} passes", g.passes.len()),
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
            group: Some(k),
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
        .filter(|x| d.resolution(&x.id) == Resolution::AcceptRead)
        .count();

    EditorView {
        duration: a.duration,
        model: p.model.clone(),
        word_count: doc.words.len(),
        words,
        after: doc.after.clone(),
        overview: overview(&model.envelope, a.duration),
        ribbon: a
            .passes
            .iter()
            .map(|pass| {
                let step = pass.words.len().div_ceil(RIBBON_POINTS).max(1);
                pass.words.iter().step_by(step).map(|r| [r.start, r.word as f64]).collect()
            })
            .collect(),
        open,
        resolved: issues.len() - open,
        issues,
        selected: model.selected.clone(),
        filters,
        punch_list: edit::punch_list(doc, a, d),
        script_edits,
        removed_sec: d.removed(a),
        unread_words: a.unread.iter().map(|(x, y)| y - x).sum(),
        clarity: a.clarity.exp().clamp(0.0, 1.0),
    }
}

fn overview(envelope: &[f32], duration: f64) -> Vec<[f32; 2]> {
    if envelope.is_empty() || duration <= 0.0 {
        return Vec::new();
    }
    let per = envelope.len().div_ceil(OVERVIEW_COLUMNS).max(1);
    envelope
        .chunks(per)
        .map(|c| {
            let peak = c.iter().copied().fold(0.0f32, f32::max);
            [-peak, peak]
        })
        .collect()
}

fn retakes(model: &Model, p: &Project, doc: &ScriptDoc) -> RetakesView {
    let a = &p.analysis;
    let d = &p.decisions;
    let groups: Vec<GroupSummary> = a
        .groups
        .iter()
        .enumerate()
        .map(|(k, g)| GroupSummary {
            index: k,
            label: doc.excerpt(g.from, (g.from + 6).min(g.to)),
            status: d.status(g),
            stitched: edit::segments(&d.owner(g), g.from).len() > 1,
            confidence: g.confidence,
        })
        .collect();
    let joins = a
        .groups
        .iter()
        .filter(|g| d.status(g) != GroupStatus::Rejected)
        .map(|g| edit::segments(&d.owner(g), g.from).len().saturating_sub(1))
        .sum();
    let active = model.group.min(a.groups.len().saturating_sub(1));
    RetakesView {
        open: groups.iter().filter(|g| g.status == GroupStatus::Open).count(),
        groups,
        active,
        card: a.groups.get(active).map(|g| card(model, p, doc, active, g)),
        floor: model.floor,
        joins,
        removed_sec: d.removed(a),
    }
}

fn card(model: &Model, p: &Project, doc: &ScriptDoc, index: usize, g: &RetakeGroup) -> CardView {
    let a = &p.analysis;
    let d = &p.decisions;
    let owner_full = d.owner(g);
    // The card shows the contested words and a little context, not a whole
    // pass that happens to share a sentence with a retake.
    let contested: Vec<usize> = (g.from..g.to)
        .filter(|&w| g.passes.iter().filter(|&&k| a.passes[k].reads(w)).count() >= 2)
        .collect();
    let from = contested.first().map_or(g.from, |w| w.saturating_sub(CARD_CONTEXT).max(g.from));
    let to = contested.last().map_or(g.to, |w| (w + 1 + CARD_CONTEXT).min(g.to));
    let local = |w: usize| w - from;

    // Column widths from the median duration of each word across the passes
    // that read it, so a lane's audio is stretched as little as possible.
    let widths: Vec<f64> = (from..to)
        .map(|w| {
            let mut durations: Vec<f64> = g
                .passes
                .iter()
                .filter_map(|&k| a.passes[k].read(w))
                .map(|r| (r.end - r.start).max(0.08))
                .collect();
            durations.sort_by(f64::total_cmp);
            let median = durations.get(durations.len() / 2).copied().unwrap_or(0.25);
            median + if doc.words[w].boundary.is_pause() { 0.05 } else { 0.0 }
        })
        .collect();
    let total: f64 = widths.iter().sum::<f64>().max(1e-9);
    let mut x = vec![0.0];
    for w in &widths {
        x.push(x.last().copied().unwrap_or(0.0) + w / total * 100.0);
    }

    let lanes = g
        .passes
        .iter()
        .enumerate()
        .map(|(m, &k)| {
            let pass = &a.passes[k];
            let read: Vec<usize> = (from..to).filter(|&w| pass.reads(w)).collect();
            let (lf, lt) = (read.first().map_or(0, |&w| local(w)), read.last().map_or(0, |&w| local(w) + 1));
            LaneView {
                member: m,
                number: pass.number,
                from: lf,
                to: lt,
                start: pass.start,
                duration: pass.end - pass.start,
                truncated: pass.truncated && pass.to <= to && pass.to > from,
                level_offset_db: pass.level_offset_db,
                divergences: a
                    .divergences
                    .iter()
                    .filter(|x| x.pass == k && x.kind != Kind::Insertion && x.from >= from && x.from < to)
                    .map(|x| (local(x.from), if x.heard.is_empty() { "(skipped)".to_string() } else { x.heard.clone() }))
                    .collect(),
                fillers: pass
                    .inserted
                    .iter()
                    .filter(|i| i.before >= from && i.before < to)
                    .map(|i| (local(i.before), i.text.clone()))
                    .collect(),
                peaks: (from..to)
                    .map(|w| pass.read(w).map(|r| lane_peaks(&model.envelope, r.start, r.end)).unwrap_or_default())
                    .collect(),
            }
        })
        .collect();

    let owner: Vec<Option<usize>> = owner_full[from - g.from..to - g.from].to_vec();
    let suggested: Vec<Option<usize>> = g.suggested[from - g.from..to - g.from].to_vec();
    let segments: Vec<SegmentView> = edit::segments(&owner, 0)
        .into_iter()
        .map(|s| SegmentView {
            member: s.member,
            from: s.from,
            to: s.to,
            manual: (s.from..s.to).any(|i| owner[i] != suggested[i]),
        })
        .collect();
    let joins = segments
        .windows(2)
        .map(|pair| {
            let at = pair[1].from;
            let pass = &a.passes[g.passes[pair[1].member]];
            let w = from + at;
            let restart = w == pass.from
                && g.passes.iter().any(|&q| q < g.passes[pair[1].member] && a.passes[q].reads(w.wrapping_sub(1)));
            JoinView { at, restart }
        })
        .collect();
    let (start, end) = edit::group_region(a, g).unwrap_or((0.0, 0.0));

    CardView {
        index,
        id: g.id.clone(),
        from,
        to,
        words: (from..to).map(|w| doc.words[w].raw.clone()).collect(),
        x,
        lanes,
        owner,
        suggested,
        segments,
        joins,
        why: edit::why(doc, a, g, &owner_full),
        notes: g.notes.clone(),
        status: d.status(g),
        confidence: g.confidence,
        doubtful: g.doubtful,
        start,
        end,
    }
}

fn lane_peaks(envelope: &[f32], start: f64, end: f64) -> Vec<f32> {
    if envelope.is_empty() {
        return Vec::new();
    }
    let a = ((start / ENVELOPE_SEC) as usize).min(envelope.len());
    let b = ((end / ENVELOPE_SEC).ceil() as usize).clamp(a, envelope.len());
    let span = &envelope[a..b];
    if span.is_empty() {
        return vec![0.0; LANE_COLUMNS];
    }
    (0..LANE_COLUMNS)
        .map(|c| {
            let lo = c * span.len() / LANE_COLUMNS;
            let hi = ((c + 1) * span.len() / LANE_COLUMNS).max(lo + 1).min(span.len());
            span[lo..hi].iter().copied().fold(0.0, f32::max)
        })
        .collect()
}
