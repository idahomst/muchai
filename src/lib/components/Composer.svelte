<script lang="ts">
  import { request } from "../stores";
  import { negativeIgnored } from "../workspace";
  import RefImagePanel from "./RefImagePanel.svelte";
  import PromptPanel from "./PromptPanel.svelte";
  import GenerateBar from "./GenerateBar.svelte";

  // The writing area under the image: picture slot, prompt, the negative
  // prompt toggle and Generate. The negative prompt is always available; at
  // CFG 1 the engine ignores it, so it is shown grayed. Collapsing it never
  // clears its text.
  let negOpen = $state(false);
  let dragOver = $state(false);
  const ignored = $derived(negativeIgnored($request.cfg_scale));
</script>

<section class="composer" class:over={dragOver} aria-label="Compose">
  <div class="row">
    <RefImagePanel ondragstate={(o) => (dragOver = o)} />
    <div class="prompt"><PromptPanel {negOpen} /></div>
  </div>
  <div class="foot">
    <button class="negtoggle" class:ignored type="button" aria-expanded={negOpen}
      title={ignored ? "Ignored at CFG 1 — raise CFG to use it" : undefined}
      onclick={() => (negOpen = !negOpen)}>
      <span aria-hidden="true">{negOpen ? "▾" : "▸"}</span> Negative prompt
      {#if !negOpen && $request.negative_prompt.trim()}<span class="set">· set</span>{/if}
    </button>
    <div class="gen"><GenerateBar /></div>
  </div>
</section>

<style>
  /* The last line of defence against page scroll: when the image is at its
     minimum and the foot carries messages, the composer may shrink, and it is
     the writing row that gives way (scrolling inside itself) — never the foot,
     so Generate and any error stay on screen. PromptPanel's cap normally makes
     this unnecessary. */
  .composer { flex:0 1 auto; min-height:0; display:flex; flex-direction:column; gap:8px; padding:10px 12px;
    background:var(--surface); border:1px solid var(--border); border-radius:var(--radius); }
  .composer.over { border-color:var(--accent); box-shadow:0 0 0 3px var(--accent-soft); }
  /* 3px of padding (cancelled by the margin) keeps the textarea's focus ring
     inside the scroll box's clip. */
  .row { flex:1 1 auto; min-height:64px; overflow-y:auto; display:flex; gap:12px; align-items:flex-start;
    min-width:0; padding:3px; margin:-3px; scrollbar-width:thin; scrollbar-color:var(--border-strong) transparent; }
  .prompt { flex:1 1 auto; min-width:0; }
  /* The foot shrinks too (down to the Generate row): its message area
     scrolls. Between them, the writing row and the foot share the squeeze. */
  .foot { flex:0 1 auto; min-height:44px; display:flex; align-items:stretch; gap:12px; min-width:0; }
  .negtoggle { flex:0 0 auto; align-self:flex-end; height:36px; background:transparent; border:none; padding:0 2px;
    color:var(--link); font:inherit; font-size:12.5px; cursor:pointer; white-space:nowrap; }
  .negtoggle:hover { text-decoration:underline; }
  .negtoggle.ignored { color:var(--text-faint); }
  .set { color:var(--text-muted); }
  .gen { flex:1 1 auto; min-width:0; min-height:0; }
</style>
