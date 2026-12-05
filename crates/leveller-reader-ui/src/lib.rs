//! What the Script Reader app *is*, with no window in sight.
//!
//! The same shape as `leveller-ui`: state, the messages that change it, and
//! the effects that fall out, which the shell runs (an analysis on a worker
//! thread, a save, something to play). The frontend draws the [`View`] and
//! sends [`Input`]s back; everything that decides what an input means — which
//! issue comes next, whether a pass read the words being taken from it, where
//! a join can move — is here, where it is tested.

use std::collections::BTreeSet;
use std::path::PathBuf;

use leveller_io::reader::{Phase, Project};
use leveller_reader::analysis::{Class, Kind, Overrides};
use leveller_reader::edit::{self, GroupStatus, Piece, Resolution};
use leveller_reader::script::ScriptDoc;

mod view;
pub use view::{Input, View};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Paste a script, choose a recording.
    Setup,
    /// The script as a document, with what happened to it.
    Editor,
    /// One retake group at a time, as take comping.
    Retakes,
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

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// `overrides`, when given, replace the project's corrections to the
    /// retakes before it is analysed again.
    Analyse { recording: PathBuf, script: String, overrides: Option<Overrides> },
    /// Write the project (the person's decisions changed).
    Save(Box<Project>),
    Play(Playback),
    Stop,
    Export { project: Box<Project>, level: bool },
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
    ModelInstalled(bool),
    Progress { phase: Phase, fraction: f64 },
    Analysed(Result<Box<Project>, String>),
    Exported(Result<(PathBuf, Option<PathBuf>), String>),
    /// A save failed. Said out loud, because what failed to save is the
    /// person's decisions.
    SaveFailed(String),
    Playing(bool),
    WindowActive(bool),
    DragOver(bool),

    // From the person.
    SetScript(String),
    Analyse,
    EditScript,
    Show(Screen),
    SelectIssue(Option<String>),
    /// Next or previous issue; `open_only` skips what is decided.
    Step { delta: i32, open_only: bool },
    Resolve { id: String, resolution: Resolution },
    /// Added words were a retake: go back where they start reading the
    /// script again.
    MarkRetake(String),
    /// A retake group was read once: the later passes are added words.
    NotRetake(usize),
    ToggleFilter(Class),
    SelectGroup(usize),
    StepGroup(i32),
    Take { group: usize, member: usize, from: usize, to: usize },
    TakeAll { group: usize, member: usize },
    Nudge { group: usize, at: usize, direction: i32 },
    ResetGroup(usize),
    SetGroupStatus { group: usize, status: GroupStatus },
    BulkApply,
    SetFloor(f32),
    PlayIssue(String),
    PlayFrom(f64),
    PlayComp(usize),
    PlayJoin { group: usize, at: usize },
    Stop,
    Export { level: bool },
    DismissNotice,
}

/// Resolution of the level envelope the shell sends.
pub const ENVELOPE_SEC: f64 = 0.01;
/// Context either side of an issue when it is played.
const PRE_ROLL: f64 = 1.5;

pub struct Model {
    revision: u64,
    screen: Screen,
    recording: Option<PathBuf>,
    script: String,
    model_installed: bool,
    status: Status,
    project: Option<Project>,
    doc: Option<ScriptDoc>,
    envelope: Vec<f32>,
    selected: Option<String>,
    /// Where a correction was made, to select what it became.
    focus_at: Option<f64>,
    hidden: BTreeSet<Class>,
    group: usize,
    floor: f32,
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
            screen: Screen::Setup,
            recording: None,
            script: String::new(),
            model_installed: false,
            status: Status::Idle,
            project: None,
            doc: None,
            envelope: Vec::new(),
            selected: None,
            focus_at: None,
            // Minor differences and fillers are the noise of any reading; the
            // default view is the work list.
            hidden: [Class::Minor].into_iter().collect(),
            group: 0,
            floor: 0.9,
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
        matches!(self.status, Status::Working { .. }) || self.export == ExportStatus::Working
    }

    pub fn project(&self) -> Option<&Project> {
        self.project.as_ref()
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

    pub fn recording(&self) -> Option<&PathBuf> {
        self.recording.as_ref()
    }

    pub fn update(&mut self, msg: Msg) -> Option<Effect> {
        self.revision += 1;
        match msg {
            Msg::Opened { recording, project } => {
                if self.is_working() {
                    return None;
                }
                self.recording = Some(recording);
                self.envelope.clear();
                self.export = ExportStatus::Idle;
                self.status = Status::Idle;
                self.selected = None;
                self.group = 0;
                match project {
                    Some(p) => {
                        self.script = p.script.clone();
                        self.set_project(*p);
                        self.screen = Screen::Editor;
                    }
                    None => {
                        self.project = None;
                        self.doc = None;
                        self.screen = Screen::Setup;
                    }
                }
                None
            }
            Msg::Envelope(envelope) => {
                self.envelope = envelope;
                None
            }
            Msg::ModelInstalled(installed) => {
                self.model_installed = installed;
                None
            }
            Msg::Progress { phase, fraction } => {
                if matches!(self.status, Status::Working { .. }) {
                    self.status = Status::Working { phase, fraction };
                }
                None
            }
            Msg::Analysed(result) => {
                match result {
                    Ok(project) => {
                        let had = self.project.as_ref().is_some_and(|p| !p.decisions.is_empty());
                        if had && project.decisions.is_empty() {
                            self.notice =
                                Some("The script changed, so the earlier decisions were set aside.".into());
                        }
                        self.status = Status::Idle;
                        self.set_project(*project);
                        self.screen = Screen::Editor;
                        if let Some(at) = self.focus_at.take() {
                            self.selected = self.issue_at(at);
                        }
                    }
                    Err(message) => {
                        self.focus_at = None;
                        self.status = Status::Failed(message);
                    }
                }
                None
            }
            Msg::Exported(result) => {
                self.export = match result {
                    Ok((edited, processed)) => ExportStatus::Done { edited, processed },
                    Err(message) => ExportStatus::Failed(message),
                };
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
                self.status = Status::Working { phase: Phase::Reading, fraction: 0.0 };
                Some(Effect::Analyse { recording, script: self.script.clone(), overrides: None })
            }
            Msg::EditScript => {
                self.screen = Screen::Setup;
                self.status = Status::Idle;
                None
            }
            Msg::Show(screen) => {
                if screen == Screen::Setup || self.project.is_some() {
                    self.screen = screen;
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
                let mut overrides = project.decisions.overrides.clone();
                let mut first = f64::INFINITY;
                // Every later pass's reading of the group, from the words it
                // added before its first script word to its last word in it.
                for &k in g.passes.iter().skip(1) {
                    let p = &a.passes[k];
                    let lead = p.inserted.iter().filter(|i| i.before <= p.from).map(|i| i.start).fold(p.start, f64::min);
                    let last = (g.from..g.to).rev().find_map(|w| p.read(w)).map_or(p.end, |r| r.end);
                    overrides.mark_not_retake(lead, last);
                    first = first.min(lead);
                }
                self.reanalyse(overrides, first)
            }
            Msg::ToggleFilter(class) => {
                if !self.hidden.remove(&class) {
                    self.hidden.insert(class);
                }
                None
            }
            Msg::SelectGroup(g) => {
                if self.project.as_ref().is_some_and(|p| g < p.analysis.groups.len()) {
                    self.group = g;
                    self.screen = Screen::Retakes;
                }
                None
            }
            Msg::StepGroup(delta) => {
                let count = self.groups_len();
                if count > 0 {
                    self.group = (self.group as i64 + i64::from(delta)).rem_euclid(count as i64) as usize;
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
            Msg::ResetGroup(group) => self.with_group(group, |p, g, _| {
                p.decisions.reset(&p.analysis.groups[g]);
                true
            }),
            Msg::SetGroupStatus { group, status } => {
                let effect = self.with_group(group, |p, g, _| {
                    p.decisions.set_status(&p.analysis.groups[g], status);
                    true
                });
                if status != GroupStatus::Open {
                    self.next_open_group();
                }
                effect
            }
            Msg::BulkApply => self.bulk_apply(),
            Msg::SetFloor(floor) => {
                self.floor = floor.clamp(0.5, 1.0);
                None
            }
            Msg::PlayIssue(id) => self.play_issue(&id),
            Msg::PlayFrom(t) => {
                let end = self.project.as_ref().map_or(t, |p| p.analysis.duration);
                Some(Effect::Play(Playback::Range { start: t.max(0.0), end }))
            }
            Msg::PlayComp(group) => {
                let p = self.project.as_ref()?;
                let g = p.analysis.groups.get(group)?;
                let pieces = edit::comp_pieces(&p.analysis, g, &p.decisions.owner(g));
                Some(Effect::Play(Playback::Pieces(pieces)))
            }
            Msg::PlayJoin { group, at } => self.play_join(group, at),
            Msg::Stop => Some(Effect::Stop),
            Msg::Export { level } => {
                if self.is_working() {
                    return None;
                }
                let project = self.project.clone()?;
                self.export = ExportStatus::Working;
                Some(Effect::Export { project: Box::new(project), level })
            }
            Msg::DismissNotice => {
                self.notice = None;
                None
            }
        }
    }

    fn set_project(&mut self, project: Project) {
        self.doc = Some(project.script_doc());
        self.project = Some(project);
        self.group = 0;
        self.selected = None;
    }

    fn groups_len(&self) -> usize {
        self.project.as_ref().map_or(0, |p| p.analysis.groups.len())
    }

    /// Apply a change to one group's decision, keep the person's note, and
    /// save if anything changed.
    fn with_group(
        &mut self,
        group: usize,
        change: impl FnOnce(&mut Project, usize, &mut Option<String>) -> bool,
    ) -> Option<Effect> {
        let project = self.project.as_mut()?;
        if group >= project.analysis.groups.len() {
            return None;
        }
        self.group = group;
        let mut notice = None;
        let changed = change(project, group, &mut notice);
        self.notice = notice;
        changed.then(|| Effect::Save(Box::new(project.clone())))
    }

    fn next_open_group(&mut self) {
        let Some(p) = &self.project else { return };
        let groups = &p.analysis.groups;
        let n = groups.len();
        if let Some(k) = (1..=n)
            .map(|d| (self.group + d) % n)
            .find(|&k| p.decisions.status(&groups[k]) == GroupStatus::Open)
        {
            self.group = k;
        }
    }

    /// Run the analysis again with new corrections, and select what is at
    /// `at` once it is back, so the person sees what their correction made.
    fn reanalyse(&mut self, overrides: Overrides, at: f64) -> Option<Effect> {
        if self.is_working() {
            return None;
        }
        let recording = self.recording.clone()?;
        self.focus_at = Some(at);
        self.status = Status::Working { phase: Phase::Aligning, fraction: 0.0 };
        Some(Effect::Analyse { recording, script: self.script.clone(), overrides: Some(overrides) })
    }

    fn resolve(&mut self, id: &str, resolution: Resolution) -> Option<Effect> {
        let project = self.project.as_mut()?;
        let d = project.analysis.divergences.iter().find(|d| d.id == id)?;
        if resolution == Resolution::Cut && d.kind != Kind::Insertion {
            self.notice = Some("Only added words can be cut; a misreading needs a new recording.".into());
            return None;
        }
        if project.decisions.resolution(id) == resolution {
            project.decisions.resolutions.remove(id);
        } else {
            project.decisions.resolutions.insert(id.to_string(), resolution);
        }
        let effect = Effect::Save(Box::new(project.clone()));
        if self.selected.as_deref() == Some(id) {
            self.step(1, true);
        }
        Some(effect)
    }

    /// The issue nearest `at`: the retake group around it if there is one,
    /// otherwise the divergence starting closest to it.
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

    /// The issues as the list shows them: live divergences in the classes
    /// shown, and retake groups, in recording order. `(id, start, open)`.
    pub(crate) fn issue_order(&self) -> Vec<(String, f64, bool)> {
        let Some(p) = &self.project else { return Vec::new() };
        let words = self.doc.as_ref().map_or(0, |d| d.words.len());
        let owners = p.decisions.owners(&p.analysis, words);
        let mut out: Vec<(String, f64, bool)> = p
            .analysis
            .divergences
            .iter()
            .filter(|d| p.decisions.live(d, &owners) && !self.hidden.contains(&d.class))
            .map(|d| (d.id.clone(), d.start, p.decisions.resolution(&d.id) == Resolution::Open))
            .collect();
        for g in &p.analysis.groups {
            let start = edit::group_region(&p.analysis, g).map_or(0.0, |r| r.0);
            out.push((g.id.clone(), start, p.decisions.status(g) == GroupStatus::Open));
        }
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
        out
    }

    fn step(&mut self, delta: i32, open_only: bool) {
        let order = self.issue_order();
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

    fn bulk_apply(&mut self) -> Option<Effect> {
        let floor = self.floor;
        let project = self.project.as_mut()?;
        let mut applied = 0;
        let mut stitched = 0;
        for g in &project.analysis.groups {
            if project.decisions.status(g) != GroupStatus::Open || g.confidence < floor || g.doubtful {
                continue;
            }
            let owner = project.decisions.owner(g);
            if edit::segments(&owner, g.from).len() > 1 {
                // Stitched comps stay below any floor until listening tests
                // show their joins hold up.
                stitched += 1;
                continue;
            }
            project.decisions.set_status(g, GroupStatus::Applied);
            applied += 1;
        }
        self.notice = Some(format!(
            "Applied {applied} single-take group{}.{}",
            if applied == 1 { "" } else { "s" },
            if stitched > 0 {
                format!(" {stitched} stitched comp{} need{} listening to first.", if stitched == 1 { "" } else { "s" }, if stitched == 1 { "s" } else { "" })
            } else {
                String::new()
            }
        ));
        self.next_open_group();
        (applied > 0).then(|| Effect::Save(Box::new(self.project.clone().expect("a project"))))
    }

    fn play_issue(&mut self, id: &str) -> Option<Effect> {
        let p = self.project.as_ref()?;
        let (start, end) = if let Some(d) = p.analysis.divergences.iter().find(|d| d.id == id) {
            (d.start, d.end)
        } else {
            let g = p.analysis.groups.iter().find(|g| g.id == id)?;
            edit::group_region(&p.analysis, g)?
        };
        Some(Effect::Play(Playback::Range {
            start: (start - PRE_ROLL).max(0.0),
            end: (end + PRE_ROLL).min(p.analysis.duration),
        }))
    }

    /// About three seconds around a join: judging a cut means hearing the
    /// cut, not the take.
    fn play_join(&mut self, group: usize, at: usize) -> Option<Effect> {
        let p = self.project.as_ref()?;
        let g = p.analysis.groups.get(group)?;
        let owner = p.decisions.owner(g);
        let i = at.checked_sub(g.from).filter(|&i| i > 0 && i < owner.len())?;
        let (left, right) = (owner[i - 1]?, owner[i]?);
        let lp = &p.analysis.passes[g.passes[left]];
        let rp = &p.analysis.passes[g.passes[right]];
        let (l, r) = (lp.read(at - 1)?, rp.read(at)?);
        Some(Effect::Play(Playback::Pieces(vec![
            Piece { start: (l.end - PRE_ROLL).max(lp.start.min(l.start)), end: l.end, lead: 0.0, tail: l.gap_after.min(0.4) },
            Piece { start: r.start, end: (r.start + PRE_ROLL).min(rp.end.max(r.end)), lead: r.gap_before.min(0.4), tail: 0.0 },
        ])))
    }

    pub fn view(&self) -> View {
        view::build(self)
    }
}

#[cfg(test)]
mod tests;
