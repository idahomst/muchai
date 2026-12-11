<script lang="ts">
  // Preferences → Agents (MCP): the local endpoint coding agents use.
  import { mcpStatus, mcpSetEnabled, mcpSetPort, mcpNewToken } from "$lib/api";
  import type { McpStatus } from "$lib/types";
  import { claudeCodeCommand, opencodeConfig, maskToken } from "$lib/agentSetup";

  let status = $state<McpStatus | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let copied = $state<string | null>(null);
  let portText = $state("");

  $effect(() => {
    mcpStatus()
      .then((s) => { status = s; portText = String(s.port); })
      .catch((e) => (error = String(e)));
  });

  async function run(action: () => Promise<McpStatus>) {
    busy = true;
    error = null;
    try {
      status = await action();
      portText = String(status.port);
    } catch (e) {
      error = String(e);
      if (status) portText = String(status.port);
    } finally {
      busy = false;
    }
  }

  function applyPort() {
    const n = Number(portText.trim());
    if (!status || n === status.port) return;
    if (!Number.isInteger(n) || n < 1024 || n > 65535) {
      error = "Choose a port from 1024 to 65535.";
      portText = String(status.port);
      return;
    }
    run(() => mcpSetPort(n));
  }

  async function copy(what: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = what;
      setTimeout(() => { if (copied === what) copied = null; }, 1500);
    } catch {
      error = "Could not copy. Select the text and copy it by hand.";
    }
  }

  const statusLine = $derived.by(() => {
    if (!status) return "";
    if (status.error) return status.error;
    if (status.listening) return `Listening on 127.0.0.1:${status.port}`;
    return "Off";
  });
</script>

<label class="check">
  <input type="checkbox"
    checked={status?.enabled ?? false}
    disabled={!status || busy}
    onchange={(e) => { const on = e.currentTarget.checked; run(() => mcpSetEnabled(on)); }} />
  <span class="check-box"></span>
  <span>Let coding agents use MuchAI</span>
</label>
<p class="hint">Agents on this computer can create images with your models while MuchAI is open. They cannot change settings or download anything.</p>

{#if status}
  <p class="status" class:bad={!!status.error} class:on={status.listening} role="status">{statusLine}</p>

  <div class="row">
    <div class="dlg-field port">
      <p class="microlabel">Port</p>
      <input class="dlg-input" inputmode="numeric" value={portText}
        disabled={busy}
        oninput={(e) => (portText = e.currentTarget.value)}
        onchange={applyPort} aria-label="Port" />
    </div>
    {#if status.token}
      <div class="dlg-field token">
        <p class="microlabel">Token</p>
        <div class="tokenfield">
          <span class="dlg-input mono masked" aria-label="Token, hidden">{maskToken(status.token)}</span>
          <button class="btn btn-ghost btn-sm" type="button" onclick={() => copy("token", status!.token)}>{copied === "token" ? "Copied" : "Copy"}</button>
          <button class="btn btn-ghost btn-sm" type="button" disabled={busy}
            title="Make a new token. Agents set up with the old one stop working until you paste the new one."
            onclick={() => run(mcpNewToken)}>New token</button>
        </div>
      </div>
    {/if}
  </div>

  {#if status.enabled && status.token}
    <div class="dlg-field">
      <div class="snip-head">
        <p class="microlabel">Claude Code — run once in a terminal</p>
        <button class="btn btn-ghost btn-sm" type="button" onclick={() => copy("claude", claudeCodeCommand(status!.port, status!.token))}>{copied === "claude" ? "Copied" : "Copy"}</button>
      </div>
      <pre class="snip">{claudeCodeCommand(status.port, maskToken(status.token))}</pre>
    </div>
    <div class="dlg-field last">
      <div class="snip-head">
        <p class="microlabel">Opencode — add to opencode.json</p>
        <button class="btn btn-ghost btn-sm" type="button" onclick={() => copy("opencode", opencodeConfig(status!.port, status!.token))}>{copied === "opencode" ? "Copied" : "Copy"}</button>
      </div>
      <pre class="snip">{opencodeConfig(status.port, maskToken(status.token))}</pre>
    </div>
  {/if}
{/if}
{#if error}<p class="err">{error}</p>{/if}

<style>
  .check { margin-top: 2px; }
  .hint { font-size: 11.5px; color: var(--text-muted); margin: 5px 0 0; }
  .status { font-size: 12.5px; color: var(--text-muted); margin: 12px 0 0; }
  .status.on { color: var(--text); }
  .status.bad { color: var(--danger); }
  .row { display: flex; gap: 12px; margin-top: 12px; align-items: flex-end; }
  .row .dlg-field { margin-bottom: 0; }
  .port { width: 96px; flex: none; }
  .token { flex: 1; min-width: 0; }
  .tokenfield { display: flex; gap: 8px; align-items: center; }
  .masked { flex: 1; display: flex; align-items: center; color: var(--text-muted); user-select: none; }
  .dlg-input.mono { font-family: var(--mono); font-size: 12px; }
  .snip-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 14px; }
  .snip-head .microlabel { margin: 0; }
  .snip { font-family: var(--mono); font-size: 11.5px; background: var(--card); border: 1px solid var(--border);
    border-radius: var(--radius-sm); padding: 8px 10px; margin: 6px 0 0; white-space: pre-wrap; word-break: break-all; }
  .dlg-field.last { margin-bottom: 0; }
  .err { font-size: 12px; color: var(--danger); margin: 8px 0 0; }
</style>
