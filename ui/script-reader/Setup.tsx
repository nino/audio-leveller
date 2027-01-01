/**
 * The first screen: a recording, a script, and the button that listens to one
 * against the other, or a script alone and the one that records it. Also where the analysis shows its progress, and where a
 * script is edited and re-aligned.
 */

import { useEffect, useRef, useState } from "react";
import type { View } from "./ipc";
import type { Send } from "./App";
import { ChaptersButton } from "./Back";
import { pluralize } from "./format";

export function Setup({ view, send, choose, begin }: { view: View; send: Send; choose: (script: boolean) => void; begin: () => void }) {
  // The draft is local while typing, so the caret never waits on a round
  // trip, and is sent when typing pauses and before every analysis.
  const [draft, setDraft] = useState(view.script);
  const sent = useRef(view.script);
  useEffect(() => {
    // A script chosen from a file or dropped on the window replaces the draft.
    if (view.script !== sent.current) {
      sent.current = view.script;
      setDraft(view.script);
    }
  }, [view.script]);
  useEffect(() => {
    if (draft === sent.current) return;
    const timer = setTimeout(() => {
      sent.current = draft;
      send({ kind: "setScript", text: draft });
    }, 400);
    return () => clearTimeout(timer);
  }, [draft, send]);

  const working = view.status.kind === "working";
  const words = draft.trim() ? draft.trim().split(/\s+/).length : 0;
  const sendDraft = () => {
    if (draft === sent.current) return;
    sent.current = draft;
    send({ kind: "setScript", text: draft });
  };
  const analyse = () => {
    sendDraft();
    send({ kind: "analyse" });
  };

  return (
    <>
    <div className="toolbar">
      <ChaptersButton send={send} disabled={working} />
      <b>{view.hasProject ? "The script" : "New chapter"}</b>
    </div>
    <div className="content setup">
      <div className="setup-grid">
        <section className="panel metal-inset">
          <h2>1. The recording</h2>
          <div
            className={`dropzone ${view.dragOver ? "hover" : ""} ${working ? "busy" : ""}`}
            role="button"
            tabIndex={0}
            onClick={working ? undefined : () => choose(false)}
            onKeyDown={(e) => {
              if (!working && (e.key === "Enter" || e.key === " ")) {
                e.preventDefault();
                choose(false);
              }
            }}
          >
            {view.recordingName ? (
              <>
                <h1>{view.recordingName}</h1>
                <div className="sub">Choose another, or drop one here</div>
              </>
            ) : (
              <>
                <h1>Drop a chapter here</h1>
                <div className="lede">A .wav of you reading, retakes and all.</div>
                <div className="sub">or click to choose one</div>
              </>
            )}
          </div>
          {!view.recordingName && (
            <div className="acts">
              <button
                className="aqua-button"
                disabled={working || !draft.trim() || !view.modelInstalled}
                onClick={() => {
                  sendDraft();
                  begin();
                }}
              >
                ● Record it here…
              </button>
            </div>
          )}
        </section>

        <section className="panel metal-inset script-entry">
          <div className="row-between">
            <h2>2. The script</h2>
            <button className="aqua-button small" onClick={() => choose(true)}>
              Open a text file…
            </button>
          </div>
          <textarea
            className="script-input"
            value={draft}
            spellCheck={false}
            placeholder="Paste the chapter's text."
            onChange={(e) => setDraft(e.target.value)}
          />
          <div className="hint small">{pluralize(words, "word")}</div>
        </section>
      </div>

      <section className="panel glass analyse-panel">
        {!view.modelInstalled && (
          <div className="acts warning-row">
            <p className="warning">The speech model is not downloaded yet.</p>
            <button className="aqua-button" onClick={() => send({ kind: "openSettings" })}>
              Open Settings…
            </button>
          </div>
        )}
        <Status view={view} />
        <div className="acts">
          {view.hasProject && !working && (
            <button className="aqua-button" onClick={() => send({ kind: "backToEditor" })}>
              Back to the editor
            </button>
          )}
          <span className="spacer" />
          <button
            className="aqua-button primary"
            disabled={working || !view.recording || !draft.trim() || !view.modelInstalled}
            onClick={analyse}
          >
            {working ? "Listening…" : view.hasProject ? "Check it again" : "Check the reading"}
          </button>
        </div>
      </section>
    </div>
    </>
  );
}

function Status({ view }: { view: View }) {
  const s = view.status;
  if (s.kind === "working") {
    return (
      <div className="status">
        <div className="working-line">
          <span className="spinner" /> {s.label}
          {s.fraction > 0 && <span className="dim"> {Math.round(s.fraction * 100)}%</span>}
        </div>
        <div className="bar">
          <span style={{ width: `${Math.max(2, s.fraction * 100)}%` }} />
        </div>
      </div>
    );
  }
  if (s.kind === "failed") {
    return <div className="status error">{s.message}</div>;
  }
  return null;
}
