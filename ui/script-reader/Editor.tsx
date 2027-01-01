/**
 * The editor: the script as a document marked with what the reading and the
 * edit did to it, what the analysis suggests down the side with the edits
 * made so far, and the timeline underneath.
 *
 * The text and the timeline share one cursor and one selection. A click puts
 * the cursor down and plays nothing; space plays from the cursor (or the
 * selection), on whichever timeline is shown: the edit, or the recording as
 * it was. Any stretch can be cut; what the analysis noticed is a list of
 * suggestions, not a list of chores.
 *
 * Keys: space play or stop, ← → word by word, ⌫ cut the selection, p record
 * it again, w say what was said there (or at a suggestion), o hear the original or the edit, ⌘Z ⇧⌘Z undo and redo,
 * ⇥ ⇧⇥ next and previous open suggestion, j k next and previous suggestion,
 * and on a suggestion a, s, i, x, k, r, n as its buttons say.
 */

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  shell,
  type EditorView,
  type EditView,
  type IssueView,
  type Meter,
  type PauseSettings,
  type PauseView,
  type Resolution,
  type SaidView,
  type StatusView,
  type TakeView,
  type View,
  type WordView,
} from "./ipc";
import { typingIn, type Send } from "./App";
import { ChaptersButton } from "./Back";
import { ContextMenu, type MenuEntries } from "./Menu";
import { currentPlayhead, onPlayhead, playheadOn, usePlayhead, useStable, type Playhead } from "./live";
import { classColor, formatDuration, formatTime, pluralize } from "./format";
import { axisOf, nearestOnAxis, wordAt, wordPositions, wordsRange, type Axis } from "./geometry";
import { folderSpan, Timeline, type Reveal, type Selection } from "./Timeline";
import { Wave } from "./waveform";

interface Props {
  view: View;
  editor: EditorView;
  send: Send;
}

/** The recording's waveform, fetched again whenever the shell has a new one. */
function useEnvelope(recording: string | null, count: number): Wave | null {
  const [envelope, setEnvelope] = useState<Wave | null>(null);
  useEffect(() => {
    if (count === 0) {
      setEnvelope(null);
      return;
    }
    let live = true;
    shell
      .envelope()
      .then((bytes) => live && setEnvelope(bytes.length > 0 ? new Wave(bytes) : null))
      .catch((error: unknown) => console.error(error));
    return () => {
      live = false;
    };
  }, [recording, count]);
  return envelope;
}

export function Editor({ view, editor, send }: Props) {
  const axis = useMemo(() => axisOf(editor), [editor.hear, editor.map, editor.duration, editor.editDuration]);
  const positions = useMemo(() => wordPositions(editor.words, axis), [editor.words, axis]);
  const envelope = useEnvelope(view.recording, editor.envelope);

  // The cursor is kept as a time in the recording, so it stays on the same
  // word when the timeline switches between the edit and the original.
  const [cursorSource, setCursorSource] = useState(0);
  const cursor = nearestOnAxis(axis, editor.map, cursorSource, editor.takeStarts);
  const setCursor = useCallback((t: number) => setCursorSource(axis.toSource(t)), [axis]);
  const [selection, setSelection] = useState<Selection | null>(null);
  const [focusEdit, setFocusEdit] = useState<string | null>(null);
  const [showExport, setShowExport] = useState(false);
  const [reveal, setReveal] = useState<Reveal | null>(null);
  const revealAt = useCallback(
    (t: number, until?: number) => setReveal((r) => ({ t, until, key: (r?.key ?? 0) + 1 })),
    [],
  );

  // A selection is on one timeline; switching drops it, and brings the
  // cursor into view on the other.
  useEffect(() => {
    setSelection(null);
    revealAt(nearestOnAxis(axis, editor.map, cursorSource, editor.takeStarts));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editor.hear]);

  // A take, put in or taken out, moves everything after it in the edit, and
  // the words selected to record it are somewhere else now.
  const takeStarts = editor.takeStarts.join();
  useEffect(() => setSelection(null), [takeStarts]);

  // Reading on, the cursor waits where the reading stopped: what is read next
  // begins there, and is in view when the editor is back.
  const reading = editor.take?.on ? editor.take : null;
  const isReading = reading !== null;
  useEffect(() => {
    if (!isReading) return;
    setSelection(null);
    setCursorSource(editor.duration);
    revealAt(axis.duration);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [isReading]);

  const selected = editor.issues.find((i) => i.id === editor.selected) ?? null;
  // Choosing a suggestion moves the cursor to it, so space plays it.
  useEffect(() => {
    if (!selected) return;
    // A retake opens out its takes in the timeline.
    const folder = selected.group != null ? editor.takes[selected.group] : undefined;
    const range = axis.edit && folder ? folderSpan(folder) : null;
    const t = range ? range[0] : nearestOnAxis(axis, editor.map, selected.start, editor.takeStarts);
    setCursorSource(axis.toSource(t));
    revealAt(t, range?.[1]);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editor.selected]);

  const scriptCursor = useStable((t: number) => {
    setSelection(null);
    setCursor(t);
    revealAt(t);
  });
  const scriptSelect = useStable((s: Selection | null) => {
    setSelection(s);
    if (s) revealAt(s.from);
  });
  const goToEdit = useStable((edit: EditView) => {
    setFocusEdit(edit.id);
    const t = nearestOnAxis(axis, editor.map, edit.at, editor.takeStarts);
    setSelection(null);
    setCursor(t);
    revealAt(t);
  });

  const play = useCallback(() => {
    if (view.playing) send({ kind: "stop" });
    else if (selection && selection.to > selection.from) send({ kind: "playRange", from: selection.from, to: selection.to });
    else send({ kind: "playFrom", seconds: cursor });
  }, [view.playing, selection, cursor, send]);

  const cut = useCallback(() => {
    if (!selection || selection.to - selection.from < 0.01) return;
    send({ kind: "cut", from: selection.from, to: selection.to });
    setCursor(selection.from);
    setSelection(null);
  }, [selection, send, setCursor]);

  // What was said at the suggestion open, as its button says, or else over
  // the selection.
  const askSaid = useCallback(() => {
    if (selected) send({ kind: "askSaidAt", id: selected.id });
    else if (selection && selection.to - selection.from >= 0.01) send({ kind: "askSaid", from: selection.from, to: selection.to });
  }, [selection, selected, send]);

  const rerecord = useCallback(() => {
    if (!selection?.words) return;
    const [a, b] = selection.words;
    send({ kind: "askTake", from: Math.min(a, b), to: Math.max(a, b) + 1 });
  }, [selection, send]);

  // On the original, a selection over hand cuts can put them back.
  const restorable =
    !axis.edit && selection !== null && editor.cuts.some(([a, b]) => a < selection.to && b > selection.from);

  const moveWord = (delta: number) => {
    const here = wordAt(positions, cursor + 1e-3);
    let i = here ?? (delta > 0 ? -1 : positions.length);
    do i += delta;
    while (i >= 0 && i < positions.length && !positions[i]);
    const p = positions[i];
    if (p) {
      setSelection(null);
      setCursor(p[0]);
      revealAt(p[0]);
    }
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // The keys are the recording sheet's while it is open.
      if (typingIn(e.target) || (editor.take && (editor.take.on || editor.take.stage !== "placing"))) return;
      if (e.metaKey || e.ctrlKey) {
        if (e.key.toLowerCase() === "z") {
          send({ kind: e.shiftKey ? "redo" : "undo" });
          e.preventDefault();
        }
        return;
      }
      const resolve = (resolution: Resolution) => {
        if (selected?.kind === "divergence") send({ kind: "resolve", id: selected.id, resolution });
      };
      const group = selected?.kind === "retake" ? selected.group : null;
      switch (e.key) {
        case " ":
          play();
          break;
        case "ArrowLeft":
          moveWord(-1);
          break;
        case "ArrowRight":
          moveWord(1);
          break;
        case "Home":
          setSelection(null);
          setCursor(0);
          revealAt(0);
          break;
        case "Backspace":
        case "Delete":
          cut();
          break;
        case "p":
          rerecord();
          break;
        case "w":
          askSaid();
          break;
        case "o":
          send({ kind: "hear", hear: axis.edit ? "original" : "edit" });
          break;
        case "Tab":
          send({ kind: "step", delta: e.shiftKey ? -1 : 1, openOnly: true });
          break;
        case "j":
        case "ArrowDown":
          send({ kind: "step", delta: 1, openOnly: false });
          break;
        case "k":
          if (group != null) {
            if (selected?.repeated) send({ kind: "setGroupStatus", group, status: "rejected" });
          } else send({ kind: "step", delta: -1, openOnly: false });
          break;
        case "ArrowUp":
          send({ kind: "step", delta: -1, openOnly: false });
          break;
        case "a":
          if (group != null) send({ kind: "setGroupStatus", group, status: "applied" });
          else resolve("acceptRead");
          break;
        case "s":
          if (selected && actionsFor(selected).some((a) => a.input.kind === "askTakeAt")) send({ kind: "askTakeAt", id: selected.id });
          break;
        case "i":
          resolve("ignore");
          break;
        case "x":
          resolve("cut");
          break;
        case "c":
          resolve("misheard");
          break;
        case "r":
          if (selected?.canRetake) send({ kind: "markRetake", id: selected.id });
          break;
        case "n":
          if (group != null && selected?.repeated) send({ kind: "notRetake", group });
          break;
        case "Escape":
          if (view.playing) send({ kind: "stop" });
          else if (selection) setSelection(null);
          else send({ kind: "selectIssue", id: null });
          break;
        default:
          return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  return (
    <>
      <div className="toolbar">
        <ChaptersButton send={send} disabled={reading !== null && reading.stage !== "waiting"} />
        <b className="chapter-name">{view.recordingName?.replace(/\.wav$/i, "")}</b>
        {!reading && (
          <>
            {editor.unfinished && (
              <button className="aqua-button small" disabled={editor.take !== null || view.status.kind === "working"} title="Read on from where the script was left" onClick={() => send({ kind: "askOn" })}>
                ● Record
              </button>
            )}
            <div className="transport-buttons">
              <button
                className="aqua-button small"
                aria-label="Back to the start"
                title="Back to the start (Home)"
                onClick={() => {
                  setSelection(null);
                  setCursor(0);
                  revealAt(0);
                }}
              >
                ⏮
              </button>
              <button className="aqua-button play" aria-label={view.playing ? "Stop" : "Play"} title="Play from the cursor (space)" onClick={play}>
                {view.playing ? "■" : "▶"}
              </button>
            </div>
            <Timecode axis={axis} cursor={cursor} />
            <div className="segmented" title="Hear the edit, or the recording as it was (o)">
              <button className={`seg ${axis.edit ? "on" : ""}`} onClick={() => send({ kind: "hear", hear: "edit" })}>
                Edit
              </button>
              <button className={`seg ${axis.edit ? "" : "on"}`} onClick={() => send({ kind: "hear", hear: "original" })}>
                Original
              </button>
            </div>
            <span className="spacer" />
            <button className="aqua-button small" disabled={!editor.canUndo} title="Undo (⌘Z)" onClick={() => send({ kind: "undo" })}>
              ↶ Undo
            </button>
            <button className="aqua-button small" disabled={!editor.canRedo} title="Redo (⇧⌘Z)" onClick={() => send({ kind: "redo" })}>
              ↷ Redo
            </button>
            <button className="aqua-button small" onClick={() => send({ kind: "editScript" })}>
              Script…
            </button>
            <button className={`aqua-button small ${showExport ? "pressed" : ""}`} onClick={() => setShowExport((s) => !s)}>
              Export…
            </button>
            {showExport && <Export view={view} editor={editor} send={send} onClose={() => setShowExport(false)} />}
          </>
        )}
      </div>
      {reading ? (
        <TakeSheet take={reading} status={view.status} playing={view.playing} send={send} />
      ) : (
        <>
          <div className="editor-body">
            <div className="text-col">
              {editor.said && (
                <SaidSheet
                  key={`${editor.said.start}:${editor.said.end}`}
                  said={editor.said}
                  playing={view.playing}
                  onPlay={() => send({ kind: view.playing ? "stop" : "playSaid" })}
                  onSay={(text) => send({ kind: "said", text })}
                  onCancel={() => send({ kind: "cancelSaid" })}
                />
              )}
              {editor.take && <TakeSheet take={editor.take} status={view.status} playing={view.playing} send={send} />}
              <SelectionBar
                selection={selection}
                restorable={restorable}
                playing={view.playing}
                onPlay={play}
                onCut={cut}
                onRerecord={rerecord}
                onSaid={() => selection && send({ kind: "askSaid", from: selection.from, to: selection.to })}
                saidKey={!selected}
                onRestore={() => {
                  if (selection) send({ kind: "restore", from: selection.from, to: selection.to });
                }}
                onClear={() => setSelection(null)}
              >
                <PauseBar
                  settings={editor.pauseSettings}
                  long={editor.longPauses}
              empty={editor.duration === 0}
                  onShortenAll={() => send({ kind: "shortenAllPauses" })}
                  onAdd={() => send({ kind: "addPause", at: cursor })}
                  onSettings={(settings) => send({ kind: "setPauseSettings", settings })}
                />
              </SelectionBar>
              <Script
                editor={editor}
                axis={axis}
                positions={positions}
                cursor={cursor}
                playing={view.playing}
                selection={selection}
                onCursor={scriptCursor}
                onSelect={scriptSelect}
                onMark={setFocusEdit}
                send={send}
              />
            </div>
            <div className="side">
              <Suggestions editor={editor} selected={selected} playing={view.playing} send={send} />
              <Edits edits={editor.edits} focus={focusEdit} onGo={goToEdit} send={send} />
            </div>
          </div>
          <Timeline
            editor={editor}
            axis={axis}
            envelope={envelope}
            waveform={view.waveform}
            positions={positions}
            cursor={cursor}
            selection={selection}
            reveal={reveal}
            onCursor={setCursor}
            onSelect={setSelection}
            send={send}
          />
        </>
      )}
    </>
  );
}

function SelectionBar(props: {
  selection: Selection | null;
  restorable: boolean;
  playing: boolean;
  onPlay: () => void;
  onCut: () => void;
  onRerecord: () => void;
  onSaid: () => void;
  /** Whether w asks about the selection: not while a suggestion is open, which it asks about instead. */
  saidKey: boolean;
  onRestore: () => void;
  onClear: () => void;
  /** What the bar holds when nothing is selected. */
  children: ReactNode;
}) {
  const s = props.selection;
  return (
    <div className="selbar">
      {s ? (
        <>
          <span className="figures">
            {formatTime(s.from)}–{formatTime(s.to)}
            <span className="dim"> ({formatDuration(s.to - s.from)})</span>
          </span>
          <button className="aqua-button small" onClick={props.onPlay}>
            {props.playing ? "■" : "▶"} <kbd>space</kbd>
          </button>
          <button className="aqua-button small" onClick={props.onCut}>
            Cut <kbd>⌫</kbd>
          </button>
          {s.words && (
            <button className="aqua-button small" onClick={props.onRerecord} title="Record these words again">
              Re-record… <kbd>p</kbd>
            </button>
          )}
          <button className="aqua-button small" onClick={props.onSaid} title="Tell the transcript what was said here">
            What was said…{props.saidKey && <> <kbd>w</kbd></>}
          </button>
          {props.restorable && (
            <button className="aqua-button small" onClick={props.onRestore}>
              Restore
            </button>
          )}
          <button className="aqua-button small" onClick={props.onClear}>
            ✕
          </button>
        </>
      ) : (
        props.children
      )}
    </div>
  );
}

/** Tightening the long pauses, and adding one at the cursor. */
function PauseBar(props: {
  settings: PauseSettings;
  long: number;
  /** Nothing is recorded yet, to pause in. */
  empty: boolean;
  onShortenAll: () => void;
  onAdd: () => void;
  onSettings: (settings: PauseSettings) => void;
}) {
  const { settings } = props;
  const set = (change: Partial<PauseSettings>) => props.onSettings({ ...settings, ...change });
  return (
    <div className="pausebar">
      <span className="dim">Pauses over</span>
      <Seconds value={settings.longerThan} onCommit={(longerThan) => set({ longerThan })} label="Long pauses are longer than" />
      <span className="dim">→</span>
      <Seconds value={settings.shortenTo} onCommit={(shortenTo) => set({ shortenTo })} label="Shorten them to" />
      <button className="aqua-button small" disabled={props.long === 0} onClick={props.onShortenAll}>
        Shorten all {props.long}
      </button>
      <span className="pause-gap" />
      <button className="aqua-button small" disabled={props.empty} onClick={props.onAdd} title="Add room tone at the cursor">
        + Pause
      </button>
      <Seconds value={settings.add} onCommit={(add) => set({ add })} label="Length of a pause to add" />
    </div>
  );
}

/** A length in seconds, sent when the field is left or Return is pressed. */
function Seconds({ value, onCommit, label }: { value: number; onCommit: (seconds: number) => void; label: string }) {
  const [text, setText] = useState(value.toFixed(1));
  useEffect(() => setText(value.toFixed(1)), [value]);
  const commit = () => {
    const seconds = Number.parseFloat(text);
    if (Number.isFinite(seconds) && seconds !== value) onCommit(seconds);
    else setText(value.toFixed(1));
  };
  return (
    <span className="seconds">
      <input
        type="number"
        step="0.1"
        min="0.1"
        aria-label={label}
        title={label}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") e.currentTarget.blur();
          if (e.key === "Escape") {
            setText(value.toFixed(1));
            e.currentTarget.blur();
          }
        }}
      />
      s
    </span>
  );
}

interface ScriptHandlers {
  down: (i: number, e: { button: number; shiftKey: boolean; ctrlKey: boolean; preventDefault: () => void }) => void;
  enter: (i: number) => void;
  up: (i: number) => void;
  play: (i: number) => void;
  issue: (id: string) => void;
  mark: (edit: string | null) => void;
  pause: (pause: PauseView, chip: HTMLElement) => void;
}

/**
 * The script as the author wrote it, marked.
 *
 * The words are drawn once per change to the edit (`Words`, memoised), and
 * what moves over them (the cursor, the selection, the word being heard) is
 * set on the drawn spans directly. Drawing a chapter's words takes tens of
 * milliseconds; moving a class from one span to another takes none, and the
 * word being heard moves several times a second.
 */
function Script(props: {
  editor: EditorView;
  axis: Axis;
  positions: ([number, number] | null)[];
  cursor: number;
  playing: boolean;
  selection: Selection | null;
  onCursor: (t: number) => void;
  onSelect: (s: Selection | null) => void;
  onMark: (edit: string | null) => void;
  send: Send;
}) {
  const { editor, axis, positions, selection, send } = props;
  const box = useRef<HTMLDivElement>(null);
  const spans = useRef<HTMLElement[]>([]);
  const cursorWord = wordAt(positions, props.cursor + 1e-3);
  const drag = useRef<{ anchor: number; moved: boolean } | null>(null);
  // Where the handle opened, in the script's own coordinates, so it scrolls
  // with the chip it belongs to rather than floating over other words.
  const [handle, setHandle] = useState<{ pause: PauseView; left: number; top: number } | null>(null);
  const [menu, setMenu] = useState<{ x: number; y: number; entries: MenuEntries } | null>(null);

  // The selected suggestion's words, marked and brought into view. Set on
  // the spans for the same reason as the cursor: choosing the next
  // suggestion should not draw the chapter again.
  const scrolledTo = useRef<string | null>(null);
  useLayoutEffect(() => {
    const root = box.current;
    if (!root) return;
    for (const el of root.querySelectorAll(".sel[data-issue]")) el.classList.remove("sel");
    if (!editor.selected) return;
    const marked = root.querySelectorAll(`[data-issue="${CSS.escape(editor.selected)}"]`);
    for (const el of marked) el.classList.add("sel");
    // Only when the choice changes, not when a decision redraws the words.
    if (scrolledTo.current !== editor.selected) marked[0]?.scrollIntoView({ block: "center", behavior: "smooth" });
    scrolledTo.current = editor.selected;
  }, [editor.selected, editor.words]);
  useEffect(() => {
    const up = () => (drag.current = null);
    window.addEventListener("mouseup", up);
    return () => window.removeEventListener("mouseup", up);
  }, []);

  const selectWords = (a: number, b: number) => {
    const range = wordsRange(positions, a, b);
    const words: [number, number] = [Math.min(a, b), Math.max(a, b)];
    props.onSelect(range ? { from: range[0], to: range[1], words } : { from: 0, to: 0, words });
  };

  const handlers: ScriptHandlers = {
    down: useStable((i: number, e: { button: number; shiftKey: boolean; ctrlKey: boolean; preventDefault: () => void }) => {
      // Control-click is the Mac's right-click: the menu has it.
      if (e.button !== 0 || e.ctrlKey) return;
      e.preventDefault();
      if (e.shiftKey && (selection?.words || cursorWord !== null)) {
        const anchor = selection?.words ? selection.words[0] : (cursorWord ?? i);
        selectWords(anchor, i);
        drag.current = { anchor, moved: true };
        return;
      }
      drag.current = { anchor: i, moved: false };
    }),
    enter: useStable((i: number) => {
      const d = drag.current;
      if (!d || (!d.moved && d.anchor === i)) return;
      d.moved = true;
      selectWords(d.anchor, i);
    }),
    up: useStable((i: number) => {
      const d = drag.current;
      if (!d || d.moved) return;
      drag.current = null;
      const p = positions[i];
      if (p) props.onCursor(p[0]);
      else props.onSelect(null);
      const word = editor.words[i];
      if (word?.issue) send({ kind: "selectIssue", id: word.issue });
      else if (word?.group != null) {
        const folder = editor.takes[word.group];
        if (folder) send({ kind: "selectIssue", id: folder.id });
      }
    }),
    play: useStable((i: number) => {
      const p = positions[i];
      if (p) send({ kind: "playFrom", seconds: p[0] });
    }),
    issue: useStable((id: string) => send({ kind: "selectIssue", id })),
    mark: useStable((edit: string | null) => props.onMark(edit)),
    // A long pause tightens with one press; a tightened one opens a handle
    // to set its length; an added one is found in the list, where it can go.
    pause: useStable((p: PauseView, chip: HTMLElement) => {
      if (p.kind === "long") send({ kind: "shortenPause", start: p.start, end: p.end, keep: null });
      else if (p.kind === "shortened") openHandle(p, chip);
      else props.onMark(p.edit);
    }),
  };
  const stable = useRef(handlers).current;

  const openHandle = (p: PauseView, chip: HTMLElement) => {
    const root = box.current;
    if (!root) return;
    const c = chip.getBoundingClientRect();
    const r = root.getBoundingClientRect();
    const left = Math.min(c.left - r.left + root.scrollLeft - 8, root.clientWidth - 250);
    setHandle({ pause: p, left: Math.max(4, left), top: c.bottom - r.top + root.scrollTop + 6 });
  };

  // What a right-click offers: the decisions open on what is under the
  // pointer, then what can be done to the words themselves.
  const entriesAt = (target: Element): MenuEntries => {
    const quote = (text: string) => {
      const plain = text.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "") || text;
      return `“${plain.length > 24 ? `${plain.slice(0, 23)}…` : plain}”`;
    };
    const chip = target.closest<HTMLElement>(".pause");
    if (chip) {
      const word = editor.words[Number(chip.dataset.word)];
      const p = word?.pauses[Number(chip.dataset.pause)];
      if (!p) return [];
      if (p.kind === "long")
        return [{ label: `Shorten to ${formatDuration(editor.pauseSettings.shortenTo)}`, run: () => send({ kind: "shortenPause", start: p.start, end: p.end, keep: null }) }];
      if (p.kind === "shortened")
        return [
          { label: "Change the length…", run: () => openHandle(p, chip) },
          { label: `Reset to ${formatDuration(p.was)}`, run: () => send({ kind: "shortenPause", start: p.start, end: p.end, keep: p.was }) },
        ];
      return [{ label: "Remove this pause", disabled: !p.edit, run: () => p.edit && send({ kind: "removeEdit", id: p.edit }) }];
    }

    const span = target.closest<HTMLElement>(".w, .ins");
    const inserted = span?.classList.contains("ins") ?? false;
    const i = span ? spans.current.indexOf(inserted ? (span.nextElementSibling as HTMLElement) : span) : -1;
    const word = i >= 0 ? editor.words[i] : undefined;
    const at = i >= 0 ? positions[i] : null;
    const out: MenuEntries = [];
    const group = (items: MenuEntries) => {
      if (items.length === 0) return;
      if (out.length > 0) out.push(null);
      out.push(...items);
    };

    // Inside a selection, the selection is what the menu acts on.
    const inSelection = selection?.words && i >= selection.words[0] && i <= selection.words[1];
    if (selection && (inSelection || i < 0)) {
      const sel = selection;
      group([
        { label: "Play the selection", run: () => send({ kind: "playRange", from: sel.from, to: sel.to }) },
        {
          label: "Cut the selection",
          disabled: sel.to - sel.from < 0.01,
          run: () => {
            send({ kind: "cut", from: sel.from, to: sel.to });
            props.onSelect(null);
          },
        },
        ...(sel.words
          ? [{ label: "Re-record these words…", run: () => send({ kind: "askTake", from: sel.words![0], to: sel.words![1] + 1 }) }]
          : []),
        { label: "What was said…", disabled: sel.to - sel.from < 0.01, run: () => send({ kind: "askSaid", from: sel.from, to: sel.to }) },
      ]);
      return out;
    }
    if (!word) return out;

    const issueId = inserted ? span?.dataset.issue : (word.issue ?? null);
    const issue = editor.issues.find((x) => x.id === issueId) ?? editor.hiddenIssues.find((x) => x.id === issueId);
    // A divergence offers its own re-record of these words, so the word's
    // own would be the same item twice. Asked of the action, not its label,
    // so renaming the button cannot bring the double back.
    let rerecords = false;
    if (issue?.kind === "divergence") {
      rerecords = actionsFor(issue).some((a) => a.input.kind === "askTakeAt");
      const items: MenuEntries = actionsFor(issue).map((a) => ({ label: a.label, checked: a.pressed, run: () => send(a.input) }));
      if (issue.alike > 1 && issue.resolution === "open")
        items.splice(items.findIndex((x) => x?.label === "Recording is correct") + 1, 0, {
          label: `Recording is correct for all ${issue.alike} like it`,
          run: () => send({ kind: "resolveAlike", id: issue.id, resolution: "misheard" }),
        });
      group(items);
    }
    const folder = word.group != null ? editor.takes[word.group] : undefined;
    const retake = folder && editor.issues.find((x) => x.id === folder.id);
    if (retake && !inserted) group(actionsFor(retake).map((a) => ({ label: a.label, checked: a.pressed, run: () => send(a.input) })));

    // Added words have their own decisions above; the word after them is
    // not what was clicked.
    if (at && !inserted) {
      const [a, b] = at;
      group([
        { label: "Play from here", run: () => send({ kind: "playFrom", seconds: a }) },
        { label: `Cut ${quote(word.raw)}`, disabled: word.state === "cut", run: () => send({ kind: "cut", from: a, to: b }) },
        ...(rerecords
          ? []
          : [{ label: `Re-record ${quote(word.raw)}…`, run: () => send({ kind: "askTake", from: i, to: i + 1 }) }]),
        { label: `Add a pause before ${quote(word.raw)}`, run: () => send({ kind: "addPause", at: a }) },
        { label: "What was said here…", run: () => send({ kind: "askSaid", from: a, to: b }) },
      ]);
    }
    return out;
  };

  // The drawn spans, by word.
  useLayoutEffect(() => {
    spans.current = Array.from(box.current?.querySelectorAll<HTMLElement>(".w") ?? []);
  }, [editor.words]);
  // Back from the recording sheet, which was in its place.
  useLayoutEffect(() => {
    if (cursorWord) spans.current[cursorWord]?.scrollIntoView({ block: "center" });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // The selection, as classes on the spans, and the cursor, as one caret
  // placed before its word.
  const caret = useRef<HTMLDivElement>(null);
  const shown = useRef<{ chosen: [number, number] | null; cur: number | null }>({ chosen: null, cur: null });
  const placeCaret = useStable(() => {
    const el = caret.current;
    const root = box.current;
    const span = shown.current.cur !== null ? spans.current[shown.current.cur] : undefined;
    const rect = span?.getClientRects()[0];
    if (!el || !root || !rect) {
      if (el) el.style.display = "none";
      return;
    }
    const r = root.getBoundingClientRect();
    // From a quarter of an em below the word's top to a tenth above its
    // bottom, as the caret on each word used to be.
    const em = parseFloat(getComputedStyle(span).fontSize);
    const left = `${rect.left - r.left + root.scrollLeft - root.clientLeft - 2}px`;
    const top = `${rect.top - r.top + root.scrollTop - root.clientTop + 0.25 * em}px`;
    const moved = el.style.display === "none" || el.style.left !== left || el.style.top !== top;
    el.style.display = "";
    el.style.left = left;
    el.style.top = top;
    el.style.height = `${Math.max(0, rect.height - 0.35 * em)}px`;
    // Solid as soon as it lands, as a text caret is, then blinking again.
    if (moved) for (const a of el.getAnimations()) a.currentTime = 0;
  });
  useLayoutEffect(() => {
    const all = spans.current;
    const was = shown.current;
    if (was.chosen) for (let i = was.chosen[0]; i <= was.chosen[1]; i++) all[i]?.classList.remove("chosen");
    const chosen = selection?.words ?? null;
    if (chosen) for (let i = chosen[0]; i <= chosen[1]; i++) all[i]?.classList.add("chosen");
    const cur = !props.playing && !selection ? cursorWord : null;
    shown.current = { chosen, cur };
    // Every time, not only when the cursor moves: any change to the text
    // (a pause chip's length, a word cut) can move its word.
    placeCaret();
  });
  // A narrower or wider window wraps the lines again.
  useEffect(() => {
    const root = box.current;
    if (!root) return;
    const observer = new ResizeObserver(() => placeCaret());
    observer.observe(root);
    return () => observer.disconnect();
  }, [placeCaret]);

  // The word being heard, followed on the spans as the playhead moves.
  useEffect(() => {
    let heard: number | null = null;
    const follow = (p: Playhead | null) => {
      // In an added pause, no word is being heard.
      const at = p && p.into === 0 ? axis.toAxis(p.source) : null;
      const i = at === null ? null : wordAt(positions, at);
      if (i === heard) return;
      if (heard !== null) spans.current[heard]?.classList.remove("play");
      heard = i;
      if (i !== null) {
        const span = spans.current[i];
        span?.classList.add("play");
        span?.scrollIntoView({ block: "nearest" });
      }
    };
    const stop = onPlayhead(follow);
    // Straight away too: new words drawn during playback lose the class.
    follow(currentPlayhead());
    return () => {
      stop();
      if (heard !== null) spans.current[heard]?.classList.remove("play");
    };
  }, [axis, positions]);

  return (
    <div
      className="script"
      ref={box}
      onContextMenu={(e) => {
        e.preventDefault();
        if (!(e.target instanceof Element)) return;
        const entries = entriesAt(e.target);
        setHandle(null);
        setMenu(entries.length ? { x: e.clientX, y: e.clientY, entries } : null);
      }}
    >
      <Words words={editor.words} after={editor.after} shortenTo={editor.pauseSettings.shortenTo} on={stable} />
      <div className="caret" ref={caret} style={{ display: "none" }} />
      {handle && (
        <PauseHandle
          key={handle.pause.start}
          pause={handle.pause}
          left={handle.left}
          top={handle.top}
          playing={props.playing}
          onKeep={(keep) => {
            send({ kind: "shortenPause", start: handle.pause.start, end: handle.pause.end, keep });
          }}
          onPlay={() => {
            if (props.playing) return send({ kind: "stop" });
            const a = axis.toAxis(handle.pause.start);
            const b = axis.toAxis(handle.pause.end);
            if (a !== null && b !== null) send({ kind: "playRange", from: Math.max(0, a - 1.5), to: b + 1.5 });
          }}
          onRestore={() => {
            // By its times, not its place in the list, which an undo while
            // the handle is open can give to another pause.
            send({ kind: "shortenPause", start: handle.pause.start, end: handle.pause.end, keep: handle.pause.was });
            setHandle(null);
          }}
          onClose={() => setHandle(null)}
        />
      )}
      {menu && <ContextMenu key={`${menu.x},${menu.y}`} x={menu.x} y={menu.y} entries={menu.entries} onClose={() => setMenu(null)} />}
    </div>
  );
}

/**
 * The script's words. Each is drawn by a memoised [`Word`], and the view
 * keeps the objects of words that did not change (see `reuse`), so an edit
 * draws again only the words it touched, not the chapter.
 */
const Words = memo(function Words({
  words,
  after,
  shortenTo,
  on,
}: {
  words: WordView[];
  after: string;
  shortenTo: number;
  on: ScriptHandlers;
}) {
  return (
    <>
      {words.map((word, i) => (
        <Word key={i} word={word} i={i} shortenTo={shortenTo} on={on} />
      ))}
      {after}
    </>
  );
});

const Word = memo(function Word({ word, i, shortenTo, on }: { word: WordView; i: number; shortenTo: number; on: ScriptHandlers }) {
  const classes = ["w", `s-${word.state}`];
  if (word.class) classes.push(`c-${word.class}`);
  if (word.wildcard) classes.push("wild");
  if (word.pickup) classes.push("pickup");
  if (word.heard !== null) classes.push("heard");
  return (
    <span>
      {word.before}
      {word.pauses.map((p, k) => (
        <PauseChip key={`${p.kind}${p.start}`} word={i} index={k} pause={p} shortenTo={shortenTo} onPause={on.pause} />
      ))}
      {word.mark && <Mark mark={word.mark} onMark={on.mark} />}
      {word.inserted && (
        <span
          className={`ins ${word.insertedCut ? "gone" : ""}`}
          data-issue={word.issue ?? undefined}
          title={word.insertedCut ? `Cut: “${word.inserted}”` : `Added: “${word.inserted}”`}
          onMouseDown={(e) => {
            e.preventDefault();
            if (e.button === 0 && !e.ctrlKey && word.issue) on.issue(word.issue);
          }}
        >
          {word.inserted}
        </span>
      )}
      <span
        className={classes.join(" ")}
        data-issue={word.issue && word.class !== null ? word.issue : undefined}
        onMouseDown={(e) => on.down(i, e)}
        onMouseEnter={() => on.enter(i)}
        onMouseUp={() => on.up(i)}
        onDoubleClick={() => on.play(i)}
        title={word.heard ? `Heard “${word.heard}”` : word.state === "cut" ? "Cut from the edit" : undefined}
      >
        {word.heard !== null && <span className="ghost">{word.heard || "—"}</span>}
        {word.raw}
      </span>
    </span>
  );
});

/** The time shown in the toolbar: the playhead while playing, the cursor otherwise. */
function Timecode({ axis, cursor }: { axis: Axis; cursor: number }) {
  const playhead = playheadOn(axis, usePlayhead());
  return (
    <span className="timecode">
      {formatTime(playhead ?? cursor)}
      <span className="dim"> / {formatTime(axis.duration)}</span>
    </span>
  );
}

function seconds(s: number): string {
  return `${s < 10 ? s.toFixed(1) : Math.round(s)}s`;
}

/** A pause in the text: one to tighten, one tightened, or one added. */
function PauseChip({
  word,
  index,
  pause,
  shortenTo,
  onPause,
}: {
  word: number;
  index: number;
  pause: PauseView;
  shortenTo: number;
  onPause: (pause: PauseView, chip: HTMLElement) => void;
}) {
  const title =
    pause.kind === "long"
      ? `Pause of ${formatDuration(pause.seconds)}: shorten to ${formatDuration(shortenTo)}`
      : pause.kind === "shortened"
        ? `Shortened from ${formatDuration(pause.was)}`
        : `${formatDuration(pause.seconds)} of room tone added`;
  return (
    <span
      className={`pause p-${pause.kind}`}
      title={title}
      data-word={word}
      data-pause={index}
      onMouseDown={(e) => {
        e.preventDefault();
        e.stopPropagation();
        // A right-click opens the menu instead.
        if (e.button === 0 && !e.ctrlKey) onPause(pause, e.currentTarget);
      }}
    >
      {pause.kind === "added" ? (
        `+${seconds(pause.seconds)}`
      ) : (
        <>
          <span className="now">‖ {seconds(pause.seconds)}</span>
          {pause.kind === "long" && <span className="to">→ {seconds(shortenTo)}</span>}
        </>
      )}
    </span>
  );
}

/** The longest a pause can be dragged to. */
const PAUSE_SCALE = 3;

/**
 * What was really said over a stretch of the recording, typed over what the
 * transcript heard there. The analysis runs again with it, so it moves
 * whatever followed from the mishearing: a misreading that was not one,
 * added words that were a retake, a retake that went back to the wrong word.
 */
function SaidSheet(props: {
  said: SaidView;
  playing: boolean;
  onPlay: () => void;
  onSay: (text: string) => void;
  onCancel: () => void;
}) {
  const { said } = props;
  const [text, setText] = useState(said.heard);
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    field.current?.focus();
    field.current?.select();
  }, []);
  return (
    <form
      className="said-sheet"
      onSubmit={(e) => {
        e.preventDefault();
        props.onSay(text);
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        props.onCancel();
      }}
    >
      <label className="said-label" htmlFor="said-text">
        What was said from <span className="figures">{formatTime(said.start)}</span> to{" "}
        <span className="figures">{formatTime(said.end)}</span>
      </label>
      <div className="said-row">
        <button type="button" className="aqua-button small" aria-label={props.playing ? "Stop" : "Play"} onClick={props.onPlay}>
          {props.playing ? "■" : "▶"}
        </button>
        <input id="said-text" ref={field} className="said-text" value={text} spellCheck={false} onChange={(e) => setText(e.target.value)} />
        <button type="button" className="aqua-button small" onClick={props.onCancel}>
          Cancel
        </button>
        <button type="submit" className="aqua-button small primary">
          Correct
        </button>
      </div>
    </form>
  );
}

/** The quietest level the meter shows. */
const METER_FLOOR_DB = -60;

/**
 * Recording: what to read, in the script around it, and the microphone. What
 * was recorded goes into the chapter as soon as it is stopped, where a take
 * can be comped with the others, or either undone.
 *
 * Words again are a sheet over the script. The script from where it was left
 * is in place of the whole editor, to be read from for minutes: as large as
 * there is room for, and scrolled with the keys a page is.
 */
function TakeSheet({ take, status, playing, send }: { take: TakeView; status: StatusView; playing: boolean; send: Send }) {
  const [meter, setMeter] = useState<Meter | null>(null);
  useEffect(() => {
    let live = true;
    const listening = shell.onMicrophone((m) => live && setMeter(m));
    return () => {
      live = false;
      void listening.then((stop) => stop());
    };
  }, []);
  const words = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    words.current?.querySelector("b")?.scrollIntoView({ block: take.on ? "start" : "nearest" });
  }, [take.on, take.text]);

  const waiting = take.stage === "waiting";
  // Nothing is left to press: the sheet stays so that the words do not seem to
  // have gone nowhere until the take is in the edit.
  const placing = take.stage === "placing";
  const record = () => {
    if (take.stage === "recording") send({ kind: "stopTake" });
    else if ((waiting && take.microphone) || take.stage === "unplaced") send({ kind: "startTake" });
  };
  const cancel = () => send({ kind: "cancelTake" });
  // Captured, so that a button last clicked is not pressed again by the
  // space that stops the take.
  const key = useStable((e: KeyboardEvent) => {
    if (placing || typingIn(e.target) || e.metaKey || e.ctrlKey) return;
    if (e.key === " ") {
      if (!e.repeat) record();
    } else if (e.key === "Escape") {
      // Left out it is gone, which is for the button that says so.
      if (take.stage !== "unplaced") cancel();
    } else return;
    e.preventDefault();
    e.stopPropagation();
  });
  useEffect(() => {
    (document.activeElement as HTMLElement | null)?.blur?.();
    if (take.on) words.current?.focus({ preventScroll: true });
    window.addEventListener("keydown", key, true);
    return () => window.removeEventListener("keydown", key, true);
  }, [key, take.on]);

  const level = meter && meter.peak > 0 ? Math.max(0, 1 - (20 * Math.log10(meter.peak)) / METER_FLOOR_DB) : 0;
  return (
    <div className={`take-sheet ${take.on ? "reading" : "said-sheet"} ${take.stage}`} role="dialog" aria-label={take.on ? "Record" : "Re-record"}>
      {take.on ? (
        <p className="take-words" ref={words} tabIndex={-1}>
          <span className="dim">{take.before}</span>
          <b>{take.text}</b>
        </p>
      ) : (
        <p className="take-words" ref={words}>
          <span className="dim">{take.before}</span> <b>{take.text}</b> <span className="dim">{take.after}</span>
        </p>
      )}
      {placing ? (
        <div className="said-row" role="status">
          <span className="spinner" /> {status.kind === "working" ? status.label : ""}
          {status.kind === "working" && status.fraction > 0 && <span className="dim figures">{Math.round(status.fraction * 100)}%</span>}
        </div>
      ) : take.stage === "unplaced" ? (
        <div className="said-row" onMouseDown={(e) => e.preventDefault()}>
          <span className="status error">{take.problem}</span>
          <span className="spacer" />
          <button className="aqua-button small" onClick={cancel}>
            Leave it out
          </button>
          <button className="aqua-button small primary" onClick={record}>
            Try again <kbd>space</kbd>
          </button>
        </div>
      ) : (
        <div className="said-row" onMouseDown={(e) => e.preventDefault()}>
          <button
            className="aqua-button small"
            aria-label={playing ? "Stop" : "Play"}
            title={take.on ? "Play the sentence before" : "Play how it is read now"}
            disabled={!take.canPlay || !waiting}
            onClick={() => send({ kind: playing ? "stop" : "playTakeWords" })}
          >
            {playing ? "■" : "▶"}
          </button>
          <span className="take-microphone">{take.microphone ?? ""}</span>
          <div className="meter" role="meter" aria-label="Level" aria-valuemin={0} aria-valuemax={1} aria-valuenow={level}>
            <div className={meter && meter.peak >= 0.99 ? "over" : ""} style={{ width: `${Math.min(1, level) * 100}%` }} />
          </div>
          <span className="figures">{formatTime(waiting ? 0 : (meter?.seconds ?? 0))}</span>
          <button className="aqua-button small" onClick={cancel} disabled={take.on ? !waiting : take.stage === "finishing"}>
            Cancel
          </button>
          {!take.on && (
            <button className="aqua-button small" disabled={!waiting} title="Put it on the list to record again" onClick={() => send({ kind: "listTake" })}>
              Later
            </button>
          )}
          <button className="aqua-button small primary" disabled={take.stage === "finishing" || (waiting && !take.microphone)} onClick={record}>
            {waiting ? "● Record" : "■ Stop"} <kbd>space</kbd>
          </button>
        </div>
      )}
      {take.problem && take.stage !== "unplaced" && <p className="status error">{take.problem}</p>}
    </div>
  );
}

/** The length a changed pause has, as a handle to drag from nothing to three seconds. */
function PauseHandle(props: {
  pause: PauseView;
  left: number;
  top: number;
  playing: boolean;
  onKeep: (keep: number) => void;
  onPlay: () => void;
  onRestore: () => void;
  onClose: () => void;
}) {
  const { pause } = props;
  const [keep, setKeep] = useState(pause.seconds);
  const box = useRef<HTMLDivElement>(null);
  const track = useRef<HTMLDivElement>(null);
  const dragging = useRef(false);
  useEffect(() => {
    const away = (e: MouseEvent) => {
      // A press that lands on nothing in the page (the window coming
      // forward, say, which WebKit reports as a press off its edge) is not a
      // click elsewhere.
      const target = e.target instanceof Node ? e.target : null;
      if (!target || !document.body.contains(target) || target === document.body) return;
      if (!box.current?.contains(target)) props.onClose();
    };
    // Captured, so Escape closes the handle and nothing else: not the
    // selection, the suggestion or playback.
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      props.onClose();
    };
    window.addEventListener("mousedown", away);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("mousedown", away);
      window.removeEventListener("keydown", key, true);
    };
  });
  // One scale for every pause, so a place on the track is always the same
  // length and the hand learns it. Past the recorded length, room tone
  // fills the rest; near it, the knob settles on it, which puts it back.
  const MIN = 0.1;
  const at = (clientX: number) => {
    const r = track.current!.getBoundingClientRect();
    const f = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
    const seconds = Math.max(MIN, Math.round(f * PAUSE_SCALE * 20) / 20);
    return Math.abs(seconds - pause.was) < 0.06 ? pause.was : seconds;
  };
  const fraction = Math.min(1, keep / PAUSE_SCALE);
  const recorded = Math.min(1, pause.was / PAUSE_SCALE);
  return (
    <div className="pause-handle" ref={box} style={{ left: props.left, top: props.top }}>
      <div
        className="pause-track"
        ref={track}
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          dragging.current = true;
          setKeep(at(e.clientX));
        }}
        onPointerMove={(e) => dragging.current && setKeep(at(e.clientX))}
        onPointerUp={(e) => {
          if (!dragging.current) return;
          dragging.current = false;
          const next = at(e.clientX);
          setKeep(next);
          props.onKeep(next);
        }}
      >
        <div className="pause-kept" style={{ width: `${fraction * 100}%` }} />
        <div className="pause-recorded" style={{ left: `${recorded * 100}%` }} title={`As recorded: ${pause.was.toFixed(1)} s`} />
        <div className="pause-knob" style={{ left: `${fraction * 100}%` }} />
      </div>
      <div className="pause-handle-row">
        <span className="figures">
          {keep.toFixed(2)} s <span className="dim">· was {pause.was.toFixed(1)} s</span>
        </span>
        <button className="aqua-button small" onClick={props.onPlay}>
          {props.playing ? "■" : "▶"}
        </button>
        <button className="aqua-button small" onClick={props.onRestore}>
          Reset
        </button>
      </div>
    </div>
  );
}

const MARK_TITLES: Record<string, string> = {
  cut: "Cut here",
  added: "Added words cut here",
  retake: "Earlier takes cut here",
  join: "Two takes joined here",
};

/** Where the edit takes something out of the text: a seam to listen to. */
function Mark({ mark, onMark }: { mark: NonNullable<WordView["mark"]>; onMark: (edit: string | null) => void }) {
  const label = mark.kind === "join" ? "⋮" : `✂ ${mark.seconds < 10 ? mark.seconds.toFixed(1) : Math.round(mark.seconds)}s`;
  return (
    <span
      className={`mark m-${mark.kind}`}
      title={`${MARK_TITLES[mark.kind] ?? ""}${mark.seconds > 0 ? `: ${formatDuration(mark.seconds)}` : ""}`}
      onMouseDown={(e) => {
        e.preventDefault();
        e.stopPropagation();
        if (e.button === 0 && !e.ctrlKey) onMark(mark.edit);
      }}
    >
      {label}
    </span>
  );
}

const Suggestions = memo(function Suggestions({ editor, selected, playing, send }: { editor: EditorView; selected: IssueView | null; playing: boolean; send: Send }) {
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    list.current?.querySelector(".issue.sel")?.scrollIntoView({ block: "nearest" });
  }, [editor.selected]);
  return (
    <section className="panel metal-inset suggestions">
      <h2>{editor.open ? pluralize(editor.open, "suggestion") : "Suggestions"}</h2>
      <div className="filters">
        {editor.filters
          .filter((f) => f.count > 0)
          .map((f) => (
            <button key={f.class} className={`chip ${f.shown ? "on" : ""}`} onClick={() => send({ kind: "toggleFilter", class: f.class })}>
              {f.label} {f.count}
            </button>
          ))}
      </div>
      {editor.issues.length === 0 ? (
        <p className="hint">{editor.duration === 0 ? "Nothing recorded yet." : "The recording reads the script as written."}</p>
      ) : (
        <ul className="issues" ref={list}>
          {editor.issues.map((issue) => (
            <IssueRow key={issue.id} issue={issue} open={issue.id === selected?.id} playing={playing} send={send} />
          ))}
        </ul>
      )}
    </section>
  );
});

function decided(issue: IssueView): boolean {
  return issue.status ? issue.status !== "open" : issue.resolution !== "open";
}

function summary(issue: IssueView): string {
  if (issue.kind === "retake") return `“${issue.expected.slice(0, 40)}${issue.expected.length > 40 ? "…" : ""}”`;
  if (!issue.expected) return `“${issue.heard}”`;
  if (!issue.heard) return `“${issue.expected}” not read`;
  return `“${issue.expected}” → “${issue.heard}”`;
}

function IssueRow({ issue, open, playing, send }: { issue: IssueView; open: boolean; playing: boolean; send: Send }) {
  const color = classColor(issue.kind === "retake" ? "retake" : issue.class);
  return (
    <li className={`issue ${open ? "sel" : ""} ${decided(issue) ? "resolved" : ""}`}>
      <div className="issue-line" onClick={() => send({ kind: "selectIssue", id: open ? null : issue.id })}>
        <span className="at">{formatTime(issue.start)}</span>
        <span className="what">
          <span className="kindbar" style={{ background: color }} />
          <b>{issue.label}</b> {summary(issue)}
        </span>
      </div>
      {open && <IssueActions issue={issue} playing={playing} send={send} />}
    </li>
  );
}

interface Action {
  label: string;
  key: string;
  pressed: boolean;
  input: Parameters<Send>[0];
  title?: string;
}

function actionsFor(issue: IssueView): Action[] {
  if (issue.kind === "retake" && issue.group != null) {
    const group = issue.group;
    const repeated: Action[] = [
      {
        label: "Keep every take",
        key: "k",
        pressed: issue.status === "rejected",
        input: { kind: "setGroupStatus", group, status: "rejected" },
        title: "A deliberate repetition: leave all the takes in",
      },
      { label: "Not a retake", key: "n", pressed: false, input: { kind: "notRetake", group }, title: "The words were read once; the later reading is added words" },
    ];
    return [
      { label: "Sounds right", key: "a", pressed: issue.status === "applied", input: { kind: "setGroupStatus", group, status: "applied" } },
      ...(issue.repeated ? repeated : []),
      rerecord(issue),
      said(issue),
    ];
  }
  const resolve = (resolution: Resolution, label: string, key: string, title?: string): Action => ({
    label,
    key,
    pressed: issue.resolution === resolution,
    input: { kind: "resolve", id: issue.id, resolution },
    title,
  });
  const misheard = resolve("misheard", "Recording is correct", "c", "The transcript misheard: the words were read as written");
  if (issue.canCut) {
    const out = [
      resolve("cut", "Cut", "x"),
      resolve("ignore", "Keep", "i"),
      resolve("acceptRead", "Add to the script", "a", "The reading is right: the script gains these words"),
      misheard,
    ];
    if (issue.canRetake) {
      out.push({ label: "It's a retake", key: "r", pressed: false, input: { kind: "markRetake", id: issue.id }, title: "The reader went back here" });
    }
    out.push(said(issue));
    return out;
  }
  return [
    misheard,
    resolve("acceptRead", "Accept as read", "a", "The reading is fine: the script changes to match it"),
    { ...rerecord(issue), pressed: issue.resolution === "keepScript" },
    resolve("ignore", "Dismiss", "i"),
    said(issue),
  ];
}

/** Record a suggestion's words again: a misreading's sentence, a retake's words. */
function rerecord(issue: IssueView): Action {
  return { label: "Re-record…", key: "s", pressed: false, input: { kind: "askTakeAt", id: issue.id }, title: "Record it again" };
}

/** Tell the transcript what was really said where a suggestion is. */
function said(issue: IssueView): Action {
  return { label: "What was said…", key: "w", pressed: false, input: { kind: "askSaidAt", id: issue.id }, title: "Tell the transcript what was said here" };
}

function IssueActions({ issue, playing, send }: { issue: IssueView; playing: boolean; send: Send }) {
  return (
    <div className="issue-detail">
      {issue.why && <p className="hint small">{issue.why}</p>}
      <div className="acts">
        <button className="aqua-button small" onClick={() => send(playing ? { kind: "stop" } : { kind: "playIssue", id: issue.id })}>
          {playing ? "■" : "▶"}
        </button>
        {actionsFor(issue).map((a) => (
          <button key={a.label} title={a.title} className={`aqua-button small ${a.pressed ? "pressed" : ""}`} onClick={() => send(a.input)}>
            {a.label} <kbd>{a.key}</kbd>
          </button>
        ))}
      </div>
    </div>
  );
}

const Edits = memo(function Edits({ edits, focus, onGo, send }: { edits: EditView[]; focus: string | null; onGo: (edit: EditView) => void; send: Send }) {
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    list.current?.querySelector(".edit.focus")?.scrollIntoView({ block: "nearest" });
  }, [focus]);
  return (
    <section className="panel metal-inset edits">
      <h2>Edits</h2>
      {edits.length === 0 ? (
        <p className="hint small">None yet.</p>
      ) : (
        <ul className="edit-list" ref={list}>
          {edits.map((e) => (
            <li key={e.id} className={`edit k-${e.kind} ${e.id === focus ? "focus" : ""}`} onClick={() => onGo(e)}>
              <span className="at">{formatTime(e.at)}</span>
              <span className="what">{e.label}</span>
              <button
                className="undo-edit"
                title="Take this edit back"
                onClick={(ev) => {
                  ev.stopPropagation();
                  send({ kind: "removeEdit", id: e.id });
                }}
              >
                ✕
              </button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
});

/** Writing the edit, and what to do about everything it cannot fix. */
function Export({ view, editor, send, onClose }: { view: View; editor: EditorView; send: Send; onClose: () => void }) {
  const [copied, setCopied] = useState<string | null>(null);
  const copy = async (what: "script" | "pickups") => {
    const notes = await shell.notes();
    const text =
      what === "script" ? (notes.revisedScript ?? "") : notes.punchList.map((p) => `${formatTime(p.start)}  ${p.text}`).join("\n\n");
    await navigator.clipboard.writeText(text);
    setCopied(what);
    setTimeout(() => setCopied(null), 1500);
  };
  const ex = view.export;
  return (
    <section className="panel glass export-pop" onKeyDown={(e) => e.key === "Escape" && onClose()}>
      <div className="row-between">
        <h2>Export</h2>
        <button className="aqua-button small" onClick={onClose}>
          ✕
        </button>
      </div>
      <div className="row">
        <span>cut from the recording</span>
        <span className="figures">{formatDuration(editor.removedSec)}</span>
      </div>
      <div className="row">
        <span>the edit runs</span>
        <span className="figures">{formatTime(editor.editDuration)}</span>
      </div>
      <div className="row">
        <span>script changed to match the reading</span>
        <span className="figures">{editor.scriptEdits}</span>
      </div>
      <div className="row">
        <span>to record again</span>
        <span className="figures">{editor.punchList.length}</span>
      </div>
      <div className="acts">
        <button className="aqua-button small" disabled={ex.kind === "working" || editor.duration === 0} onClick={() => send({ kind: "export", level: false })}>
          Write the edit
        </button>
        <button className="aqua-button small" disabled={ex.kind === "working" || editor.duration === 0} onClick={() => send({ kind: "export", level: true })}>
          Write and level it
        </button>
      </div>
      {ex.kind === "working" && (
        <p className="hint small">
          <span className="spinner" /> Writing…
        </p>
      )}
      {ex.kind === "failed" && <p className="status error">{ex.message}</p>}
      {ex.kind === "done" && (
        <div className="written">
          {[ex.edited, ex.processed]
            .filter((p): p is string => !!p)
            .map((path) => (
              <div key={path} className="row">
                <span className="figures path">{path.split(/[\\/]/).pop()}</span>
                <button className="aqua-button small" onClick={() => void shell.reveal(path)}>
                  Show
                </button>
              </div>
            ))}
        </div>
      )}
      <div className="acts">
        <button className="aqua-button small" disabled={editor.scriptEdits === 0} onClick={() => void copy("script")}>
          {copied === "script" ? "Copied" : "Copy the revised script"}
        </button>
        <button className="aqua-button small" disabled={editor.punchList.length === 0} onClick={() => void copy("pickups")}>
          {copied === "pickups" ? "Copied" : "Copy the re-record list"}
        </button>
      </div>
      {editor.punchList.length > 0 && (
        <ol className="pickups">
          {editor.punchList.map((p) => (
            <li key={p.id}>
              <span className="figures">{formatTime(p.start)}</span> {p.text}{" "}
              <button
                className="aqua-button small"
                onClick={() => {
                  send(p.id.startsWith("pickup-") ? { kind: "askTake", from: p.from, to: p.to } : { kind: "askTakeAt", id: p.id });
                  onClose();
                }}
              >
                Record…
              </button>
            </li>
          ))}
        </ol>
      )}
      {editor.unreadWords > 0 && <p className="hint small">{pluralize(editor.unreadWords, "word")} of the script never read.</p>}
    </section>
  );
}
