<script lang="ts">
  import { currentItem, settings, request, selectedModelId, loras,
           pendingRun, viewingLive, toggleParamsExpanded } from "$lib/stores";
  import { pickRefImage } from "$lib/api";
  import { SAMPLERS, modelLabel } from "$lib/types";
  import type { LoraSelection } from "$lib/types";

  let busy = $state(false);
  let error = $state<string | null>(null);

  /** Whether the image area is showing the run in flight rather than a settled
   *  image. Parameters follows the same selection the filmstrip does — showing
   *  the previously-viewed image's settings beside a draft describes the wrong
   *  picture. */
  const live = $derived($viewingLive && $pendingRun !== null);
  /** The request Parameters is describing: the one being generated, or the one
   *  behind the selected gallery image. Null when there is neither. */
  const shown = $derived(live ? $pendingRun : ($currentItem?.request ?? null));

  // Brief confirmation on the Load button. Without it the click looks inert:
  // the panel that changed is on the other side of the window.
  let justLoaded = $state(false);
  let loadedTimer: ReturnType<typeof setTimeout> | undefined;

  /** Copy this image's settings into the settings bar and the prompt. Explicit, never automatic —
   *  selecting an image is for looking at it, and silently overwriting a
   *  half-composed prompt to do that was the old behaviour. */
  function load() {
    const item = $currentItem;
    if (!item) return;
    // A replay is ad-hoc: keep the frozen ModelRef verbatim rather than
    // re-resolving it against a manifest that may have changed since.
    request.set({ ...item.request, model_id: null });
    selectedModelId.set(null);
    justLoaded = true;
    clearTimeout(loadedTimer);
    loadedTimer = setTimeout(() => (justLoaded = false), 1600);
  }

  // The engine tag is the pool filename; show the label the user knows it by.
  function loraLabel(s: LoraSelection): string {
    const name = $loras.find((l) => l.name === s.name)?.display_name ?? s.name;
    return `${name} @ ${s.weight.toFixed(2)}`;
  }

  // Whether each reference of the *shown* item still resolves. Keyed by path so
  // a stale answer can never be painted next to a different image. Null = not
  // checked yet, which renders as plain text rather than as either verdict.
  let refStatus = $state<Record<string, boolean>>({});
  $effect(() => {
    const paths = shown?.ref_images ?? [];
    if (paths.length === 0) return;
    for (const p of paths) {
      if (p in refStatus) continue;
      pickRefImage(p)
        .then(() => (refStatus = { ...refStatus, [p]: true }))
        .catch(() => (refStatus = { ...refStatus, [p]: false }));
    }
  });

  const basename = (p: string) => p.split(/[/\\]/).pop() ?? p;

  const samplerLabel = (v: string) =>
    SAMPLERS.find((s) => s.value === v)?.label ?? v;

  // Collapsed by default; a not-yet-loaded config is treated as collapsed.
  const expanded = $derived($settings?.params_expanded ?? false);

  async function toggle() {
    if (busy) return;
    busy = true;
    error = null;
    try {
      await toggleParamsExpanded();
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

</script>

{#if shown && expanded}
  {@const r = shown}
  <!-- A random seed is only decided by the engine, so mid-run there is no
       number to show — "-1" would read as if that were the seed used. -->
  {@const seedText = live && r.seed < 0 ? "random" : String(r.seed)}
  <div class="params">
    <div class="top">
      <span class="ttl">Image details</span>
      <span class="src">{live ? "generating now" : "from this image"}</span>
      <!-- Hidden mid-run: these settings came from the bars and prompt, so
           loading them back does nothing. -->
      {#if !live}
        <button class="load" onclick={load}
                title="Copy these settings into the settings bar and the prompt">
          {justLoaded ? "Loaded ✓" : "Load"}
        </button>
      {/if}
      <button class="close" onclick={toggle} disabled={busy}
              aria-label="Close image details" title="Close image details">✕</button>
    </div>
    {#if expanded}
      <div class="grid">
        <div class="kv"><span class="k">Model</span><span class="v mono" title={modelLabel(r.model)}>{modelLabel(r.model)}</span></div>
        <div class="kv"><span class="k">Seed</span><span class="v mono">{seedText}</span></div>
        <div class="kv"><span class="k">Steps</span><span class="v">{r.steps}</span></div>
        <div class="kv"><span class="k">CFG</span><span class="v">{r.cfg_scale}</span></div>
        <div class="kv"><span class="k">Sampler</span><span class="v">{samplerLabel(r.sampler)}</span></div>
        <div class="kv"><span class="k">Size</span><span class="v">{r.width}×{r.height}</span></div>
        <div class="kv"><span class="k">Format</span><span class="v">{r.output_format.toUpperCase()}</span></div>
        {#if r.loras.length > 0}
          <div class="kv wide"><span class="k">LoRAs</span><span class="v">{r.loras.map(loraLabel).join(", ")}</span></div>
        {/if}
        {#if r.ref_images.length > 0}
          <div class="kv wide">
            <span class="k">Editing</span>
            <span class="v">
              {#each r.ref_images as p (p)}
                <span class="ref" class:gone={refStatus[p] === false} title={p}>
                  {basename(p)}{#if refStatus[p] === false} <em>(file missing)</em>{/if}
                </span>
              {/each}
            </span>
          </div>
        {/if}
        <div class="kv wide">
          <span class="k">{r.ref_images.length > 0 ? "Instruction" : "Prompt"}</span>
          <span class="v">{r.prompt}</span>
        </div>
        {#if r.negative_prompt}
          <div class="kv wide"><span class="k">Negative</span><span class="v">{r.negative_prompt}</span></div>
        {/if}
      </div>
    {/if}
    {#if error}<span class="err">{error}</span>{/if}
  </div>
{/if}

<style>
  /* An overlay over the lower part of the image (mounted inside ImagePreview),
     opened with the ⓘ on the image's toolbar. Opaque, so text never sits on
     image pixels. */
  .params { position:absolute; left:12px; right:12px; bottom:12px; z-index:2; max-height:60%;
    overflow-y:auto; box-sizing:border-box; background:var(--dialog-bg);
    border:1px solid var(--border-strong); border-radius:var(--radius);
    box-shadow:0 10px 30px var(--overlay-soft);
    padding:.6rem .8rem; display:flex; flex-direction:column; gap:.55rem;
    scrollbar-width:thin; scrollbar-color:var(--border-strong) transparent; }
  .top { display:flex; align-items:center; gap:.6rem; }
  .load { flex:0 0 auto; background:var(--card); border:1px solid var(--border);
    color:var(--text-muted); border-radius:var(--radius-sm); font:inherit;
    font-size:11.5px; font-weight:600; padding:3px 10px; cursor:pointer; white-space:nowrap; }
  .load:hover { background:var(--card-hover); color:var(--text); border-color:var(--border-strong); }
  .close { flex:0 0 auto; width:24px; height:24px; display:grid; place-items:center; border-radius:6px;
    background:transparent; border:none; color:var(--text-muted); cursor:pointer; font:inherit; font-size:12px; }
  .close:hover { background:var(--card-hover); color:var(--text); }
  .ttl { color:var(--text-muted); font-size:11px; letter-spacing:.03em; text-transform:uppercase; font-weight:600; flex:0 0 auto; }
  .src { margin-left:auto; font-size:11px; color:var(--text-faint); }
  .grid { display:grid; grid-template-columns:repeat(3,1fr); gap:4px 24px; }
  .kv { display:flex; gap:10px; font-size:12.5px; padding:2px 0; min-width:0; }
  .kv .k { color:var(--text-faint); min-width:54px; flex:0 0 auto; }
  .kv .v { color:var(--text-muted); font-variant-numeric:tabular-nums;
    overflow:hidden; text-overflow:ellipsis; white-space:nowrap; min-width:0; }
  .kv .v.mono { font-family:var(--mono); font-size:11.5px; }
  .kv.wide { grid-column:1 / -1; }
  .kv.wide .v { color:var(--text); white-space:normal; word-break:break-word; }
  .ref { margin-right:10px; }
  .ref.gone { text-decoration:line-through; color:var(--text-faint); }
  .ref.gone em { font-style:normal; text-decoration:none; color:var(--warn); }
  .err { color:var(--danger); font-size:.78rem; }
</style>
