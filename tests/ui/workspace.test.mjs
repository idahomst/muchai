import { test } from "node:test";
import assert from "node:assert/strict";
import {
  showNegativeToggle, sizeLabel, seedLabel, numLabel, sizeFromPicture, promptCap, SIZE_PRESETS,
} from "../../src/lib/workspace.ts";

test("negative toggle only above CFG 1", () => {
  assert.equal(showNegativeToggle(1), false);
  assert.equal(showNegativeToggle(0.5), false);
  assert.equal(showNegativeToggle(1.5), true);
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
test("prompt cap: 40% of the window, image keeps 180px, never below 64", () => {
  assert.equal(promptCap(800, 300), 320);
  assert.equal(promptCap(620, 300), 140);
  assert.equal(promptCap(400, 300), 64);
  assert.equal(promptCap(2000, 300), 800);
});
test("presets are multiples of 64", () => {
  assert.ok(SIZE_PRESETS.length >= 4);
  for (const p of SIZE_PRESETS) {
    assert.equal(p.width % 64, 0);
    assert.equal(p.height % 64, 0);
  }
});
