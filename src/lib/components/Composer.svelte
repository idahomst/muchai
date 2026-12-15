<script lang="ts">
  import RefImagePanel from "./RefImagePanel.svelte";
  import PromptPanel from "./PromptPanel.svelte";
  import GenerateBar from "./GenerateBar.svelte";

  // The writing area under the image: picture slot, the Prompt / Negative
  // prompt tabs, and under them the run's messages and Generate.
  let dragOver = $state(false);
</script>

<section class="composer" class:over={dragOver} aria-label="Compose">
  <div class="row">
    <RefImagePanel ondragstate={(o) => (dragOver = o)} />
    <div class="prompt"><PromptPanel /></div>
  </div>
  <div class="foot">
    <div class="gen"><GenerateBar /></div>
  </div>
</section>

<style>
  /* The last line of defence against page scroll: when the image is at its
     minimum and the foot carries messages, the composer may shrink, and it is
     the writing row that gives way (scrolling inside itself) — never the foot,
     so Generate and any error stay on screen. PromptPanel's cap normally makes
     this unnecessary. */
  /* The tab row's height, shared with PromptPanel (which draws it) and
     RefImagePanel (which drops the picture slots by it), so the slots' top edge
     lines up with the text box, not with the tabs. */
  .composer { --tabs-row:22px; --tabs-gap:5px; flex:0 1 auto; min-height:0; display:flex; flex-direction:column; gap:8px; padding:10px 12px;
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
  .gen { flex:1 1 auto; min-width:0; min-height:0; }
</style>
