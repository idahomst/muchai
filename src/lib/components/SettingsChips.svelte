<script lang="ts">
  import { request, selectedModelId, settings, refSuggestedSize } from "../stores";
  import { SAMPLERS, FORMATS } from "../types";
  import type { GenDefaults } from "../types";
  import { recommendedSettings, setSettings } from "../api";
  import { HELP } from "../helpText";
  import { sizeLabel, seedLabel, numLabel, sizeFromPicture, SIZE_PRESETS, parseSeed } from "../workspace";
  import NumberStepper from "./NumberStepper.svelte";
  import ChipPopover from "./ChipPopover.svelte";

  // Row 2 of the top bar: every run setting as a chip showing its value, the
  // control behind a click. Logic moved from SettingsPanel (recommended
  // settings, seed handling), now in runes.

  type Key = "size" | "steps" | "cfg" | "sampler" | "seed" | "batch" | "format";
  let open = $state<Key | null>(null);
  let anchors = $state<Partial<Record<Key, HTMLElement>>>({});
  function toggle(k: Key) { open = open === k ? null : k; }
  function close() { open = null; }

  // Recommended settings for the current model (null → the family has no
  // preset, so the link is hidden). Re-fetched only when the model changes.
  let recommended = $state<GenDefaults | null>(null);
  let lastId: string | null = null;
  $effect(() => {
    const id = $selectedModelId;
    if (id !== lastId) {
      lastId = id;
      void loadRecommended(id);
    }
  });
  async function loadRecommended(id: string | null) {
    if (!id) { recommended = null; return; }
    try {
      const res = await recommendedSettings(id);
      if (id === lastId) recommended = res;   // discard a stale fetch (a501753)
    } catch {
      if (id === lastId) recommended = null;
    }
  }
  function applyRecommended() {
    const r = recommended;
    if (!r) return;
    request.update((req) => {
      // With a reference picture the size is not a free choice: it was matched
      // to the picture, and the family's square default is how an edit comes
      // back stretched. Everything else still applies.
      const size = req.ref_images.length > 0 ? {} : { width: r.width, height: r.height };
      return { ...req, steps: r.steps, cfg_scale: r.cfg_scale, sampler: r.sampler, ...size };
    });
  }

  // ⟳ pins a fresh concrete seed (reproducible), unlike the -1 "random each
  // run" sentinel.
  function randomizeSeed() { $request.seed = Math.floor(Math.random() * 1_000_000_000); }
  // The typed seed counts as soon as it parses, so Ctrl+Enter mid-typing and
  // an outside click (which closes the popover before the field blurs) both
  // keep it. Only an empty field waits for commit, where it becomes -1.
  function onSeedInput(e: Event) {
    const n = parseSeed((e.currentTarget as HTMLInputElement).value);
    if (n !== null) $request.seed = n;
  }
  // Clearing the field would leave the store non-numeric; empty → -1.
  function onSeedCommit(e: Event) {
    const raw = (e.currentTarget as HTMLInputElement).value;
    if (raw === "") { $request.seed = -1; return; }
    const n = Number(raw);
    if (!Number.isNaN(n)) $request.seed = Math.trunc(n);
  }

  // The size marker: only while the size is still exactly what the attached
  // picture suggested.
  const suggestion = $derived(
    $refSuggestedSize && $request.ref_images[0] === $refSuggestedSize.path ? $refSuggestedSize : null,
  );
  const fromPicture = $derived(sizeFromPicture($request.width, $request.height, suggestion));

  const samplerLabel = $derived(SAMPLERS.find((s) => s.value === $request.sampler)?.label ?? $request.sampler);
  const formatLabel = $derived(FORMATS.find((f) => f.value === $request.output_format)?.label ?? $request.output_format);

  // Optimistic, rolled back if the config cannot be written — the same
  // pattern as the image-details toggle.
  const historyVisible = $derived($settings?.history_visible ?? true);
  async function toggleHistory() {
    const prev = $settings;
    if (!prev) return;
    const next = { ...prev, history_visible: !(prev.history_visible ?? true) };
    settings.set(next);
    try { await setSettings(next); } catch { settings.set(prev); }
  }
</script>

<div class="row2">
  <div class="chips">
    <button class="chip" type="button" bind:this={anchors.size} onclick={() => toggle("size")}
      aria-haspopup="dialog" aria-expanded={open === "size"}
      title={fromPicture ? "Size matched to your picture" : "Image size"}>
      {#if fromPicture}<span class="pic" aria-label="Matched to your picture">🖼</span>{/if}{sizeLabel($request.width, $request.height)}
    </button>
    <button class="chip" type="button" bind:this={anchors.steps} onclick={() => toggle("steps")}
      aria-haspopup="dialog" aria-expanded={open === "steps"}><span class="k">Steps</span> {$request.steps}</button>
    <button class="chip" type="button" bind:this={anchors.cfg} onclick={() => toggle("cfg")}
      aria-haspopup="dialog" aria-expanded={open === "cfg"}><span class="k">CFG</span> {numLabel($request.cfg_scale)}</button>
    <button class="chip" type="button" bind:this={anchors.sampler} onclick={() => toggle("sampler")}
      aria-haspopup="dialog" aria-expanded={open === "sampler"} title="Sampler">{samplerLabel}</button>
    <span class="group">
      <button class="chip left" type="button" bind:this={anchors.seed} onclick={() => toggle("seed")}
        aria-haspopup="dialog" aria-expanded={open === "seed"}>{seedLabel($request.seed)}</button>
      <button class="chip right" type="button" title="Randomize seed" aria-label="Randomize seed"
        onclick={randomizeSeed}>⟳</button>
    </span>
    <button class="chip" type="button" bind:this={anchors.batch} onclick={() => toggle("batch")}
      aria-haspopup="dialog" aria-expanded={open === "batch"}><span class="k">Batch</span> {$request.batch_count}</button>
    <button class="chip" type="button" bind:this={anchors.format} onclick={() => toggle("format")}
      aria-haspopup="dialog" aria-expanded={open === "format"} title="Output format">{formatLabel}</button>
    {#if recommended}
      <button class="linkbtn" type="button" onclick={applyRecommended}>Use recommended</button>
    {/if}
  </div>
  <button class="iconbtn" class:on={historyVisible} type="button"
    aria-label={historyVisible ? "Hide history" : "Show history"} aria-pressed={historyVisible}
    title={historyVisible ? "Hide history" : "Show history"} onclick={toggleHistory}>▥</button>
</div>

{#if open === "size" && anchors.size}
  <ChipPopover anchor={anchors.size} label="Image size" onclose={close}>
    <div class="pair">
      <label class="f"><span class="flabel">Width</span>
        <NumberStepper id="width" ariaLabel="Width" min={64} max={2048} step={64} bind:value={$request.width} /></label>
      <label class="f"><span class="flabel">Height</span>
        <NumberStepper id="height" ariaLabel="Height" min={64} max={2048} step={64} bind:value={$request.height} /></label>
    </div>
    <div class="presets">
      {#each SIZE_PRESETS as p}
        <button class="preset" type="button" class:on={$request.width === p.width && $request.height === p.height}
          onclick={() => { $request.width = p.width; $request.height = p.height; }}>
          {p.label} <span class="dim">{p.width}×{p.height}</span></button>
      {/each}
    </div>
    {#if fromPicture && suggestion}
      <p class="note">Size matched to your picture — {suggestion.width}×{suggestion.height}</p>
    {/if}
    <p class="help">{HELP.width}</p>
  </ChipPopover>
{:else if open === "steps" && anchors.steps}
  <ChipPopover anchor={anchors.steps} label="Steps" onclose={close}>
    <NumberStepper id="steps" ariaLabel="Steps" min={1} max={150} step={1} bind:value={$request.steps} />
    <p class="help">{HELP.steps}</p>
  </ChipPopover>
{:else if open === "cfg" && anchors.cfg}
  <ChipPopover anchor={anchors.cfg} label="CFG" onclose={close}>
    <NumberStepper id="cfg" ariaLabel="CFG" min={1} max={30} step={0.5} bind:value={$request.cfg_scale} />
    <p class="help">{HELP.cfg}</p>
  </ChipPopover>
{:else if open === "sampler" && anchors.sampler}
  <ChipPopover anchor={anchors.sampler} label="Sampler" onclose={close}>
    <select id="sampler" class="select" bind:value={$request.sampler}>
      {#each SAMPLERS as s}<option value={s.value}>{s.label}</option>{/each}
    </select>
    <p class="help">{HELP.sampler}</p>
  </ChipPopover>
{:else if open === "seed" && anchors.seed}
  <ChipPopover anchor={anchors.seed} label="Seed" onclose={close}>
    <div class="num">
      <input class="val" id="seed" type="number" aria-label="Seed" value={$request.seed} oninput={onSeedInput} onchange={onSeedCommit} />
      <button type="button" class="stp" title="Randomize seed" aria-label="Randomize seed" onclick={randomizeSeed}>⟳</button>
    </div>
    <p class="help">{HELP.seed}</p>
  </ChipPopover>
{:else if open === "batch" && anchors.batch}
  <ChipPopover anchor={anchors.batch} label="Batch" onclose={close}>
    <NumberStepper id="batch" ariaLabel="Batch" min={1} max={8} step={1} bind:value={$request.batch_count} />
    <p class="help">{HELP.batch}</p>
  </ChipPopover>
{:else if open === "format" && anchors.format}
  <ChipPopover anchor={anchors.format} label="Output format" onclose={close}>
    <select id="format" class="select" bind:value={$request.output_format}>
      {#each FORMATS as f}<option value={f.value}>{f.label}</option>{/each}
    </select>
    <p class="help">{HELP.format}</p>
  </ChipPopover>
{/if}

<style>
  .row2 { display:flex; align-items:center; gap:10px; padding:0 12px 8px; min-width:0; }
  .chips { flex:1 1 auto; min-width:0; display:flex; flex-wrap:wrap; align-items:center; gap:6px; }
  .chip { height:28px; padding:0 11px; border-radius:14px; cursor:pointer; white-space:nowrap;
    background:var(--card); border:1px solid var(--border); color:var(--text);
    font:inherit; font-size:12.5px; font-variant-numeric:tabular-nums; }
  .chip:hover, .chip[aria-expanded="true"] { border-color:var(--border-strong); background:var(--card-hover); }
  .k { color:var(--text-muted); }
  .pic { margin-right:5px; }
  .group { display:inline-flex; }
  .chip.left { border-radius:14px 0 0 14px; padding-right:8px; }
  .chip.right { border-radius:0 14px 14px 0; border-left:none; padding:0 9px; color:var(--text-muted); }
  .chip.right:hover { color:var(--text); }
  .linkbtn { background:transparent; border:none; color:var(--link); font:inherit; font-size:12.5px;
    cursor:pointer; padding:0 4px; white-space:nowrap; }
  .linkbtn:hover { text-decoration:underline; }
  .iconbtn { flex:0 0 auto; width:30px; height:28px; border-radius:8px; display:grid; place-items:center;
    color:var(--text-muted); cursor:pointer; font:inherit; font-size:15px;
    background:transparent; border:1px solid transparent; }
  .iconbtn:hover { background:var(--card-hover); color:var(--text); }
  .iconbtn.on { color:var(--accent); }

  /* Popover contents (rendered inside ChipPopover's portalled box; scoped
     styles still apply because the nodes are authored here). */
  .pair { display:grid; grid-template-columns:1fr 1fr; gap:10px; }
  .f { display:flex; flex-direction:column; gap:5px; min-width:0; }
  .flabel { font-size:11px; letter-spacing:.03em; text-transform:uppercase; font-weight:600; color:var(--text-muted); }
  .presets { display:flex; flex-wrap:wrap; gap:5px; margin-top:10px; }
  .preset { background:var(--card); border:1px solid var(--border); border-radius:999px; color:var(--text);
    font:inherit; font-size:11.5px; padding:3px 9px; cursor:pointer; }
  .preset:hover { background:var(--card-hover); border-color:var(--border-strong); }
  .preset.on { border-color:var(--accent); }
  .dim { color:var(--text-muted); font-variant-numeric:tabular-nums; }
  .note { margin:10px 0 0; padding:6px 8px; border-radius:var(--radius-sm); font-size:12px;
    background:var(--accent-soft); color:var(--text); }
  .help { margin:10px 0 0; font-size:12px; line-height:1.45; color:var(--text-muted); max-width:340px; }
  .select { width:100%; min-width:200px; background:var(--card); border:1px solid var(--border);
    border-radius:var(--radius-sm); color:var(--text); font:inherit; font-size:13px; padding:8px 10px; cursor:pointer; }
  .select:focus { outline:none; border-color:var(--accent); box-shadow:0 0 0 3px var(--accent-soft); }
  .num { display:flex; align-items:center; background:var(--card); border:1px solid var(--border);
    border-radius:var(--radius-sm); overflow:hidden; min-width:220px; }
  .num:focus-within { border-color:var(--accent); box-shadow:0 0 0 3px var(--accent-soft); }
  .val { flex:1; min-width:0; background:none; border:none; color:var(--text); font:inherit;
    font-size:13px; padding:8px 10px; outline:none; font-variant-numeric:tabular-nums; }
  .val::-webkit-inner-spin-button, .val::-webkit-outer-spin-button { -webkit-appearance:none; margin:0; }
  .val { -moz-appearance:textfield; appearance:textfield; }
  .stp { width:32px; align-self:stretch; display:grid; place-items:center; color:var(--text-muted);
    cursor:pointer; font-size:14px; background:transparent; border:none; border-left:1px solid var(--border); }
  .stp:hover { background:var(--card-hover); color:var(--text); }
</style>
