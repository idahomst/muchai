// Copy-ready setup for coding agents that connect to MuchAI's endpoint.
// No runtime imports: tested directly by `npm test`.

const url = (port: number) => `http://127.0.0.1:${port}/mcp`;

/** The Claude Code command that registers MuchAI as an MCP server. */
export function claudeCodeCommand(port: number, token: string): string {
  return `claude mcp add --transport http muchai ${url(port)} --header "Authorization: Bearer ${token}"`;
}

/** The block to merge into an Opencode config (opencode.json). */
export function opencodeConfig(port: number, token: string): string {
  const cfg = {
    mcp: {
      muchai: {
        type: "remote",
        url: url(port),
        headers: { Authorization: `Bearer ${token}` },
      },
    },
  };
  return JSON.stringify(cfg, null, 2);
}

/** A token as shown on screen: only its last 4 characters. */
export function maskToken(token: string): string {
  return token ? `••••${token.slice(-4)}` : "";
}
