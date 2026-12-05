/**
 * The Script Reader window: the title strip, the toolbar, and one of three
 * screens (setup, the script editor, the retake comper).
 *
 * Like the leveller window it holds no state of its own beyond the latest
 * `View` and what is local to a gesture in progress. Every decision is an
 * `Input` sent to the shell, and whatever comes back is drawn; progress, the
 * end of playback and the playhead arrive as events.
 */

import { useCallback, useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { shell, type Input, type View } from "./ipc";
import { Setup } from "./Setup";
import { Editor } from "./Editor";
import { Retakes } from "./Retakes";

export type Send = (input: Input) => void;

/** The latest view, and a way to send an input and draw its reply. */
function useShell(): [View | null, Send, (script: boolean) => void] {
  const [view, setView] = useState<View | null>(null);
  // Replies and events can arrive in either order. Each carries the whole
  // view and the model's revision, so the newest is drawn and an older one
  // that turns up late is dropped.
  const show = useCallback((next: View) => {
    setView((current) => (current && current.revision > next.revision ? current : next));
  }, []);
  const apply = useCallback(
    (promise: Promise<View>) => {
      promise.then(show).catch((error: unknown) => console.error(error));
    },
    [show],
  );

  useEffect(() => {
    const unlisten = shell.onView(show);
    apply(shell.view());
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [apply, show]);

  const send = useCallback((input: Input) => apply(shell.send(input)), [apply]);
  const choose = useCallback((script: boolean) => apply(shell.chooseFile(script)), [apply]);
  return [view, send, choose];
}

/** Where playback is, in seconds of the recording; null when nothing plays. */
export function usePlayhead(): number | null {
  const [at, setAt] = useState<number | null>(null);
  useEffect(() => {
    const unlisten = shell.onPlayhead(setAt);
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);
  return at;
}

export function App() {
  const [view, send, choose] = useShell();

  useEffect(() => {
    document.body.classList.toggle("inactive", view ? !view.windowActive : false);
  }, [view?.windowActive]);

  return (
    <div className={`window ${view?.dragOver ? "drag-over" : ""}`}>
      <TitleBar name={view?.recordingName ?? null} />
      {view && (
        <>
          {view.screen === "setup" && <Setup view={view} send={send} choose={choose} />}
          {view.screen === "editor" && view.editor && <Editor view={view} editor={view.editor} send={send} choose={choose} />}
          {view.screen === "retakes" && view.retakes && <Retakes view={view} retakes={view.retakes} send={send} />}
          <Notice text={view.notice} send={send} />
        </>
      )}
    </div>
  );
}

function TitleBar({ name }: { name: string | null }) {
  const window = getCurrentWindow();
  return (
    <div className="titlebar" data-tauri-drag-region>
      <div className="lights">
        <button className="light red" aria-label="Close" onClick={() => void window.close()} />
        <button className="light yellow" aria-label="Minimise" onClick={() => void window.minimize()} />
        <button className="light green" aria-label="Zoom" onClick={() => void window.toggleMaximize()} />
      </div>
      <span className="title" data-tauri-drag-region>
        Script Reader{name ? ` — ${name}` : ""}
      </span>
    </div>
  );
}

/**
 * The model's one-line notices ("pass 4 did not read those words"). They
 * fade on their own: they explain why a gesture did nothing, and by the time
 * the next one starts they are stale.
 */
function Notice({ text, send }: { text: string | null; send: Send }) {
  useEffect(() => {
    if (!text) return;
    const timer = setTimeout(() => send({ kind: "dismissNotice" }), 4000);
    return () => clearTimeout(timer);
  }, [text, send]);
  return (
    <div className={`toast ${text ? "on" : ""}`} role="status" onClick={() => send({ kind: "dismissNotice" })}>
      {text}
    </div>
  );
}

/** Keys typed into a text field are text, not commands. */
export function typingIn(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName);
}
