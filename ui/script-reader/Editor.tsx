/**
 * The script editor: the author's text as a document, marked with what the
 * reading did to it, the recording underneath on one timeline, and the list
 * of things to decide down the side.
 *
 * Keys: ⇥ / ⇧⇥ next and previous open issue, j / k next and previous issue,
 * space plays the selected issue (or stops), a accepts the reading, s keeps
 * the script (records it again), i ignores, x cuts added words, ⏎ opens a
 * retake group.
 */

import { useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import { shell, type EditorView, type IssueView, type Resolution, type View, type WordView } from "./ipc";
import { typingIn, usePlayhead, type Send } from "./App";
import { classColor, formatDuration, formatTime, passHue, pluralize } from "./format";

interface Props {
  view: View;
  editor: EditorView;
  send: Send;
  choose: (script: boolean) => void;
}

export function Editor({ view, editor, send }: Props) {
  const selected = editor.issues.find((i) => i.id === editor.selected) ?? null;
  const playhead = usePlayhead();

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (typingIn(e.target) || e.metaKey || e.ctrlKey) return;
      const resolve = (resolution: Resolution) => {
        if (selected?.kind === "divergence") send({ kind: "resolve", id: selected.id, resolution });
      };
      switch (e.key) {
        case "Tab":
          send({ kind: "step", delta: e.shiftKey ? -1 : 1, openOnly: true });
          break;
        case "j":
        case "ArrowDown":
          send({ kind: "step", delta: 1, openOnly: false });
          break;
        case "k":
        case "ArrowUp":
          send({ kind: "step", delta: -1, openOnly: false });
          break;
        case " ":
          if (view.playing) send({ kind: "stop" });
          else if (selected) send({ kind: "playIssue", id: selected.id });
          break;
        case "a":
          resolve("acceptRead");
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
          if (selected?.kind === "retake" && selected.group != null) send({ kind: "notRetake", group: selected.group });
          break;
        case "Enter":
          if (selected?.group != null) send({ kind: "selectGroup", group: selected.group });
          break;
        case "Escape":
          send(view.playing ? { kind: "stop" } : { kind: "selectIssue", id: null });
          break;
        default:
          return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [selected, view.playing, send]);

  const groups = editor.issues.filter((i) => i.kind === "retake");
  const openGroups = groups.filter((g) => g.status === "open").length;

  return (
    <>
      <div className="toolbar">
        <button className="aqua-button small" onClick={() => send({ kind: "editScript" })}>
          ← Script
        </button>
        <div className="segmented">
          <button className="seg on">Script</button>
          <button
            className="seg"
            disabled={groups.length === 0}
            onClick={() => send({ kind: "show", screen: "retakes" })}
          >
            Retakes{openGroups ? ` (${openGroups})` : ""}
          </button>
        </div>
        <span className="spacer" />
        <span className="hint small">
          {pluralize(editor.open, "open issue")} · {pluralize(editor.resolved, "decided", "decided")}
        </span>
        <button
          className="aqua-button small"
          onClick={() => send(view.playing ? { kind: "stop" } : { kind: "playFrom", seconds: playhead ?? 0 })}
        >
          {view.playing ? "■ Stop" : "▶ Play"}
        </button>
      </div>
      <div className="content editor">
        <div className="cols">
          <div className="main-col">
            <Script editor={editor} send={send} />
            <Transport editor={editor} playhead={playhead} send={send} />
          </div>
          <div className="rail">
            <Issues editor={editor} send={send} />
            {selected && <Detail issue={selected} playing={view.playing} send={send} />}
            <Export view={view} editor={editor} send={send} />
          </div>
        </div>
      </div>
    </>
  );
}

/** The script as the author wrote it, marked. */
function Script({ editor, send }: { editor: EditorView; send: Send }) {
  const box = useRef<HTMLDivElement>(null);
  // Keep the selected issue in view as the keys walk through them.
  useEffect(() => {
    const el = box.current?.querySelector(".w.sel");
    el?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  }, [editor.selected]);

  const onClick = (word: WordView) => (e: MouseEvent) => {
    e.stopPropagation();
    if (word.issue) send({ kind: "selectIssue", id: word.issue });
    else if (word.group != null) send({ kind: "selectGroup", group: word.group });
    else if (word.at != null) send({ kind: "playFrom", seconds: word.at });
  };

  return (
    <div className="script" ref={box}>
      {editor.words.map((word, i) => {
        // States and classes are prefixed: bare names like "issue" are taken by
        // the rail's own rows.
        const classes = ["w", `s-${word.state}`];
        if (word.class) classes.push(`c-${word.class}`);
        // A word that only has added words before it carries their issue, so a
        // click on it finds them, but only the added words light up.
        if (word.issue && word.issue === editor.selected && word.class !== null) classes.push("sel");
        if (word.wildcard) classes.push("wild");
        return (
          <span key={i}>
            {word.before}
            {word.inserted && (
              <span
                className={`ins ${word.issue === editor.selected ? "sel" : ""}`}
                title={`Added: “${word.inserted}”`}
                onClick={onClick(word)}
              >
                {word.inserted}
              </span>
            )}
            <span className={classes.join(" ")} onClick={onClick(word)} title={word.heard ? `Heard “${word.heard}”` : undefined}>
              {word.heard !== null && <span className="ghost">{word.heard || "—"}</span>}
              {word.raw}
            </span>
          </span>
        );
      })}
      {editor.after}
    </div>
  );
}

/**
 * The whole recording: the waveform, with the problems on it, and above it
 * the ribbon, which plots where in the script each pass was against time.
 * A retake shows as the ribbon stepping back; a skip as it jumping forward.
 */
function Transport({ editor, playhead, send }: { editor: EditorView; playhead: number | null; send: Send }) {
  const duration = Math.max(editor.duration, 1e-6);
  const x = useMemo(() => (t: number) => (t / duration) * 1000, [duration]);
  const wave = useMemo(() => {
    const n = editor.overview.length;
    if (n === 0) return "";
    return editor.overview
      .map(([lo, hi], i) => {
        const px = ((i + 0.5) / n) * 1000;
        return `M${px.toFixed(1)},${(40 - hi * 38).toFixed(1)}V${(40 - lo * 38).toFixed(1)}`;
      })
      .join("");
  }, [editor.overview]);
  const ribbon = useMemo(() => {
    const words = Math.max(1, editor.wordCount);
    return editor.ribbon.map((points) =>
      points.map(([t, w]) => `${x(t).toFixed(1)},${(92 - (w / words) * 86).toFixed(1)}`).join(" "),
    );
  }, [editor.ribbon, editor.wordCount, x]);

  const seek = (e: MouseEvent<SVGSVGElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const t = ((e.clientX - rect.left) / rect.width) * duration;
    send({ kind: "playFrom", seconds: Math.max(0, t) });
  };

  return (
    <div className="transport">
      <div className="ribbonwrap">
        <svg className="ribbon" viewBox="0 0 1000 96" preserveAspectRatio="none" onClick={seek}>
          {ribbon.map((points, k) => (
            <polyline
              key={k}
              points={points}
              fill="none"
              stroke={passHue(k + 1)}
              strokeWidth="2"
              vectorEffect="non-scaling-stroke"
            />
          ))}
          {playhead !== null && <line x1={x(playhead)} x2={x(playhead)} y1="0" y2="96" className="playhead-line" />}
        </svg>
        <svg className="wave" viewBox="0 0 1000 80" preserveAspectRatio="none" onClick={seek}>
          <path d={wave} stroke="#41618f" strokeWidth="1" vectorEffect="non-scaling-stroke" opacity="0.85" />
          {editor.issues.map((issue) => (
            <rect
              key={issue.id}
              x={x(issue.start)}
              width={Math.max(1.5, x(issue.end) - x(issue.start))}
              y={issue.id === editor.selected ? 0 : 66}
              height={issue.id === editor.selected ? 80 : 14}
              fill={classColor(issue.kind === "retake" ? "retake" : issue.class)}
              opacity={issue.id === editor.selected ? 0.35 : 0.85}
            />
          ))}
          {playhead !== null && <line x1={x(playhead)} x2={x(playhead)} y1="0" y2="80" className="playhead-line" />}
        </svg>
      </div>
      <div className="tcontrols">
        <span className="time">
          {formatTime(playhead ?? 0)} / {formatTime(editor.duration)}
        </span>
        <span className="hint small">
          {editor.ribbon.length > 1 ? `${editor.ribbon.length} passes` : "one pass"} · heard{" "}
          {Math.round(editor.clarity * 100)}% clearly
          {editor.unreadWords > 0 && ` · ${pluralize(editor.unreadWords, "word")} never read`}
        </span>
        <span className="legend">
          {(["misreading", "disfluency", "minor", "retake"] as const).map((k) => (
            <span key={k}>
              <span className="sw" style={{ background: classColor(k) }} />
              {k}
            </span>
          ))}
        </span>
      </div>
    </div>
  );
}

function Issues({ editor, send }: { editor: EditorView; send: Send }) {
  const list = useRef<HTMLUListElement>(null);
  useEffect(() => {
    list.current?.querySelector(".issue.sel")?.scrollIntoView({ block: "nearest" });
  }, [editor.selected]);
  return (
    <section className="panel metal-inset">
      <h2>To decide</h2>
      <div className="filters">
        {editor.filters
          .filter((f) => f.count > 0)
          .map((f) => (
            <button
              key={f.class}
              className={`chip ${f.shown ? "on" : ""}`}
              onClick={() => send({ kind: "toggleFilter", class: f.class })}
            >
              {f.label} {f.count}
            </button>
          ))}
      </div>
      {editor.issues.length === 0 ? (
        <p className="hint">Nothing to decide: the recording reads the script as written.</p>
      ) : (
        <ul className="issues" ref={list}>
          {editor.issues.map((issue) => (
            <IssueRow key={issue.id} issue={issue} selected={issue.id === editor.selected} send={send} />
          ))}
        </ul>
      )}
    </section>
  );
}

function decided(issue: IssueView): boolean {
  return issue.status ? issue.status !== "open" : issue.resolution !== "open";
}

function IssueRow({ issue, selected, send }: { issue: IssueView; selected: boolean; send: Send }) {
  const color = classColor(issue.kind === "retake" ? "retake" : issue.class);
  return (
    <li
      className={`issue ${selected ? "sel" : ""} ${decided(issue) ? "resolved" : ""}`}
      onClick={() => send({ kind: "selectIssue", id: issue.id })}
      onDoubleClick={() => send({ kind: "playIssue", id: issue.id })}
    >
      <span className="at">{formatTime(issue.start)}</span>
      <span className="what">
        <span className="kindbar" style={{ background: color }} />
        <b>{issue.label}</b> {summary(issue)}
      </span>
      <span className="conf">{Math.round(issue.confidence * 100)}</span>
    </li>
  );
}

function summary(issue: IssueView): string {
  if (issue.kind === "retake") return `“${issue.expected.slice(0, 40)}${issue.expected.length > 40 ? "…" : ""}”`;
  if (!issue.expected) return `“${issue.heard}”`;
  if (!issue.heard) return `“${issue.expected}” not read`;
  return `“${issue.expected}” → “${issue.heard}”`;
}

const RESOLUTIONS: { resolution: Resolution; label: string; key: string; title: string }[] = [
  { resolution: "acceptRead", label: "Keep the reading", key: "a", title: "The reading is fine: change the script to match it" },
  { resolution: "keepScript", label: "Record again", key: "s", title: "The script is right: add this to the list of pick-ups" },
  { resolution: "ignore", label: "Ignore", key: "i", title: "Not a problem: leave both as they are" },
];

function Detail({ issue, playing, send }: { issue: IssueView; playing: boolean; send: Send }) {
  if (issue.kind === "retake") {
    return (
      <section className="panel glass detail">
        <h2>Retake</h2>
        <p className="quote">“{issue.expected}”</p>
        <p className="hint small">{issue.why}</p>
        <div className="row">
          <span>status</span>
          <span className={`badge ${issue.status ?? ""}`}>{issue.status}</span>
        </div>
        <div className="acts">
          <button className="aqua-button small" onClick={() => send(playing ? { kind: "stop" } : { kind: "playIssue", id: issue.id })}>
            {playing ? "■" : "▶"} <kbd>space</kbd>
          </button>
          <button
            className="aqua-button small primary"
            onClick={() => issue.group != null && send({ kind: "selectGroup", group: issue.group })}
          >
            Compare the passes <kbd>⏎</kbd>
          </button>
          <button
            title="These were read once: treat the later reading as added words"
            className="aqua-button small"
            onClick={() => issue.group != null && send({ kind: "notRetake", group: issue.group })}
          >
            Not a retake <kbd>n</kbd>
          </button>
        </div>
      </section>
    );
  }
  return (
    <section className="panel glass detail">
      <h2>{issue.label}</h2>
      <div className="heard">
        {issue.expected && <span className="a">{issue.expected}</span>} {issue.heard && <span className="b">{issue.heard}</span>}
        {!issue.heard && <span className="dim"> (not read)</span>}
      </div>
      <p className="hint small">{issue.why}</p>
      <div className="row">
        <span>at</span>
        <span className="mono">
          {formatTime(issue.start)}–{formatTime(issue.end)}
        </span>
      </div>
      <div className="row">
        <span>confidence</span>
        <span className="mono">{Math.round(issue.confidence * 100)}%</span>
      </div>
      <div className="acts">
        <button className="aqua-button small" onClick={() => send(playing ? { kind: "stop" } : { kind: "playIssue", id: issue.id })}>
          {playing ? "■" : "▶"} <kbd>space</kbd>
        </button>
        {RESOLUTIONS.map((r) => (
          <button
            key={r.resolution}
            title={r.title}
            className={`aqua-button small ${issue.resolution === r.resolution ? "pressed" : ""}`}
            onClick={() => send({ kind: "resolve", id: issue.id, resolution: r.resolution })}
          >
            {r.label} <kbd>{r.key}</kbd>
          </button>
        ))}
        {issue.canCut && (
          <button
            title="Take these words out of the edit"
            className={`aqua-button small ${issue.resolution === "cut" ? "pressed" : ""}`}
            onClick={() => send({ kind: "resolve", id: issue.id, resolution: "cut" })}
          >
            Cut <kbd>x</kbd>
          </button>
        )}
        {issue.canRetake && (
          <button
            title="The reader went back here: compare this reading with the one before it"
            className="aqua-button small"
            onClick={() => send({ kind: "markRetake", id: issue.id })}
          >
            It's a retake <kbd>r</kbd>
          </button>
        )}
      </div>
    </section>
  );
}

/** Writing the edit, and what to do about everything it cannot fix. */
function Export({ view, editor, send }: { view: View; editor: EditorView; send: Send }) {
  const [copied, setCopied] = useState<string | null>(null);
  const copy = async (what: "script" | "pickups") => {
    const notes = await shell.notes();
    const text =
      what === "script"
        ? (notes.revisedScript ?? "")
        : notes.punchList.map((p) => `${formatTime(p.start)}  ${p.text}`).join("\n\n");
    await navigator.clipboard.writeText(text);
    setCopied(what);
    setTimeout(() => setCopied(null), 1500);
  };
  const ex = view.export;
  return (
    <section className="panel metal-inset export">
      <h2>The edit</h2>
      <div className="row">
        <span>cut from the recording</span>
        <span className="mono">{formatDuration(editor.removedSec)}</span>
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
          {[ex.edited, ex.processed].filter((p): p is string => !!p).map((path) => (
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
            <li key={p.id} onClick={() => send({ kind: "selectIssue", id: p.id })}>
              <span className="mono">{formatTime(p.start)}</span> {p.text}
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
