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
export type Resolution = "open" | "acceptRead" | "keepScript" | "ignore" | "cut" | "misheard";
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

export type Hear = "edit" | "original";

/** A piece of the edit: `start..end` of the recording plays from `at`. */
export interface Placed {
  start: number;
  end: number;
  at: number;
  /**
   * Room tone for a pause added at this moment of the recording; then
   * `start..end` is where the tone comes from, not where it plays.
   */
  fill?: number | null;
}

export interface PauseView {
  kind: "long" | "shortened" | "added";
  /** How long it is in the edit now. */
  seconds: number;
  /** How long it was as recorded. */
  was: number;
  /** The silence, in seconds of the recording. */
  start: number;
  end: number;
  edit: string | null;
}

export interface PauseSettings {
  longerThan: number;
  shortenTo: number;
  add: number;
}

export interface MarkView {
  /** What the edit took out just before a word. */
  kind: "cut" | "added" | "retake" | "join";
  seconds: number;
  /** The id of the edit in the list that made it. */
  edit: string | null;
}

export interface WordView {
  raw: string;
  before: string;
  state: "read" | "unread" | "cut" | "issue" | "resolved" | "retake";
  class: Class | null;
  heard: string | null;
  inserted: string | null;
  insertedCut: boolean;
  issue: string | null;
  group: number | null;
  /** The reading the edit keeps, in seconds of the recording. */
  span: [number, number] | null;
  pickup: boolean;
  mark: MarkView | null;
  /** The pauses just before this word. */
  pauses: PauseView[];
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
  /** A retake the chapter's own recording has more than one take of. */
  repeated: boolean;
  /** Open divergences just like this one, itself included. */
  alike: number;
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

export interface TakeLane {
  member: number;
  number: number;
  /** Per word of the folder, the stretch of the recording this take spent on it. */
  reads: ([number, number] | null)[];
  /** Script indices of words this take misread or skipped. */
  misread: number[];
  truncated: boolean;
  levelOffsetDb: number;
}

export interface TakeFolder {
  group: number;
  id: string;
  status: GroupStatus;
  label: string;
  /** Script words `from..to`. */
  from: number;
  to: number;
  /** Where the group starts in the edit. */
  at: number;
  /** Per word, the stretch of the edit it fills. */
  columns: ([number, number] | null)[];
  lanes: TakeLane[];
  owner: (number | null)[];
  suggested: (number | null)[];
  /** Script indices of the first word after each change of take. */
  joins: number[];
  /** The comp's runs of words from one take, with their edges in time. */
  segments: Segment[];
  doubtful: boolean;
}

/** A run of a comp's words from one take, as its edges can be moved. */
export interface Segment {
  member: number;
  /** Script words `from..to`. */
  from: number;
  to: number;
  /** In seconds of the recording, and how far either edge may go. */
  start: number;
  end: number;
  reach: [number, number];
  trimmedStart: boolean;
  trimmedEnd: boolean;
  /** Where it starts and ends in the edit. */
  at: number;
  until: number;
  /** Which stretch of the group it was read in: segments meet only within one. */
  stretch: number;
}

/** The edit and one retake's folder as a dragged comp edge would leave them. */
export interface Preview {
  map: Placed[];
  editDuration: number;
  folder: TakeFolder;
}

/** How a waveform's height follows the level. */
export type Waveform = "linear" | "squareRoot" | "decibels";

export type Side = "start" | "end";

/** A correction of what was said, being written. */
export interface SaidView {
  /** In seconds of the recording. */
  start: number;
  end: number;
  /** What the transcript heard there. */
  heard: string;
}

/** What is being recorded. */
export interface TakeView {
  /** The script is read on from here, rather than some words of it again. */
  on: boolean;
  /** The words, and the script either side of them: all of it, when reading on. */
  before: string;
  text: string;
  after: string;
  /**
   * "finishing" is written to the disk, "placing" listened to and put in the
   * chapter, and "unplaced" is when that could not be done.
   */
  stage: "waiting" | "recording" | "finishing" | "placing" | "unplaced";
  /** Its name, once it is open. */
  microphone: string | null;
  problem: string | null;
  /** The edit has a reading of the words, or of the ones before the rest. */
  canPlay: boolean;
}

/** What the microphone hears, twenty times a second while it is open. */
export interface Meter {
  /** The loudest sample since the last one, 1 being full scale. */
  peak: number;
  /** How long the take is, while one is recorded. */
  seconds: number | null;
}

export interface EditView {
  id: string;
  kind: "cut" | "script" | "pickup" | "takes" | "retake" | "pause" | "heard" | "said" | "recorded";
  label: string;
  /** In seconds of the recording. */
  at: number;
}

export interface EditorView {
  duration: number;
  /** Where on the timeline after the recording each take starts. */
  takeStarts: number[];
  editDuration: number;
  hear: Hear;
  map: Placed[];
  /** Stretches of the recording the edit leaves out. */
  removed: [number, number][];
  /** Of those, the ones cut by hand. */
  cuts: [number, number][];
  /** Which waveform the shell holds, 0 for none; fetch it again when it changes. */
  envelope: number;
  model: string;
  wordCount: number;
  words: WordView[];
  after: string;
  issues: IssueView[];
  /** Divergences in classes filtered out of the list, for the menu. */
  hiddenIssues: IssueView[];
  selected: string | null;
  filters: FilterView[];
  open: number;
  resolved: number;
  takes: TakeFolder[];
  edits: EditView[];
  canUndo: boolean;
  canRedo: boolean;
  punchList: PunchItem[];
  scriptEdits: number;
  removedSec: number;
  unreadWords: number;
  clarity: number;
  pauseSettings: PauseSettings;
  /** Long pauses not yet tightened. */
  longPauses: number;
  /** A correction of what was said, being written. */
  said: SaidView | null;
  take: TakeView | null;
  /** There is more of the script to read. */
  unfinished: boolean;
}

export interface Chapter {
  recording: string;
  name: string;
  folder: string;
  /** Seconds since 1970. */
  opened: number;
  exists: boolean;
  checked: boolean;
  duration: number;
  left: number;
  total: number;
  edits: number;
  /** In its script, and how many of them are still to be read. */
  words: number;
  toRead: number;
}

/** A speech model, as the settings window lists it. */
export interface ModelView {
  id: string;
  name: string;
  maker: string;
  summary: string;
  licence: string;
  source: string;
  bytes: number;
  state: "installed" | "missing" | "downloading" | "failed";
  fraction: number;
  error: string | null;
  /** Transcribes the next check. */
  chosen: boolean;
  /** The aligner, which every check needs whichever model transcribes. */
  aligner: boolean;
}

export interface View {
  /** Counts the messages the model has applied; a higher one is newer. */
  revision: number;
  screen: "chapters" | "setup" | "editor";
  recording: string | null;
  recordingName: string | null;
  script: string;
  /** The models a check needs are installed. */
  modelInstalled: boolean;
  models: ModelView[];
  hasProject: boolean;
  status: StatusView;
  notice: string | null;
  export: ExportView;
  playing: boolean;
  windowActive: boolean;
  dragOver: boolean;
  chapters: Chapter[];
  editor: EditorView | null;
  waveform: Waveform;
}

/**
 * What a click or a key can ask for. Mirrors `Input` in `view.rs`. Times are
 * on the timeline shown; word indices are script indices, and `take`'s `to`
 * is the last word taken, not one past it.
 */
export type Input =
  | { kind: "openSettings" }
  | { kind: "downloadModel"; id: string }
  | { kind: "cancelDownload"; id: string }
  | { kind: "removeModel"; id: string }
  | { kind: "chooseTranscriber"; id: string }
  | { kind: "showChapters" }
  | { kind: "openChapter"; path: string }
  | { kind: "forgetChapter"; path: string }
  | { kind: "newChapter" }
  | { kind: "setScript"; text: string }
  | { kind: "analyse" }
  | { kind: "editScript" }
  | { kind: "backToEditor" }
  | { kind: "selectIssue"; id: string | null }
  | { kind: "step"; delta: number; openOnly: boolean }
  | { kind: "resolve"; id: string; resolution: Resolution }
  | { kind: "resolveAlike"; id: string; resolution: Resolution }
  | { kind: "markRetake"; id: string }
  | { kind: "notRetake"; group: number }
  | { kind: "toggleFilter"; class: Class }
  | { kind: "take"; group: number; member: number; from: number; to: number }
  | { kind: "takeAll"; group: number; member: number }
  | { kind: "nudge"; group: number; at: number; direction: number }
  | { kind: "trim"; group: number; member: number; from: number; to: number; side: Side; at: number }
  | { kind: "slide"; group: number; member: number; from: number; to: number; by: number }
  | { kind: "setWaveform"; waveform: Waveform }
  | { kind: "askSaid"; from: number; to: number }
  | { kind: "askSaidAt"; id: string }
  | { kind: "said"; text: string }
  | { kind: "cancelSaid" }
  | { kind: "playSaid" }
  | { kind: "resetGroup"; group: number }
  | { kind: "setGroupStatus"; group: number; status: GroupStatus }
  | { kind: "hear"; hear: Hear }
  | { kind: "cut"; from: number; to: number }
  | { kind: "restore"; from: number; to: number }
  | { kind: "askTake"; from: number; to: number }
  | { kind: "askTakeAt"; id: string }
  | { kind: "askOn" }
  | { kind: "startTake" }
  | { kind: "stopTake" }
  | { kind: "cancelTake" }
  | { kind: "listTake" }
  | { kind: "playTakeWords" }
  | { kind: "shortenPause"; start: number; end: number; keep: number | null }
  | { kind: "shortenAllPauses" }
  | { kind: "addPause"; at: number }
  | { kind: "setPauseSettings"; settings: PauseSettings }
  | { kind: "removeEdit"; id: string }
  | { kind: "undo" }
  | { kind: "redo" }
  | { kind: "playIssue"; id: string }
  | { kind: "playFrom"; seconds: number }
  | { kind: "playRange"; from: number; to: number }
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
  /** The save panel for a chapter that begins as the script in the window, and the chapter begun. */
  beginChapter: (): Promise<View> => invoke("begin_chapter"),
  notes: (): Promise<Notes> => invoke("notes"),
  /**
   * The recording's waveform: the peak of every millisecond, a byte each,
   * from 0 (96 dB below the loudest peak, or silence) to 255 (the loudest).
   */
  envelope: async (): Promise<Uint8Array> => new Uint8Array(await invoke<ArrayBuffer>("envelope_bytes")),
  /** The edit as a trim or a slide would leave it, without making it. */
  preview: (input: Input): Promise<Preview | null> => invoke("preview", { input }),
  reveal: (path: string): Promise<void> => invoke("reveal", { path }),
  onView: (callback: (view: View) => void): Promise<UnlistenFn> =>
    listen<View>("view", (event) => callback(event.payload)),
  /**
   * Where playback is: seconds of the recording, and seconds into a pause
   * added there; null when stopped.
   */
  onPlayhead: (callback: (playhead: [number, number] | null) => void): Promise<UnlistenFn> =>
    listen<[number, number] | null>("playhead", (event) => callback(event.payload)),
  onMicrophone: (callback: (meter: Meter) => void): Promise<UnlistenFn> =>
    listen<Meter>("microphone", (event) => callback(event.payload)),
};
