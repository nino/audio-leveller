/**
 * The bridge to the Rust shell, and the shapes that cross it.
 *
 * The shell owns the state (`leveller-reader-ui`'s `Model`). It sends a `View`
 * after every change, as the result of `send` or as a `view` event when the
 * analysis makes progress or playback stops, and the window draws from that
 * alone. These types mirror `crates/leveller-reader-ui/src/view.rs`.
 */

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Class = "misreading" | "minor" | "disfluency" | "falseStart" | "aside" | "skip" | "uncertain";
export type Resolution = "open" | "acceptRead" | "keepScript" | "ignore" | "cut";
export type GroupStatus = "open" | "applied" | "rejected";

export type StatusView =
  | { kind: "idle" }
  | { kind: "working"; label: string; fraction: number }
  | { kind: "failed"; message: string };

export type ExportView =
  | { kind: "idle" }
  | { kind: "working" }
  | { kind: "done"; edited: string; processed: string | null }
  | { kind: "failed"; message: string };

export interface WordView {
  raw: string;
  before: string;
  state: "read" | "unread" | "issue" | "resolved" | "retake";
  class: Class | null;
  heard: string | null;
  inserted: string | null;
  issue: string | null;
  group: number | null;
  at: number | null;
  wildcard: boolean;
}

export interface IssueView {
  id: string;
  kind: "divergence" | "retake";
  class: Class | null;
  label: string;
  start: number;
  end: number;
  from: number;
  to: number;
  expected: string;
  heard: string;
  confidence: number;
  resolution: Resolution;
  status: GroupStatus | null;
  why: string;
  canCut: boolean;
  /** Added words the person can say were a retake after all. */
  canRetake: boolean;
  group: number | null;
}

export interface FilterView {
  class: Class;
  label: string;
  shown: boolean;
  count: number;
}

export interface PunchItem {
  id: string;
  from: number;
  to: number;
  text: string;
  start: number;
  end: number;
  class: Class;
}

export interface EditorView {
  duration: number;
  model: string;
  wordCount: number;
  words: WordView[];
  after: string;
  overview: [number, number][];
  ribbon: [number, number][][];
  issues: IssueView[];
  selected: string | null;
  filters: FilterView[];
  open: number;
  resolved: number;
  punchList: PunchItem[];
  scriptEdits: number;
  removedSec: number;
  unreadWords: number;
  clarity: number;
}

export interface GroupSummary {
  index: number;
  label: string;
  status: GroupStatus;
  stitched: boolean;
  confidence: number;
}

export interface LaneView {
  member: number;
  number: number;
  /** Card-local words this pass read, `from..to`. */
  from: number;
  to: number;
  start: number;
  duration: number;
  truncated: boolean;
  levelOffsetDb: number;
  divergences: [number, string][];
  fillers: [number, string][];
  /** Per card-local word, the peaks of its audio; empty where not read. */
  peaks: number[][];
}

export interface SegmentView {
  member: number;
  from: number;
  to: number;
  manual: boolean;
}

export interface JoinView {
  /** Card-local index of the first word after the join. */
  at: number;
  restart: boolean;
}

export interface WhyLine {
  tone: string;
  text: string;
}

export interface CardView {
  index: number;
  id: string;
  /** Script words `from..to` are on the card; everything else is card-local. */
  from: number;
  to: number;
  words: string[];
  /** Column edges in percent, one more than the words. */
  x: number[];
  lanes: LaneView[];
  owner: (number | null)[];
  suggested: (number | null)[];
  segments: SegmentView[];
  joins: JoinView[];
  why: WhyLine[];
  notes: string[];
  status: GroupStatus;
  confidence: number;
  doubtful: boolean;
  start: number;
  end: number;
}

export interface RetakesView {
  groups: GroupSummary[];
  active: number;
  card: CardView | null;
  floor: number;
  open: number;
  joins: number;
  removedSec: number;
}

export interface View {
  /** Counts the messages the model has applied; a higher one is newer. */
  revision: number;
  screen: "setup" | "editor" | "retakes";
  recording: string | null;
  recordingName: string | null;
  script: string;
  modelInstalled: boolean;
  hasProject: boolean;
  status: StatusView;
  notice: string | null;
  export: ExportView;
  playing: boolean;
  windowActive: boolean;
  dragOver: boolean;
  editor: EditorView | null;
  retakes: RetakesView | null;
}

/**
 * What a click or a key can ask for. Mirrors `Input` in `view.rs`. Word
 * indices in the comp inputs are script indices, and `take`'s `to` is the
 * last word taken, not one past it.
 */
export type Input =
  | { kind: "setScript"; text: string }
  | { kind: "analyse" }
  | { kind: "editScript" }
  | { kind: "show"; screen: "setup" | "editor" | "retakes" }
  | { kind: "selectIssue"; id: string | null }
  | { kind: "step"; delta: number; openOnly: boolean }
  | { kind: "resolve"; id: string; resolution: Resolution }
  | { kind: "markRetake"; id: string }
  | { kind: "notRetake"; group: number }
  | { kind: "toggleFilter"; class: Class }
  | { kind: "selectGroup"; group: number }
  | { kind: "stepGroup"; delta: number }
  | { kind: "take"; group: number; member: number; from: number; to: number }
  | { kind: "takeAll"; group: number; member: number }
  | { kind: "nudge"; group: number; at: number; direction: number }
  | { kind: "resetGroup"; group: number }
  | { kind: "setGroupStatus"; group: number; status: GroupStatus }
  | { kind: "bulkApply" }
  | { kind: "setFloor"; floor: number }
  | { kind: "playIssue"; id: string }
  | { kind: "playFrom"; seconds: number }
  | { kind: "playComp"; group: number }
  | { kind: "playJoin"; group: number; at: number }
  | { kind: "stop" }
  | { kind: "export"; level: boolean }
  | { kind: "dismissNotice" };

export interface Notes {
  revisedScript: string | null;
  punchList: PunchItem[];
}

export const shell = {
  view: (): Promise<View> => invoke("view"),
  send: (input: Input): Promise<View> => invoke("send", { input }),
  /** The open panel, for the recording or for a script file. */
  chooseFile: (script: boolean): Promise<View> => invoke("choose_file", { script }),
  notes: (): Promise<Notes> => invoke("notes"),
  reveal: (path: string): Promise<void> => invoke("reveal", { path }),
  onView: (callback: (view: View) => void): Promise<UnlistenFn> =>
    listen<View>("view", (event) => callback(event.payload)),
  /** Where playback is, in seconds of the recording, or null when stopped. */
  onPlayhead: (callback: (seconds: number | null) => void): Promise<UnlistenFn> =>
    listen<number | null>("playhead", (event) => callback(event.payload)),
};
