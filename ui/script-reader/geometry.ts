/**
 * The geometry of the timeline, kept apart from drawing so it is tested
 * without a window.
 *
 * The view's times are times in the recording. The editor shows either the
 * edit (the recording cut and comped, laid end to end) or the recording as it
 * was, and the `Axis` here is the one map between the two that everything
 * drawn goes through.
 */

import type { EditorView, Placed, WordView } from "./ipc";

/** Seconds of audio per peak in the envelope; `ENVELOPE_SEC` in the model. */
export const ENVELOPE_SEC = 0.01;

/**
 * Where a moment of the recording is in the edit, or null if the edit leaves
 * it out. Room tone in an added pause is not where its stretch of the
 * recording is.
 */
export function toEdit(map: Placed[], source: number): number | null {
  for (const p of map) {
    if (p.fill == null && source >= p.start - 1e-6 && source <= p.end + 1e-6) {
      return p.at + Math.min(Math.max(source - p.start, 0), p.end - p.start);
    }
  }
  // A pause added where the edit took the recording out: its start is the
  // one place that moment still has.
  return map.find((p) => p.fill != null && Math.abs(p.fill - source) < 1e-9)?.at ?? null;
}

/** Where a moment of the edit comes from in the recording: in an added pause, where it was added. */
export function toSource(map: Placed[], edit: number): number {
  const p = pieceAt(map, edit);
  if (!p) return edit;
  return p.fill ?? p.start + Math.min(Math.max(edit - p.at, 0), p.end - p.start);
}

/** Where the sound at a moment of the edit comes from: in an added pause, the room tone. */
export function audioAt(map: Placed[], edit: number): number {
  const p = pieceAt(map, edit);
  return p ? p.start + Math.min(Math.max(edit - p.at, 0), p.end - p.start) : edit;
}

function pieceAt(map: Placed[], edit: number): Placed | undefined {
  if (map.length === 0) return undefined;
  let lo = 0;
  let hi = map.length - 1;
  // The last piece that starts at or before `edit`.
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if ((map[mid]?.at ?? 0) <= edit + 1e-9) lo = mid;
    else hi = mid - 1;
  }
  return map[lo];
}

export interface Axis {
  /** The edit, rather than the recording as it was. */
  edit: boolean;
  duration: number;
  /** A time in the recording on this axis, or null where the edit has no place for it. */
  toAxis(source: number): number | null;
  toSource(t: number): number;
  /** Where the sound at a time on this axis comes from in the recording. */
  audioAt(t: number): number;
  /** Where the edit joins two pieces, on this axis. */
  joins: number[];
  /** The pauses the person added, on this axis. */
  fills: [number, number][];
}

export function axisOf(editor: Pick<EditorView, "hear" | "map" | "duration" | "editDuration">): Axis {
  if (editor.hear === "original") {
    return {
      edit: false,
      duration: editor.duration,
      toAxis: (s) => s,
      toSource: (t) => t,
      audioAt: (t) => t,
      joins: [],
      fills: [],
    };
  }
  const map = editor.map;
  // An added pause loops its tone, and the loops are not joins anyone made.
  const joins: number[] = [];
  const fills: [number, number][] = [];
  map.forEach((p, i) => {
    const before = map[i - 1];
    const sameFill = p.fill != null && before?.fill === p.fill;
    if (before && !sameFill) joins.push(p.at);
    if (p.fill == null) return;
    const end = p.at + p.end - p.start;
    const last = fills[fills.length - 1];
    if (sameFill && last) last[1] = end;
    else fills.push([p.at, end]);
  });
  return {
    edit: true,
    duration: editor.editDuration,
    toAxis: (s) => toEdit(map, s),
    toSource: (t) => toSource(map, t),
    audioAt: (t) => audioAt(map, t),
    joins,
    fills,
  };
}

/**
 * A time in the recording on the axis, or where the axis carries on after
 * it when the edit removed it: where a cursor put on the original lands in
 * the edit.
 */
export function nearestOnAxis(axis: Axis, map: Placed[], source: number): number {
  const t = axis.toAxis(source);
  if (t !== null) return t;
  let best: Placed | null = null;
  for (const p of map) if (p.start >= source && (!best || p.start < best.start)) best = p;
  return best ? best.at : axis.duration;
}

/** The loudest peak, 0 to 255, in `from..to` of the recording. */
export function peakIn(envelope: Uint8Array, from: number, to: number): number {
  const a = Math.max(0, Math.floor(from / ENVELOPE_SEC));
  const b = Math.min(envelope.length, Math.max(a + 1, Math.ceil(to / ENVELOPE_SEC)));
  let peak = 0;
  for (let i = a; i < b; i++) peak = Math.max(peak, envelope[i] ?? 0);
  return peak;
}

/**
 * The loudest peak in `from..to` of the axis. A stretch of the edit can come
 * from several places in the recording, so it is sampled through the map at
 * the envelope's own resolution rather than mapped as one range.
 */
export function peakOnAxis(envelope: Uint8Array, axis: Axis, from: number, to: number): number {
  if (!axis.edit) return peakIn(envelope, from, to);
  const n = Math.max(1, Math.ceil((to - from) / ENVELOPE_SEC));
  const step = (to - from) / n;
  let peak = 0;
  for (let k = 0; k < n; k++) {
    const s = axis.audioAt(from + (k + 0.5) * step);
    peak = Math.max(peak, envelope[Math.floor(s / ENVELOPE_SEC)] ?? 0);
  }
  return peak;
}

/** Each word's kept reading on the axis, or null where it has none there. */
export function wordPositions(words: WordView[], axis: Axis): ([number, number] | null)[] {
  return words.map((w) => {
    // A word the edit cuts has no place in the edit, though the edges of
    // its reading may land on the pieces either side.
    if (!w.span || (axis.edit && w.state === "cut")) return null;
    const a = axis.toAxis(w.span[0]);
    const b = axis.toAxis(w.span[1]);
    return a === null || b === null ? null : [a, Math.max(a, b)];
  });
}

/**
 * The word a time on the axis falls in or after: the one the cursor is at.
 * The word that starts last at or before the time, not the last in script
 * order: on the original recording a comp can take later words from an
 * earlier take, so script order is not time order there.
 */
export function wordAt(positions: ([number, number] | null)[], t: number): number | null {
  let found: number | null = null;
  let start = -Infinity;
  for (let i = 0; i < positions.length; i++) {
    const p = positions[i];
    if (!p || p[0] > t + 1e-6 || p[0] < start) continue;
    found = i;
    start = p[0];
  }
  return found;
}

/**
 * The stretch of the axis words `a..=b` cover: from the first one's start to
 * where the next word after them starts, so cutting them takes the pause
 * after them too and leaves the one before.
 */
export function wordsRange(positions: ([number, number] | null)[], a: number, b: number): [number, number] | null {
  const [lo, hi] = a <= b ? [a, b] : [b, a];
  let from: number | null = null;
  let last: number | null = null;
  for (let i = lo; i <= hi; i++) {
    const p = positions[i];
    if (!p) continue;
    from ??= p[0];
    last = p[1];
  }
  if (from === null || last === null) return null;
  for (let i = hi + 1; i < positions.length; i++) {
    const p = positions[i];
    if (p) return p[0] > last && p[0] - last < 2 ? [from, p[0]] : [from, last];
  }
  return [from, last];
}

/** A tick spacing that leaves labels at least `minPx` apart. */
export function tickStep(pxPerSec: number, minPx = 70): number {
  const steps = [0.1, 0.2, 0.5, 1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 1800];
  return steps.find((s) => s * pxPerSec >= minPx) ?? 3600;
}
