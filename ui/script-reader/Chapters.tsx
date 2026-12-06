/**
 * The first screen: every chapter opened before, newest first, with how far
 * along each one is, and a way to start a new one. A chapter opens with its
 * script, its analysis and every decision made in it, from its project
 * beside the recording.
 */

import type { Chapter, View } from "./ipc";
import type { Send } from "./App";
import { formatOpened, formatTime, pluralize } from "./format";

function progress(c: Chapter): { fraction: number; text: string } {
  if (!c.exists) return { fraction: 0, text: "the recording has moved" };
  if (!c.checked) return { fraction: 0, text: "not checked yet" };
  const edits = c.edits > 0 ? ` · ${pluralize(c.edits, "edit")}` : "";
  if (c.total === 0) return { fraction: 1, text: `nothing suggested${edits}` };
  if (c.left === 0) return { fraction: 1, text: `every suggestion looked at${edits}` };
  return { fraction: 1 - c.left / c.total, text: `${c.left} of ${c.total} suggestions left${edits}` };
}

export function Chapters({ view, send, choose }: { view: View; send: Send; choose: (script: boolean) => void }) {
  const now = Date.now() / 1000;
  const chapters = view.chapters;
  const last = chapters.find((c) => c.exists && c.checked);
  return (
    <>
      <div className="toolbar">
        <b>Chapters</b>
        <span className="spacer" />
        <button className="aqua-button small" onClick={() => choose(false)}>
          Open a recording…
        </button>
      </div>
      <div className="content chapters">
        <div className="chapters-grid">
          <section className="panel metal-inset chapter-list">
            {chapters.length === 0 ? (
              <p className="hint">Chapters you open appear here.</p>
            ) : (
              <table>
                <thead>
                  <tr>
                    <th>Chapter</th>
                    <th>Length</th>
                    <th>Progress</th>
                    <th>Opened</th>
                    <th />
                  </tr>
                </thead>
                <tbody>
                  {chapters.map((c) => {
                    const p = progress(c);
                    return (
                      <tr
                        key={c.recording}
                        className={c.exists ? "" : "missing"}
                        onClick={() => c.exists && send({ kind: "openChapter", path: c.recording })}
                        title={c.recording}
                      >
                        <td>
                          <b>{c.name}</b>
                          <div className="mono dim">{c.folder}</div>
                        </td>
                        <td className="mono">{c.checked ? formatTime(c.duration).replace(/\.\d$/, "") : "—"}</td>
                        <td>
                          <div className="meter">
                            <span style={{ width: `${Math.round(p.fraction * 100)}%` }} />
                          </div>
                          <div className="hint small">{p.text}</div>
                        </td>
                        <td className="dim">{formatOpened(c.opened, now)}</td>
                        <td>
                          <button
                            className="forget"
                            title="Take it off this list (the files stay)"
                            onClick={(e) => {
                              e.stopPropagation();
                              send({ kind: "forgetChapter", path: c.recording });
                            }}
                          >
                            ✕
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </section>
          <div className="chapters-side">
            <section
              className={`panel dropzone new-chapter ${view.dragOver ? "hover" : ""}`}
              role="button"
              tabIndex={0}
              onClick={() => send({ kind: "newChapter" })}
              onKeyDown={(e) => {
                if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  send({ kind: "newChapter" });
                }
              }}
            >
              <h1>New chapter</h1>
              <div className="sub">or drop a recording here</div>
            </section>
            {last && (
              <section className="panel metal-inset">
                <h2>Carry on</h2>
                <p>
                  <b>{last.name}</b>
                  <br />
                  <span className="hint small">{progress(last).text}</span>
                </p>
                <button className="aqua-button primary" onClick={() => send({ kind: "openChapter", path: last.recording })}>
                  Open
                </button>
              </section>
            )}
          </div>
        </div>
      </div>
    </>
  );
}
