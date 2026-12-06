/**
 * Keeping the editor quick on a whole chapter.
 *
 * A chapter is a thousand words or more, each a few spans, beside a
 * waveform, two lists and a lane for every take. Drawing all of that again
 * costs tens of milliseconds, which is fine once per click and is not fine
 * twenty times a second while the playhead moves. So:
 *
 * - The playhead is a small store of its own, read only by the few things
 *   that move with it (the timecode, the line on the timeline, the word being
 *   heard), never by the editor as a whole.
 * - Each view from the shell reuses the parts of the last one that did not
 *   change, so the memoised pieces of the screen see the same arrays and skip
 *   their work.
 * - Handlers passed to memoised pieces are stable (`useStable`), so a new
 *   closure does not undo the memo.
 */

import { useCallback, useLayoutEffect, useRef, useSyncExternalStore } from "react";
import type { Axis } from "./geometry";
import { shell, type View } from "./ipc";

/**
 * Where playback is: a time in the recording, and the seconds into a pause
 * added there (zero outside one, which is nearly always).
 */
export interface Playhead {
  source: number;
  into: number;
}

let playhead: Playhead | null = null;
const listeners = new Set<() => void>();
let subscribed = false;

function subscribe(listener: () => void): () => void {
  if (!subscribed) {
    // One listener on the shell for the life of the window, fanned out here.
    subscribed = true;
    void shell.onPlayhead((p) => {
      playhead = p && { source: p[0], into: p[1] };
      for (const l of listeners) l();
    });
  }
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Where playback is; null when nothing plays. */
export function usePlayhead(): Playhead | null {
  return useSyncExternalStore(subscribe, () => playhead);
}

/** The playhead as it is now, for a handler that needs it once. */
export function currentPlayhead(): Playhead | null {
  return playhead;
}

/**
 * The playhead on the axis shown. An added pause has room only in the edit;
 * on the recording the playhead waits where it was added.
 */
export function playheadOn(axis: Axis, p: Playhead | null): number | null {
  if (!p) return null;
  const t = axis.toAxis(p.source);
  return t === null ? null : t + (axis.edit ? p.into : 0);
}

/** Calls `listener` on every move of the playhead, outside React's render. */
export function onPlayhead(listener: (playhead: Playhead | null) => void): () => void {
  const run = () => listener(playhead);
  return subscribe(run);
}

/**
 * A function whose identity never changes but which always runs the latest
 * `f`, for handing to memoised components.
 */
export function useStable<A extends unknown[], R>(f: (...args: A) => R): (...args: A) => R {
  const latest = useRef(f);
  useLayoutEffect(() => {
    latest.current = f;
  });
  return useCallback((...args: A) => latest.current(...args), []);
}

/**
 * `next`, with every part of `previous.editor` that is the same in value put
 * back in place of its copy, so a memo keyed on it holds. Comparing as JSON
 * costs a millisecond or two on a long chapter, far less than drawing the
 * script again.
 */
export function reuse(previous: View | null, next: View): View {
  const a = previous?.editor;
  const b = next.editor;
  if (!a || !b) return next;
  const editor = { ...b } as Record<string, unknown>;
  const old = a as unknown as Record<string, unknown>;
  let same = Object.keys(old).length === Object.keys(editor).length;
  for (const key of Object.keys(editor)) {
    const value = editor[key];
    if (value !== null && typeof value === "object" && JSON.stringify(value) === JSON.stringify(old[key])) {
      editor[key] = old[key];
    }
    same &&= editor[key] === old[key];
  }
  // An editor that did not change at all is the old one, so a piece of the
  // screen memoised on the whole of it holds too.
  return { ...next, editor: same ? a : (editor as unknown as View["editor"]) };
}
