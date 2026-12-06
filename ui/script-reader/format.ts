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
 * When a chapter was last opened, the way a person says it: "today",
 * "yesterday", a weekday within the week, a date before that. `now` and
 * `opened` are seconds since 1970.
 */
export function formatOpened(opened: number, now: number): string {
  const day = (seconds: number) => {
    const d = new Date(seconds * 1000);
    return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  };
  const days = Math.round((day(now) - day(opened)) / 86_400_000);
  const date = new Date(opened * 1000);
  if (days <= 0) return "today";
  if (days === 1) return "yesterday";
  if (days < 7) return date.toLocaleDateString("en-GB", { weekday: "long" });
  return date.toLocaleDateString("en-GB", { day: "numeric", month: "short", year: "numeric" });
}

/** Which column of a take folder a point falls in, or null between and beside them. */
export function columnAt(columns: ([number, number] | null)[], t: number): number | null {
  for (let i = 0; i < columns.length; i++) {
    const c = columns[i];
    if (c && t >= c[0] && t < c[1]) return i;
  }
  return null;
}

/** A download's size, to two figures: "378 MB", "2.7 GB". */
export function formatBytes(bytes: number): string {
  if (bytes >= 1e9) return `${(bytes / 1e9).toFixed(1)} GB`;
  return `${Math.max(1, Math.round(bytes / 1e6))} MB`;
}
