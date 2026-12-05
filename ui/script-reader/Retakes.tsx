/**
 * Take comping, one retake group at a time: every pass at the contested
 * words, lined up on one word axis, with the comp that will be used drawn
 * above them.
 *
 * Gestures: drag across a lane to take those words from it; click a pass's
 * name to take everything it read; click or ⇧click ruler words and press 1–9
 * to take them from that pass; click a join and press ⌥← / ⌥→ to move it a
 * word, or space to hear it. ⏎ applies the group, r rejects it (keeps every
 * pass), u goes back to the suggestion, ⇧⏎ applies every single-take group
 * above the floor, [ and ] move between groups.
 */

import { useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import type { CardView, LaneView, RetakesView, View } from "./ipc";
import { typingIn, type Send } from "./App";
import { formatDuration, formatTime, passHue, pluralize, span, wordAt } from "./format";

interface Range {
  a: number;
  b: number;
}

export function Retakes({ view, retakes, send }: { view: View; retakes: RetakesView; send: Send }) {
  const card = retakes.card;
  return (
    <>
      <div className="toolbar">
        <button className="aqua-button small" onClick={() => send({ kind: "show", screen: "editor" })}>
          ← Script
        </button>
        <div className="segmented">
          <button className="seg" onClick={() => send({ kind: "show", screen: "editor" })}>
            Script
          </button>
          <button className="seg on">Retakes{retakes.open ? ` (${retakes.open})` : ""}</button>
        </div>
        <span className="spacer" />
        <span className="slider">
          <span className="hint small">bulk-apply floor</span>
          <input
            type="range"
            min={50}
            max={100}
            value={Math.round(retakes.floor * 100)}
            onChange={(e) => send({ kind: "setFloor", floor: Number(e.target.value) / 100 })}
          />
          <span className="mono">{retakes.floor.toFixed(2)}</span>
        </span>
        <button
          className="aqua-button small"
          title="Stitched comps are never applied in bulk: each join needs a listen"
          onClick={() => send({ kind: "bulkApply" })}
        >
          Apply single-take groups <kbd>⇧⏎</kbd>
        </button>
      </div>
      <div className="content retakes">
        <div className="panel glass summary-panel">
          <div className="summary">
            <div>
              <div className="big">{retakes.open}</div>
              <div className="hint small">groups to review</div>
            </div>
            <div>
              <div className="big">{retakes.joins}</div>
              <div className="hint small">joins in the comps</div>
            </div>
            <div>
              <div className="big">{formatDuration(retakes.removedSec)}</div>
              <div className="hint small">cut from the recording</div>
            </div>
          </div>
          <div className="pills">
            {retakes.groups.map((g) => (
              <button
                key={g.index}
                className={`pill ${g.status} ${g.index === retakes.active ? "active" : ""}`}
                title={g.label}
                onClick={() => send({ kind: "selectGroup", group: g.index })}
              >
                {g.index + 1}
                {g.stitched && g.status === "open" ? " ✂" : ""}
              </button>
            ))}
          </div>
        </div>
        {card ? (
          <Card key={card.id} card={card} count={retakes.groups.length} playing={view.playing} send={send} />
        ) : (
          <p className="hint">No retakes: every part of the script was read once.</p>
        )}
        <div className="keys hint small">
          <span>
            <b>drag</b> across a lane: take those words from it
          </span>
          <span>
            <b>click</b> a pass name: take everything it read
          </span>
          <span>
            <b>click / ⇧click</b> ruler words, then <kbd>1</kbd>–<kbd>9</kbd>: take them from that pass
          </span>
          <span>
            <b>click</b> a join, then <kbd>⌥←</kbd> <kbd>⌥→</kbd> to move it, <kbd>space</kbd> to hear it
          </span>
          <span>
            <kbd>⏎</kbd> apply · <kbd>r</kbd> reject · <kbd>u</kbd> undo to the suggestion · <kbd>[</kbd> <kbd>]</kbd>{" "}
            groups
          </span>
        </div>
      </div>
    </>
  );
}

function Card({ card, count, playing, send }: { card: CardView; count: number; playing: boolean; send: Send }) {
  const group = card.index;
  const [ruler, setRuler] = useState<Range | null>(null);
  const [join, setJoin] = useState<number | null>(null);
  const [drag, setDrag] = useState<{ member: number; range: Range } | null>(null);
  // A join that the model moved or removed is no longer selected.
  const joinAts = card.joins.map((j) => j.at);
  const selectedJoin = join !== null && joinAts.includes(join) ? join : null;

  const take = (member: number, range: Range) => {
    const lo = Math.min(range.a, range.b);
    const hi = Math.max(range.a, range.b);
    send({ kind: "take", group, member, from: card.from + lo, to: card.from + hi });
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (typingIn(e.target) || e.metaKey || e.ctrlKey) return;
      if (/^[1-9]$/.test(e.key)) {
        const member = Number(e.key) - 1;
        if (member >= card.lanes.length) return;
        if (ruler) take(member, ruler);
        else send({ kind: "takeAll", group, member });
      } else if (e.altKey && (e.key === "ArrowLeft" || e.key === "ArrowRight") && selectedJoin !== null) {
        const direction = e.key === "ArrowLeft" ? -1 : 1;
        send({ kind: "nudge", group, at: card.from + selectedJoin, direction });
        setJoin(selectedJoin + direction);
      } else if (e.key === " ") {
        if (playing) send({ kind: "stop" });
        else if (selectedJoin !== null) send({ kind: "playJoin", group, at: card.from + selectedJoin });
        else send({ kind: "playComp", group });
      } else if (e.key === "Enter") {
        send(e.shiftKey ? { kind: "bulkApply" } : { kind: "setGroupStatus", group, status: "applied" });
      } else if (e.key === "r") {
        send({ kind: "setGroupStatus", group, status: "rejected" });
      } else if (e.key === "u") {
        send({ kind: "resetGroup", group });
      } else if (e.key === "n") {
        send({ kind: "notRetake", group });
      } else if (e.key === "]" || e.key === "ArrowDown") {
        send({ kind: "stepGroup", delta: 1 });
      } else if (e.key === "[" || e.key === "ArrowUp") {
        send({ kind: "stepGroup", delta: -1 });
      } else if (e.key === "Escape") {
        if (ruler || selectedJoin !== null) {
          setRuler(null);
          setJoin(null);
        } else {
          send({ kind: "show", screen: "editor" });
        }
      } else {
        return;
      }
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const onRuler = (i: number) => (e: ReactMouseEvent) => {
    setJoin(null);
    setRuler(e.shiftKey && ruler ? { a: ruler.a, b: i } : { a: i, b: i });
  };

  const inRuler = (i: number) => ruler !== null && i >= Math.min(ruler.a, ruler.b) && i <= Math.max(ruler.a, ruler.b);

  return (
    <div className={`panel glass card ${card.status}`}>
      <div className="cardhead">
        <h2>
          Group {group + 1} of {count}
        </h2>
        <span className={`status-chip ${card.status}`}>{card.status}</span>
        <span className={`chip ${card.segments.length > 1 ? "stitched" : "single"}`}>
          {card.segments.length > 1 ? `stitched · ${pluralize(card.joins.length, "join")}` : "one take"}
        </span>
        <span className="mono dim">
          {formatTime(card.start)}–{formatTime(card.end)} · confidence {Math.round(card.confidence * 100)}%
        </span>
        <span className="grow" />
        {card.doubtful && <span className="chip warn">check this one</span>}
      </div>

      <div className="comp">
        <div className="row">
          <div className="name hint small">script</div>
          <div className="ruler">
            {card.words.map((w, i) => (
              <div key={i} className={`w ${inRuler(i) ? "sel" : ""}`} style={span(card.x, i, i + 1)} onClick={onRuler(i)}>
                {w}
              </div>
            ))}
          </div>
        </div>
        <div className="row comprow">
          <div className="name">
            <b>Comp</b>
            <span className="mono">used in the edit</span>
          </div>
          <div className="track">
            {card.segments.map((s, k) => {
              const lane = card.lanes[s.member];
              return (
                <div
                  key={k}
                  className={`seg ${s.manual ? "manual" : ""}`}
                  style={{ ...span(card.x, s.from, s.to), background: passHue(lane?.number ?? 1) }}
                >
                  P{lane?.number}
                </div>
              );
            })}
            {card.joins.map((j) => (
              <div
                key={j.at}
                className={`join ${j.restart ? "restart" : ""} ${j.at === selectedJoin ? "sel" : ""}`}
                style={{ left: `${card.x[j.at]}%` }}
                title={j.restart ? "This join lands on a restart: the reader began again here" : "A join: click, then space to hear it"}
                onClick={() => {
                  setRuler(null);
                  setJoin(j.at);
                }}
                onDoubleClick={() => send({ kind: "playJoin", group, at: card.from + j.at })}
              />
            ))}
          </div>
        </div>
        {card.lanes.map((lane) => (
          <Lane
            key={lane.member}
            card={card}
            lane={lane}
            drag={drag?.member === lane.member ? drag.range : null}
            onDrag={(range) => setDrag(range ? { member: lane.member, range } : null)}
            onTake={(range) => take(lane.member, range)}
            onTakeAll={() => send({ kind: "takeAll", group, member: lane.member })}
          />
        ))}
      </div>
      <div className="legend hint small">
        <span>
          <i className="lg-own" /> taken from this pass
        </span>
        <span>
          <i className="lg-div" /> read differently
        </span>
        <span>
          <i className="lg-dis" /> filler before the word
        </span>
        <span>
          <i className="lg-trunc" /> cut off
        </span>
      </div>

      <Result card={card} />

      {(card.why.length > 0 || card.notes.length > 0) && (
        <div className="why metal-inset">
          <b>Why this comp</b>
          <ul>
            {card.why.map((line, k) => (
              <li key={k} className={line.tone ? `${line.tone}line` : ""}>
                {line.text}
              </li>
            ))}
          </ul>
        </div>
      )}

      <div className="acts">
        <button className="aqua-button small" onClick={() => send(playing ? { kind: "stop" } : { kind: "playComp", group })}>
          {playing ? "■ Stop" : "▶ Play the comp"} <kbd>space</kbd>
        </button>
        <button
          className="aqua-button small"
          disabled={selectedJoin === null}
          onClick={() => selectedJoin !== null && send({ kind: "playJoin", group, at: card.from + selectedJoin })}
        >
          ▶ Hear the join
        </button>
        <button className="aqua-button small" onClick={() => send({ kind: "resetGroup", group })}>
          Back to the suggestion <kbd>u</kbd>
        </button>
        <button
          className="aqua-button small"
          title="These were read once: treat the later reading as added words"
          onClick={() => send({ kind: "notRetake", group })}
        >
          Not a retake <kbd>n</kbd>
        </button>
        <span className="spacer" />
        <button className="aqua-button small" onClick={() => send({ kind: "setGroupStatus", group, status: "rejected" })}>
          Keep every pass <kbd>r</kbd>
        </button>
        <button
          className={`aqua-button small ${card.status === "open" ? "primary" : ""}`}
          onClick={() => send({ kind: "setGroupStatus", group, status: card.status === "applied" ? "open" : "applied" })}
        >
          {card.status === "applied" ? "Reopen" : "Apply"} <kbd>⏎</kbd>
        </button>
      </div>
    </div>
  );
}

interface LaneProps {
  card: CardView;
  lane: LaneView;
  drag: Range | null;
  onDrag: (range: Range | null) => void;
  onTake: (range: Range) => void;
  onTakeAll: () => void;
}

function Lane({ card, lane, drag, onDrag, onTake, onTakeAll }: LaneProps) {
  const track = useRef<HTMLDivElement>(null);
  const hue = passHue(lane.number);
  const dragging = useRef<Range | null>(null);

  const wordUnder = (clientX: number) => {
    const rect = track.current?.getBoundingClientRect();
    if (!rect || rect.width === 0) return 0;
    return wordAt(card.x, ((clientX - rect.left) / rect.width) * 100);
  };

  // The drag is followed on the window, so it carries on when the pointer
  // leaves the lane, and ends wherever the button comes up.
  const onMouseDown = (e: ReactMouseEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const start = wordUnder(e.clientX);
    dragging.current = { a: start, b: start };
    onDrag(dragging.current);
    const move = (ev: MouseEvent) => {
      if (!dragging.current) return;
      dragging.current = { a: dragging.current.a, b: wordUnder(ev.clientX) };
      onDrag(dragging.current);
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
      const range = dragging.current;
      dragging.current = null;
      onDrag(null);
      if (range) onTake(range);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };

  const peaks = useMemo(() => {
    const parts: string[] = [];
    // Each lane is scaled to its own loudest word: the point is the shape of
    // the reading, and a quieter pass is flagged by its level offset instead.
    const max = Math.max(...lane.peaks.flat(), 1e-6);
    lane.peaks.forEach((cols, i) => {
      if (cols.length === 0) return;
      const a = (card.x[i] ?? 0) * 10;
      const b = (card.x[i + 1] ?? 100) * 10;
      cols.forEach((p, c) => {
        const px = a + ((c + 0.5) / cols.length) * (b - a);
        const h = (p / max) * 16;
        parts.push(`M${px.toFixed(1)},${(19 - h).toFixed(1)}V${(19 + h).toFixed(1)}`);
      });
    });
    return parts.join("");
  }, [lane.peaks, card.x]);

  const read = (i: number) => (lane.peaks[i]?.length ?? 0) > 0 || (i >= lane.from && i < lane.to);

  return (
    <div className="row lane">
      <div className="name" onClick={onTakeAll} title="Take everything this pass read">
        <b>
          <span className="swatch" style={{ background: hue }} />
          Pass {lane.number}
        </b>
        <span className="mono">
          {formatTime(lane.start)}
          {Math.abs(lane.levelOffsetDb) >= 2 && ` · ${lane.levelOffsetDb > 0 ? "+" : ""}${lane.levelOffsetDb.toFixed(0)} dB`}
        </span>
      </div>
      <div className="track" ref={track} onMouseDown={onMouseDown}>
        {card.words.map((_, i) =>
          read(i) ? <div key={`c${i}`} className="cov" style={span(card.x, i, i + 1)} /> : null,
        )}
        {card.owner.map((owner, i) =>
          owner === lane.member ? (
            <div key={`o${i}`} className="own" style={{ ...span(card.x, i, i + 1), background: `${hue}55` }} />
          ) : null,
        )}
        <svg viewBox="0 0 1000 38" preserveAspectRatio="none">
          <path d={peaks} stroke="#2f4a73" strokeWidth="1.4" opacity="0.8" vectorEffect="non-scaling-stroke" />
        </svg>
        {lane.truncated && lane.to > 0 && <div className="trunc" style={span(card.x, lane.to - 1, lane.to)} />}
        {lane.divergences.map(([i, heard]) => (
          <div key={`d${i}`} className="div" style={span(card.x, i, i + 1)} title={`Heard “${heard}”`} />
        ))}
        {lane.fillers.map(([i, text]) => (
          <div key={`f${i}`} className="dis" style={{ left: `${card.x[i]}%` }} title={`“${text}”`} />
        ))}
        {drag && <div className="drag" style={span(card.x, Math.min(drag.a, drag.b), Math.max(drag.a, drag.b) + 1)} />}
      </div>
    </div>
  );
}

/** The words as the comp will play them, coloured by the pass each comes from. */
function Result({ card }: { card: CardView }) {
  const joins = new Set(card.joins.map((j) => j.at));
  return (
    <div className="result">
      {card.words.map((w, i) => {
        const owner = card.owner[i];
        const hue = owner == null ? "#999999" : passHue(card.lanes[owner]?.number ?? 1);
        return (
          <span key={i}>
            {i > 0 && (joins.has(i) ? <span className="seam">|</span> : " ")}
            <span className="rw" style={{ background: `${hue}33`, boxShadow: `inset 0 -2px 0 ${hue}` }}>
              {w}
            </span>
          </span>
        );
      })}
    </div>
  );
}
