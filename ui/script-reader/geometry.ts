/**
 * The geometry of the timeline, kept apart from drawing so it is tested
 * without a window.
 *
 * The view's times are times in the recording. The editor shows either the
 * edit (the recording cut and comped, laid end to end) or the recording as it
 * was, and the `Axis` here is the one map between the two that everything
 * drawn goes through.
 */

import type { EditorView, Placed, Segment, TakeFolder, WordView } from "./ipc";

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

/** The stretches of the recording that play over `from..to` of the edit, room tone included. */
export function sources(map: Placed[], from: number, to: number): [number, number][] {
  const out: [number, number][] = [];
  for (let i = Math.max(0, pieceIndex(map, from)); i < map.length; i++) {
    const p = map[i]!;
    if (p.at >= to) break;
    const a = Math.max(from, p.at);
    const b = Math.min(to, p.at + p.end - p.start);
    if (b > a) out.push([p.start + a - p.at, p.start + b - p.at]);
  }
  return out;
}

function pieceAt(map: Placed[], edit: number): Placed | undefined {
  return map[pieceIndex(map, edit)];
}

/** The index of the last piece that starts at or before `edit`, or -1 with no pieces. */
function pieceIndex(map: Placed[], edit: number): number {
  if (map.length === 0) return -1;
  let lo = 0;
  let hi = map.length - 1;
  // The last piece that starts at or before `edit`.
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if ((map[mid]?.at ?? 0) <= edit + 1e-9) lo = mid;
    else hi = mid - 1;
  }
  return lo;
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
  /** The stretches of the recording heard over `from..to` of this axis, room tone included. */
  sources(from: number, to: number): [number, number][];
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
      sources: (from, to) => [[from, to]],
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
    sources: (from, to) => sources(map, from, to),
    joins,
    fills,
  };
}

/**
 * A time in the recording on the axis, or where the axis carries on after
 * it when the edit removed it: where a cursor put on the original lands in
 * the edit. Carries on in the same recording: a take is later on the
 * timeline than the whole chapter, whose end does not carry on in one. The
 * original has no place for a take, so a cursor in one goes to its end.
 */
export function nearestOnAxis(axis: Axis, map: Placed[], source: number, takeStarts: number[]): number {
  const t = axis.toAxis(source);
  if (t !== null) return Math.min(t, axis.duration);
  const until = takeStarts.find((s) => s > source) ?? Infinity;
  let best: Placed | null = null;
  for (const p of map) if (p.start >= source && p.start < until && (!best || p.start < best.start)) best = p;
  return best ? best.at : axis.duration;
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

/**
 * A stretch of the edit where one take of a retake is drawn: `origin` is the
 * moment of the recording drawn at `at`, and the take's audio runs on from
 * there at its own pace. `owned` when the comp plays it there.
 */
export interface LaneSpan {
  at: number;
  until: number;
  origin: number;
  owned: boolean;
}

/** How much of each take is shown before and after its comp, to trim into. */
export const LANE_PAD = 0.5;

/**
 * Where each take of a retake is drawn under the comp, lane by lane.
 *
 * Each take is drawn at its own pace, never stretched, so a pixel is the
 * same length of audio in every take and in the edit above; an edge dragged
 * so many pixels moves that much audio. Under each segment of the comp, the
 * take that plays it is drawn where it plays, and each other take is lined
 * up on its own reading of the first word they share, so the takes can be
 * compared word for word. Before the comp and after it each lane carries on
 * the way it was lined up, so what an edge can reveal is in view.
 */
export function laneSpans(folder: TakeFolder, pad = LANE_PAD): LaneSpan[][] {
  const segs = [...folder.segments].sort((a, b) => a.at - b.at);
  return folder.lanes.map((lane, m) => {
    const out: LaneSpan[] = [];
    segs.forEach((s, k) => {
      const origin = originIn(folder, s, m);
      if (origin === null) return;
      const until = s.until;
      if (k === 0) out.push({ at: s.at - pad, until: s.at, origin: origin - pad, owned: false });
      out.push({ at: s.at, until, origin, owned: s.member === lane.member });
      if (k === segs.length - 1) out.push({ at: until, until: until + pad, origin: origin + (until - s.at), owned: false });
    });
    return out;
  });
}

/** The moment of take `m` drawn where segment `s` starts in the edit, or null if it read none of its words. */
function originIn(folder: TakeFolder, s: Segment, m: number): number | null {
  const lane = folder.lanes[m]!;
  if (lane.member === s.member) return s.start;
  const owner = folder.lanes.find((l) => l.member === s.member);
  for (let w = s.from; w < s.to; w++) {
    const mine = lane.reads[w - folder.from];
    const theirs = owner?.reads[w - folder.from];
    if (mine && theirs) return mine[0] - (theirs[0] - s.start);
  }
  return null;
}

/** The moment of the recording a lane plays at a time of the edit, if the lane is drawn there. */
export function laneSourceAt(spans: LaneSpan[], t: number): number | null {
  // At a changeover, the span that starts there.
  const span = spans.find((x) => t >= x.at && t < x.until) ?? spans.find((x) => t === x.until);
  return span ? span.origin + (t - span.at) : null;
}

/**
 * The word of the folder (counted from its first) a take was reading at a
 * moment of the recording, the pause after it included; null outside them.
 */
export function laneWordAt(folder: TakeFolder, m: number, source: number): number | null {
  const reads = folder.lanes[m]?.reads ?? [];
  const i = reads.findIndex((r) => r !== null && source >= r[0] && source < r[1]);
  return i < 0 ? null : i;
}

/** Changeovers in a comp: segment `k` meets segment `k + 1` with no audio between them. */
export function changeovers(folder: TakeFolder): number[] {
  const segs = folder.segments;
  const out: number[] = [];
  for (let k = 0; k + 1 < segs.length; k++) {
    const [a, b] = [segs[k]!, segs[k + 1]!];
    if (b.from === a.to && b.stretch === a.stretch) out.push(k);
  }
  return out;
}
