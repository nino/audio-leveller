import { describe, expect, test } from "bun:test";
import { formatDuration, formatTime, passHue, span, wordAt } from "./format";

describe("formatTime", () => {
  test("keeps tenths under an hour and drops them over it", () => {
    expect(formatTime(7.42)).toBe("0:07.4");
    expect(formatTime(723)).toBe("12:03.0");
    expect(formatTime(3723.9)).toBe("1:02:03");
    expect(formatTime(-1)).toBe("0:00.0");
    expect(formatTime(59.96)).toBe("1:00.0");
  });
});

test("formatDuration switches to minutes at a minute", () => {
  expect(formatDuration(4.24)).toBe("4.2 s");
  expect(formatDuration(125)).toBe("2 min 05 s");
});

test("a pass keeps its colour by number", () => {
  expect(passHue(1)).toBe(passHue(10));
  expect(passHue(2)).not.toBe(passHue(1));
});

describe("wordAt", () => {
  const edges = [0, 25, 60, 100];
  test("finds the column a point falls in", () => {
    expect(wordAt(edges, 0)).toBe(0);
    expect(wordAt(edges, 24.9)).toBe(0);
    expect(wordAt(edges, 25)).toBe(1);
    expect(wordAt(edges, 99)).toBe(2);
  });
  test("clamps outside the card", () => {
    expect(wordAt(edges, -10)).toBe(0);
    expect(wordAt(edges, 140)).toBe(2);
    expect(wordAt([0], 50)).toBe(0);
  });
});

test("span covers words from..to", () => {
  expect(span([0, 25, 60, 100], 1, 3)).toEqual({ left: "25%", width: "75%" });
});
