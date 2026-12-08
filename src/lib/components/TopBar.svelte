<script lang="ts">
  import type { Snippet } from "svelte";
  import { engineUpdateTag, modelNotice } from "../stores";
  import type { LibraryEntry, LoraInfo } from "../types";
  import ModelSelector from "./ModelSelector.svelte";
  import LoraChips from "./LoraChips.svelte";
  import ThemeToggle from "./ThemeToggle.svelte";
  import NoticeStrip, { type Notice } from "./NoticeStrip.svelte";

  // Row 1: what the run is made of (model, LoRAs) plus the app icons.
  // Row 2 (`children`): the run settings. Then any notices, full width.
  let { onHelp, onPrefs, onNewModel, onEditModel, onAddLora, onEditLora, children }: {
    onHelp: () => void;
    onPrefs: () => void;
    onNewModel: () => void;
    onEditModel: (e: LibraryEntry) => void;
    onAddLora: () => void;
    onEditLora: (l: LoraInfo) => void;
    children?: Snippet;
  } = $props();

  let loraNotices = $state<Notice[]>([]);
  const notices = $derived<Notice[]>([
    ...($modelNotice ? [{ id: "model", text: $modelNotice, ondismiss: () => modelNotice.set(null) }] : []),
    ...loraNotices,
  ]);
</script>

<header class="topbar">
  <div class="row">
    <h1 class="brand">Much<span class="ai">AI</span></h1>
    <div class="ingredients">
      <ModelSelector onNew={onNewModel} onEdit={onEditModel} />
      <LoraChips onAdd={onAddLora} onEdit={onEditLora} onnotices={(n) => (loraNotices = n)} />
    </div>
    <div class="hdr-actions">
      <button class="iconbtn" aria-label="Help" title="Help (F1)" onclick={onHelp}>?</button>
      <button class="iconbtn" aria-label="Preferences"
        title={$engineUpdateTag ? "Preferences — engine update available" : "Preferences"}
        onclick={onPrefs}>⚙{#if $engineUpdateTag}<span class="dot" aria-hidden="true"></span>{/if}</button>
      <ThemeToggle />
    </div>
  </div>
  {#if children}{@render children()}{/if}
  <NoticeStrip {notices} />
</header>

<style>
  .topbar { flex:0 0 auto; border-bottom:1px solid var(--border); background:var(--bg); }
  .row { display:flex; align-items:center; gap:10px; padding:8px 12px; min-width:0; }
  .brand { flex:0 0 auto; margin:0 4px 0 2px; font-size:16px; font-weight:650; letter-spacing:-.01em; }
  .brand .ai { color:var(--accent); }
  /* Chips wrap onto more lines rather than scroll; each chip ellipsizes its own
     name only when it alone is wider than the row. */
  .ingredients { flex:1 1 auto; min-width:0; display:flex; flex-wrap:wrap; align-items:center; gap:6px; }
  .hdr-actions { flex:0 0 auto; display:flex; align-items:center; gap:4px; }
  .iconbtn { position:relative; width:30px; height:30px; border-radius:8px; display:grid; place-items:center;
    color:var(--text-muted); cursor:pointer; font:inherit; font-size:14px;
    background:transparent; border:1px solid transparent; }
  .iconbtn:hover { background:var(--card-hover); color:var(--text); }
  /* The whole engine-update notification: a dot riding the gear. */
  .dot { position:absolute; top:4px; right:4px; width:6px; height:6px;
    border-radius:50%; background:var(--accent); }
</style>
