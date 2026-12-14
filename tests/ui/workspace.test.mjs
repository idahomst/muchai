import { test } from "node:test";
import assert from "node:assert/strict";
import {
  negativeIgnored, negativeTabTitle, sizeLabel, seedLabel, numLabel, sizeFromPicture, promptCap, SIZE_PRESETS, parseSeed,
} from "../../src/lib/workspace.ts";

test("the negative prompt is ignored (shown grayed) at CFG 1 or below", () => {
  assert.equal(negativeIgnored(1), true);
  assert.equal(negativeIgnored(0.5), true);
  assert.equal(negativeIgnored(1.5), false);
});
test("the negative tab says why it is grayed and whether text is waiting in it", () => {
  assert.equal(negativeTabTitle("", 6), undefined);
  assert.equal(negativeTabTitle("blurry", 6), "Has text");
  assert.equal(negativeTabTitle("", 1), "Ignored at CFG 1 — raise CFG to use it");
  assert.equal(negativeTabTitle("  ", 1), "Ignored at CFG 1 — raise CFG to use it");
  assert.equal(negativeTabTitle("blurry", 1), "Has text, but ignored at CFG 1 — raise CFG to use it");
});
test("labels", () => {
  assert.equal(sizeLabel(1024, 732), "1024 × 732");
  assert.equal(seedLabel(-1), "Seed random");
  assert.equal(seedLabel(416679209), "Seed 416679209");
  assert.equal(numLabel(6), "6");
  assert.equal(numLabel(4.5), "4.5");
  assert.equal(numLabel(0.75), "0.75");
});
test("size marker follows the picture's suggestion", () => {
  assert.equal(sizeFromPicture(1024, 732, { width: 1024, height: 732 }), true);
  assert.equal(sizeFromPicture(1024, 768, { width: 1024, height: 732 }), false);
  assert.equal(sizeFromPicture(1024, 732, null), false);
});
test("prompt cap: 40% of the window, image keeps 180px, never below one line", () => {
  assert.equal(promptCap(800, 300), 320);
  assert.equal(promptCap(620, 300), 140);
  // 900×620 with an engine error and a notice: the budget is gone, so the
  // prompt gives way to a single line rather than pushing the page to scroll.
  assert.equal(promptCap(620, 420), 40);
  assert.equal(promptCap(400, 300), 40);
  assert.equal(promptCap(2000, 300), 800);
});
test("presets are multiples of 64", () => {
  assert.ok(SIZE_PRESETS.length >= 4);
  for (const p of SIZE_PRESETS) {
    assert.equal(p.width % 64, 0);
    assert.equal(p.height % 64, 0);
  }
});

test("a typed seed counts as soon as it parses", () => {
  assert.equal(parseSeed("123"), 123);
  assert.equal(parseSeed("12.7"), 12);
  assert.equal(parseSeed("-1"), -1);
  assert.equal(parseSeed(""), null);
  assert.equal(parseSeed("-"), null);
});
