<script lang="ts">
  import { untrack } from "svelte";
  import { get } from "svelte/store";
  import { loras, library, request, selectedModelId } from "../stores";
  import type { LoraInfo, LibraryEntry } from "../types";
  import { mismatched } from "../loraFit";
  import ChipPopover from "./ChipPopover.svelte";
  import { numLabel } from "../workspace";
  import type { Notice } from "./NoticeStrip.svelte";
  import LoraSelector from "./LoraSelector.svelte";

  // The run's LoRAs as chips in the top bar. Everything below the props is
  // LoraPanel's logic, moved unchanged: the startup prune must still wait for
  // the library (see +page.svelte's onMount) or a valid selection is dropped.
  let { onAdd, onEdit, onnotices }: {
    onAdd: () => void;
    onEdit: (lora: LoraInfo) => void;
    onnotices: (n: Notice[]) => void;
  } = $props();

  let entries = $state<LoraInfo[]>([]);
  loras.subscribe((v) => (entries = v));

  let lib = $state<LibraryEntry[]>([]);
  library.subscribe((v) => (lib = v));

  let selId = $state<string | null>(null);
  selectedModelId.subscribe((v) => (selId = v));

  let selected = $state<{ name: string; weight: number }[]>([]);
  request.subscribe((r) => (selected = r.loras));

  const modelFamily = $derived(lib.find((e) => e.id === selId)?.family ?? "");

  function isOn(name: string): boolean {
    return selected.some((s) => s.name === name);
  }
  function weightOf(name: string): number {
    return selected.find((s) => s.name === name)?.weight ?? 1.0;
  }

  // The sidebar shows the run, not the library. Its length tracks what is
  // switched on rather than how many files the user owns, so a fiftieth LoRA
  // costs nothing here.
  const active = $derived(entries.filter((l) => isOn(l.name)));

  function turnOff(l: LoraInfo) {
    request.update((r) => ({ ...r, loras: r.loras.filter((s) => s.name !== l.name) }));
  }
  function setWeight(name: string, weight: number) {
    request.update((r) => ({
      ...r,
      loras: r.loras.map((s) => (s.name === name ? { ...s, weight } : s)),
    }));
  }

  // Whole-word test, not `includes`: a plain substring check would treat the
  // trigger "grain" as already present in "grainy texture" and the chip would
  // silently do nothing. Trigger words routinely contain spaces and regex
  // metacharacters ("35mm photo", "a photo of (x)"), so the needle is escaped.
  function promptHas(prompt: string, word: string): boolean {
    const esc = word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return new RegExp(`(^|[^\\w-])${esc}($|[^\\w-])`, "i").test(prompt);
  }

  // Appending, not inserting at the cursor — see the deviation note in the plan.
  function insertTrigger(word: string) {
    request.update((r) => {
      if (promptHas(r.prompt, word)) return r;
      const p = r.prompt.trimEnd().replace(/,$/, "");
      return { ...r, prompt: p === "" ? word : `${p}, ${word}` };
    });
  }

  let prompt = $state("");
  request.subscribe((r) => (prompt = r.prompt));

  let notice = $state<string | null>(null);

  /** Drop `names` from the run and say so. Returns true if anything changed. */
  function dropSelections(names: Set<string>, all: LoraInfo[], why: string): boolean {
    const dropped = get(request).loras.filter((s) => names.has(s.name));
    if (dropped.length === 0) return false;
    request.update((r) => ({ ...r, loras: r.loras.filter((s) => !names.has(s.name)) }));
    const labels = dropped.map((s) => all.find((l) => l.name === s.name)?.display_name ?? s.name);
    notice = `Turned off ${labels.join(", ")} — ${why}`;
    return true;
  }

  // Prune selections naming a LoRA that isn't in the pool at all. Without this
  // the run is blocked forever: `resolve_selection` rejects the unknown name
  // pre-flight, but the panel only renders rows for LoRAs that are on *and* in
  // the pool, so there is nothing left to clear it with. Reachable by changing
  // models_dir, by an index.json that recovered to empty, or by reusing a
  // gallery item's settings after the LoRA was deleted. Guarded on a non-empty
  // pool so a selection restored at startup isn't pruned against a list that
  // hasn't loaded yet.
  $effect(() => {
    const all = entries;
    if (all.length === 0) return;
    untrack(() => {
      const known = new Set(all.map((l) => l.name));
      const gone = new Set(
        get(request).loras.map((s) => s.name).filter((n) => !known.has(n)),
      );
      if (gone.size === 0) return;
      dropSelections(
        gone,
        all,
        `${gone.size === 1 ? "it is" : "they are"} no longer in your library.`,
      );
    });
  });

  // Switching models never turns anything off. The old behaviour silently
  // un-picked a LoRA the user had deliberately chosen, on the strength of a
  // guessed family. Selections that look wrong are flagged here and in the
  // picker instead, and the run is left to the user.
  const selectedMismatches = $derived(
    active.filter((l) => mismatched(l, modelFamily)).map((l) => l.display_name),
  );

  // Which chip's popover is open, and the chip buttons it anchors to.
  let openId = $state<string | null>(null);
  let anchors = $state<Record<string, HTMLElement>>({});
  const openLora = $derived(active.find((l) => l.id === openId) ?? null);

  // Notices render in the top bar's strip, next to the model notice.
  $effect(() => {
    const list: Notice[] = [];
    if (notice) list.push({ id: "lora-notice", text: notice, ondismiss: () => (notice = null) });
    if (selectedMismatches.length > 0) {
      list.push({
        id: "lora-mismatch",
        text: `${selectedMismatches.join(", ")} ${selectedMismatches.length === 1 ? "was" : "were"} trained for a different model family than the one selected. It may be ignored, or stop the run — turn it off if generation fails.`,
      });
    }
    onnotices(list);
  });
</script>

{#each active as l (l.id)}
  <span class="lchip" class:broken={l.broken} class:open={openId === l.id}>
    <button class="lbody" type="button" bind:this={anchors[l.id]}
      aria-haspopup="dialog" aria-expanded={openId === l.id}
      title="LoRA: {l.display_name} — strength {numLabel(weightOf(l.name))}"
      onclick={() => (openId = openId === l.id ? null : l.id)}>
      {#if l.broken || mismatched(l, modelFamily)}<span class="warn" aria-label="Warning">⚠</span>{/if}
      <span class="lname">{l.display_name}</span>
      <span class="w">{numLabel(weightOf(l.name))}</span>
    </button>
    <button class="off" type="button" title="Turn off {l.display_name}"
      aria-label="Turn off {l.display_name}" onclick={() => turnOff(l)}>✕</button>
  </span>
{/each}

<LoraSelector {onAdd} {onEdit} />

{#if openLora && anchors[openLora.id]}
  {@const l = openLora}
  <ChipPopover anchor={anchors[l.id]} label="{l.display_name} settings" onclose={() => (openId = null)}>
    <div class="ptitle">{l.display_name}</div>
    {#if l.base_model}<p class="basemodel">for {l.base_model}</p>{/if}
    {#if l.broken}
      <p class="brokenmsg">File missing — re-add this LoRA or turn it off.</p>
    {:else}
      {#if mismatched(l, modelFamily)}
        <p class="brokenmsg">Trained for {l.family}; this model is {modelFamily}. You can still try it.</p>
      {/if}
      <div class="strength">
        <input class="slider" type="range" min="0" max="2" step="0.05"
          aria-label="{l.display_name} strength" value={weightOf(l.name)}
          oninput={(e) => setWeight(l.name, Number(e.currentTarget.value))} />
        <span class="weight">{weightOf(l.name).toFixed(2)}</span>
      </div>
      {#if l.trigger_words.length > 0}
        <div class="chips">
          <span class="chiplabel">triggers:</span>
          {#each l.trigger_words as w}
            <button class="chip" class:used={promptHas(prompt, w)} type="button"
              title={promptHas(prompt, w) ? "Already in your prompt" : "Add to prompt"}
              onclick={() => insertTrigger(w)}>{w}</button>
          {/each}
        </div>
      {/if}
    {/if}
    <div class="pfoot">
      <button class="linkbtn" type="button" onclick={() => { openId = null; onEdit(l); }}>Edit…</button>
    </div>
  </ChipPopover>
{/if}

<style>
  .lchip { display:inline-flex; align-items:center; min-width:0; max-width:100%; height:32px;
    border-radius:16px; background:var(--card); border:1px solid var(--border); }
  .lchip:hover, .lchip.open { border-color:var(--border-strong); }
  .lchip.broken { opacity:.65; }
  .lbody { display:flex; align-items:center; gap:6px; min-width:0; height:100%; padding:0 4px 0 12px;
    background:transparent; border:none; color:var(--text); font:inherit; font-size:12.5px; cursor:pointer;
    border-radius:16px 0 0 16px; }
  .lname { min-width:0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; font-weight:550; }
  .w { flex:0 0 auto; color:var(--text-muted); font-variant-numeric:tabular-nums; }
  .warn { flex:0 0 auto; color:var(--warn); }
  .off { flex:0 0 auto; width:26px; height:100%; display:grid; place-items:center; cursor:pointer;
    background:transparent; border:none; color:var(--text-faint); font:inherit; font-size:11px;
    border-radius:0 16px 16px 0; }
  .off:hover { color:var(--danger); background:var(--card-hover); }

  .ptitle { font-weight:600; font-size:13.5px; margin-bottom:2px; overflow-wrap:anywhere; }
  .basemodel { margin:0 0 6px; font-size:11px; color:var(--text-muted); overflow-wrap:anywhere; }
  .brokenmsg { margin:4px 0 6px; font-size:12px; color:var(--warn); }
  .strength { display:flex; align-items:center; gap:8px; margin-top:8px; }
  .slider { flex:1 1 auto; min-width:160px; accent-color:var(--accent); cursor:pointer; }
  .weight { flex:0 0 auto; font-size:12px; color:var(--text-muted); font-variant-numeric:tabular-nums; }
  .chips { display:flex; flex-wrap:wrap; gap:5px; margin:10px 0 0; align-items:center; }
  .chiplabel { font-size:11px; color:var(--text-muted); }
  .chip { background:var(--card); border:1px solid var(--border); border-radius:999px;
    color:var(--text-muted); font:inherit; font-size:11.5px; padding:2px 9px; cursor:pointer; }
  .chip:hover { background:var(--card-hover); color:var(--text); border-color:var(--border-strong); }
  /* Already in the prompt — clicking is a deliberate no-op, so say so visually. */
  .chip.used { border-color:var(--accent); color:var(--accent); }
  .pfoot { display:flex; justify-content:flex-end; margin-top:10px; }
  .linkbtn { background:transparent; border:none; color:var(--link); font:inherit; font-size:12.5px; cursor:pointer; padding:2px 0; }
  .linkbtn:hover { text-decoration:underline; }
</style>
