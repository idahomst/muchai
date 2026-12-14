<script lang="ts">
  import {
    downloadBusy, downloadLabel, downloadKind, downloadProgress, downloadError,
    catalogQueue, engineInstalling, enginePct, engineError,
  } from "../stores";
  import { cancelDownload } from "../api";
  import { taskLine, type TaskTarget } from "../taskStatus";

  let { onOpen }: { onOpen: (target: TaskTarget) => void } = $props();

  const line = $derived(taskLine({
    download: {
      busy: $downloadBusy, label: $downloadLabel, kind: $downloadKind,
      progress: $downloadProgress, queued: $catalogQueue.length, error: $downloadError,
    },
    engine: { installing: $engineInstalling, pct: $enginePct, error: $engineError },
  }));

  const openTitle = (t: TaskTarget) =>
    t === "engine" ? "Open Preferences" : t === "lora" ? "Open Add LoRA" : "Open Add model";

  function dismiss(t: TaskTarget) {
    if (t === "engine") engineError.set(null);
    else downloadError.set(null);
  }
</script>

<!-- Lives in the status bar so it can never cover the composer or Generate,
     which the floating toasts it replaced did. -->
{#if line.kind === "running"}
  <span class="task run" class:eng={line.target === "engine"}>
    <button class="open" title="{line.name}{line.queued > 0 ? ` · ${line.queued} queued` : ""} — {openTitle(line.target)}" onclick={() => onOpen(line.target)}>
      <span class="glyph" aria-hidden="true">⬇</span>
      <span class="name">{line.title}</span>
      <span class="bar"><i class:indet={line.pct === null} style:width={line.pct !== null ? line.pct + "%" : undefined}></i></span>
      {#if line.pct !== null}<span class="pct">{line.pct}%</span>{/if}
      {#if line.queued > 0}<span class="queued"><span class="long">· {line.queued} queued</span><span class="short">+{line.queued}</span></span>{/if}
    </button>
    <button class="act" onclick={() => cancelDownload().catch(() => {})}>Cancel</button>
  </span>
{:else if line.kind !== "none"}
  <span class="task" class:err={line.kind === "failed"}>
    <button class="open" title="{line.error} — {openTitle(line.target)}" onclick={() => onOpen(line.target)}>
      <span class="glyph" aria-hidden="true">{line.kind === "failed" ? "⚠" : "⬇"}</span>
      <span class="name">{line.title}</span>
    </button>
    <button class="act x" aria-label="Dismiss" title="Dismiss" onclick={() => dismiss(line.target)}>✕</button>
  </span>
{/if}

<style>
  .task { display:inline-flex; align-items:center; gap:6px; flex-shrink:0; }
  .open { display:inline-flex; align-items:center; gap:7px; font:inherit; color:var(--text);
    background:none; border:none; padding:0; cursor:pointer; }
  .name { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  /* Narrow window (the status bar is the container): the name gives way, never
     the percent, the queue or Cancel. The tooltip keeps it whole. */
  .queued .short { display:none; }
  @container (max-width: 1000px) {
    .task.run .name { max-width:10ch; }
    .task.run.eng .name { max-width:none; }
    .task .name { max-width:23ch; }
    .task.run .bar { width:40px; }
    .queued .long { display:none; }
    .queued .short { display:inline; }
  }
  .open:hover .name { text-decoration:underline; }
  .task.err .open { color:var(--danger); }
  .glyph { color:var(--text-faint); }
  .task.err .glyph { color:var(--danger); }
  .bar { width:60px; height:5px; border-radius:3px; background:var(--card); overflow:hidden; }
  .bar i { display:block; height:100%; border-radius:3px; background:var(--accent); transition:width .15s linear; }
  .bar i.indet { width:35%; animation:slide 1.1s ease-in-out infinite; }
  @keyframes slide { 0% { margin-left:-35%; } 100% { margin-left:100%; } }
  .pct { display:inline-block; min-width:4ch; text-align:right; font-variant-numeric:tabular-nums; }
  .queued { color:var(--text-muted); }
  .act { font:inherit; font-size:11px; cursor:pointer; color:var(--text-muted);
    border:1px solid var(--border); border-radius:5px; background:transparent; padding:1px 7px; }
  .act:hover { color:var(--text); }
  .act.x { border:none; padding:0 3px; }
</style>
