import { test } from "node:test";
import assert from "node:assert/strict";
import { placeBelow } from "../../src/lib/popover.ts";

const view = { w: 1280, h: 800 };

test("sits below the anchor, left-aligned", () => {
  assert.deepEqual(placeBelow({ left: 100, top: 40, bottom: 70, width: 120 }, { w: 300, h: 200 }, view), { x: 100, y: 76 });
});
test("clamps into the window on the right", () => {
  assert.deepEqual(placeBelow({ left: 1200, top: 40, bottom: 70, width: 60 }, { w: 300, h: 200 }, view).x, 964);
});
test("flips above when there is no room below", () => {
  assert.equal(placeBelow({ left: 100, top: 700, bottom: 730, width: 60 }, { w: 300, h: 200 }, view).y, 494);
});
test("a box wider than the window starts at the margin", () => {
  assert.equal(placeBelow({ left: 100, top: 40, bottom: 70, width: 60 }, { w: 1400, h: 200 }, view).x, 16);
});
