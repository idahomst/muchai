import { test } from "node:test";
import assert from "node:assert/strict";
import { userRunOwnsView } from "../../src/lib/runState.ts";

test("a user run hands the view back only while it still owns it", () => {
  assert.equal(userRunOwnsView("user"), true);
  assert.equal(userRunOwnsView(null), true);
  // An agent claimed the slot as the user's run was finishing, or the user's
  // Generate was refused because an agent had just started: the agent's
  // progress, tile and Cancel must stay.
  assert.equal(userRunOwnsView("agent"), false);
});
