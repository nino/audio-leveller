/**
 * The first screen: a recording, a script, and the button that listens to one
 * against the other. Also where the analysis shows its progress, and where a
 * script is edited and re-aligned.
 */

import { useEffect, useRef, useState } from "react";
import type { View } from "./ipc";
import type { Send } from "./App";
import { pluralize } from "./format";

export function Setup({ view, send, choose }: { view: View; send: Send; choose: (script: boolean) => void }) {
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
  const analyse = () => {
    if (draft !== sent.current) {
      sent.current = draft;
      send({ kind: "setScript", text: draft });
    }
    send({ kind: "analyse" });
  };

  return (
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
          <p className="hint small">
            Nothing is uploaded. The analysis is kept in a <span className="mono">.reader</span> folder beside the
            recording, and the edit is written beside it as <span className="mono">_edited.wav</span>.
          </p>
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
            placeholder="Paste the chapter's text. Numbers, dates and common abbreviations are checked the way they are usually read; anything else that is not a word is left unchecked."
            onChange={(e) => setDraft(e.target.value)}
          />
          <div className="hint small">{pluralize(words, "word")}</div>
        </section>
      </div>

      <section className="panel glass analyse-panel">
        {!view.modelInstalled && (
          <p className="warning">
            The speech model is not installed yet. Run <span className="mono">cargo xtask fetch-model wav2vec2-base-960h</span>{" "}
            (378 MB, from Hugging Face) and come back to this window.
          </p>
        )}
        <Status view={view} />
        <div className="acts">
          {view.hasProject && !working && (
            <button className="aqua-button" onClick={() => send({ kind: "show", screen: "editor" })}>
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
