import { describe, expect, test } from "bun:test";
import { formatBytes, formatDuration, formatOpened, formatTime, passHue } from "./format";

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

test("a chapter's last opening reads as a day", () => {
  const now = new Date(2026, 11, 6, 15, 0).getTime() / 1000;
  const at = (d: number, h = 10) => new Date(2026, 11, d, h, 0).getTime() / 1000;
  expect(formatOpened(at(6), now)).toBe("today");
  expect(formatOpened(at(5, 23), now)).toBe("yesterday");
  expect(formatOpened(at(2), now)).toBe("Wednesday");
  expect(formatOpened(new Date(2026, 10, 20).getTime() / 1000, now)).toBe("20 Nov 2026");
});

test("a download's size reads in megabytes, then gigabytes", () => {
  expect(formatBytes(378_103_773)).toBe("378 MB");
  expect(formatBytes(2_668_609_093)).toBe("2.7 GB");
  expect(formatBytes(93_939)).toBe("1 MB");
});
