use std::path::PathBuf;

use leveller_io::reader::{PROJECT_VERSION, Phase, Project};
use leveller_reader::analysis::Class;
use leveller_reader::edit::{Decisions, GroupStatus, Resolution};
use leveller_reader::synthetic::{analyse_said, analyse_takes};

use super::*;

const SCRIPT: &str = "Nobody has ever found a reliable way to notice it from the inside, which is why the second pass exists at all. \
                      The cat sat on the mat.";
const SAID: &str = "nobody has ever found a reliable way to notice it from the inside which is why the second pass exists at all / \
                    nobody has ever found a dependable way to notice it from the inside which is why the second pass exists at all / \
                    which is why the secon / \
                    which is why the second pass exists at all / \
                    the cat um sat on the mat and so on";

fn project() -> Project {
    let (_, analysis) = analyse_said(SCRIPT, SAID);
    Project {
        version: PROJECT_VERSION,
        script: SCRIPT.into(),
        recording: "take.wav".into(),
        model: "test".into(),
        heard: Vec::new(),
        analysis,
        decisions: Decisions::default(),
        parts: Parts::default(),
    }
}

/// A model with the aligner installed, as on any machine that has checked
/// a chapter.
fn ready() -> Model {
    let mut m = Model::new();
    m.update(Msg::ModelsInstalled(vec![WAV2VEC2_READING.id.to_string()]));
    m
}

fn opened() -> Model {
    let mut m = ready();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/take.wav"), project: Some(Box::new(project())) });
    m
}

#[test]
fn a_new_recording_asks_for_its_script_and_an_old_one_opens_its_project() {
    let mut m = ready();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/new.wav"), project: None });
    assert_eq!(m.view().screen, "setup");
    assert_eq!(m.update(Msg::Analyse), None, "no script yet");
    assert!(m.view().notice.is_some());
    m.update(Msg::SetScript("Hello.".into()));
    assert!(matches!(m.update(Msg::Analyse), Some(Effect::Analyse { correction: false, .. })));
    assert!(m.is_working());
    m.update(Msg::Progress { phase: Phase::Listening, fraction: 0.5 });
    assert!(matches!(m.view().status, view::StatusView::Working { fraction, .. } if fraction == 0.5));

    let m = opened();
    let v = m.view();
    assert_eq!(v.screen, "editor");
    assert_eq!(v.script, SCRIPT);
    assert!(v.editor.is_some());
}

#[test]
fn the_issue_list_is_live_divergences_and_groups_in_recording_order() {
    let m = opened();
    let editor = m.view().editor.expect("an editor");
    let kinds: Vec<&str> = editor.issues.iter().map(|i| i.kind).collect();
    assert_eq!(kinds.first(), Some(&"retake"));
    // Pass 2's "dependable" is in audio the comp drops, so it is not listed.
    assert!(editor.issues.iter().all(|i| i.heard != "dependable"), "{:#?}", editor.issues);
    assert!(editor.issues.iter().any(|i| i.class == Some(Class::Disfluency)));
    assert!(editor.issues.iter().any(|i| i.class == Some(Class::Aside)));
    assert!(editor.issues.windows(2).all(|w| w[0].start <= w[1].start));
}

#[test]
fn stepping_skips_decided_issues_and_resolving_moves_on() {
    let mut m = opened();
    m.update(Msg::Step { delta: 1, open_only: true });
    let first = m.view().editor.unwrap().selected.expect("a selection");
    m.update(Msg::Step { delta: 1, open_only: true });
    let second = m.view().editor.unwrap().selected.expect("a selection");
    assert_ne!(first, second);
    let effect = m.update(Msg::Resolve { id: second.clone(), resolution: Resolution::Ignore });
    assert!(matches!(effect, Some(Effect::Save(_))));
    let now = m.view().editor.unwrap().selected;
    assert_ne!(now.as_deref(), Some(second.as_str()), "resolving moves to the next open issue");
    // Back past the ignored one, open only, lands on the first.
    m.update(Msg::Step { delta: -1, open_only: true });
    assert_eq!(m.view().editor.unwrap().selected, Some(first));
}

#[test]
fn only_added_words_can_be_cut() {
    let mut m = opened();
    let p = m.project().unwrap().clone();
    let sub = p.analysis.divergences.iter().find(|d| d.kind == leveller_reader::analysis::Kind::Substitution);
    if let Some(sub) = sub {
        assert_eq!(m.update(Msg::Resolve { id: sub.id.clone(), resolution: Resolution::Cut }), None);
    }
    let ins = p.analysis.divergences.iter().find(|d| d.class == Class::Aside).expect("the aside");
    assert!(m.update(Msg::Resolve { id: ins.id.clone(), resolution: Resolution::Cut }).is_some());
    assert_eq!(m.project().unwrap().decisions.resolution(&ins.id), Resolution::Cut);
    // Pressing it again takes it back.
    m.update(Msg::Resolve { id: ins.id.clone(), resolution: Resolution::Cut });
    assert_eq!(m.project().unwrap().decisions.resolution(&ins.id), Resolution::Open);
}

#[test]
fn hiding_a_class_hides_its_issues_but_not_its_marks() {
    let mut m = opened();
    m.update(Msg::ToggleFilter(Class::Disfluency));
    let editor = m.view().editor.unwrap();
    assert!(editor.issues.iter().all(|i| i.class != Some(Class::Disfluency)));
    assert!(editor.words.iter().any(|w| w.inserted.as_deref() == Some("um")));
}

#[test]
fn inputs_arrive_as_json_from_the_webview() {
    let input: Input = serde_json::from_str(r#"{"kind":"take","group":0,"member":2,"from":3,"to":5}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::Take { group: 0, member: 2, from: 3, to: 5 });
    let input: Input = serde_json::from_str(r#"{"kind":"resolve","id":"x","resolution":"keepScript"}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::Resolve { id: "x".into(), resolution: Resolution::KeepScript });
    let input: Input = serde_json::from_str(r#"{"kind":"step","delta":1,"openOnly":true}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::Step { delta: 1, open_only: true });
    let input: Input = serde_json::from_str(r#"{"kind":"setGroupStatus","group":1,"status":"applied"}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::SetGroupStatus { group: 1, status: GroupStatus::Applied });
}

#[test]
fn added_words_can_be_called_a_retake_and_a_group_can_be_called_one_reading() {
    let mut m = opened();
    let p = m.project().unwrap().clone();
    let aside = p.analysis.divergences.iter().find(|d| d.class == Class::Aside).unwrap();
    // As a correction, which the shell may run from what it kept.
    let Some(Effect::Analyse { kept: Some(d), correction: true, .. }) = m.update(Msg::MarkRetake(aside.id.clone())) else {
        panic!("a correction runs the analysis again");
    };
    let o = d.decisions.overrides;
    assert_eq!(o.retakes, [aside.retake_at.unwrap_or(aside.start)]);
    assert!(m.is_working());
    m.update(Msg::Analysed(Err("stopped".into())));

    let Some(Effect::Analyse { kept: Some(d), .. }) = m.update(Msg::NotRetake(0)) else {
        panic!("a correction runs the analysis again");
    };
    let o = d.decisions.overrides;
    let g = &p.analysis.groups[0];
    assert_eq!(o.not_retakes.len(), g.passes.len() - 1);
    let second = &p.analysis.passes[g.passes[1]];
    assert!(o.not_retakes[0].0 <= second.start && second.start < o.not_retakes[0].1);
}

#[test]
fn what_was_said_starts_from_what_was_heard_and_runs_the_analysis_again() {
    let mut m = opened();
    let p = m.project().unwrap().clone();
    let aside = p.analysis.divergences.iter().find(|d| d.class == Class::Aside).unwrap();
    assert_eq!(m.update(Msg::AskSaidAt(aside.id.clone())), None);
    let said = m.view().editor.unwrap().said.expect("the question is open");
    assert_eq!(said.heard, aside.heard, "it starts from what the transcript heard");
    assert_eq!((said.start, said.end), (aside.start, aside.end));

    // Saying what it already says changes nothing.
    assert_eq!(m.update(Msg::Said(format!(" {} ", aside.heard))), None);
    assert!(m.view().editor.unwrap().said.is_none());

    m.update(Msg::AskSaidAt(aside.id.clone()));
    let Some(Effect::Analyse { kept: Some(d), .. }) = m.update(Msg::Said("and  so forth".into())) else {
        panic!("a correction runs the analysis again");
    };
    assert_eq!(d.decisions.overrides.said.len(), 1);
    assert_eq!(d.decisions.overrides.said[0].text, "and so forth");
    m.update(Msg::Analysed(Ok(Box::new(Project { decisions: d.decisions, ..p.clone() }))));
    let editor = m.view().editor.unwrap();
    assert!(editor.said.is_none());
    let edit = editor.edits.iter().find(|e| e.kind == "said").expect("the correction is in the list");
    assert!(
        matches!(m.update(Msg::RemoveEdit(edit.id.clone())), Some(Effect::Analyse { kept: Some(d), .. }) if d.decisions.overrides.said.is_empty())
    );
}

#[test]
fn a_correction_the_transcript_cannot_spell_or_make_yet_stays_open() {
    let mut m = opened();
    let p = m.project().unwrap().clone();
    let aside = p.analysis.divergences.iter().find(|d| d.class == Class::Aside).unwrap();
    m.update(Msg::AskSaidAt(aside.id.clone()));
    assert_eq!(m.update(Msg::Said("Søren said".into())), None);
    assert!(m.view().notice.unwrap().contains("Søren"));
    assert!(m.view().editor.unwrap().said.is_some(), "kept open to be written again");

    let g = p.analysis.groups[0].id.clone();
    assert!(m.update(Msg::AskSaidAt(g)).is_none());
    let Some(Effect::Analyse { .. }) = m.update(Msg::Said("nobody has".into())) else { panic!("runs") };
    // Another correction asked while that runs waits for it.
    m.update(Msg::AskSaidAt(aside.id.clone()));
    assert_eq!(m.update(Msg::Said("and so forth".into())), None);
}

#[test]
fn a_retake_asks_about_every_take_and_a_long_selection_is_refused() {
    let mut m = opened();
    let g = m.project().unwrap().analysis.groups[0].clone();
    m.update(Msg::AskSaidAt(g.id.clone()));
    let said = m.view().editor.unwrap().said.unwrap();
    assert!(said.heard.contains("dependable") && said.heard.contains("secon"), "{}", said.heard);
    assert!(said.heard.starts_with("Nobody"), "words read as written are given as the script writes them: {}", said.heard);
    m.update(Msg::CancelSaid);
    assert!(m.view().editor.unwrap().said.is_none());

    m.update(Msg::Hear(Hear::Original));
    m.update(Msg::AskSaid { from: 0.0, to: 100.0 });
    assert!(m.view().editor.unwrap().said.is_none());
    assert!(m.view().notice.is_some());
}

#[test]
fn a_comp_edge_moves_in_time_and_can_be_undone() {
    let mut m = opened();
    let folder = m.view().editor.unwrap().takes[0].clone();
    let seg = folder.segments.last().unwrap().clone();
    let effect =
        m.update(Msg::Trim { group: 0, member: seg.member, from: seg.from, to: seg.to, side: Side::Start, at: seg.start - 0.1 });
    assert!(matches!(effect, Some(Effect::Save(_))));
    let now = m.view().editor.unwrap().takes[0].segments.last().unwrap().clone();
    assert!(now.trimmed_start && now.start < seg.start, "{now:?}");
    assert!(m.view().editor.unwrap().edits.iter().any(|e| e.kind == "takes"));
    m.update(Msg::Undo);
    assert_eq!(m.view().editor.unwrap().takes[0].segments.last().unwrap(), &seg);

    let input: Input =
        serde_json::from_str(r#"{"kind":"trim","group":0,"member":1,"from":3,"to":5,"side":"end","at":2.5}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::Trim { group: 0, member: 1, from: 3, to: 5, side: Side::End, at: 2.5 });
}

#[test]
fn a_dragged_edge_is_previewed_as_it_lands_and_nothing_is_made_until_it_is_let_go() {
    let mut m = opened();
    let before = m.view().editor.unwrap();
    let folder = before.takes[0].clone();
    let k = (0..folder.segments.len() - 1)
        .find(|&k| folder.segments[k + 1].from == folder.segments[k].to && folder.segments[k + 1].stretch == folder.segments[k].stretch)
        .expect("a changeover");
    let seg = folder.segments[k].clone();
    for msg in [
        Msg::Trim { group: 0, member: seg.member, from: seg.from, to: seg.to, side: Side::End, at: seg.end + 0.04 },
        Msg::Slide { group: 0, member: seg.member, from: seg.from, to: seg.to, by: 0.04 },
    ] {
        let preview = m.preview(msg.clone()).expect("a preview");
        let still = m.view().editor.unwrap();
        assert!(still.map == before.map && still.takes == before.takes, "a preview changes nothing");
        assert!(m.update(msg).is_some());
        let after = m.view().editor.unwrap();
        assert_eq!(preview.map, after.map, "the edit lands where the preview drew it");
        assert_eq!(preview.folder, after.takes[0]);
        assert!((preview.edit_duration - after.edit_duration).abs() < 1e-9);
        m.update(Msg::Undo);
    }
    // A slide keeps the edit's length; the trim lengthened it by its move.
    assert!(m.preview(Msg::Slide { group: 0, member: seg.member, from: seg.from, to: seg.to, by: 0.04 }).is_some_and(|p| (p.edit_duration - before.edit_duration).abs() < 1e-6));
    assert!(m.preview(Msg::Undo).is_none());

    let input: Input = serde_json::from_str(r#"{"kind":"slide","group":0,"member":1,"from":3,"to":5,"by":-0.2}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::Slide { group: 0, member: 1, from: 3, to: 5, by: -0.2 });
}

#[test]
fn the_waveform_scale_is_a_setting() {
    let mut m = opened();
    assert_eq!(m.view().waveform, Waveform::Linear);
    let input: Input = serde_json::from_str(r#"{"kind":"setWaveform","waveform":"decibels"}"#).unwrap();
    assert!(matches!(m.update(input.into()), Some(Effect::SaveSettings(s)) if s.waveform == Waveform::Decibels));
    assert_eq!(m.view().waveform, Waveform::Decibels);
    assert_eq!(m.update(Msg::SetWaveform(Waveform::Decibels)), None, "no change, nothing saved");
}

#[test]
fn the_window_opens_on_the_chapters_and_lists_them_again_on_the_way_back() {
    let mut m = ready();
    assert_eq!(m.view().screen, "chapters");
    let mut m2 = opened();
    assert_eq!(m2.update(Msg::ShowChapters), Some(Effect::ListChapters));
    assert_eq!(m2.view().screen, "chapters");
    assert_eq!(m.update(Msg::OpenChapter("/tmp/take.wav".into())), Some(Effect::Open("/tmp/take.wav".into())));
    assert_eq!(m.update(Msg::NewChapter), Some(Effect::Stop));
    assert_eq!(m.view().screen, "setup");
    assert!(m.view().recording.is_none());
}

#[test]
fn a_chapter_is_summarised_from_its_project() {
    let recent = leveller_io::reader::Recent { recording: "/books/chili/02.wav".into(), opened: 7 };
    let p = project();
    let c = Chapter::new(&recent, Some(&p), true);
    assert_eq!((c.name.as_str(), c.folder.as_str()), ("02", "chili"));
    assert!(c.checked);
    assert!(c.total > 0 && c.left == c.total, "nothing looked at yet");
    let unchecked = Chapter::new(&recent, None, false);
    assert!(!unchecked.checked && !unchecked.exists);
}

#[test]
fn retakes_are_comped_from_the_start_and_shown_as_takes_in_the_timeline() {
    let m = opened();
    let e = m.view().editor.unwrap();
    assert!(e.removed_sec > 5.0, "the earlier takes are already out of the edit");
    assert!((e.edit_duration + e.removed_sec - e.duration).abs() < 1e-6);
    let folder = &e.takes[0];
    assert_eq!(folder.lanes.len(), 4);
    assert_eq!(folder.columns.len(), folder.to - folder.from);
    // The comp's columns tile the edit, each starting where the last ends.
    let cols: Vec<(f64, f64)> = folder.columns.iter().flatten().copied().collect();
    assert!(cols.windows(2).all(|w| (w[0].1 - w[1].0).abs() < 1e-6), "{cols:?}");
    assert!(!folder.joins.is_empty(), "stitched");
    assert!(folder.lanes[3].reads.first().unwrap().is_none(), "the last take starts halfway");
    // The words at the join carry a mark in the text.
    assert!(e.words.iter().any(|w| w.mark.as_ref().is_some_and(|m| m.kind == "join")));
}

#[test]
fn takes_can_be_changed_and_the_change_undone() {
    let mut m = opened();
    let before = m.view().editor.unwrap();
    assert!(matches!(m.update(Msg::TakeAll { group: 0, member: 0 }), Some(Effect::Save(_))));
    let after = m.view().editor.unwrap();
    assert_eq!(after.takes[0].owner.iter().flatten().next(), Some(&0));
    assert!(after.edits.iter().any(|e| e.kind == "takes"), "{:?}", after.edits);
    assert!(after.can_undo);
    // Words pass 4 did not read cannot be taken from it.
    let from = before.takes[0].from;
    m.update(Msg::Take { group: 0, member: 3, from, to: from });
    assert!(m.view().notice.is_some_and(|n| n.contains("did not read")));

    m.update(Msg::Undo);
    assert_eq!(m.view().editor.unwrap().takes[0].owner, before.takes[0].owner);
    m.update(Msg::Redo);
    assert_eq!(m.view().editor.unwrap().takes[0].owner, after.takes[0].owner);
    // Taking it back from the list of edits.
    m.update(Msg::RemoveEdit("group:".to_string() + &before.takes[0].id));
    assert_eq!(m.view().editor.unwrap().takes[0].owner, before.takes[0].owner);
}

#[test]
fn a_stretch_of_the_edit_can_be_cut_and_put_back() {
    let mut m = opened();
    let e = m.view().editor.unwrap();
    // The word "sat", found on the edit's timeline.
    let sat = e.words.iter().position(|w| w.raw == "sat").unwrap();
    let (s, end) = e.words[sat].span.unwrap();
    let to_edit = |t: f64| e.map.iter().find(|p| t >= p.start && t <= p.end).map(|p| p.at + t - p.start).unwrap();
    let (a, b) = (to_edit(s), to_edit(end));
    assert!(matches!(m.update(Msg::Cut { from: a, to: b }), Some(Effect::Save(_))));
    let cut = m.view().editor.unwrap();
    assert!((e.edit_duration - cut.edit_duration - (end - s)).abs() < 0.02);
    assert_eq!(cut.words[sat].state, "cut");
    let mark = cut.words[sat + 1].mark.as_ref().expect("a mark after the cut");
    assert_eq!((mark.kind, mark.edit.as_deref()), ("cut", Some("cut:0")));
    assert_eq!(cut.edits.iter().find(|x| x.id == "cut:0").map(|x| x.label.as_str()), Some("Cut “sat”"));
    assert_eq!(cut.cuts.len(), 1);

    m.update(Msg::RemoveEdit("cut:0".into()));
    assert!((m.view().editor.unwrap().edit_duration - e.edit_duration).abs() < 1e-9);

    // On the original, times are the recording's own.
    m.update(Msg::Hear(Hear::Original));
    m.update(Msg::Cut { from: s, to: end });
    assert_eq!(m.view().editor.unwrap().words[sat].state, "cut");
    m.update(Msg::Restore { from: s, to: s + 0.01 });
    assert_eq!(m.view().editor.unwrap().words[sat].state, "read");
}

#[test]
fn playback_follows_the_timeline_shown() {
    let mut m = opened();
    let e = m.view().editor.unwrap();
    let Some(Effect::Play(Playback::Pieces(pieces))) = m.update(Msg::PlayFrom(1.0)) else { panic!("the edit plays") };
    assert!((pieces[0].start - e.map[0].start - 1.0).abs() < 1e-9);
    let total: f64 = pieces.iter().map(|p| p.end - p.start).sum();
    assert!((total - (e.edit_duration - 1.0)).abs() < 1e-6);
    let Some(Effect::Play(Playback::Pieces(pieces))) = m.update(Msg::PlayRange { from: 1.0, to: 3.0 }) else { panic!() };
    let total: f64 = pieces.iter().map(|p| p.end - p.start).sum();
    assert!((total - 2.0).abs() < 1e-6);

    m.update(Msg::Hear(Hear::Original));
    assert_eq!(m.update(Msg::PlayRange { from: 3.0, to: 1.0 }), Some(Effect::Play(Playback::Range { start: 1.0, end: 3.0 })));
}

#[test]
fn words_can_be_sent_to_the_pickup_list() {
    let mut m = opened();
    let e = m.view().editor.unwrap();
    let cat = e.words.iter().position(|w| w.raw == "cat").unwrap();
    m.update(Msg::Pickup { from: cat, to: cat + 2 });
    m.update(Msg::Pickup { from: cat + 1, to: cat + 3 });
    let e = m.view().editor.unwrap();
    assert!(e.words[cat].pickup && e.words[cat + 2].pickup);
    assert_eq!(e.punch_list.iter().filter(|p| p.id.starts_with("pickup")).count(), 1, "merged");
    assert!(e.edits.iter().any(|x| x.label == "Re-record “cat sat on”"), "{:?}", e.edits);
}

/// The names `ui/script-reader/ipc.ts` reads. A rename here that is not
/// made there would draw an empty window rather than fail to compile.
#[test]
fn the_view_serialises_with_the_names_the_webview_reads() {
    let m = opened();
    let v = serde_json::to_value(m.view()).unwrap();
    for key in ["revision", "screen", "recordingName", "modelInstalled", "hasProject", "status", "export", "chapters", "editor"] {
        assert!(v.get(key).is_some(), "{key}");
    }
    for key in [
        "duration", "editDuration", "hear", "map", "removed", "cuts", "envelope", "words", "issues", "takes", "edits",
        "canUndo", "canRedo", "punchList", "removedSec",
    ] {
        assert!(v["editor"].get(key).is_some(), "editor.{key}");
    }
    assert_eq!(v["editor"]["hear"], "edit");
    for key in ["span", "mark", "insertedCut", "pickup"] {
        assert!(v["editor"]["words"][0].get(key).is_some(), "word.{key}");
    }
    for key in ["columns", "lanes", "owner", "joins", "at"] {
        assert!(v["editor"]["takes"][0].get(key).is_some(), "takes.{key}");
    }
    assert!(v["editor"]["takes"][0]["lanes"][0].get("reads").is_some());
    let input: Input = serde_json::from_str(r#"{"kind":"hear","hear":"original"}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::Hear(Hear::Original));
    let input: Input = serde_json::from_str(r#"{"kind":"openChapter","path":"/a.wav"}"#).unwrap();
    assert_eq!(Msg::from(input), Msg::OpenChapter("/a.wav".into()));
}

#[test]
fn nothing_changes_under_an_analysis_that_is_running() {
    let mut m = opened();
    let p = m.project().unwrap().clone();
    let aside = p.analysis.divergences.iter().find(|d| d.class == Class::Aside).unwrap();
    assert!(matches!(m.update(Msg::MarkRetake(aside.id.clone())), Some(Effect::Analyse { .. })));
    // A decision made now would be replaced by the project the analysis
    // brings back, so none is taken.
    assert!(m.update(Msg::Cut { from: 0.1, to: 0.2 }).is_none());
    assert!(m.update(Msg::Undo).is_none());
    // And the analysis stays the thing happening.
    m.update(Msg::EditScript);
    assert!(m.is_working());
    assert_eq!(m.view().screen, "editor");
    m.update(Msg::Analysed(Ok(Box::new(p.clone()))));
    assert!(!m.is_working());
    // A result nobody is waiting for any more is not installed.
    let mut other = p;
    other.decisions.cuts.push((0.1, 0.2));
    m.update(Msg::Analysed(Ok(Box::new(other))));
    assert!(m.project().unwrap().decisions.cuts.is_empty());
}

#[test]
fn a_correction_is_checked_against_the_chapters_own_script() {
    let mut m = opened();
    // Edits to the script that were never checked stay out of it.
    m.update(Msg::EditScript);
    m.update(Msg::SetScript("Something else entirely.".into()));
    m.update(Msg::BackToEditor);
    let aside = m.project().unwrap().analysis.divergences.iter().find(|d| d.class == Class::Aside).unwrap().id.clone();
    let Some(Effect::Analyse { script, .. }) = m.update(Msg::MarkRetake(aside)) else {
        panic!("a correction runs the analysis again");
    };
    assert_eq!(script, SCRIPT);
}

#[test]
fn another_recording_does_not_inherit_the_last_chapters_script() {
    let mut m = opened();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/next.wav"), project: None });
    assert_eq!(m.view().screen, "setup");
    assert!(m.view().script.is_empty());
    // A script dropped before the recording is kept for it.
    let mut m = ready();
    m.update(Msg::SetScript(SCRIPT.into()));
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/next.wav"), project: None });
    assert_eq!(m.view().script, SCRIPT);
}

fn long_pauses(m: &Model) -> Vec<(usize, view::PauseView)> {
    let editor = m.view().editor.expect("an editor");
    editor.words.into_iter().enumerate().flat_map(|(i, w)| w.pauses.into_iter().map(move |p| (i, p))).collect()
}

fn loosely(m: &mut Model) {
    let settings = PauseSettings { longer_than: 0.8, ..PauseSettings::default() };
    assert_eq!(m.update(Msg::SetPauseSettings(settings)), Some(Effect::SaveSettings(Settings { pauses: settings, ..Settings::default() })));
}

#[test]
fn a_long_pause_is_tightened_with_one_press_and_can_be_put_back() {
    let mut m = opened();
    loosely(&mut m);
    let pauses = long_pauses(&m);
    let (word, pause) = pauses.iter().find(|(_, p)| p.kind == "long").cloned().expect("the pause before “The cat”");
    assert_eq!(m.view().editor.unwrap().words[word].raw, "The");
    let before = m.view().editor.unwrap().edit_duration;

    assert!(matches!(
        m.update(Msg::ShortenPause {
            start: pause.start,
            end: pause.end,
            keep: None
        }),
        Some(Effect::Save(_))
    ));
    let editor = m.view().editor.unwrap();
    let now = &editor.words[word].pauses[0];
    assert_eq!((now.kind, now.seconds), ("shortened", 0.7));
    assert!(editor.words[word].mark.is_none(), "a tightened pause is not also a cut");
    let gone = before - editor.edit_duration;
    assert!((gone - (pause.seconds - 0.7)).abs() < 0.06, "{gone}");
    let listed = editor.edits.iter().find(|e| e.kind == "pause").expect("in the list");
    assert!(listed.label.starts_with("Pause "), "{}", listed.label);

    // Dragged to another length, and then out to the whole pause.
    m.update(Msg::ShortenPause {
        start: pause.start,
        end: pause.end,
        keep: Some(0.4),
    });
    assert_eq!(
        long_pauses(&m)
            .iter()
            .find(|(w, _)| *w == word)
            .unwrap()
            .1
            .seconds,
        0.4
    );
    m.update(Msg::ShortenPause {
        start: pause.start,
        end: pause.end,
        keep: Some(pause.seconds),
    });
    assert_eq!(
        long_pauses(&m)
            .iter()
            .find(|(w, _)| *w == word)
            .unwrap()
            .1
            .kind,
        "long"
    );
    m.update(Msg::Undo);

    // Dragged past its length, it grows with room tone.
    let shortened = m.view().editor.unwrap().edit_duration;
    m.update(Msg::ShortenPause { start: pause.start, end: pause.end, keep: Some(pause.seconds + 1.0) });
    let grown = m.view().editor.unwrap().edit_duration - shortened;
    assert!((grown - (pause.seconds + 1.0 - 0.4)).abs() < 0.06, "{grown}");
    assert_eq!(long_pauses(&m).iter().find(|(w, _)| *w == word).unwrap().1.seconds, pause.seconds + 1.0);
    m.update(Msg::Undo);

    m.update(Msg::RemoveEdit(listed.id.clone()));
    assert_eq!(m.view().editor.unwrap().edit_duration, before);
    m.update(Msg::Undo);
    assert_eq!(long_pauses(&m).iter().find(|(w, _)| *w == word).unwrap().1.kind, "shortened");
}

#[test]
fn shorten_all_tightens_every_long_pause_in_one_step() {
    let mut m = opened();
    loosely(&mut m);
    let long = m.view().editor.unwrap().long_pauses;
    assert!(long >= 1);
    assert!(matches!(m.update(Msg::ShortenAllPauses), Some(Effect::Save(_))));
    let editor = m.view().editor.unwrap();
    assert_eq!(editor.long_pauses, 0);
    assert_eq!(editor.edits.iter().filter(|e| e.kind == "pause").count(), long);
    m.update(Msg::Undo);
    assert_eq!(m.view().editor.unwrap().long_pauses, long, "one undo takes them all back");
}

#[test]
fn speech_the_analysis_missed_is_not_offered_as_a_pause() {
    let mut m = opened();
    loosely(&mut m);
    let (_, pause) = long_pauses(&m).into_iter().find(|(_, p)| p.kind == "long").unwrap();
    let a = &m.project().unwrap().analysis;
    let mut envelope = vec![0.01f32; (a.duration / ENVELOPE_SEC) as usize + 1];
    for r in a.passes.iter().flat_map(|p| &p.words) {
        for e in &mut envelope[(r.start / ENVELOPE_SEC) as usize..(r.end / ENVELOPE_SEC) as usize] {
            *e = 0.8;
        }
    }
    m.update(Msg::Envelope(envelope.clone()));
    assert!(long_pauses(&m).iter().any(|(_, p)| p.start == pause.start), "quiet, so still a pause");
    let middle = ((pause.start + pause.end) / 2.0 / ENVELOPE_SEC) as usize;
    for e in &mut envelope[middle - 20..middle + 20] {
        *e = 0.7;
    }
    m.update(Msg::Envelope(envelope));
    assert!(long_pauses(&m).iter().all(|(_, p)| p.start != pause.start), "something was said in it");
}

#[test]
fn an_added_pause_lengthens_the_edit_and_is_listed() {
    let mut m = opened();
    let editor = m.view().editor.unwrap();
    let before = editor.edit_duration;
    let the = editor.words.iter().position(|w| w.raw == "The").unwrap();
    let span = editor.words[the].span.unwrap();
    let at = m.map.to_edit(span.0).unwrap();

    assert!(matches!(m.update(Msg::AddPause { at }), Some(Effect::Save(_))));
    let editor = m.view().editor.unwrap();
    assert!((editor.edit_duration - before - 2.0).abs() < 1e-6, "{}", editor.edit_duration - before);
    let added = editor.words[the].pauses.iter().find(|p| p.kind == "added").expect("shown before “The”");
    assert_eq!(added.seconds, 2.0);
    assert!(added.start < span.0, "in the silence before the word");
    assert!(editor.map.iter().any(|p| p.fill.is_some()));

    m.update(Msg::RemoveEdit(added.edit.clone().unwrap()));
    assert_eq!(m.view().editor.unwrap().edit_duration, before);
}

fn misheard() -> Model {
    let script = "So Mahuika came home. Then Mahuika slept, and Mahuika dreamed.";
    let (_, analysis) = analyse_said(
        script,
        "so maheka came home then maheka slept and maheka dreamed",
    );
    let project = Project {
        script: script.into(),
        analysis,
        ..project()
    };
    let mut m = ready();
    m.update(Msg::Opened {
        recording: PathBuf::from("/tmp/take.wav"),
        project: Some(Box::new(project)),
    });
    m
}

#[test]
fn a_misheard_word_reads_as_written_and_can_be_taken_back() {
    let mut m = misheard();
    let editor = m.view().editor.unwrap();
    let first = editor
        .issues
        .iter()
        .find(|i| i.heard == "maheka")
        .expect("the mishearing")
        .clone();
    assert_eq!(first.alike, 3, "the same name misheard three times");
    assert!(
        m.update(Msg::Resolve {
            id: first.id.clone(),
            resolution: Resolution::Misheard
        })
        .is_some()
    );
    let editor = m.view().editor.unwrap();
    let word = &editor.words[first.from];
    assert_eq!(
        (word.heard.as_deref(), word.class, word.state),
        (None, None, "read"),
        "shown as read"
    );
    assert_eq!(
        word.issue.as_deref(),
        Some(first.id.as_str()),
        "still found by a click"
    );
    let edit = editor
        .edits
        .iter()
        .find(|e| e.id == format!("res:{}", first.id))
        .expect("listed among the edits");
    assert_eq!(edit.label, "Read right: “Mahuika”");
    // The others are still open, and say so.
    let rest: Vec<_> = editor
        .issues
        .iter()
        .filter(|i| i.heard == "maheka" && i.id != first.id)
        .collect();
    assert_eq!(rest.len(), 2);
    assert!(
        rest.iter()
            .all(|i| i.alike == 2 && i.resolution == Resolution::Open)
    );
    // The script and the edit are as they were.
    let p = m.project().unwrap();
    let doc = leveller_reader::script::ScriptDoc::parse(&p.script);
    assert_eq!(p.decisions.revised_script(&doc, &p.analysis), p.script);
    assert!(edit::punch_list(&doc, &p.analysis, &p.decisions).is_empty());
    m.update(Msg::RemoveEdit(format!("res:{}", first.id)));
    assert_eq!(
        m.project().unwrap().decisions.resolution(&first.id),
        Resolution::Open
    );
}

#[test]
fn one_decision_settles_every_like_mishearing_but_not_one_already_decided() {
    let mut m = misheard();
    let ids: Vec<String> = m
        .view()
        .editor
        .unwrap()
        .issues
        .iter()
        .filter(|i| i.heard == "maheka")
        .map(|i| i.id.clone())
        .collect();
    assert_eq!(ids.len(), 3);
    m.update(Msg::Resolve {
        id: ids[2].clone(),
        resolution: Resolution::KeepScript,
    });
    let edits = m.view().editor.unwrap().edits;
    assert!(edits.iter().any(|x| x.kind == "pickup" && x.label.starts_with("Re-record “Mahuika")), "{edits:?}");
    assert!(
        m.update(Msg::ResolveAlike {
            id: ids[0].clone(),
            resolution: Resolution::Misheard
        })
        .is_some()
    );
    let d = &m.project().unwrap().decisions;
    assert_eq!(d.resolution(&ids[0]), Resolution::Misheard);
    assert_eq!(d.resolution(&ids[1]), Resolution::Misheard);
    assert_eq!(
        d.resolution(&ids[2]),
        Resolution::KeepScript,
        "a decision made by hand stands"
    );
    // One step back undoes all of them.
    m.update(Msg::Undo);
    let d = &m.project().unwrap().decisions;
    assert_eq!(d.resolution(&ids[1]), Resolution::Open);
}

#[test]
fn a_check_waits_for_the_models_it_needs() {
    let mut m = Model::new();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/new.wav"), project: None });
    m.update(Msg::SetScript("Hello.".into()));
    assert!(!m.view().model_installed);
    assert_eq!(m.update(Msg::Analyse), None, "no aligner");
    assert!(m.view().notice.is_some());
    m.update(Msg::ModelsInstalled(vec![WAV2VEC2_READING.id.into()]));
    assert!(m.view().model_installed);
    let Some(Effect::Analyse { transcriber, .. }) = m.update(Msg::Analyse) else {
        panic!("a check with the aligner's own reading");
    };
    assert_eq!(transcriber.id, WAV2VEC2_READING.id);
}

#[test]
fn a_model_is_downloaded_chosen_and_kept_while_chosen() {
    use leveller_model::transcriber::PARAKEET_V3;
    let mut m = ready();
    let id = PARAKEET_V3.id.to_string();
    let row = |m: &Model| m.view().models.into_iter().find(|r| r.id == PARAKEET_V3.id).unwrap();
    assert_eq!(row(&m).state, "missing");
    assert_eq!(m.update(Msg::ChooseTranscriber(id.clone())), None, "not until it is there");

    assert_eq!(m.update(Msg::DownloadModel(id.clone())), Some(Effect::Download { spec: &PARAKEET_V3, generation: 1 }));
    assert_eq!(m.update(Msg::DownloadModel(id.clone())), None, "once at a time");
    m.update(Msg::DownloadProgress { id: id.clone(), generation: 1, fraction: 0.5 });
    assert_eq!((row(&m).state, row(&m).fraction), ("downloading", 0.5));
    m.update(Msg::Downloaded { id: id.clone(), generation: 1, result: Err("offline".into()) });
    assert_eq!((row(&m).state, row(&m).error), ("failed", Some("offline".to_string())));

    m.update(Msg::DownloadModel(id.clone()));
    m.update(Msg::Downloaded { id: id.clone(), generation: 2, result: Ok(()) });
    assert_eq!(row(&m).state, "installed");

    let Some(Effect::SaveSettings(settings)) = m.update(Msg::ChooseTranscriber(id.clone())) else {
        panic!("the choice is saved");
    };
    assert_eq!(settings.transcriber, id);
    assert!(row(&m).chosen);
    assert_eq!(m.update(Msg::RemoveModel(id.clone())), None, "not while chosen");
    assert_eq!(m.update(Msg::RemoveModel(WAV2VEC2_READING.id.into())), None, "never the aligner");

    m.update(Msg::ChooseTranscriber(WAV2VEC2_READING.id.into()));
    assert_eq!(m.update(Msg::RemoveModel(id.clone())), Some(Effect::RemoveModel(&PARAKEET_V3)));
    assert_eq!(row(&m).state, "missing");
}

#[test]
fn a_stopped_download_is_forgotten_not_failed() {
    use leveller_model::transcriber::FLUID_SPEECH_PRO;
    let mut m = ready();
    let id = FLUID_SPEECH_PRO.id.to_string();
    let row = |m: &Model| m.view().models.into_iter().find(|r| r.id == FLUID_SPEECH_PRO.id).unwrap();
    m.update(Msg::DownloadModel(id.clone()));
    assert_eq!(
        m.update(Msg::CancelDownload(id.clone())),
        Some(Effect::CancelDownload { spec: &FLUID_SPEECH_PRO, generation: 1 })
    );
    m.update(Msg::Downloaded { id: id.clone(), generation: 1, result: Err("checksum".into()) });
    assert_eq!(row(&m).state, "missing");

    // Started again before the stopped one has finished: what the stopped one
    // says late is not about this one.
    m.update(Msg::DownloadModel(id.clone()));
    m.update(Msg::DownloadProgress { id: id.clone(), generation: 1, fraction: 0.9 });
    m.update(Msg::Downloaded { id: id.clone(), generation: 1, result: Err("checksum".into()) });
    assert_eq!((row(&m).state, row(&m).fraction), ("downloading", 0.0));
    m.update(Msg::DownloadProgress { id: id.clone(), generation: 2, fraction: 0.3 });
    assert_eq!(row(&m).fraction, 0.3);
}

const STORY: &str = "It was late. The old cat sat down by the fire. Then the rain came.";
const MISREAD: &str = "it was late the cold cat sat down by the fire then the rain came";

/// A chapter with one word misread, and what it is with `takes` after it.
fn story(takes: &[(&str, (usize, usize))]) -> Project {
    let said: Vec<_> = takes.iter().map(|&(text, words)| (text, Some(words))).collect();
    let (_, analysis) = analyse_takes(STORY, MISREAD, &said);
    let recordings = analysis
        .takes
        .iter()
        .enumerate()
        .map(|(k, t)| Recorded { file: format!("take-{:03}.wav", k + 1), at: t.start, seconds: t.end - t.start, words: t.words, level: Matched::default() })
        .collect();
    Project {
        version: PROJECT_VERSION,
        script: STORY.into(),
        recording: "story.wav".into(),
        model: WAV2VEC2_READING.id.into(),
        heard: Vec::new(),
        analysis,
        decisions: Decisions::default(),
        parts: Parts { recordings, ..Parts::default() },
    }
}

fn story_open() -> Model {
    let mut m = ready();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/story.wav"), project: Some(Box::new(story(&[]))) });
    m
}

/// Record words `from..to`, up to the analysis that puts the take in.
const LEVEL: Matched = Matched { gain_db: 7.5, beside_db: Some(-26.0) };

fn record(m: &mut Model, from: usize, to: usize) -> Kept {
    m.update(Msg::AskTake { from, to });
    m.update(Msg::Microphone(Ok("Desk".into())));
    m.update(Msg::StartTake);
    m.update(Msg::StopTake);
    let taken = Taken { file: "take-001.wav".into(), seconds: 2.0, spoken: (0.2, 1.8), level: LEVEL, cut_short: None };
    match m.update(Msg::Taken(Ok(taken))) {
        Some(Effect::Analyse { kept: Some(kept), correction: true, .. }) => *kept,
        other => panic!("the take is analysed: {other:?}"),
    }
}

/// What the analysis of `kept` would bring back.
fn back(kept: &Kept, project: Project) -> Msg {
    Msg::Analysed(Ok(Box::new(Project { decisions: kept.decisions.clone(), ..project })))
}

#[test]
fn recording_again_opens_the_microphone_and_closes_it() {
    let mut m = story_open();
    assert_eq!(m.microphone(), Microphone::Off);
    assert_eq!(m.update(Msg::AskTake { from: 4, to: 6 }), None);
    assert_eq!(m.microphone(), Microphone::Listening);
    let take = m.view().editor.unwrap().take.expect("the sheet");
    assert_eq!((take.before.as_str(), take.text.as_str()), ("It was late. The", "old cat"));
    assert!(take.after.starts_with("sat down") && take.can_play && take.stage == "waiting");

    m.update(Msg::StartTake);
    assert_eq!(m.microphone(), Microphone::Listening, "not before the microphone is open");
    m.update(Msg::Microphone(Ok("Desk".into())));
    m.update(Msg::MicrophoneSilent(true));
    assert!(m.view().editor.unwrap().take.unwrap().problem.is_some());
    m.update(Msg::MicrophoneSilent(false));
    assert!(m.view().editor.unwrap().take.unwrap().problem.is_none());
    assert!(matches!(m.update(Msg::PlayTakeWords), Some(Effect::Play(_))));
    assert_eq!(m.update(Msg::StartTake), Some(Effect::Stop), "nothing plays into the take");
    assert_eq!(m.microphone(), Microphone::Recording("/tmp/story.wav".into()));

    // Nothing else starts under it.
    assert_eq!(m.update(Msg::PlayTakeWords), None);
    assert_eq!(m.update(Msg::ShowChapters), None);
    assert_eq!(m.update(Msg::OpenChapter("/tmp/other.wav".into())), None);
    assert_eq!(m.update(Msg::Export { level: false }), None);
    m.update(Msg::CancelTake);
    assert_eq!(m.microphone(), Microphone::Off);

    // Other words while it is open are recorded with the same microphone.
    m.update(Msg::AskTake { from: 4, to: 6 });
    m.update(Msg::Microphone(Ok("Desk".into())));
    m.update(Msg::AskTake { from: 7, to: 9 });
    assert_eq!(m.view().editor.unwrap().take.unwrap().microphone.as_deref(), Some("Desk"));
    m.update(Msg::StartTake);
    assert!(matches!(m.microphone(), Microphone::Recording(_)));
    m.update(Msg::AskTake { from: 0, to: 2 });
    assert!(matches!(m.microphone(), Microphone::Recording(_)), "not while one is being read");
    m.update(Msg::CancelTake);

    // Leaving the editor takes the sheet, and the microphone, with it.
    m.update(Msg::AskTake { from: 4, to: 6 });
    m.update(Msg::ShowChapters);
    assert_eq!(m.microphone(), Microphone::Off);
}

#[test]
fn a_take_joins_the_comp_and_can_be_undone_and_redone() {
    let mut m = story_open();
    m.update(Msg::Pickup { from: 4, to: 5 });
    let kept = record(&mut m, 4, 5);
    assert_eq!(m.microphone(), Microphone::Off);
    assert_eq!(kept.parts.recordings.len(), 1);
    assert_eq!((kept.parts.recordings[0].words, kept.parts.recordings[0].level), (Some((4, 5)), LEVEL));
    assert!(kept.parts.recordings[0].at > m.project().unwrap().analysis.duration);
    // Its words stay up until it is in the chapter.
    let sheet = |m: &Model| m.view().editor.unwrap().take.map(|t| (t.text, t.stage));
    assert_eq!(sheet(&m), Some(("old".into(), "placing")));
    m.update(Msg::Progress { phase: Phase::Listening, fraction: 0.5 });
    assert_eq!(sheet(&m), Some(("old".into(), "placing")));

    let with = story(&[("the old cat sat", (4, 5))]);
    let Some(Effect::Save(saved)) = m.update(back(&kept, with.clone())) else { panic!("saved") };
    assert_eq!(saved.parts.recordings, with.parts.recordings);
    assert!(saved.decisions.pickups.is_empty(), "recorded, so no longer to be");
    assert_eq!(sheet(&m), None);
    let editor = m.view().editor.unwrap();
    assert!(editor.map.iter().any(|p| p.start >= editor.duration), "the take plays");
    assert!(editor.removed.iter().all(|r| r.1 <= editor.duration + 1e-9), "{:?}", editor.removed);
    assert_eq!(editor.selected.as_deref(), Some(with.analysis.groups[0].id.as_str()));
    let edit = editor.edits.iter().find(|e| e.kind == "recorded").expect("it is in the list");
    assert_eq!(edit.label, "Recorded “old”");

    let Some(Effect::Analyse { kept: Some(kept), .. }) = m.update(Msg::Undo) else { panic!("analysed without it") };
    assert!(kept.parts.recordings.is_empty());
    assert_eq!(kept.decisions.pickups, [(4, 5)], "to be recorded again, as before");
    m.update(back(&kept, story(&[])));
    let editor = m.view().editor.unwrap();
    assert!(editor.can_redo && editor.takes.is_empty());

    let Some(Effect::Analyse { kept: Some(kept), .. }) = m.update(Msg::Redo) else { panic!("analysed with it") };
    assert_eq!(kept.parts.recordings, with.parts.recordings);
    m.update(Msg::Analysed(Err("stopped".into())));
    assert!(m.view().editor.unwrap().can_redo, "a redo that failed can be tried again");
    m.update(Msg::Redo);
    m.update(back(&kept, with.clone()));

    // Or taken off the list of edits, which is undone like any other.
    let Some(Effect::Analyse { kept: Some(kept), .. }) = m.update(Msg::RemoveEdit("take:0".into())) else { panic!("analysed") };
    assert!(kept.parts.recordings.is_empty());
    m.update(back(&kept, story(&[])));
    assert!(m.view().editor.unwrap().can_undo);
}

#[test]
fn a_take_that_says_something_else_is_not_put_in() {
    let mut m = story_open();
    let before = m.project().unwrap().clone();
    let kept = record(&mut m, 4, 5);
    let Some(Effect::Save(saved)) = m.update(back(&kept, story(&[("then the rain came", (4, 5))]))) else { panic!("saved") };
    assert!(saved.parts.recordings.is_empty());
    assert_eq!(saved.analysis, before.analysis);
    assert_eq!(saved.decisions.pickups, [(4, 5)], "still to be recorded");
    assert!(m.view().notice.is_some());

    // Nor is one whose analysis failed, or that was never written.
    record(&mut m, 9, 10);
    assert!(matches!(m.update(Msg::Analysed(Err("stopped".into()))), Some(Effect::Save(_))));
    assert_eq!(m.view().notice.as_deref(), Some("The take could not be put in: stopped"));
    assert_eq!(m.view().editor.unwrap().take, None);
    assert_eq!(m.project().unwrap().decisions.pickups, [(4, 5), (9, 10)]);
    m.update(Msg::AskTake { from: 4, to: 5 });
    m.update(Msg::Microphone(Ok("Desk".into())));
    m.update(Msg::StartTake);
    assert_eq!(m.update(Msg::Taken(Err("the disk is full".into()))), None);
    assert!(m.view().notice.unwrap().contains("the disk is full"));
    assert_eq!(m.microphone(), Microphone::Off);
}

#[test]
fn a_suggestion_is_recorded_as_its_sentence_or_put_on_the_list() {
    let mut m = story_open();
    let id = m.project().unwrap().analysis.divergences[0].id.clone();
    m.update(Msg::AskTakeAt(id.clone()));
    assert_eq!(m.view().editor.unwrap().take.unwrap().text, "The old cat sat down by the fire.");
    assert!(matches!(m.update(Msg::ListTake), Some(Effect::Save(_))));
    assert_eq!(m.project().unwrap().decisions.resolution(&id), Resolution::KeepScript);
    m.update(Msg::AskTakeAt(id.clone()));
    assert_eq!(m.update(Msg::ListTake), None);
    assert_eq!(m.project().unwrap().decisions.resolution(&id), Resolution::KeepScript, "on the list still");
    assert_eq!(m.punch_list().len(), 1);

    let kept = record(&mut m, 3, 10);
    m.update(back(&kept, story(&[("the old cat sat down by the fire", (3, 10))])));
    assert!(m.punch_list().is_empty(), "recorded, so off the list");
    assert!(m.view().editor.unwrap().edits.iter().all(|e| e.kind != "pickup"));

    m.update(Msg::AskTake { from: 0, to: 2 });
    assert!(matches!(m.update(Msg::ListTake), Some(Effect::Save(_))));
    assert_eq!(m.project().unwrap().decisions.pickups, [(0, 2)]);
}

#[test]
fn words_a_take_did_not_read_stay_on_the_list() {
    let mut m = story_open();
    m.update(Msg::Pickup { from: 3, to: 10 });
    let kept = record(&mut m, 3, 10);
    let some = story(&[("the old cat sat", (3, 10))]);
    let read = |w| some.analysis.passes.iter().any(|p| p.take.is_some() && p.reads(w));
    assert!((3..7).all(read) && !(7..10).any(read));
    m.update(back(&kept, some.clone()));
    assert_eq!(m.project().unwrap().decisions.pickups, [(7, 10)]);
    assert!(m.view().notice.unwrap().starts_with("3 of those words"));
}

#[test]
fn a_take_read_after_a_wait_is_shown_as_what_it_did() {
    let mut m = story_open();
    let kept = record(&mut m, 4, 5);
    let late = story(&[("......................................................... the old cat sat", (4, 5))]);
    let take = late.analysis.passes.iter().find(|p| p.take.is_some()).unwrap();
    assert!(take.start - late.parts.recordings[0].at > 1.5, "{} {}", take.start, late.parts.recordings[0].at);
    m.update(back(&kept, late.clone()));
    assert_eq!(m.view().editor.unwrap().selected, Some(late.analysis.groups[0].id.clone()));
}

#[test]
fn the_original_has_only_the_chapters_own_recording_on_it() {
    let mut m = story_open();
    let kept = record(&mut m, 4, 5);
    m.update(back(&kept, story(&[("the old cat sat", (4, 5))])));
    let duration = m.project().unwrap().analysis.duration;
    assert!(m.view().editor.unwrap().words[4].span.unwrap().0 > duration, "the edit has the take's");
    m.update(Msg::Hear(Hear::Original));
    let editor = m.view().editor.unwrap();
    assert!(editor.words.iter().all(|w| w.span.is_some_and(|s| s.1 <= duration)));

    // The one reading the chapter has of it cannot be called one reading.
    let group = editor.issues.iter().find(|i| i.kind == "retake").unwrap();
    assert!(!group.repeated);
    assert_eq!(m.update(Msg::NotRetake(group.group.unwrap())), None);

    // What a take misread is heard in the take, whichever is shown.
    let mut m = story_open();
    let kept = record(&mut m, 3, 10);
    m.update(back(&kept, story(&[("the old cat sat town by the fire", (3, 10))])));
    let a = &m.project().unwrap().analysis;
    let wrong = a.divergences.iter().find(|d| d.start > a.duration).expect("town for down").id.clone();
    m.update(Msg::Hear(Hear::Original));
    let Some(Effect::Play(Playback::Range { start, end })) = m.update(Msg::PlayIssue(wrong)) else { panic!("plays") };
    assert!(start < end, "{start}..{end}");
}

#[test]
fn a_pause_at_the_end_is_not_drawn_at_a_take() {
    let mut m = story_open();
    let kept = record(&mut m, 4, 5);
    let mut project = story(&[("the old cat sat", (4, 5))]);
    project.decisions = kept.decisions.clone();
    let end = project.analysis.duration - 0.01;
    assert!(project.decisions.add_pause(end, 2.0, (0.0, 0.3)));
    m.update(Msg::Analysed(Ok(Box::new(project))));
    let words = m.view().editor.unwrap().words;
    assert!(words.iter().all(|w| w.pauses.iter().all(|p| p.kind != "added")), "no word comes after it");
}

/// A chapter of the story recorded here, when what was read of it so far is
/// these sessions.
fn sittings(sessions: &[&str], takes: &[(&str, (usize, usize))]) -> Project {
    let said: Vec<_> = takes.iter().map(|&(text, words)| (text, Some(words))).collect();
    let analysis = |sessions: &[&str]| analyse_takes(STORY, &sessions.join(" / "), &said).1;
    let of = story(takes);
    let recordings = of.parts.recordings.iter().zip(&analysis(sessions).takes).map(|(r, t)| Recorded { at: t.start, ..r.clone() }).collect();
    let mut all = Vec::new();
    for k in 0..sessions.len() {
        let before: f64 = all.iter().map(|s: &Session| s.to - s.from).sum();
        let length = analysis(&sessions[..=k]).duration - before;
        all.push(Session { file: format!("take-{:03}.wav", k + 1), from: 0.0, to: length, level: LEVEL });
    }
    let mut analysis = analysis(sessions);
    if sessions.is_empty() {
        (analysis.duration, analysis.passes) = (0.0, Vec::new());
    }
    Project { analysis, parts: Parts { scripted: true, sessions: all, recordings }, ..of }
}

/// What the shell would bring back of `project` for `kept`: with its one take
/// where that has it.
fn placed(kept: &Kept, mut project: Project) -> Project {
    let a = &mut project.analysis;
    let by = kept.parts.recordings[0].at - a.takes[0].start;
    (a.takes[0].start, a.takes[0].end) = (a.takes[0].start + by, a.takes[0].end + by);
    for pass in a.passes.iter_mut().filter(|p| p.take.is_some()) {
        (pass.start, pass.end) = (pass.start + by, pass.end + by);
        for r in &mut pass.words {
            (r.start, r.end, r.heard_span) = (r.start + by, r.end + by, (r.heard_span.0 + by, r.heard_span.1 + by));
        }
    }
    Project { parts: kept.parts.clone(), ..project }
}

/// Begin the story from its script, up to the sheet.
fn begun() -> Model {
    let mut m = ready();
    m.update(Msg::SetScript(STORY.into()));
    let Some(Effect::Analyse { recording, kept: Some(kept), correction: false, .. }) = m.update(Msg::Begin("/tmp/story.wav".into())) else {
        panic!("the empty chapter is made")
    };
    assert_eq!((recording, kept.parts.scripted), ("/tmp/story.wav".into(), true));
    m.update(back(&kept, sittings(&[], &[])));
    m
}

/// Read on into an open sheet, until the analysis of `session`.
fn read_on(m: &mut Model, session: &Session) -> Kept {
    m.update(Msg::Microphone(Ok("Desk".into())));
    m.update(Msg::StartTake);
    assert!(matches!(m.microphone(), Microphone::Recording(_)));
    // Which stops a session as well as Stop does.
    m.update(Msg::CancelTake);
    assert!(m.wanted().is_some() && m.holds_a_recording());
    let taken = Taken { file: session.file.clone(), seconds: 99.0, spoken: (session.from, session.to), level: session.level, cut_short: None };
    match m.update(Msg::Taken(Ok(taken))) {
        Some(Effect::Analyse { kept: Some(kept), correction: true, .. }) => *kept,
        other => panic!("the session is analysed: {other:?}"),
    }
}

#[test]
fn a_chapter_begins_from_its_script_with_the_microphone_open() {
    let mut m = ready();
    assert_eq!(m.update(Msg::Begin("/tmp/story.wav".into())), None, "no script yet");
    assert!(m.view().notice.is_some());

    let mut m = begun();
    assert_eq!(m.microphone(), Microphone::Listening);
    let v = m.view();
    assert_eq!((v.screen, v.recording_name.as_deref(), v.script.as_str()), ("editor", Some("story"), STORY));
    let editor = v.editor.unwrap();
    assert!(editor.unfinished && editor.words.iter().all(|w| w.state == "unread") && editor.issues.is_empty());
    let take = editor.take.unwrap();
    assert!(take.on && !take.can_play && take.before.is_empty());
    assert_eq!(take.text, STORY);
    assert_eq!(m.update(Msg::ListTake), None);
    assert!(m.wanted().is_some(), "there is no later for it");
    m.update(Msg::CancelTake);
    assert_eq!(m.update(Msg::Export { level: false }), None, "nothing to write");
    assert_eq!(m.update(Msg::PlayFrom(0.0)), None, "nor to play");
    // Some of its words, marked to be recorded, are the first to be.
    m.update(Msg::AskTake { from: 3, to: 5 });
    assert_eq!(m.wanted(), Some(&Wanted::On { from: 0 }));

    // Where it could not be begun, the script is still there to begin from.
    let mut m = ready();
    m.update(Msg::SetScript(STORY.into()));
    m.update(Msg::Begin("/tmp/story.wav".into()));
    m.update(Msg::Analysed(Err("the disk is full".into())));
    let v = m.view();
    assert_eq!((v.screen, v.recording_name, v.script.as_str()), ("setup", None, STORY));
    assert!(matches!(v.status, view::StatusView::Failed { .. }));
}

#[test]
fn a_chapter_is_read_on_from_where_it_stopped() {
    let (first, second) = ("it was late the cold cat sat down by the fire", "then the rain came");
    let mut m = begun();
    let one = sittings(&[first], &[]);
    let kept = read_on(&mut m, &one.parts.sessions[0]);
    assert_eq!(kept.parts, one.parts);
    assert!((kept.duration - one.analysis.duration).abs() < 1e-6);
    let sheet = m.view().editor.unwrap().take.unwrap();
    assert!(sheet.on && sheet.stage == "placing");
    assert!(matches!(m.update(back(&kept, one.clone())), Some(Effect::Save(_))));
    assert_eq!(m.microphone(), Microphone::Off);
    let editor = m.view().editor.unwrap();
    assert!(editor.take.is_none() && editor.unfinished && m.view().notice.is_none());

    // A word of it again, which is then after what is read next, and so is
    // what is cut in it. A line not read yet is on the list to be.
    m.update(Msg::Pickup { from: 11, to: 13 });
    let kept = record(&mut m, 4, 5);
    let with = sittings(&[first], &[("the old cat sat", (4, 5))]);
    let with = placed(&kept, with);
    m.update(back(&kept, with.clone()));
    let at = with.parts.recordings[0].at;
    m.update(Msg::Hear(Hear::Original));
    m.update(Msg::Cut { from: at + 0.1, to: at + 0.2 });
    m.update(Msg::Hear(Hear::Edit));

    m.update(Msg::AskOn);
    let sheet = m.view().editor.unwrap().take.unwrap();
    assert_eq!((sheet.before.as_str(), sheet.text.as_str()), ("It was late. The old cat sat down by the fire. ", "Then the rain came."));
    let whole = m.view().editor.unwrap().edit_duration;
    let Some(Effect::Play(Playback::Pieces(pieces))) = m.update(Msg::PlayTakeWords) else { panic!("the sentence before") };
    let length: f64 = pieces.iter().map(|p| p.end - p.start).sum();
    assert!(length > 0.5 && length < whole - 0.5, "{length} of {whole}");

    let both = sittings(&[first, second], &[("the old cat sat", (4, 5))]);
    let before = m.project().unwrap().clone();
    let kept = read_on(&mut m, &both.parts.sessions[1]);
    assert_eq!(kept.parts.sessions, both.parts.sessions);
    let by = kept.parts.recordings[0].at - at;
    assert!(by > 0.0 && kept.parts.recordings[0].at >= kept.duration + 1.0);
    assert!((kept.decisions.cuts[0].0 - at - by - 0.1).abs() < 1e-6);
    m.update(back(&kept, placed(&kept, both)));
    let editor = m.view().editor.unwrap();
    assert!(!editor.unfinished && editor.unread_words == 0);
    assert!(editor.edits.iter().all(|e| e.kind != "pickup"), "read, so no longer to be");
    assert_eq!(editor.selected, None);
    assert_eq!(m.update(Msg::AskOn), None, "read to the end");

    // Taken back, it is the chapter it was; and put back.
    let Some(Effect::Analyse { kept: Some(back_to), .. }) = m.update(Msg::Undo) else { panic!("analysed without it") };
    assert_eq!(*back_to, Kept::of(&before));
    m.update(back(&back_to, with));
    assert!(m.view().editor.unwrap().unfinished);
    let Some(Effect::Analyse { kept: Some(again), .. }) = m.update(Msg::Redo) else { panic!("analysed with it") };
    assert_eq!(again.parts, kept.parts);
    assert_eq!(again.decisions.cuts, kept.decisions.cuts);
}

#[test]
fn a_session_with_none_of_the_script_in_it_is_left_out() {
    let first = "it was late the cold cat sat down by the fire";
    let mut m = begun();
    let one = sittings(&[first], &[]);
    let kept = read_on(&mut m, &one.parts.sessions[0]);
    m.update(back(&kept, one));
    let before = m.project().unwrap().clone();
    m.update(Msg::AskOn);
    let noise = sittings(&[first, "um"], &[]);
    let kept = read_on(&mut m, &noise.parts.sessions[1]);
    assert_eq!(m.update(back(&kept, noise)), Some(Effect::Save(Box::new(before.clone()))));
    assert!(m.view().notice.is_some());

    // Nor is there anything in one that could not be listened to.
    m.update(Msg::AskOn);
    let more = sittings(&[first, "then the rain came"], &[]);
    let kept = read_on(&mut m, &more.parts.sessions[1]);
    assert_eq!(m.update(Msg::PlayFrom(0.0)), None, "its audio is not the edit's any more");
    assert_eq!(m.update(Msg::Analysed(Err("stopped".into()))), None);
    assert_eq!(m.project(), Some(&before));
    // But it was read, and can be put in once that works.
    let sheet = m.view().editor.unwrap().take.unwrap();
    assert_eq!((sheet.stage, sheet.problem.as_deref()), ("unplaced", Some("The recording could not be put in: stopped")));
    assert!(m.holds_a_recording() && m.microphone() == Microphone::Off);
    let Some(Effect::Analyse { kept: Some(again), .. }) = m.update(Msg::StartTake) else { panic!("tried again") };
    assert_eq!(*again, kept);
    m.update(Msg::Analysed(Err("stopped".into())));
    m.update(Msg::CancelTake);
    assert!(!m.holds_a_recording() && m.view().editor.unwrap().take.is_none());
    m.update(Msg::AskOn);
    let kept = read_on(&mut m, &more.parts.sessions[1]);
    m.update(back(&kept, more));
    assert!(!m.view().editor.unwrap().unfinished);
}

#[test]
fn what_could_not_be_written_can_be_when_there_is_room() {
    let first = "it was late the cold cat sat down by the fire";
    let mut m = begun();
    let one = sittings(&[first], &[]);
    m.update(Msg::Microphone(Ok("Desk".into())));
    m.update(Msg::StartTake);
    // The disk filled up under it, and ended it.
    m.update(Msg::Unwritten("no space left".into()));
    assert_eq!(m.view().editor.unwrap().take.unwrap().stage, "unplaced");
    assert_eq!(m.microphone(), Microphone::Keeping);
    m.update(Msg::StartTake);
    assert_eq!(m.microphone(), Microphone::Finishing);
    m.update(Msg::Unwritten("no space left".into()));
    m.update(Msg::StartTake);
    let Session { file, from, to, level } = one.parts.sessions[0].clone();
    let taken = Taken { file, seconds: to, spoken: (from, to), level, cut_short: None };
    assert!(matches!(m.update(Msg::Taken(Ok(taken))), Some(Effect::Analyse { .. })));
    assert_eq!(m.microphone(), Microphone::Off);
}

#[test]
fn a_correction_to_what_both_have_stays_when_a_session_is_taken_back() {
    let first = "it was late the cold cat sat down by the fire";
    let mut m = begun();
    let one = sittings(&[first], &[]);
    let kept = read_on(&mut m, &one.parts.sessions[0]);
    m.update(back(&kept, one.clone()));
    m.update(Msg::AskOn);
    let both = sittings(&[first, "then the train came"], &[]);
    let kept = read_on(&mut m, &both.parts.sessions[1]);
    m.update(back(&kept, both.clone()));
    for word in [4, 13] {
        let id = m.project().unwrap().analysis.divergences.iter().find(|d| d.from == word).expect("misread").id.clone();
        m.update(Msg::AskSaidAt(id));
        let Some(Effect::Analyse { kept: Some(kept), .. }) = m.update(Msg::Said("rain".into())) else { panic!("analysed") };
        m.update(back(&kept, both.clone()));
    }
    assert_eq!(m.project().unwrap().decisions.overrides.said.len(), 2);
    let Some(Effect::Analyse { kept: Some(kept), .. }) = m.update(Msg::Undo) else { panic!("analysed without it") };
    let said = &kept.decisions.overrides.said;
    assert!(said.len() == 1 && said[0].start < one.analysis.duration, "{said:?}");
}
