import { describe, expect, test } from "bun:test";
import { axisOf, changeovers, laneSourceAt, laneSpans, laneWordAt, nearestOnAxis, tickStep, toEdit, toSource, wordAt, wordsRange } from "./geometry";
import { Wave, heightOf } from "./waveform";
import type { TakeFolder } from "./ipc";
import type { Placed } from "./ipc";

// The recording 0..10 with 3..5 cut out: 0..3 then 5..10, eight seconds.
const map: Placed[] = [
  { start: 0, end: 3, at: 0 },
  { start: 5, end: 10, at: 3 },
];
const editor = { hear: "edit" as const, map, duration: 10, editDuration: 8 };

describe("the edit map", () => {
  test("runs both ways", () => {
    expect(toEdit(map, 1)).toBe(1);
    expect(toEdit(map, 6)).toBe(4);
    expect(toEdit(map, 4)).toBe(null);
    expect(toSource(map, 1)).toBe(1);
    expect(toSource(map, 4)).toBe(6);
    expect(toSource(map, 3)).toBe(5);
    expect(toSource([], 2)).toBe(2);
  });
  test("a removed moment lands where the edit carries on", () => {
    const axis = axisOf(editor);
    expect(nearestOnAxis(axis, map, 4, [])).toBe(3);
    // Not in a take, which is later than the end of the chapter.
    const withTake = [{ start: 0, end: 2, at: 0 }, { start: 12, end: 13, at: 2 }, { start: 3, end: 8, at: 3 }];
    const edit = axisOf({ ...editor, map: withTake });
    expect(nearestOnAxis(edit, withTake, 9, [12])).toBe(8);
    expect(nearestOnAxis(axisOf({ ...editor, hear: "original" }), withTake, 12.5, [12])).toBe(10);
    expect(axis.joins).toEqual([3]);
    expect(axisOf({ ...editor, hear: "original" }).toAxis(4)).toBe(4);
  });
});

describe("an added pause", () => {
  // 0..3, then two seconds of tone from 8..9 looped, added at 3, then 3..10.
  const paused: Placed[] = [
    { start: 0, end: 3, at: 0 },
    { start: 8, end: 9, at: 3, fill: 3 },
    { start: 8, end: 9, at: 4, fill: 3 },
    { start: 3, end: 10, at: 5 },
  ];
  const axis = axisOf({ hear: "edit", map: paused, duration: 10, editDuration: 12 });
  test("maps back to where it was added, and its tone's own place stays put", () => {
    expect(toSource(paused, 4.5)).toBe(3);
    expect(toEdit(paused, 8.5)).toBe(10.5);
    expect(axis.audioAt(4.5)).toBe(8.5);
  });
  test("added where the edit removed the recording, it is found by its start", () => {
    const inCut: Placed[] = [
      { start: 0, end: 3, at: 0 },
      { start: 8, end: 9, at: 3, fill: 4 },
      { start: 5, end: 10, at: 4 },
    ];
    expect(toEdit(inCut, 4)).toBe(3);
  });
  test("is one stretch, with joins only at its edges", () => {
    expect(axis.fills).toEqual([[3, 5]]);
    expect(axis.joins).toEqual([3, 5]);
  });
});

test("peaks are read through the map, at any span", () => {
  const bytes = new Uint8Array(10_000);
  bytes[5500] = 200; // 5.5 s of the recording, 3.5 s of the edit
  bytes[3500] = 90; // inside the cut
  const wave = new Wave(bytes);
  expect(wave.peak(5.4, 5.6)).toBe(200);
  expect(wave.peak(5.5, 5.501)).toBe(200);
  expect(wave.peak(5.501, 5.6)).toBe(0);
  expect(wave.peak(0, 10)).toBe(200);
  expect(wave.peakOnAxis(axisOf(editor), 3.4, 3.6)).toBe(200);
  expect(wave.peakOnAxis(axisOf(editor), 0, 8)).toBe(200);
  expect(wave.peakOnAxis(axisOf({ ...editor, hear: "original" }), 3, 4)).toBe(90);
});

test("a waveform scale lifts quiet sound but keeps the loudest at full height", () => {
  const quiet = 128; // 48 dB down
  expect(heightOf(255, "linear")).toBeCloseTo(1);
  expect(heightOf(255, "decibels")).toBeCloseTo(1);
  expect(heightOf(quiet, "linear")).toBeLessThan(0.01);
  expect(heightOf(quiet, "squareRoot")).toBeGreaterThan(0.06);
  expect(heightOf(quiet, "decibels")).toBeCloseTo(0.2, 1);
  expect(heightOf(0, "decibels")).toBe(0);
});

describe("takes under a comp", () => {
  // Take 1 read "a b c" at 0–3 s; take 2 read them again at 10–13 s, a
  // little slower. The comp plays "a" from take 1 and "b c" from take 2,
  // from 1 s into the edit.
  const segment = (member: number, from: number, to: number, start: number, end: number, at: number) => ({
    member, from, to, start, end, at, until: at + end - start, reach: [0, 20] as [number, number],
    trimmedStart: false, trimmedEnd: false, stretch: 0,
  });
  const lane = (member: number, reads: [number, number][]) => ({ member, number: member + 1, reads, misread: [], truncated: false, levelOffsetDb: 0 });
  const folder = {
    group: 0, id: "g0", status: "open", label: "a b c", from: 0, to: 3, at: 1, columns: [], owner: [0, 1, 1], suggested: [0, 1, 1],
    joins: [1], doubtful: false,
    lanes: [lane(0, [[0, 1], [1, 2], [2, 3]]), lane(1, [[10, 11.2], [11.2, 12.4], [12.4, 13.6]])],
    segments: [segment(0, 0, 1, 0, 1, 1), segment(1, 1, 3, 11.2, 13.6, 2)],
  } as unknown as TakeFolder;
  const spans = laneSpans(folder, 0.5);

  test("the take a segment plays is drawn where it plays, at its own pace", () => {
    expect(laneSourceAt(spans[1]!, 2)).toBe(11.2);
    expect(laneSourceAt(spans[1]!, 3)).toBeCloseTo(12.2);
    expect(laneSourceAt(spans[0]!, 1.5)).toBe(0.5);
  });

  test("another take is lined up on its reading of the segment's first word", () => {
    expect(laneSourceAt(spans[0]!, 2)).toBe(1);
    expect(laneSourceAt(spans[1]!, 1)).toBe(10);
    expect(spans[1]!.find((s) => s.at === 2)?.owned).toBe(true);
    expect(spans[0]!.find((s) => s.at === 2)?.owned).toBe(false);
  });

  test("the lanes run on past the comp, so an edge can be dragged into what is there", () => {
    expect(laneSourceAt(spans[0]!, 0.6)).toBeCloseTo(-0.4);
    expect(laneSourceAt(spans[1]!, 4.8)).toBeCloseTo(14);
    expect(laneSourceAt(spans[1]!, 5)).toBeNull();
  });

  test("a moment of a take is the word it was reading", () => {
    expect(laneWordAt(folder, 1, 11.5)).toBe(1);
    expect(laneWordAt(folder, 1, 20)).toBeNull();
    expect(laneWordAt(folder, 1, 5)).toBeNull();
  });

  test("the takes change over where two segments meet", () => {
    expect(changeovers(folder)).toEqual([0]);
  });
});

describe("words on the axis", () => {
  const positions: ([number, number] | null)[] = [[0, 0.4], [0.5, 0.9], null, [1.2, 1.6]];
  test("the cursor sits in the word it falls in or after", () => {
    expect(wordAt(positions, 0.45)).toBe(0);
    expect(wordAt(positions, 1.0)).toBe(1);
    expect(wordAt(positions, -1)).toBe(null);
  });
  test("on the original, later words can come from an earlier take", () => {
    // Words 2 and 3 were taken from the first reading, word 1 from a retake.
    const original: ([number, number] | null)[] = [[0, 0.4], [5, 5.4], [0.9, 1.2], [1.3, 1.6]];
    expect(wordAt(original, 1.4)).toBe(3);
    expect(wordAt(original, 5.2)).toBe(1);
  });
  test("a run of words reaches to the start of the next", () => {
    expect(wordsRange(positions, 0, 1)).toEqual([0, 1.2]);
    expect(wordsRange(positions, 3, 3)).toEqual([1.2, 1.6]);
    expect(wordsRange(positions, 2, 2)).toBe(null);
  });
});

test("ticks stay readable at every zoom", () => {
  expect(tickStep(1000)).toBe(0.1);
  expect(tickStep(20)).toBe(5);
  expect(tickStep(0.01)).toBe(3600);
});
