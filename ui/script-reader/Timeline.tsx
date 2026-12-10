/**
 * The timeline under the script: the whole chapter as an overview strip, a
 * ruler, the chapter's waveform at any zoom, and under it, wherever a passage
 * was read more than once, every take of it lined up with where the comp puts
 * it in the edit.
 *
 * Zoom and scroll are the timeline's own: they change nothing the model
 * cares about. ⌘-scroll or a pinch zooms around the pointer, scrolling moves
 * along, a click puts the cursor down, a drag selects. In a take, a click or
 * a drag takes those words from it, and a join between takes can be dragged
 * to another word.
 */

import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import type { EditorView, Segment, Side, TakeFolder, TakeLane } from "./ipc";
import type { Send } from "./App";
import { classColor, columnAt, formatTime, passHue } from "./format";
import { type Axis, peakIn, peakOnAxis, tickStep } from "./geometry";
import { currentPlayhead, onPlayhead, playheadOn, usePlayhead, useStable } from "./live";

/** The closest zoom, in pixels per second: a word is then a hand wide. */
const MAX_ZOOM = 600;
const LANE_HEIGHT = 96;
const TAKE_HEIGHT = 26;
/** The retake label above a folder's takes. */
const FOLDER_HEAD = 16;
/** A retake narrower than this shows as a block to zoom into, not as lanes. */
const MIN_FOLDER_PX = 160;
/** Pixels a press may move and still be a click. */
const CLICK_SLOP = 3;

/** A time, or a stretch, to bring into view when `key` changes. */
export interface Reveal {
  t: number;
  until?: number;
  key: number;
}

/** Where a retake's comp starts and ends in the edit, if it has one. */
export function folderSpan(folder: TakeFolder): [number, number] | null {
  const cols = folder.columns.filter((c): c is [number, number] => c !== null);
  if (folder.status === "rejected" || cols.length === 0) return null;
  // A trimmed segment can start before its first word's column, or end
  // after its last word's.
  const at = Math.min(cols[0]![0], ...folder.segments.map((s) => s.at));
  const until = Math.max(cols[cols.length - 1]![1], ...folder.segments.map((s) => s.until));
  return [at, until];
}

export interface Selection {
  from: number;
  to: number;
  /** Script words, when the selection was made in the text. */
  words: [number, number] | null;
}

interface Props {
  editor: EditorView;
  axis: Axis;
  envelope: Uint8Array | null;
  positions: ([number, number] | null)[];
  cursor: number;
  selection: Selection | null;
  /** A time to bring into view when it changes. */
  reveal: Reveal | null;
  onCursor: (t: number) => void;
  onSelect: (selection: Selection | null) => void;
  send: Send;
}

function useWidth(ref: React.RefObject<HTMLElement | null>): number {
  const [width, setWidth] = useState(800);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver(() => setWidth(el.clientWidth));
    observer.observe(el);
    setWidth(el.clientWidth);
    return () => observer.disconnect();
  }, [ref]);
  return width;
}

/** A canvas at the screen's own resolution, redrawn when `deps` change. */
function useCanvas(
  draw: (ctx: CanvasRenderingContext2D, width: number, height: number) => void,
  width: number,
  height: number,
  deps: unknown[],
) {
  const ref = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    const canvas = ref.current;
    if (!canvas || width <= 0) return;
    const dpr = window.devicePixelRatio || 1;
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);
    draw(ctx, width, height);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [width, height, ...deps]);
  return ref;
}

export function Timeline(props: Props) {
  const { editor, axis, envelope, cursor, selection, reveal, onCursor, onSelect, send } = props;
  const box = useRef<HTMLDivElement>(null);
  const width = useWidth(box);
  const duration = Math.max(axis.duration, 0.1);
  const fit = width / duration;
  const [zoom, setZoom] = useState<number | null>(null);
  const [left, setLeft] = useState(0);
  const scale = Math.min(MAX_ZOOM, Math.max(fit, zoom ?? fit));
  const span = width / scale;
  const l = Math.min(Math.max(0, left), Math.max(0, duration - span));
  const x = (t: number) => (t - l) * scale;

  // Keep the playhead on screen, a page at a time, as a DAW does. Followed
  // outside React's render: the timeline is drawn again only when it pages.
  const page = useRef({ l, span, axis });
  page.current = { l, span, axis };
  useEffect(
    () =>
      onPlayhead((p) => {
        const { l, span, axis } = page.current;
        const at = playheadOn(axis, p);
        if (at !== null && (at < l || at > l + span * 0.95)) setLeft(at - span * 0.05);
      }),
    [],
  );
  // Where to zoom about: the playhead while playing, the cursor otherwise.
  const centre = () => {
    return playheadOn(axis, currentPlayhead()) ?? cursor;
  };
  // Zoom so a stretch fills most of the width: what clicking a retake does,
  // so its takes open out.
  const focusRange = (a: number, b: number) => {
    const next = Math.min(MAX_ZOOM, Math.max(fit, (width * 0.6) / Math.max(0.2, b - a)));
    setZoom(next);
    setLeft(a - (width / next) * 0.2);
  };
  useEffect(() => {
    if (!reveal) return;
    if (reveal.until !== undefined && (reveal.until - reveal.t) * scale < MIN_FOLDER_PX) {
      focusRange(reveal.t, reveal.until);
    } else if (reveal.t < l || reveal.t > l + span * 0.9) {
      setLeft(reveal.t - span * 0.3);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reveal?.key]);

  // Wheel: zoom with ⌘ or a pinch (which arrives as ctrl), scroll otherwise.
  // Not a React handler: it has to be able to stop the page scrolling.
  const view = useRef({ l, scale, fit });
  view.current = { l, scale, fit };
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const onWheel = (e: WheelEvent) => {
      const { l, scale, fit } = view.current;
      e.preventDefault();
      if (e.ctrlKey || e.metaKey) {
        const px = e.clientX - el.getBoundingClientRect().left;
        const t = l + px / scale;
        const next = Math.min(MAX_ZOOM, Math.max(fit, scale * Math.exp(-e.deltaY * 0.01)));
        setZoom(next);
        setLeft(t - px / next);
      } else {
        const delta = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
        setLeft(l + delta / scale);
      }
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, []);

  const zoomBy = (factor: number) => {
    const next = Math.min(MAX_ZOOM, Math.max(fit, scale * factor));
    setZoom(next);
    setLeft(centre() - (width / next) / 2);
  };

  const focus = useStable(focusRange);
  const jump = useStable((t: number) => setLeft(t - span / 2));
  const raw = useMemo(() => editor.words.map((w) => w.raw), [editor.words]);
  const issues = editor.issues;
  const marks = useMemo(
    () =>
      issues
        .map((i) => ({ issue: i, a: axis.toAxis(i.start), b: axis.toAxis(i.end) }))
        .filter((m): m is { issue: (typeof issues)[number]; a: number; b: number } => m.a !== null && m.b !== null),
    [issues, axis],
  );

  return (
    <div className="timeline">
      <div className="tl-head">
        <span className="figures dim">
          {formatTime(l)} – {formatTime(Math.min(duration, l + span))}
        </span>
        <span className="spacer" />
        <button className="aqua-button small" onClick={() => setZoom(null)} disabled={zoom === null || scale <= fit}>
          Whole chapter
        </button>
        <button className="aqua-button small" aria-label="Zoom out" onClick={() => zoomBy(1 / 1.6)}>
          −
        </button>
        <input
          className="zoom"
          type="range"
          min={0}
          max={1}
          step={0.001}
          aria-label="Zoom"
          value={Math.log(scale / fit) / Math.log(MAX_ZOOM / fit || 1) || 0}
          onChange={(e) => {
            const next = fit * Math.pow(MAX_ZOOM / fit, Number(e.target.value));
            setZoom(next);
            setLeft(centre() - width / next / 2);
          }}
        />
        <button className="aqua-button small" aria-label="Zoom in" onClick={() => zoomBy(1.6)}>
          +
        </button>
      </div>
      <div className="tl-body" ref={box}>
        <Overview
          issues={editor.issues}
          axis={axis}
          envelope={envelope}
          width={width}
          from={l}
          to={l + span}
          onJump={jump}
        />
        <Ruler width={width} l={l} scale={scale} positions={props.positions} words={raw} />
        <Lane
          editor={editor}
          axis={axis}
          envelope={envelope}
          width={width}
          l={l}
          scale={scale}
          cursor={cursor}
          selection={selection}
          marks={marks}
          onCursor={onCursor}
          onSelect={onSelect}
          send={send}
        />
        {axis.edit && (
          <Takes editor={editor} envelope={envelope} width={width} l={l} scale={scale} onFocus={focus} send={send} />
        )}
        <Playhead axis={axis} at={(t) => (t >= l && t <= l + span ? x(t) : null)} />
      </div>
    </div>
  );
}

/** The whole chapter at a glance, with the part in view boxed. */
const Overview = memo(function Overview(props: {
  issues: EditorView["issues"];
  axis: Axis;
  envelope: Uint8Array | null;
  width: number;
  from: number;
  to: number;
  onJump: (t: number) => void;
}) {
  const { issues, axis, envelope, width, from, to, onJump } = props;
  const height = 22;
  const duration = Math.max(axis.duration, 0.1);
  const ref = useCanvas(
    (ctx, w, h) => {
      ctx.fillStyle = "#1a1c1f";
      ctx.fillRect(0, 0, w, h);
      if (envelope) {
        ctx.fillStyle = "#5d7799";
        for (let px = 0; px < w; px++) {
          const a = (px / w) * duration;
          const b = ((px + 1) / w) * duration;
          const p = (peakOnAxis(envelope, axis, a, b) / 255) * (h / 2 - 1);
          ctx.fillRect(px, h / 2 - p, 1, Math.max(1, p * 2));
        }
      }
      for (const i of issues) {
        const t = axis.toAxis(i.start);
        if (t === null) continue;
        ctx.fillStyle = classColor(i.kind === "retake" ? "retake" : i.class);
        ctx.fillRect((t / duration) * w, h - 4, 2, 4);
      }
    },
    width,
    height,
    [envelope, axis, issues, duration],
  );
  const drag = useRef(false);
  const at = (e: ReactPointerEvent<HTMLDivElement>) =>
    ((e.clientX - e.currentTarget.getBoundingClientRect().left) / width) * duration;
  return (
    <div
      className="tl-overview"
      onPointerDown={(e) => {
        drag.current = true;
        e.currentTarget.setPointerCapture(e.pointerId);
        onJump(at(e));
      }}
      onPointerMove={(e) => drag.current && onJump(at(e))}
      onPointerUp={() => (drag.current = false)}
    >
      <canvas ref={ref} style={{ width, height }} />
      <div
        className="tl-viewport"
        style={{ left: (from / duration) * width, width: Math.max(4, ((to - from) / duration) * width) }}
      />
      <Playhead axis={axis} at={(t) => (t / duration) * width} />
    </div>
  );
});

/**
 * The playhead's line, drawn by itself so that following it redraws one
 * element, not the timeline. `at` places a time on the axis, or hides the
 * line with null.
 */
function Playhead({ axis, at }: { axis: Axis; at: (t: number) => number | null }) {
  const t = playheadOn(axis, usePlayhead());
  const px = t === null ? null : at(t);
  return px === null ? null : <div className="tl-playhead" style={{ left: px }} />;
}

const Ruler = memo(function Ruler(props: { width: number; l: number; scale: number; positions: ([number, number] | null)[]; words: string[] }) {
  const { width, l, scale, positions, words } = props;
  const step = tickStep(scale);
  const ticks: number[] = [];
  for (let t = Math.ceil(l / step) * step; t < l + width / scale; t += step) ticks.push(t);
  // Words get a label where there is room for one: at a close zoom, every
  // word; further out, none, rather than a smear of the short ones.
  const labels: { i: number; px: number }[] = [];
  let lastEnd = -Infinity;
  positions.forEach((p, i) => {
    if (!p || scale < 40) return;
    const px = (p[0] - l) * scale;
    if (px < -40 || px > width) return;
    const room = (p[1] - p[0]) * scale;
    const need = (words[i]?.length ?? 1) * 6.5;
    if (px > lastEnd + 4 && room + 8 > need) {
      labels.push({ i, px });
      lastEnd = px + need;
    }
  });
  return (
    <div className="tl-ruler" style={{ width }}>
      {ticks.map((t) => (
        <span key={t.toFixed(2)} className="tick" style={{ left: (t - l) * scale }}>
          {formatTime(t).replace(/\.0$/, "")}
        </span>
      ))}
      {labels.map(({ i, px }) => (
        <span key={i} className="word" style={{ left: px }}>
          {words[i]}
        </span>
      ))}
    </div>
  );
});

interface Mark {
  issue: EditorView["issues"][number];
  a: number;
  b: number;
}

/** The chapter's waveform on the axis shown, where the cursor goes and selections are made. */
function Lane(props: {
  editor: EditorView;
  axis: Axis;
  envelope: Uint8Array | null;
  width: number;
  l: number;
  scale: number;
  cursor: number;
  selection: Selection | null;
  marks: Mark[];
  onCursor: (t: number) => void;
  onSelect: (selection: Selection | null) => void;
  send: Send;
}) {
  const { editor, axis, envelope, width, l, scale, cursor, selection, marks, onCursor, onSelect, send } = props;
  const x = (t: number) => (t - l) * scale;
  const ref = useCanvas(
    (ctx, w, h) => {
      ctx.fillStyle = "#1d1f22";
      ctx.fillRect(0, 0, w, h);
      // On the original, what the edit leaves out is shaded, and what the
      // person cut by hand more so.
      if (!axis.edit) {
        for (const [a, b] of editor.removed) {
          ctx.fillStyle = "rgba(120, 70, 70, 0.35)";
          ctx.fillRect(x(a), 0, Math.max(1, (b - a) * scale), h);
        }
        for (const [a, b] of editor.cuts) {
          ctx.fillStyle = "rgba(220, 80, 70, 0.28)";
          ctx.fillRect(x(a), 0, Math.max(1, (b - a) * scale), h);
        }
      }
      // Added pauses, as the room tone they play.
      for (const [a, b] of axis.fills) {
        ctx.fillStyle = "rgba(90, 170, 200, 0.22)";
        ctx.fillRect(x(a), 0, Math.max(1, (b - a) * scale), h);
      }
      ctx.strokeStyle = "rgba(255,255,255,0.07)";
      ctx.beginPath();
      ctx.moveTo(0, h / 2 + 0.5);
      ctx.lineTo(w, h / 2 + 0.5);
      ctx.stroke();
      if (!envelope) return;
      const removed = (t: number) => !axis.edit && editor.removed.some(([a, b]) => t >= a && t < b);
      for (let px = 0; px < w; px++) {
        const a = l + px / scale;
        if (a >= axis.duration) break;
        const p = (peakOnAxis(envelope, axis, a, a + 1 / scale) / 255) * (h / 2 - 3);
        ctx.fillStyle = removed(a) ? "#6b5555" : "#8ab4f0";
        ctx.fillRect(px, h / 2 - p, 1, Math.max(1, p * 2));
      }
    },
    width,
    LANE_HEIGHT,
    [envelope, axis, l, scale, editor.removed, editor.cuts],
  );

  const press = useRef<{ t: number; px: number; moved: boolean } | null>(null);
  const timeAt = (e: { clientX: number; currentTarget: HTMLElement }) =>
    Math.min(axis.duration, Math.max(0, l + (e.clientX - e.currentTarget.getBoundingClientRect().left) / scale));

  return (
    <div
      className="tl-lane"
      style={{ height: LANE_HEIGHT }}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        const t = timeAt(e);
        if (e.shiftKey) {
          // Extend from the cursor or the selection.
          const anchor = selection ? (Math.abs(t - selection.from) < Math.abs(t - selection.to) ? selection.to : selection.from) : cursor;
          press.current = { t: anchor, px: -Infinity, moved: true };
          onSelect({ from: Math.min(anchor, t), to: Math.max(anchor, t), words: null });
          return;
        }
        press.current = { t, px: e.clientX, moved: false };
      }}
      onPointerMove={(e) => {
        const p = press.current;
        if (!p) return;
        if (!p.moved && Math.abs(e.clientX - p.px) < CLICK_SLOP) return;
        p.moved = true;
        const t = timeAt(e);
        onSelect({ from: Math.min(p.t, t), to: Math.max(p.t, t), words: null });
      }}
      onPointerUp={() => {
        const p = press.current;
        press.current = null;
        if (p && !p.moved) {
          onSelect(null);
          onCursor(p.t);
        }
      }}
      onDoubleClick={(e) => send({ kind: "playFrom", seconds: timeAt(e) })}
    >
      <canvas ref={ref} style={{ width, height: LANE_HEIGHT }} />
      {axis.joins.map((t) =>
        t >= l && t <= l + width / scale ? <div key={t} className="tl-join" style={{ left: x(t) }} /> : null,
      )}
      {marks.map(({ issue, a, b }) =>
        b < l || a > l + width / scale ? null : (
          <div
            key={issue.id}
            className={`tl-issue ${issue.id === editor.selected ? "sel" : ""}`}
            title={issue.label}
            style={{
              left: x(a),
              width: Math.max(3, (b - a) * scale),
              background: classColor(issue.kind === "retake" ? "retake" : issue.class),
            }}
            onPointerDown={(e) => {
              e.stopPropagation();
              send({ kind: "selectIssue", id: issue.id });
            }}
          />
        ),
      )}
      {selection && <div className="tl-selection" style={{ left: x(selection.from), width: Math.max(1, (selection.to - selection.from) * scale) }} />}
      <div className="tl-cursor" style={{ left: x(cursor) }} />
    </div>
  );
}

/** Every retake in view, its takes lined up under the comp. */
const Takes = memo(function Takes(props: {
  editor: EditorView;
  envelope: Uint8Array | null;
  width: number;
  l: number;
  scale: number;
  onFocus: (a: number, b: number) => void;
  send: Send;
}) {
  const { editor, width, l, scale, send } = props;
  const r = l + width / scale;
  const visible = editor.takes.filter((f) => {
    const s = folderSpan(f);
    return s ? s[1] >= l && s[0] <= r : f.at >= l && f.at <= r;
  });
  const open = (f: TakeFolder) => {
    const s = folderSpan(f);
    return s !== null && (s[1] - s[0]) * scale >= MIN_FOLDER_PX;
  };
  const rows = Math.max(0, ...visible.filter(open).map((f) => f.lanes.length));
  return (
    <div className="tl-takes" style={{ height: rows > 0 ? rows * TAKE_HEIGHT + 18 : 20 }}>
      {visible.map((f) => {
        const s = folderSpan(f);
        if (s && !open(f)) {
          return (
            <button
              key={f.id}
              className={`tl-compact ${f.status} ${editor.selected === f.id ? "sel" : ""}`}
              style={{ left: (s[0] - l) * scale, width: Math.max(12, (s[1] - s[0]) * scale) }}
              title={`Retake, ${f.lanes.length} takes: “${f.label}”`}
              onClick={() => {
                send({ kind: "selectIssue", id: f.id });
                props.onFocus(s[0], s[1]);
              }}
            >
              {f.lanes.length}
            </button>
          );
        }
        return s === null ? (
          <button
            key={f.id}
            className="tl-kept"
            style={{ left: (f.at - l) * scale }}
            title={`Every take of “${f.label}” is kept`}
            onClick={() => props.send({ kind: "setGroupStatus", group: f.group, status: "rejected" })}
          >
            all {f.lanes.length} takes kept · comp them
          </button>
        ) : (
          <Folder key={f.id} folder={f} {...props} />
        );
      })}
    </div>
  );
});

function Folder(props: {
  folder: TakeFolder;
  envelope: Uint8Array | null;
  l: number;
  scale: number;
  editor: EditorView;
  send: Send;
}) {
  const { folder, l, scale, send } = props;
  const [start, end] = folderSpan(folder)!;
  const left = (start - l) * scale;
  const width = Math.max(8, (end - start) * scale);
  const selected = props.editor.selected === folder.id;
  // A join being dragged, and the word it would move to.
  const [drag, setDrag] = useState<{ join: number; to: number } | null>(null);
  const colAt = (clientX: number, el: HTMLElement) =>
    columnAt(folder.columns, start + (clientX - el.getBoundingClientRect().left) / scale);

  return (
    <div
      className={`tl-folder ${folder.status} ${selected ? "sel" : ""}`}
      style={{ left, width }}
      onPointerDown={() => send({ kind: "selectIssue", id: folder.id })}
    >
      <div className="tl-folder-head">
        <span>
          Retake · {folder.lanes.length} takes{folder.status === "applied" ? " · ✓" : ""}
        </span>
      </div>
      {folder.lanes.map((lane) => (
        <TakeRow
          key={lane.member}
          folder={folder}
          lane={lane}
          envelope={props.envelope}
          start={start}
          width={width}
          scale={scale}
          onTake={(a, b) =>
            send({ kind: "take", group: folder.group, member: lane.member, from: folder.from + Math.min(a, b), to: folder.from + Math.max(a, b) })
          }
          onTakeAll={() => send({ kind: "takeAll", group: folder.group, member: lane.member })}
          colAt={colAt}
        />
      ))}
      {folder.joins.map((w) => {
        const i = w - folder.from;
        const c = folder.columns[i];
        if (!c) return null;
        const shown = drag?.join === w ? folder.columns[drag.to]?.[0] ?? c[0] : c[0];
        return (
          // The line runs through every take; only its knob in the head
          // takes the pointer, so the edges of the takes either side of it
          // can be moved in time in their own rows.
          <div key={w} className={`tl-take-join ${drag?.join === w ? "drag" : ""}`} style={{ left: (shown - start) * scale }}>
          <div
            className="tl-take-join-knob"
            title="Drag to join the takes at another word"
            onPointerDown={(e) => {
              e.stopPropagation();
              e.currentTarget.setPointerCapture(e.pointerId);
              setDrag({ join: w, to: i });
            }}
            onPointerMove={(e) => {
              if (drag?.join !== w) return;
              const k = colAt(e.clientX, e.currentTarget.closest<HTMLElement>(".tl-folder")!);
              if (k !== null && k > 0) setDrag({ join: w, to: k });
            }}
            onPointerUp={() => {
              if (!drag || drag.join !== w) return;
              setDrag(null);
              const to = drag.to;
              if (to === i) return;
              // Moving the join is taking the words it passes over from the
              // take on the other side of it.
              const leftOwner = folder.owner[i - 1];
              const rightOwner = folder.owner[i];
              if (to < i && rightOwner != null) {
                send({ kind: "take", group: folder.group, member: rightOwner, from: folder.from + to, to: folder.from + i - 1 });
              } else if (to > i && leftOwner != null) {
                send({ kind: "take", group: folder.group, member: leftOwner, from: folder.from + i, to: folder.from + to - 1 });
              }
            }}
          />
          </div>
        );
      })}
      {folder.segments.flatMap((seg) =>
        (["start", "end"] as const).map((side) => (
          <SegmentEdge
            key={`${seg.member}:${seg.from}:${side}`}
            seg={seg}
            side={side}
            row={folder.lanes.findIndex((lane) => lane.member === seg.member)}
            origin={start}
            scale={scale}
            onTrim={(at) => send({ kind: "trim", group: folder.group, member: seg.member, from: seg.from, to: seg.to, side, at })}
          />
        )),
      )}
    </div>
  );
}

/**
 * One edge of a segment of the comp, dragged in time: a drag of so many
 * pixels moves the edge that many seconds' worth of the take's own audio, so
 * it can keep a breath, or reach a word the transcript did not count. Pulled
 * past the segment's other edge, the segment is left out of the comp.
 */
function SegmentEdge(props: {
  seg: Segment;
  side: Side;
  row: number;
  origin: number;
  scale: number;
  onTrim: (at: number) => void;
}) {
  const { seg, side, scale } = props;
  const [drag, setDrag] = useState<{ x0: number; dt: number } | null>(null);
  const was = side === "start" ? seg.start : seg.end;
  const clamp = (t: number) => Math.min(seg.reach[1], Math.max(seg.reach[0], t));
  const dt = drag ? clamp(was + drag.dt) - was : 0;
  const x = ((side === "start" ? seg.at : seg.until) + dt - props.origin) * scale;
  const trimmed = side === "start" ? seg.trimmedStart : seg.trimmedEnd;
  if (props.row < 0) return null;
  return (
    <div
      className={`tl-seg-edge ${side} ${trimmed ? "trimmed" : ""} ${drag ? "drag" : ""}`}
      style={{ left: x, top: FOLDER_HEAD + props.row * TAKE_HEIGHT }}
      title={side === "start" ? "Drag to start this take earlier or later" : "Drag to end this take earlier or later"}
      onPointerDown={(e) => {
        e.stopPropagation();
        e.currentTarget.setPointerCapture(e.pointerId);
        setDrag({ x0: e.clientX, dt: 0 });
      }}
      onPointerMove={(e) => drag && setDrag({ x0: drag.x0, dt: (e.clientX - drag.x0) / scale })}
      onPointerCancel={() => setDrag(null)}
      onLostPointerCapture={() => setDrag(null)}
      onPointerUp={() => {
        if (!drag) return;
        setDrag(null);
        // A press without a drag is a click, not a trim.
        if (Math.abs(drag.dt * scale) < 2) return;
        props.onTrim(was + drag.dt);
      }}
    >
      {drag && <span className="tl-seg-delta">{`${dt >= 0 ? "+" : "−"}${Math.abs(dt).toFixed(2)} s`}</span>}
    </div>
  );
}

/** One take of a retake, each word of it stretched into the comp's column for that word. */
function TakeRow(props: {
  folder: TakeFolder;
  lane: TakeLane;
  envelope: Uint8Array | null;
  start: number;
  width: number;
  scale: number;
  onTake: (a: number, b: number) => void;
  onTakeAll: () => void;
  colAt: (clientX: number, el: HTMLElement) => number | null;
}) {
  const { folder, lane, envelope, start, width, scale } = props;
  const hue = passHue(lane.number);
  const ref = useCanvas(
    (ctx, w, h) => {
      ctx.fillStyle = "#24262a";
      ctx.fillRect(0, 0, w, h);
      folder.columns.forEach((c, i) => {
        const read = lane.reads[i];
        if (!c || !read) return;
        const x0 = (c[0] - start) * scale;
        const x1 = (c[1] - start) * scale;
        const owned = folder.owner[i] === lane.member;
        const misread = lane.misread.includes(folder.from + i);
        ctx.fillStyle = owned ? "rgba(255,255,255,0.10)" : "rgba(255,255,255,0.03)";
        ctx.fillRect(x0, 0, x1 - x0, h);
        if (misread) {
          ctx.fillStyle = "rgba(217,138,18,0.35)";
          ctx.fillRect(x0, h - 4, x1 - x0, 4);
        }
        if (!envelope) return;
        ctx.fillStyle = owned ? hue : "#5b6068";
        const cols = Math.max(1, Math.floor(x1 - x0));
        const per = (read[1] - read[0]) / cols;
        for (let k = 0; k < cols; k++) {
          const s = read[0] + k * per;
          const p = (peakIn(envelope, s, s + per) / 255) * (h / 2 - 2);
          ctx.fillRect(x0 + k, h / 2 - p, 1, Math.max(1, p * 2));
        }
        ctx.fillStyle = "rgba(0,0,0,0.5)";
        ctx.fillRect(x1 - 1, 0, 1, h);
      });
    },
    width,
    TAKE_HEIGHT - 2,
    [envelope, folder, lane, start, scale],
  );
  const press = useRef<number | null>(null);
  return (
    <div className="tl-take">
      <canvas
        ref={ref}
        style={{ width, height: TAKE_HEIGHT - 2 }}
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          press.current = props.colAt(e.clientX, e.currentTarget);
        }}
        onPointerUp={(e) => {
          const a = press.current;
          press.current = null;
          const b = props.colAt(e.clientX, e.currentTarget) ?? a;
          if (a !== null && b !== null) props.onTake(a, b);
        }}
      />
      <button className="tl-take-name" style={{ color: hue }} onClick={props.onTakeAll} title="Use this take for all the words it read">
        Take {lane.number}
        {lane.truncated ? " (stops)" : ""}
      </button>
    </div>
  );
}
