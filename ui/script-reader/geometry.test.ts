import { describe, expect, test } from "bun:test";
import { axisOf, nearestOnAxis, peakIn, peakOnAxis, tickStep, toEdit, toSource, wordAt, wordsRange } from "./geometry";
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
    expect(nearestOnAxis(axis, map, 4)).toBe(3);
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

test("peaks are read through the map", () => {
  const envelope = new Uint8Array(1000);
  envelope[550] = 200; // 5.5 s of the recording, 3.5 s of the edit
  envelope[350] = 90; // inside the cut
  expect(peakIn(envelope, 5.4, 5.6)).toBe(200);
  expect(peakOnAxis(envelope, axisOf(editor), 3.4, 3.6)).toBe(200);
  expect(peakOnAxis(envelope, axisOf(editor), 0, 8)).toBe(200);
  expect(peakOnAxis(envelope, axisOf({ ...editor, hear: "original" }), 3, 4)).toBe(90);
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
