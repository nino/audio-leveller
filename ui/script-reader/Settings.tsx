/**
 * The settings window: which speech model transcribes a check, the models
 * themselves, to download or remove, and how waveforms are drawn.
 *
 * A window of its own, as a Mac app's settings are, opened from the
 * application menu or with ⌘,. It draws the same `View` as the main window
 * from the same model in the shell, so a download started here shows its
 * progress in both, and a choice made here is the one the next check uses.
 */

import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type { ModelView, Waveform } from "./ipc";
import { useShell, type Send, TitleBar } from "./App";
import { formatBytes } from "./format";

export function SettingsWindow() {
  const [view, send] = useShell();
  const active = useFocused();

  useEffect(() => {
    document.body.classList.toggle("inactive", !active);
  }, [active]);

  return (
    <div className="window">
      <TitleBar title="Settings" fixed />
      <div className="content settings">
        <h2>Transcribe with</h2>
        <div className="panel glass model-list" role="radiogroup" aria-label="Transcription model">
          {view?.models.map((m) => <ModelRow key={m.id} model={m} send={send} busy={view.status.kind === "working"} />)}
        </div>
        <h2>Waveform scale</h2>
        <div className="panel glass waveform-scales" role="radiogroup" aria-label="Waveform scale">
          {SCALES.map(([id, name]) => (
            <label key={id}>
              <input
                type="radio"
                name="waveform"
                checked={view?.waveform === id}
                onChange={() => send({ kind: "setWaveform", waveform: id })}
              />
              {name}
            </label>
          ))}
        </div>
      </div>
    </div>
  );
}

const SCALES: [Waveform, string][] = [
  ["linear", "Linear"],
  ["squareRoot", "Square root"],
  ["decibels", "Logarithmic (dB)"],
];

function ModelRow({ model: m, send, busy }: { model: ModelView; send: Send; busy: boolean }) {
  const installed = m.state === "installed";
  const choose = () => {
    if (installed && !m.chosen) send({ kind: "chooseTranscriber", id: m.id });
  };
  return (
    <div className={`model-row ${m.chosen ? "chosen" : ""}`}>
      <input
        type="radio"
        name="transcriber"
        checked={m.chosen}
        disabled={!installed}
        onChange={choose}
        aria-label={m.name}
      />
      <div className="model-text" onClick={choose}>
        <div className="model-name">
          <b>{m.name}</b> <span className="dim small">{m.maker}</span>
        </div>
        <div className="small">{m.summary}</div>
        <div className="dim small figures">
          {formatBytes(m.bytes)} · {m.licence}
        </div>
        {m.state === "failed" && <div className="error small">{m.error}</div>}
      </div>
      <div className="model-action">
        {m.state === "missing" && (
          <button className="aqua-button" onClick={() => send({ kind: "downloadModel", id: m.id })}>
            Download
          </button>
        )}
        {m.state === "failed" && (
          <button className="aqua-button" onClick={() => send({ kind: "downloadModel", id: m.id })}>
            Try Again
          </button>
        )}
        {m.state === "downloading" && (
          <div className="downloading">
            <div className="bar">
              <span style={{ width: `${Math.max(2, m.fraction * 100)}%` }} />
            </div>
            <span className="figures">{Math.floor(m.fraction * 100)}%</span>
            <button className="aqua-button" onClick={() => send({ kind: "cancelDownload", id: m.id })}>
              Stop
            </button>
          </div>
        )}
        {installed && m.aligner && <span className="dim small">Required</span>}
        {installed && !m.aligner && !m.chosen && (
          <button className="aqua-button" disabled={busy} onClick={() => send({ kind: "removeModel", id: m.id })}>
            Remove
          </button>
        )}
      </div>
    </div>
  );
}

/** Whether this window has the focus, for the inactive look. */
function useFocused(): boolean {
  const [focused, setFocused] = useState(document.hasFocus());
  useEffect(() => {
    const unlisten = getCurrentWindow().onFocusChanged(({ payload }) => setFocused(payload));
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);
  return focused;
}
