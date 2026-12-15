import { test } from "node:test";
import assert from "node:assert/strict";
import {
  addPictures, removePicture, movePicture, replacePicture, replaceFile, withBase, baseChanged, MAX_PICTURES,
  HISTORY_DRAG_TYPE, draggedHistoryPath, isHistoryDrag,
} from "../../src/lib/pictures.ts";

test("the limit is 3 pictures", () => assert.equal(MAX_PICTURES, 3));
test("adds in order, skips duplicates, refuses past the limit", () => {
  assert.deepEqual(addPictures([], ["a", "b"]), { list: ["a", "b"], refused: 0, duplicates: 0 });
  assert.deepEqual(addPictures(["a"], ["a", "b"]), { list: ["a", "b"], refused: 0, duplicates: 1 });
  assert.deepEqual(addPictures(["a", "b"], ["c", "d", "e"]), { list: ["a", "b", "c"], refused: 2, duplicates: 0 });
});
test("removing Picture 1 promotes Picture 2", () => {
  assert.deepEqual(removePicture(["a", "b", "c"], 0), ["b", "c"]);
  assert.deepEqual(removePicture(["a"], 0), []);
});
test("moves one place, not past either end", () => {
  assert.deepEqual(movePicture(["a", "b", "c"], 1, -1), ["b", "a", "c"]);
  assert.deepEqual(movePicture(["a", "b", "c"], 1, 1), ["a", "c", "b"]);
  assert.deepEqual(movePicture(["a", "b"], 0, -1), ["a", "b"]);
  assert.deepEqual(movePicture(["a", "b"], 1, 1), ["a", "b"]);
});
test("replace keeps the slot; a path already elsewhere is refused", () => {
  assert.deepEqual(replacePicture(["a", "b"], 1, "c"), ["a", "c"]);
  assert.deepEqual(replacePicture(["a", "b"], 1, "a"), ["a", "b"]);
});
test("edit-this-image makes the image Picture 1 and keeps the rest", () => {
  assert.deepEqual(withBase([], "x"), ["x"]);
  assert.deepEqual(withBase(["a", "b", "c"], "x"), ["x", "b", "c"]);
  assert.deepEqual(withBase(["a", "b", "c"], "b"), ["b", "c"]);
});
test("base changes only when Picture 1 is a different file", () => {
  assert.equal(baseChanged(["a", "b"], ["b"]), true);
  assert.equal(baseChanged(["a"], ["a", "b"]), false);
  assert.equal(baseChanged(["a"], []), false);
  assert.equal(baseChanged([], ["a"]), true);
});

test("replace targets the file, not a slot that moved while the dialog was open", () => {
  // Replace… on Picture 2 (b); Picture 1 removed meanwhile → b is now at 0.
  assert.deepEqual(replaceFile(["b", "c"], "b", "x"), ["x", "c"]);
  // The target itself was removed meanwhile: nothing is replaced.
  assert.deepEqual(replaceFile(["a", "c"], "b", "x"), ["a", "c"]);
  // A file already attached elsewhere is still refused.
  assert.deepEqual(replaceFile(["a", "b"], "b", "a"), ["a", "b"]);
});

test("a drag from the history column carries the image's path; other drags carry none", () => {
  const dt = (data) => ({ types: Object.keys(data), getData: (t) => data[t] ?? "" });
  assert.equal(HISTORY_DRAG_TYPE, "application/x-muchai-history");
  assert.equal(draggedHistoryPath(dt({ [HISTORY_DRAG_TYPE]: "/g/1.png" })), "/g/1.png");
  assert.equal(draggedHistoryPath(dt({ "text/uri-list": "file:///x.png" })), null);
  assert.equal(draggedHistoryPath(dt({ [HISTORY_DRAG_TYPE]: "" })), null);
  assert.equal(draggedHistoryPath(null), null);
  assert.equal(isHistoryDrag(dt({ [HISTORY_DRAG_TYPE]: "" })), true); // getData is empty during dragover
  assert.equal(isHistoryDrag(dt({ Files: "" })), false);
  assert.equal(isHistoryDrag(null), false);
});
