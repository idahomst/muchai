<script lang="ts">
  import { request } from "../stores";
  import { showNegativeToggle } from "../workspace";
  import RefImagePanel from "./RefImagePanel.svelte";
  import PromptPanel from "./PromptPanel.svelte";
  import GenerateBar from "./GenerateBar.svelte";

  // The writing area under the image: picture slot, prompt, the negative
  // prompt toggle and Generate. The negative prompt only exists while CFG > 1
  // (at CFG 1 the engine ignores it); hiding it never clears its text.
  let negOpen = $state(false);
  let dragOver = $state(false);
  const negAvailable = $derived(showNegativeToggle($request.cfg_scale));
</script>

<section class="composer" class:over={dragOver} aria-label="Compose">
  <div class="row">
    <RefImagePanel ondragstate={(o) => (dragOver = o)} />
    <div class="prompt"><PromptPanel {negOpen} /></div>
  </div>
  <div class="foot">
    {#if negAvailable}
      <button class="negtoggle" type="button" aria-expanded={negOpen} onclick={() => (negOpen = !negOpen)}>
        <span aria-hidden="true">{negOpen ? "▾" : "▸"}</span> Negative prompt
        {#if !negOpen && $request.negative_prompt.trim()}<span class="set">· set</span>{/if}
      </button>
    {/if}
    <div class="gen"><GenerateBar /></div>
  </div>
</section>

<style>
  .composer { flex:0 0 auto; display:flex; flex-direction:column; gap:8px; padding:10px 12px;
    background:var(--surface); border:1px solid var(--border); border-radius:var(--radius); }
  .composer.over { border-color:var(--accent); box-shadow:0 0 0 3px var(--accent-soft); }
  .row { display:flex; gap:12px; align-items:flex-start; min-width:0; }
  .prompt { flex:1 1 auto; min-width:0; }
  .foot { display:flex; align-items:flex-end; gap:12px; min-width:0; }
  .negtoggle { flex:0 0 auto; height:36px; background:transparent; border:none; padding:0 2px;
    color:var(--link); font:inherit; font-size:12.5px; cursor:pointer; white-space:nowrap; }
  .negtoggle:hover { text-decoration:underline; }
  .set { color:var(--text-muted); }
  .gen { flex:1 1 auto; min-width:0; }
</style>
