import { test } from "node:test";
import assert from "node:assert/strict";
import { claudeCodeCommand, opencodeConfig, maskToken } from "../../src/lib/agentSetup.ts";

test("claudeCodeCommand is the exact claude mcp add line", () => {
  assert.equal(
    claudeCodeCommand(47860, "abc"),
    'claude mcp add --transport http muchai http://127.0.0.1:47860/mcp --header "Authorization: Bearer abc"',
  );
});

test("opencodeConfig is parseable JSON for a remote MCP server", () => {
  const cfg = JSON.parse(opencodeConfig(47860, "abc"));
  assert.deepEqual(cfg, {
    mcp: {
      muchai: {
        type: "remote",
        url: "http://127.0.0.1:47860/mcp",
        headers: { Authorization: "Bearer abc" },
      },
    },
  });
  assert.ok(opencodeConfig(47860, "abc").includes("\n"), "pretty-printed");
});

test("maskToken keeps only the last 4 characters", () => {
  assert.equal(maskToken("0123456789abcdef"), "••••cdef");
  assert.equal(maskToken(""), "");
});
