use std::path::PathBuf;

use leveller_io::reader::{PROJECT_VERSION, Phase, Project};
use leveller_reader::analysis::Class;
use leveller_reader::edit::{Decisions, GroupStatus, Resolution};
use leveller_reader::synthetic::analyse_said;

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
    }
}

fn opened() -> Model {
    let mut m = Model::new();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/take.wav"), project: Some(Box::new(project())) });
    m
}

#[test]
fn a_new_recording_asks_for_its_script_and_an_old_one_opens_its_project() {
    let mut m = Model::new();
    m.update(Msg::Opened { recording: PathBuf::from("/tmp/new.wav"), project: None });
    assert_eq!(m.view().screen, "setup");
    assert_eq!(m.update(Msg::Analyse), None, "no script yet");
    assert!(m.view().notice.is_some());
    m.update(Msg::SetScript("Hello.".into()));
    assert!(matches!(m.update(Msg::Analyse), Some(Effect::Analyse { .. })));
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
fn the_retakes_card_shows_lanes_on_a_shared_word_axis() {
    let mut m = opened();
    m.update(Msg::SelectGroup(0));
    let v = m.view();
    assert_eq!(v.screen, "retakes");
    let card = v.retakes.expect("retakes").card.expect("a card");
    assert_eq!(card.x.len(), card.words.len() + 1);
    assert!((card.x.last().unwrap() - 100.0).abs() < 1e-6);
    assert_eq!(card.lanes.len(), 4);
    assert!(card.lanes[3].from > 0, "the last pass starts halfway across");
    assert!(card.lanes[2].truncated);
    assert!(card.segments.len() >= 2, "stitched");
    assert_eq!(card.joins.len(), card.segments.len() - 1);
    assert!(!card.why.is_empty());
}

#[test]
fn taking_applying_and_bulk_apply_respect_stitching() {
    let mut m = opened();
    let card = {
        m.update(Msg::SelectGroup(0));
        m.view().retakes.unwrap().card.unwrap()
    };
    // Take the whole of pass 1. The word after the retake was only read by
    // the last pass, so there is still one join, into it.
    let effect = m.update(Msg::TakeAll { group: 0, member: 0 });
    assert!(matches!(effect, Some(Effect::Save(_))));
    let after = m.view().retakes.unwrap().card.unwrap();
    assert_eq!(after.segments.len(), 2);
    assert!(after.segments[0].manual);
    assert_eq!(after.segments[0].member, 0);
    assert_eq!(after.joins[0].at, after.words.len() - 1);
    // Words pass 4 did not read cannot be taken from it.
    m.update(Msg::Take { group: 0, member: 3, from: card.from, to: card.from });
    assert!(m.view().notice.is_some_and(|n| n.contains("did not read")));

    // Back to the suggestion, which is stitched: bulk apply leaves it.
    m.update(Msg::ResetGroup(0));
    m.update(Msg::SetFloor(0.5));
    m.update(Msg::BulkApply);
    assert_eq!(m.project().unwrap().decisions.status(&m.project().unwrap().analysis.groups[0]), GroupStatus::Open);
    assert!(m.view().notice.is_some_and(|n| n.contains("stitched")));

    m.update(Msg::SetGroupStatus { group: 0, status: GroupStatus::Applied });
    let v = m.view();
    assert!(v.retakes.unwrap().removed_sec > 5.0);
}

#[test]
fn a_join_plays_both_sides_of_the_cut() {
    let mut m = opened();
    m.update(Msg::SelectGroup(0));
    let card = m.view().retakes.unwrap().card.unwrap();
    let at = card.from + card.joins[0].at;
    match m.update(Msg::PlayJoin { group: 0, at }) {
        Some(Effect::Play(Playback::Pieces(pieces))) => {
            assert_eq!(pieces.len(), 2);
            assert!(pieces[0].end <= pieces[1].start, "the earlier pass, then the later one");
        }
        other => panic!("{other:?}"),
    }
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

/// The names `ui/script-reader/ipc.ts` reads. A rename here that is not
/// made there would draw an empty window rather than fail to compile.
#[test]
fn the_view_serialises_with_the_names_the_webview_reads() {
    let mut m = opened();
    let editor = serde_json::to_value(m.view()).unwrap();
    for key in ["revision", "screen", "recordingName", "modelInstalled", "hasProject", "status", "export", "editor"] {
        assert!(editor.get(key).is_some(), "{key}");
    }
    for key in ["wordCount", "words", "overview", "ribbon", "issues", "punchList", "removedSec", "unreadWords"] {
        assert!(editor["editor"].get(key).is_some(), "editor.{key}");
    }
    assert_eq!(editor["status"]["kind"], "idle");
    m.update(Msg::SelectGroup(0));
    let retakes = serde_json::to_value(m.view()).unwrap();
    for key in ["x", "lanes", "owner", "segments", "joins", "why"] {
        assert!(retakes["retakes"]["card"].get(key).is_some(), "card.{key}");
    }
    assert!(retakes["retakes"]["card"]["lanes"][0].get("levelOffsetDb").is_some());
}

#[test]
fn added_words_can_be_called_a_retake_and_a_group_can_be_called_one_reading() {
    let mut m = opened();
    let p = m.project().unwrap().clone();
    let aside = p.analysis.divergences.iter().find(|d| d.class == Class::Aside).unwrap();
    let Some(Effect::Analyse { overrides: Some(o), .. }) = m.update(Msg::MarkRetake(aside.id.clone())) else {
        panic!("a correction runs the analysis again");
    };
    assert_eq!(o.retakes, [aside.retake_at.unwrap_or(aside.start)]);
    assert!(m.is_working());
    m.update(Msg::Analysed(Err("stopped".into())));

    let Some(Effect::Analyse { overrides: Some(o), .. }) = m.update(Msg::NotRetake(0)) else {
        panic!("a correction runs the analysis again");
    };
    let g = &p.analysis.groups[0];
    assert_eq!(o.not_retakes.len(), g.passes.len() - 1);
    let second = &p.analysis.passes[g.passes[1]];
    assert!(o.not_retakes[0].0 <= second.start && second.start < o.not_retakes[0].1);
}
