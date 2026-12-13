/**
 * The timeline under the script: the whole chapter as an overview strip, a
 * ruler, the chapter's waveform at any zoom, and under it, wherever a passage
 * was read more than once, every take of it lined up with where the comp puts
 * it in the edit.
 *
 * Zoom and scroll are the timeline's own: they change nothing the model
 * cares about. ⌘-scroll or a pinch zooms around the pointer, scrolling moves
 * along, a click puts the cursor down, a drag selects. In a take, a click or
 * a drag takes those words from it. The edges of the takes in the comp, and
 * the changeovers between them, are dragged in time, and the edit follows
 * the drag as it happens: the model works out each step of it on a copy
 * (`preview`), and the timeline draws that until the drag is let go and the
 * edit it made arrives, so nothing moves when the pointer is released.
 */

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from "react";
import { shell, type EditorView, type Input, type Placed, type Preview, type TakeFolder, type TakeLane, type Waveform } from "./ipc";
import type { Send } from "./App";
import { classColor, formatTime, passHue } from "./format";
import {
  type Axis,
  type LaneSpan,
  LANE_PAD,
  axisOf,
  changeovers,
  laneSourceAt,
  laneSpans,
  laneWordAt,
  tickStep,
  wordPositions,
} from "./geometry";
import { currentPlayhead, onPlayhead, playheadOn, usePlayhead, useStable } from "./live";
import { type Wave, fillWave } from "./waveform";

/** The closest zoom, in pixels per second: a word is then a hand wide. */
const MAX_ZOOM = 600;
const LANE_HEIGHT = 96;
/** A take lane's height, which the person sets by dragging, and its limits. */
const TAKE_HEIGHT = 40;
const MIN_TAKE_HEIGHT = 20;
const MAX_TAKE_HEIGHT = 200;
const TAKE_HEIGHT_KEY = "script-reader.take-height";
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
  if (folder.status === "rejected") return null;
  if (folder.segments.length > 0) {
    return [Math.min(...folder.segments.map((s) => s.at)), Math.max(...folder.segments.map((s) => s.until))];
  }
  const cols = folder.columns.filter((c): c is [number, number] => c !== null);
  return cols.length === 0 ? null : [cols[0]![0], cols[cols.length - 1]![1]];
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
  envelope: Wave | null;
  waveform: Waveform;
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

/**
 * A comp edge being dragged: the retake, the edit as it was when the drag
 * began, the edge that stays put on screen (the far side of the segment from
 * the edge dragged, so the take being trimmed holds still and the rest of the
 * edit makes room), and the latest preview. `done` once let go, until the
 * edit it made arrives.
 */
interface Drag {
  id: number;
  group: number;
  base: Placed[];
  /** The segment that holds still, and which of its edges. */
  segment: number;
  edge: "at" | "until";
  /** Where that edge was in the edit when the drag began. */
  was: number;
  preview: Preview | null;
  done: boolean;
}

/**
 * What a folder needs to drag its edges: begun (with the segment that holds
 * still on screen, and which of its edges), moved, let go (with what to
 * make, or nothing).
 */
export interface CompDrag {
  /** False when it cannot start yet: the last drag's edit has not arrived. */
  start(group: number, segment: number, edge: "at" | "until", was: number): boolean;
  move(input: Input): void;
  end(input: Input | null): void;
}

/** Where the segment a drag holds still has its edge in a folder, if it has it. */
function anchorIn(folder: TakeFolder | undefined, d: Drag): number | null {
  const seg = folder?.segments[d.segment];
  return seg ? seg[d.edge] : null;
}

/** The take lanes' height, kept between launches: how the person likes to see them, not part of any chapter. */
function useTakeHeight(): [number, (h: number) => void, () => void] {
  const [height, setHeight] = useState(() => {
    const saved = Number(localStorage.getItem(TAKE_HEIGHT_KEY));
    return Number.isFinite(saved) && saved >= MIN_TAKE_HEIGHT ? Math.min(MAX_TAKE_HEIGHT, saved) : TAKE_HEIGHT;
  });
  const set = useCallback((h: number) => setHeight(Math.round(Math.min(MAX_TAKE_HEIGHT, Math.max(MIN_TAKE_HEIGHT, h)))), []);
  const save = useCallback(() => setHeight((h) => (localStorage.setItem(TAKE_HEIGHT_KEY, String(h)), h)), []);
  return [height, set, save];
}

export function Timeline(props: Props) {
  const { editor, axis, envelope, waveform, cursor, selection, reveal, onCursor, onSelect, send } = props;
  const box = useRef<HTMLDivElement>(null);
  const width = useWidth(box);
  const duration = Math.max(axis.duration, 0.1);
  const fit = width / duration;
  const [zoom, setZoom] = useState<number | null>(null);
  const [left, setLeft] = useState(0);
  const scale = Math.min(MAX_ZOOM, Math.max(fit, zoom ?? fit));
  const span = width / scale;
  const l = Math.min(Math.max(0, left), Math.max(0, duration - span));
  const [takeHeight, setTakeHeight, saveTakeHeight] = useTakeHeight();

  // ---- a comp edge being dragged ----
  const [drag, setDrag] = useState<Drag | null>(null);
  const dragRef = useRef(drag);
  dragRef.current = drag;
  const editorMap = useRef(editor.map);
  editorMap.current = editor.map;
  const scaleRef = useRef(scale);
  scaleRef.current = scale;
  // One preview asked for at a time, and only the latest move: the pointer
  // moves faster than the model answers on a long chapter.
  const queue = useRef<{ busy: boolean; next: { input: Input; id: number } | null }>({ busy: false, next: null });
  const ask = useCallback(() => {
    const q = queue.current;
    const next = q.next;
    q.next = null;
    if (!next) {
      q.busy = false;
      return;
    }
    q.busy = true;
    shell
      .preview(next.input)
      .then((preview) => {
        // Not for a drag let go since, nor for the next one.
        if (preview) setDrag((d) => (d && !d.done && d.id === next.id ? { ...d, preview } : d));
      })
      .catch((error: unknown) => console.error(error))
      .finally(ask);
  }, []);
  const drags = useRef(0);
  const compDrag = useMemo<CompDrag>(
    () => ({
      start: (group, segment, edge, was) => {
        // Until the last drag's edit arrives, the timeline is still drawn
        // from its preview, and a new drag would measure from that.
        if (dragRef.current?.done) return false;
        setDrag({ id: ++drags.current, group, base: editorMap.current, segment, edge, was, preview: null, done: false });
        return true;
      },
      move: (input) => {
        const d = dragRef.current;
        if (!d) return;
        // Fitted to the window, the zoom would change with the edit's
        // length, and everything would move when it is let go.
        setZoom((z) => z ?? scaleRef.current);
        queue.current.next = { input, id: d.id };
        if (!queue.current.busy) ask();
      },
      end: (input) => {
        queue.current.next = null;
        const d = dragRef.current;
        if (!input || !d) {
          setDrag(null);
          if (input) send(input);
          return;
        }
        send(input);
        // Nothing in the edit moves: put the drag down now, rather than
        // wait for an edit that looks the same.
        if (d.preview && JSON.stringify(d.preview.map) === JSON.stringify(d.base)) setDrag(null);
        else setDrag({ ...d, done: true });
      },
    }),
    [ask, send],
  );
  // The edit the drag made has arrived: draw it, scrolled so the anchor is
  // where the preview had it, in the same frame.
  useLayoutEffect(() => {
    const d = dragRef.current;
    if (!d?.done || editor.map === d.base) return;
    const now = anchorIn(editor.takes.find((f) => f.group === d.group), d);
    if (now !== null) setLeft(l + now - d.was);
    setDrag(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editor.map]);
  // Should the edit never arrive (the model turned it down), stop drawing
  // the preview rather than hold it forever.
  useEffect(() => {
    if (!drag?.done) return;
    const timer = setTimeout(() => setDrag(null), 1000);
    return () => clearTimeout(timer);
  }, [drag?.done]);

  // What is drawn: the edit, or while dragging the preview of it, scrolled
  // so the anchor holds still.
  const preview = drag?.preview ?? null;
  const shown = useMemo(
    () =>
      preview
        ? axisOf({ hear: editor.hear, map: preview.map, duration: editor.duration, editDuration: preview.editDuration })
        : axis,
    [preview, axis, editor.hear, editor.duration],
  );
  const shift = (() => {
    const now = drag && preview ? anchorIn(preview.folder, drag) : null;
    return drag && now !== null ? now - drag.was : 0;
  })();
  const lv = l + shift;
  const shownPositions = useMemo(
    () => (preview ? wordPositions(editor.words, shown) : props.positions),
    [preview, editor.words, shown, props.positions],
  );
  const takes = useMemo(
    () => (preview && drag ? editor.takes.map((f) => (f.group === drag.group ? preview.folder : f)) : editor.takes),
    [preview, drag?.group, editor.takes],
  );
  const x = (t: number) => (t - lv) * scale;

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
        .map((i) => ({ issue: i, a: shown.toAxis(i.start), b: shown.toAxis(i.end) }))
        .filter((m): m is { issue: (typeof issues)[number]; a: number; b: number } => m.a !== null && m.b !== null),
    [issues, shown],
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
          waveform={waveform}
          width={width}
          from={l}
          to={l + span}
          onJump={jump}
        />
        <Ruler width={width} l={lv} scale={scale} positions={shownPositions} words={raw} />
        <Lane
          editor={editor}
          axis={shown}
          envelope={envelope}
          waveform={waveform}
          width={width}
          l={lv}
          scale={scale}
          cursor={cursor}
          selection={selection}
          marks={marks}
          onCursor={onCursor}
          onSelect={onSelect}
          send={send}
        />
        {axis.edit && (
          <Takes
            takes={takes}
            selected={editor.selected}
            envelope={envelope}
            waveform={waveform}
            width={width}
            l={lv}
            scale={scale}
            takeHeight={takeHeight}
            onTakeHeight={setTakeHeight}
            onTakeHeightDone={saveTakeHeight}
            drag={compDrag}
            dragging={drag?.group ?? null}
            onFocus={focus}
            send={send}
          />
        )}
        <Playhead axis={shown} at={(t) => (t >= lv && t <= lv + span ? x(t) : null)} />
      </div>
    </div>
  );
}

/** The whole chapter at a glance, with the part in view boxed. */
const Overview = memo(function Overview(props: {
  issues: EditorView["issues"];
  axis: Axis;
  envelope: Wave | null;
  waveform: Waveform;
  width: number;
  from: number;
  to: number;
  onJump: (t: number) => void;
}) {
  const { issues, axis, envelope, waveform, width, from, to, onJump } = props;
  const height = 22;
  const duration = Math.max(axis.duration, 0.1);
  const ref = useCanvas(
    (ctx, w, h) => {
      ctx.fillStyle = "#1a1c1f";
      ctx.fillRect(0, 0, w, h);
      if (envelope) {
        ctx.fillStyle = "#5d7799";
        fillWave(ctx, 0, w, h / 2, h / 2 - 1, (px, pw) => envelope.peakOnAxis(axis, (px / w) * duration, ((px + pw) / w) * duration), waveform);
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
    [envelope, waveform, axis, issues, duration],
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
  envelope: Wave | null;
  waveform: Waveform;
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
  const { editor, axis, envelope, waveform, width, l, scale, cursor, selection, marks, onCursor, onSelect, send } = props;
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
      const end = Math.min(w, x(axis.duration));
      const peak = (px: number, pw: number) => envelope.peakOnAxis(axis, l + px / scale, l + (px + pw) / scale);
      ctx.fillStyle = "#8ab4f0";
      fillWave(ctx, 0, end, h / 2, h / 2 - 3, peak, waveform);
      // What the edit leaves out, drawn again in its own colour.
      if (!axis.edit) {
        ctx.fillStyle = "#6b5555";
        for (const [a, b] of editor.removed) {
          const [x0, x1] = [Math.max(0, x(a)), Math.min(end, x(b))];
          if (x1 > x0) fillWave(ctx, x0, x1, h / 2, h / 2 - 3, peak, waveform);
        }
      }
    },
    width,
    LANE_HEIGHT,
    [envelope, waveform, axis, l, scale, editor.removed, editor.cuts],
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
  takes: TakeFolder[];
  selected: string | null;
  envelope: Wave | null;
  waveform: Waveform;
  width: number;
  l: number;
  scale: number;
  takeHeight: number;
  onTakeHeight: (h: number) => void;
  onTakeHeightDone: () => void;
  drag: CompDrag;
  /** The retake an edge of which is being dragged, which stays open however narrow it gets. */
  dragging: number | null;
  onFocus: (a: number, b: number) => void;
  send: Send;
}) {
  const { takes, width, l, scale, takeHeight, send } = props;
  const r = l + width / scale;
  const visible = takes.filter((f) => {
    const s = folderSpan(f);
    return s ? s[1] + LANE_PAD >= l && s[0] - LANE_PAD <= r : f.at >= l && f.at <= r;
  });
  const open = (f: TakeFolder) => {
    const s = folderSpan(f);
    return s !== null && (f.group === props.dragging || (s[1] - s[0]) * scale >= MIN_FOLDER_PX);
  };
  const rows = Math.max(0, ...visible.filter(open).map((f) => f.lanes.length));
  const resize = useRef<{ y: number; h: number } | null>(null);
  return (
    <>
      <div className="tl-takes" style={{ height: rows > 0 ? FOLDER_HEAD + rows * takeHeight + 4 : 20 }}>
        {visible.map((f) => {
          const s = folderSpan(f);
          if (s && !open(f)) {
            return (
              <button
                key={f.id}
                className={`tl-compact ${f.status} ${props.selected === f.id ? "sel" : ""}`}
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
              onClick={() => send({ kind: "setGroupStatus", group: f.group, status: "rejected" })}
            >
              all {f.lanes.length} takes kept · comp them
            </button>
          ) : (
            <Folder
              key={f.id}
              folder={f}
              selected={props.selected === f.id}
              envelope={props.envelope}
              waveform={props.waveform}
              l={l}
              scale={scale}
              takeHeight={takeHeight}
              drag={props.drag}
              send={send}
            />
          );
        })}
      </div>
      {rows > 0 && (
        <div
          className="tl-takes-resize"
          title="Drag to make the takes taller or shorter"
          onPointerDown={(e) => {
            e.currentTarget.setPointerCapture(e.pointerId);
            resize.current = { y: e.clientY, h: takeHeight };
          }}
          onPointerMove={(e) => {
            const r = resize.current;
            if (r) props.onTakeHeight(r.h + (e.clientY - r.y) / rows);
          }}
          onPointerUp={() => {
            resize.current = null;
            props.onTakeHeightDone();
          }}
          onLostPointerCapture={() => (resize.current = null)}
        />
      )}
    </>
  );
});

/**
 * One retake: its takes, each in its own lane at its own pace (see
 * `laneSpans`), under a head row with a handle at each changeover. Each take
 * in the comp has a handle at either edge in its own lane.
 */
function Folder(props: {
  folder: TakeFolder;
  selected: boolean;
  envelope: Wave | null;
  waveform: Waveform;
  l: number;
  scale: number;
  takeHeight: number;
  drag: CompDrag;
  send: Send;
}) {
  const { folder, l, scale, takeHeight, drag, send } = props;
  const [compAt, compUntil] = folderSpan(folder)!;
  const start = compAt - LANE_PAD;
  const left = (start - l) * scale;
  const width = Math.max(8, (compUntil + LANE_PAD - start) * scale);
  const spans = useMemo(() => laneSpans(folder), [folder]);
  const px = (t: number) => (t - start) * scale;
  const segs = folder.segments;

  return (
    <div className={`tl-folder ${folder.status} ${props.selected ? "sel" : ""}`} style={{ left, width }}>
      <div className="tl-folder-head" onPointerDown={() => send({ kind: "selectIssue", id: folder.id })}>
        <span style={{ left: Math.max(-left, px(compAt)) }}>
          Retake · {folder.lanes.length} takes{folder.status === "applied" ? " · ✓" : ""}
        </span>
      </div>
      {folder.lanes.map((lane, m) => (
        <TakeRow
          key={lane.member}
          folder={folder}
          lane={lane}
          spans={spans[m]!}
          envelope={props.envelope}
          waveform={props.waveform}
          start={start}
          width={width}
          height={takeHeight}
          nameAt={Math.max(0, -left)}
          scale={scale}
          onSelect={() => send({ kind: "selectIssue", id: folder.id })}
          onTake={(a, b) =>
            send({ kind: "take", group: folder.group, member: lane.member, from: folder.from + Math.min(a, b), to: folder.from + Math.max(a, b) })
          }
          onTakeAll={() => send({ kind: "takeAll", group: folder.group, member: lane.member })}
        />
      ))}
      {changeovers(folder).map((k) => (
        <div key={`line:${k}`} className="tl-changeover-line" style={{ left: px(segs[k]!.until), height: FOLDER_HEAD + folder.lanes.length * takeHeight }} />
      ))}
      {changeovers(folder).map((k) => (
        <Handle
          key={`over:${k}`}
          className="tl-changeover"
          style={{ left: px(segs[k]!.until), height: FOLDER_HEAD }}
          title="Drag to change over between the takes earlier or later"
          scale={scale}
          moved={segs[k]!.until}
          onStart={() => {
            const a = segs[k]!;
            if (!drag.start(folder.group, k, "at", a.at)) return null;
            return (dt) => ({ kind: "slide", group: folder.group, member: a.member, from: a.from, to: a.to, by: dt });
          }}
          drag={drag}
        />
      ))}
      {segs.flatMap((seg, k) =>
        (["start", "end"] as const).map((side) => {
          const row = folder.lanes.findIndex((lane) => lane.member === seg.member);
          if (row < 0) return null;
          const trimmed = side === "start" ? seg.trimmedStart : seg.trimmedEnd;
          const at = side === "start" ? seg.at : seg.until;
          return (
            <Handle
              key={`${k}:${side}`}
              className={`tl-seg-edge ${side} ${trimmed ? "trimmed" : ""}`}
              style={{ left: px(at), top: FOLDER_HEAD + row * takeHeight, height: takeHeight - 2 }}
              title={side === "start" ? "Drag to start this take earlier or later" : "Drag to end this take earlier or later"}
              scale={scale}
              moved={at}
              onStart={() => {
                const was = side === "start" ? seg.start : seg.end;
                const still = side === "start" ? "until" : "at";
                if (!drag.start(folder.group, k, still, seg[still])) return null;
                return (dt) => ({ kind: "trim", group: folder.group, member: seg.member, from: seg.from, to: seg.to, side, at: was + dt });
              }}
              drag={drag}
            />
          );
        }),
      )}
    </div>
  );
}

/**
 * Something dragged in time: a pixel is a pixel's worth of audio, so the
 * edge stays under the pointer. `onStart` says what the drag makes for a
 * move of so many seconds; `moved` is where the edge is drawn now, which
 * the label of how far it has gone is measured from.
 */
function Handle(props: {
  className: string;
  style: React.CSSProperties;
  title: string;
  scale: number;
  moved: number;
  /** What a move of so many seconds makes, or null if the drag cannot start. */
  onStart: () => ((dt: number) => Input) | null;
  drag: CompDrag;
}) {
  const { scale, drag } = props;
  const [held, setHeld] = useState<{ x0: number; from: number; make: (dt: number) => Input; dt: number } | null>(null);
  // Whether a drag is on, as of this event rather than the last render:
  // letting go also loses the pointer capture, and the drag ends once.
  const live = useRef(false);
  const finish = (make: Input | null) => {
    if (!live.current) return;
    live.current = false;
    setHeld(null);
    drag.end(make);
  };
  // Gone mid-drag (its retake was closed, say): the drag ends, unmade.
  const end = useRef(drag.end);
  end.current = drag.end;
  useEffect(
    () => () => {
      if (live.current) end.current(null);
    },
    [],
  );
  const shown = held ? props.moved - held.from : 0;
  return (
    <div
      className={`${props.className} ${held ? "drag" : ""}`}
      style={props.style}
      title={held ? undefined : props.title}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.stopPropagation();
        const make = props.onStart();
        if (!make) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        live.current = true;
        setHeld({ x0: e.clientX, from: props.moved, make, dt: 0 });
      }}
      onPointerMove={(e) => {
        if (!held) return;
        const dt = (e.clientX - held.x0) / scale;
        setHeld({ ...held, dt });
        drag.move(held.make(dt));
      }}
      onPointerUp={() => {
        if (!held) return;
        // A press without a drag is a click, not an edit.
        finish(Math.abs(held.dt * scale) < 2 ? null : held.make(held.dt));
      }}
      onPointerCancel={() => finish(null)}
      onLostPointerCapture={() => finish(null)}
    >
      {held && Math.abs(shown) > 1e-4 && <span className="tl-seg-delta">{`${shown >= 0 ? "+" : "−"}${Math.abs(shown).toFixed(2)} s`}</span>}
    </div>
  );
}

/** One take of a retake, drawn at its own pace wherever `spans` put it. */
function TakeRow(props: {
  folder: TakeFolder;
  lane: TakeLane;
  spans: LaneSpan[];
  envelope: Wave | null;
  waveform: Waveform;
  start: number;
  width: number;
  height: number;
  scale: number;
  /** Where the take's name goes, so it stays in view when the folder starts off screen. */
  nameAt: number;
  onSelect: () => void;
  onTake: (a: number, b: number) => void;
  onTakeAll: () => void;
}) {
  const { folder, lane, spans, envelope, waveform, start, width, height, scale } = props;
  const hue = passHue(lane.number);
  const h = height - 2;
  const ref = useCanvas(
    (ctx, w, hh) => {
      ctx.fillStyle = "#24262a";
      ctx.fillRect(0, 0, w, hh);
      for (const span of spans) {
        const x0 = Math.max(0, (span.at - start) * scale);
        const x1 = Math.min(w, (span.until - start) * scale);
        if (x1 <= x0) continue;
        if (span.owned) {
          ctx.fillStyle = "rgba(255,255,255,0.10)";
          ctx.fillRect(x0, 0, x1 - x0, hh);
        }
        // The words this take misread, underlined where they are drawn.
        ctx.fillStyle = "rgba(217,138,18,0.45)";
        for (const w of lane.misread) {
          const r = lane.reads[w - folder.from];
          if (!r) continue;
          const a = Math.max(x0, (span.at + r[0] - span.origin - start) * scale);
          const b = Math.min(x1, (span.at + r[1] - span.origin - start) * scale);
          if (b > a) ctx.fillRect(a, hh - 3, b - a, 3);
        }
        if (envelope) {
          ctx.fillStyle = span.owned ? hue : "#5b6068";
          const sourceAt = (px: number) => span.origin + (start + px / scale - span.at);
          fillWave(ctx, x0, x1, hh / 2, hh / 2 - 2, (px, pw) => envelope.peak(sourceAt(px), sourceAt(px + pw)), waveform);
        }
      }
      // A seam wherever the lane is lined up afresh.
      ctx.fillStyle = "rgba(0,0,0,0.6)";
      for (const span of spans.slice(1)) ctx.fillRect(Math.round((span.at - start) * scale) - 0.5, 0, 1, hh);
    },
    width,
    h,
    [envelope, waveform, folder, lane, spans, start, scale],
  );
  const wordAt = (e: { clientX: number; currentTarget: HTMLElement }) => {
    const t = start + (e.clientX - e.currentTarget.getBoundingClientRect().left) / scale;
    const source = laneSourceAt(spans, t);
    return source === null ? null : laneWordAt(folder, folder.lanes.indexOf(lane), source);
  };
  const press = useRef<number | null>(null);
  return (
    <div className="tl-take" style={{ height }}>
      <canvas
        ref={ref}
        style={{ width, height: h }}
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          props.onSelect();
          press.current = wordAt(e);
        }}
        onPointerUp={(e) => {
          const a = press.current;
          press.current = null;
          const b = wordAt(e) ?? a;
          if (a !== null && b !== null) props.onTake(a, b);
        }}
      />
      <button className="tl-take-name" style={{ color: hue, left: props.nameAt + 2 }} onClick={props.onTakeAll} title="Use this take for all the words it read">
        Take {lane.number}
        {lane.truncated ? " (stops)" : ""}
      </button>
    </div>
  );
}
