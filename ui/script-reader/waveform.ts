/**
 * The recording's waveform: its peaks, how loud each is drawn, and drawing
 * it as one smooth shape.
 *
 * The shell sends the peak of every millisecond as a byte on a decibel scale
 * (`wave` in the shell). That is fine enough for the closest zoom, where a
 * pixel is about a millisecond and a half; the ten-millisecond envelope this
 * replaced drew a word there as a row of boxes. In decibels so that a scale
 * which lifts quiet sound has something to lift: as a fraction of the peak,
 * a breath forty decibels down would be a byte or nothing.
 */

import type { Waveform } from "./ipc";
import type { Axis } from "./geometry";

/** Seconds of audio per peak; `WAVE_SEC` in the shell. */
export const WAVE_SEC = 0.001;
/** The level byte 0 stands for; byte 255 is the recording's loudest peak. */
export const FLOOR_DB = -96;
/** The quietest level the decibel scale draws above the centre line. */
const SHOWN_DB = -60;

/**
 * The peaks, with coarser copies of themselves, each the loudest of four of
 * the one below, so the peak of any stretch costs a handful of lookups. A
 * chapter at the widest zoom is a few thousand seconds a few hundred pixels
 * wide, and scanning a million bytes for every redraw would be slow.
 */
export class Wave {
  readonly levels: Uint8Array[];

  constructor(bytes: Uint8Array) {
    const levels = [bytes];
    let last = bytes;
    while (last.length > 1) {
      const next = new Uint8Array(Math.ceil(last.length / 4));
      for (let i = 0; i < next.length; i++) {
        let peak = 0;
        for (let k = i * 4; k < Math.min(last.length, i * 4 + 4); k++) peak = Math.max(peak, last[k]!);
        next[i] = peak;
      }
      levels.push(next);
      last = next;
    }
    this.levels = levels;
  }

  /** The loudest byte in `from..to` seconds of the recording. */
  peak(from: number, to: number): number {
    // Before the recording starts, as a take lane's run-up can be: silence.
    if (to <= 0) return 0;
    const bytes = this.levels[0]!;
    let a = Math.max(0, Math.floor(from / WAVE_SEC));
    let b = Math.min(bytes.length, Math.max(a + 1, Math.ceil(to / WAVE_SEC - 1e-9)));
    let peak = 0;
    // The ragged ends at each level, then the rest from the level above:
    // exact, and a few dozen lookups however long the stretch.
    for (let k = 0; a < b; k++) {
      const level = this.levels[k]!;
      if (k + 1 === this.levels.length || b - a < 8) {
        for (let i = a; i < b; i++) peak = Math.max(peak, level[i]!);
        break;
      }
      while (a % 4 !== 0 && a < b) peak = Math.max(peak, level[a++]!);
      while (b % 4 !== 0 && b > a) peak = Math.max(peak, level[--b]!);
      a /= 4;
      b /= 4;
    }
    return peak;
  }

  /** The loudest byte in `from..to` of the axis, through the edit's map. */
  peakOnAxis(axis: Axis, from: number, to: number): number {
    let peak = 0;
    for (const [a, b] of axis.sources(from, to)) peak = Math.max(peak, this.peak(a, b));
    return peak;
  }
}

/** For each byte, how much of half the lane it fills, on each scale. */
const HEIGHTS: Record<Waveform, Float32Array> = (() => {
  const make = (shape: (amplitude: number, db: number) => number) => {
    const out = new Float32Array(256);
    for (let b = 1; b < 256; b++) {
      const db = FLOOR_DB + (b / 255) * -FLOOR_DB;
      out[b] = Math.min(1, Math.max(0, shape(Math.pow(10, db / 20), db)));
    }
    return out;
  };
  return {
    linear: make((a) => a),
    squareRoot: make((a) => Math.sqrt(a)),
    decibels: make((_, db) => (db - SHOWN_DB) / -SHOWN_DB),
  };
})();

export function heightOf(byte: number, scale: Waveform): number {
  return HEIGHTS[scale][byte] ?? 0;
}

/**
 * Fill the waveform between `x0` and `x1` (CSS pixels) as one shape: its
 * outline through the peak of every device pixel, mirrored about `mid`.
 * Drawn as an outline rather than a bar per pixel, so a zoom closer than the
 * peaks are fine still draws a smooth shape and not steps.
 */
export function fillWave(
  ctx: CanvasRenderingContext2D,
  x0: number,
  x1: number,
  mid: number,
  half: number,
  peakAt: (px: number, width: number) => number,
  scale: Waveform,
) {
  if (x1 <= x0) return;
  const step = 1 / (window.devicePixelRatio || 1);
  const xs: number[] = [];
  const hs: number[] = [];
  for (let x = x0; x < x1; x += step) {
    const w = Math.min(step, x1 - x);
    xs.push(x + w / 2);
    // Never thinner than a hairline, so silence still reads as the line
    // through the middle of the take.
    hs.push(Math.max(step / 2, heightOf(peakAt(x, w), scale) * half));
  }
  ctx.beginPath();
  ctx.moveTo(x0, mid - hs[0]!);
  for (let i = 0; i < xs.length; i++) ctx.lineTo(xs[i]!, mid - hs[i]!);
  ctx.lineTo(x1, mid - hs[hs.length - 1]!);
  ctx.lineTo(x1, mid + hs[hs.length - 1]!);
  for (let i = xs.length - 1; i >= 0; i--) ctx.lineTo(xs[i]!, mid + hs[i]!);
  ctx.lineTo(x0, mid + hs[0]!);
  ctx.closePath();
  ctx.fill();
}
