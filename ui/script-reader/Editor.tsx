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
 * Keys: space play or stop, ← → word by word, ⌫ cut the selection, p send it
 * to the pick-up list, o hear the original or the edit, ⌘Z ⇧⌘Z undo and redo,
 * ⇥ ⇧⇥ next and previous open suggestion, j k next and previous suggestion,
 * and on a suggestion a, s, i, x, k, r, n as its buttons say.
 */

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  shell,
  type EditorView,
  type EditView,
  type IssueView,
  type PauseSettings,
  type PauseView,
  type Resolution,
  type View,
  type WordView,
} from "./ipc";
import { typingIn, type Send } from "./App";
import { currentPlayhead, onPlayhead, playheadOn, usePlayhead, useStable, type Playhead } from "./live";
import { classColor, formatDuration, formatTime, pluralize } from "./format";
import { axisOf, nearestOnAxis, wordAt, wordPositions, wordsRange, type Axis } from "./geometry";
import { folderSpan, Timeline, type Reveal, type Selection } from "./Timeline";

interface Props {
  view: View;
  editor: EditorView;
  send: Send;
}

/** The recording's peaks, fetched again whenever the shell has new ones. */
function useEnvelope(recording: string | null, count: number): Uint8Array | null {
  const [envelope, setEnvelope] = useState<Uint8Array | null>(null);
  useEffect(() => {
    if (count === 0) {
      setEnvelope(null);
      return;
    }
    let live = true;
    shell
      .envelope()
      .then((bytes) => live && setEnvelope(bytes))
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
  const cursor = nearestOnAxis(axis, editor.map, cursorSource);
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
    revealAt(nearestOnAxis(axis, editor.map, cursorSource));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editor.hear]);

  const selected = editor.issues.find((i) => i.id === editor.selected) ?? null;
  // Choosing a suggestion moves the cursor to it, so space plays it.
  useEffect(() => {
    if (!selected) return;
    // A retake opens out its takes in the timeline.
    const folder = selected.group != null ? editor.takes[selected.group] : undefined;
    const range = axis.edit && folder ? folderSpan(folder) : null;
    const t = range ? range[0] : nearestOnAxis(axis, editor.map, selected.start);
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
    const t = nearestOnAxis(axis, editor.map, edit.at);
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

  const pickup = useCallback(() => {
    if (!selection?.words) return;
    const [a, b] = selection.words;
    send({ kind: "pickup", from: Math.min(a, b), to: Math.max(a, b) + 1 });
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
      if (typingIn(e.target)) return;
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
          pickup();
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
          if (group != null) send({ kind: "setGroupStatus", group, status: "rejected" });
          else send({ kind: "step", delta: -1, openOnly: false });
          break;
        case "ArrowUp":
          send({ kind: "step", delta: -1, openOnly: false });
          break;
        case "a":
          if (group != null) send({ kind: "setGroupStatus", group, status: "applied" });
          else resolve("acceptRead");
          break;
        case "s":
          resolve("keepScript");
          break;
        case "i":
          resolve("ignore");
          break;
        case "x":
          resolve("cut");
          break;
        case "r":
          if (selected?.canRetake) send({ kind: "markRetake", id: selected.id });
          break;
        case "n":
          if (group != null) send({ kind: "notRetake", group });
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
        <button className="aqua-button small" onClick={() => send({ kind: "showChapters" })}>
          ‹ Chapters
        </button>
        <b className="chapter-name">{view.recordingName?.replace(/\.wav$/i, "")}</b>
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
      </div>
      <div className="editor-body">
        <div className="text-col">
          <SelectionBar
            selection={selection}
            restorable={restorable}
            playing={view.playing}
            onPlay={play}
            onCut={cut}
            onPickup={pickup}
            onRestore={() => {
              if (selection) send({ kind: "restore", from: selection.from, to: selection.to });
            }}
            onClear={() => setSelection(null)}
          >
            <PauseBar
              settings={editor.pauseSettings}
              long={editor.longPauses}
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
        positions={positions}
        cursor={cursor}
        selection={selection}
        reveal={reveal}
        onCursor={setCursor}
        onSelect={setSelection}
        send={send}
      />
    </>
  );
}

function SelectionBar(props: {
  selection: Selection | null;
  restorable: boolean;
  playing: boolean;
  onPlay: () => void;
  onCut: () => void;
  onPickup: () => void;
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
          <span className="mono">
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
            <button className="aqua-button small" onClick={props.onPickup} title="Record these words again">
              Pick-up <kbd>p</kbd>
            </button>
          )}
          {props.restorable && (
            <button className="aqua-button small" onClick={props.onRestore}>
              Put back what was cut here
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
      <button className="aqua-button small" onClick={props.onAdd} title="Add room tone at the cursor">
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
  down: (i: number, e: { button: number; shiftKey: boolean; preventDefault: () => void }) => void;
  enter: (i: number) => void;
  up: (i: number) => void;
  play: (i: number) => void;
  issue: (id: string) => void;
  mark: (edit: string | null) => void;
  pause: (pause: PauseView) => void;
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
    down: useStable((i: number, e: { button: number; shiftKey: boolean; preventDefault: () => void }) => {
      if (e.button !== 0) return;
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
    // A long pause tightens with one press, and a tightened one goes back
    // the same way; an added one is found in the list, where it can go.
    pause: useStable((p: PauseView) => {
      if (p.kind === "long") send({ kind: "shortenPause", start: p.start, end: p.end });
      else if (p.kind === "shortened" && p.edit) send({ kind: "removeEdit", id: p.edit });
      else props.onMark(p.edit);
    }),
  };
  const stable = useRef(handlers).current;

  // The drawn spans, by word.
  useLayoutEffect(() => {
    spans.current = Array.from(box.current?.querySelectorAll<HTMLElement>(".w") ?? []);
  }, [editor.words]);

  // The selection and the cursor, as classes on the spans.
  const shown = useRef<{ chosen: [number, number] | null; cur: number | null }>({ chosen: null, cur: null });
  useLayoutEffect(() => {
    const all = spans.current;
    const was = shown.current;
    if (was.chosen) for (let i = was.chosen[0]; i <= was.chosen[1]; i++) all[i]?.classList.remove("chosen");
    if (was.cur !== null) all[was.cur]?.classList.remove("cur");
    const chosen = selection?.words ?? null;
    if (chosen) for (let i = chosen[0]; i <= chosen[1]; i++) all[i]?.classList.add("chosen");
    const cur = !props.playing && !selection ? cursorWord : null;
    if (cur !== null) all[cur]?.classList.add("cur");
    shown.current = { chosen, cur };
  });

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
    <div className="script" ref={box}>
      <Words words={editor.words} after={editor.after} shortenTo={editor.pauseSettings.shortenTo} on={stable} />
    </div>
  );
}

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
      {words.map((word, i) => {
        const classes = ["w", `s-${word.state}`];
        if (word.class) classes.push(`c-${word.class}`);
        if (word.wildcard) classes.push("wild");
        if (word.pickup) classes.push("pickup");
        return (
          <span key={i}>
            {word.before}
            {word.pauses.map((p) => (
              <PauseChip key={`${p.kind}${p.start}`} pause={p} shortenTo={shortenTo} onPause={on.pause} />
            ))}
            {word.mark && <Mark mark={word.mark} onMark={on.mark} />}
            {word.inserted && (
              <span
                className={`ins ${word.insertedCut ? "gone" : ""}`}
                data-issue={word.issue ?? undefined}
                title={word.insertedCut ? `Cut: “${word.inserted}”` : `Added: “${word.inserted}”`}
                onMouseDown={(e) => {
                  e.preventDefault();
                  if (word.issue) on.issue(word.issue);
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
      })}
      {after}
    </>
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
function PauseChip({ pause, shortenTo, onPause }: { pause: PauseView; shortenTo: number; onPause: (pause: PauseView) => void }) {
  const title =
    pause.kind === "long"
      ? `Pause of ${formatDuration(pause.seconds)}: shorten to ${formatDuration(shortenTo)}`
      : pause.kind === "shortened"
        ? `Shortened from ${formatDuration(pause.was)}: put it back`
        : `${formatDuration(pause.seconds)} of room tone added`;
  return (
    <span
      className={`pause p-${pause.kind}`}
      title={title}
      onMouseDown={(e) => {
        e.preventDefault();
        e.stopPropagation();
        onPause(pause);
      }}
    >
      {pause.kind === "added" ? (
        `+${seconds(pause.seconds)}`
      ) : (
        <>
          ‖ {seconds(pause.seconds)}
          {pause.kind === "long" && <span className="to"> → {seconds(shortenTo)}</span>}
        </>
      )}
    </span>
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
        onMark(mark.edit);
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
      <div className="row-between">
        <h2>Suggestions</h2>
        <span className="hint small">{editor.open ? `${editor.open} to look at` : "all looked at"}</span>
      </div>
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
        <p className="hint">The recording reads the script as written.</p>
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
    return [
      { label: "Sounds right", key: "a", pressed: issue.status === "applied", input: { kind: "setGroupStatus", group, status: "applied" } },
      {
        label: "Keep every take",
        key: "k",
        pressed: issue.status === "rejected",
        input: { kind: "setGroupStatus", group, status: "rejected" },
        title: "A deliberate repetition: leave all the takes in",
      },
      { label: "Not a retake", key: "n", pressed: false, input: { kind: "notRetake", group }, title: "The words were read once; the later reading is added words" },
    ];
  }
  const resolve = (resolution: Resolution, label: string, key: string, title?: string): Action => ({
    label,
    key,
    pressed: issue.resolution === resolution,
    input: { kind: "resolve", id: issue.id, resolution },
    title,
  });
  if (issue.canCut) {
    const out = [
      resolve("cut", "Cut", "x"),
      resolve("ignore", "Keep", "i"),
      resolve("acceptRead", "Add to the script", "a", "The reading is right: the script gains these words"),
    ];
    if (issue.canRetake) {
      out.push({ label: "It's a retake", key: "r", pressed: false, input: { kind: "markRetake", id: issue.id }, title: "The reader went back here" });
    }
    return out;
  }
  return [
    resolve("acceptRead", "Accept as read", "a", "The reading is fine: the script changes to match it"),
    resolve("keepScript", "Pick-up", "s", "Record it again"),
    resolve("ignore", "Dismiss", "i"),
  ];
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
      <h2>Your edits</h2>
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
        <span className="mono">{formatDuration(editor.removedSec)}</span>
      </div>
      <div className="row">
        <span>the edit runs</span>
        <span className="mono">{formatTime(editor.editDuration)}</span>
      </div>
      <div className="row">
        <span>script changed to match the reading</span>
        <span className="mono">{editor.scriptEdits}</span>
      </div>
      <div className="row">
        <span>to record again</span>
        <span className="mono">{editor.punchList.length}</span>
      </div>
      <div className="acts">
        <button className="aqua-button small" disabled={ex.kind === "working"} onClick={() => send({ kind: "export", level: false })}>
          Write the edit
        </button>
        <button className="aqua-button small" disabled={ex.kind === "working"} onClick={() => send({ kind: "export", level: true })}>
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
                <span className="mono path">{path.split(/[\\/]/).pop()}</span>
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
          {copied === "pickups" ? "Copied" : "Copy the pick-up list"}
        </button>
      </div>
      {editor.punchList.length > 0 && (
        <ol className="pickups">
          {editor.punchList.map((p) => (
            <li key={p.id}>
              <span className="mono">{formatTime(p.start)}</span> {p.text}
            </li>
          ))}
        </ol>
      )}
      {editor.unreadWords > 0 && <p className="hint small">{pluralize(editor.unreadWords, "word")} of the script never read.</p>}
    </section>
  );
}
