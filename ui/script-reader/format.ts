/** Text, colour and geometry helpers for the window. Pure, so they are tested without one. */

import type { Class } from "./ipc";

export function basename(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

export function pluralize(count: number, singular: string, plural = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

/** "0:07.4", "12:03.0", "1:02:03": tenths while a chapter is short enough to want them. */
export function formatTime(seconds: number): string {
  // Round to what is shown first, so 59.96 reads "1:00.0" and not "0:60.0".
  const s = Math.round(Math.max(0, seconds) * 10) / 10;
  const hours = Math.floor(s / 3600);
  const minutes = Math.floor((s % 3600) / 60);
  if (hours > 0) {
    const secs = Math.floor(s % 60);
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(secs).padStart(2, "0")}`;
  }
  const secs = (s % 60).toFixed(1).padStart(4, "0");
  return `${minutes}:${secs}`;
}

/** "4.2 s", "2 min 05 s". */
export function formatDuration(seconds: number): string {
  if (seconds < 60) return `${seconds.toFixed(1)} s`;
  const minutes = Math.floor(seconds / 60);
  return `${minutes} min ${String(Math.round(seconds % 60)).padStart(2, "0")} s`;
}

/**
 * One colour per pass, by its number in the recording rather than its place in
 * a group, so pass 3 is the same colour on every card it appears on.
 */
const PASS_HUES = ["#4a7fd0", "#d98b2b", "#8a5cc2", "#2a9d8f", "#c9506a", "#6f8f2f", "#b07a3c", "#3f6f8f", "#9a4f9a"];

export function passHue(number: number): string {
  return PASS_HUES[(Math.max(1, number) - 1) % PASS_HUES.length] ?? "#4a7fd0";
}

/** The colour of each kind of problem, on the script, the timeline and the list. */
export function classColor(kind: Class | "retake" | null): string {
  switch (kind) {
    case "misreading":
      return "#d98a12";
    case "minor":
      return "#8d8d8d";
    case "disfluency":
    case "falseStart":
      return "#c2413a";
    case "aside":
      return "#b2453c";
    case "skip":
      return "#6b6b6b";
    case "uncertain":
      return "#a8a8a8";
    case "retake":
      return "#b98ede";
    default:
      return "#7a6bbd";
  }
}

/**
 * Which card-local word a point across a lane falls on, given the column
 * edges in percent. Points outside the card clamp to its first or last word.
 */
export function wordAt(edges: number[], percent: number): number {
  const words = edges.length - 1;
  if (words <= 0) return 0;
  for (let i = 0; i < words; i++) {
    const right = edges[i + 1] ?? 100;
    if (percent < right) return i;
  }
  return words - 1;
}

/** `left: a%; width: b%` for card-local words `from..to`. */
export function span(edges: number[], from: number, to: number): { left: string; width: string } {
  const a = edges[from] ?? 0;
  const b = edges[to] ?? 100;
  return { left: `${a}%`, width: `${Math.max(0, b - a)}%` };
}
