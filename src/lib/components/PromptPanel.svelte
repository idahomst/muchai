<script lang="ts">
  import { tick } from "svelte";
  import { request, isEditingModel } from "../stores";
  import { HELP } from "../helpText";
  import InfoHint from "./InfoHint.svelte";
  import { negativeIgnored, promptCap } from "../workspace";

  // The prompt box grows with its text up to a cap (40% of the window, never
  // squeezing the image under its minimum), then scrolls inside itself. The
  // negative prompt's visibility is owned by the composer's toggle.
  let { negOpen = false }: { negOpen?: boolean } = $props();

  // The label must agree with the picture slot, so both read the one store
  // that mirrors the backend's gate. An edit-capable model also generates from
  // scratch, so the field is an instruction only while a picture is attached.
  const editing = $derived($isEditingModel && $request.ref_images.length > 0);
  const showNeg = $derived(negOpen);
  const negIgnored = $derived(negativeIgnored($request.cfg_scale));

  let ta = $state<HTMLTextAreaElement>();

  // How far the nearest scrolling box between the textarea and its composer
  // is short of its content (0 when nothing is squeezed).
  function squeezed(el: HTMLElement): number {
    for (let n = el.parentElement; n && n.tagName !== "SECTION"; n = n.parentElement) {
      if (getComputedStyle(n).overflowY === "auto") return Math.max(0, n.scrollHeight - n.clientHeight);
    }
    return 0;
  }

  // Everything stacked vertically except the textarea and the image is fixed;
  // measure it from the live layout, then size the box.
  function fit() {
    if (!ta) return;
    const img = document.querySelector<HTMLElement>('[data-region="image"]');
    const vh = window.innerHeight;
    // When the layout already overflows (the image is pinned at its minimum),
    // the overflow is part of what the prompt must give back. Measured on the
    // image's own column, whose content height includes anything spilling out.
    const column = img?.parentElement;
    const overflow = column ? Math.max(0, column.scrollHeight - column.clientHeight) : 0;
    // And when the composer has already been squeezed (its writing row
    // scrolls), that shortfall is room the prompt must give back too.
    const total = vh + overflow + squeezed(ta);
    const fixed = img ? total - img.offsetHeight - ta.offsetHeight : vh * 0.6;
    const cap = promptCap(vh, fixed);
    ta.style.height = "auto";
    const border = ta.offsetHeight - ta.clientHeight;
    ta.style.height = `${Math.min(ta.scrollHeight + border, cap)}px`;
  }

  // Re-fit when the text changes from anywhere (typing, Clear, a trigger word,
  // Load) and when the layout around it changes (window size, the negative
  // field opening).
  $effect(() => {
    void $request.prompt;
    void showNeg;
    void tick().then(fit);
  });
  // The image region changes size whenever anything around it does (notices
  // appear, history toggles, image details open), which changes how much room
  // the prompt may take. Re-fitting is stable: the cap depends only on the
  // space the textarea and image share, so a second pass lands on the same
  // height.
  $effect(() => {
    window.addEventListener("resize", fit);
    // The image region shrinks until its minimum, then stops reporting: past
    // that point only the composer's own growth (the negative field opening,
    // a message above Generate) says the prompt must give room back.
    const ro = new ResizeObserver(() => fit());
    const img = document.querySelector<HTMLElement>('[data-region="image"]');
    if (img) ro.observe(img);
    // The column itself changes height when the top bar grows (a notice, a
    // chip row wrapping) even while the image is pinned at its minimum.
    if (img?.parentElement) ro.observe(img.parentElement);
    const composer = ta?.closest("section");
    if (composer) ro.observe(composer);
    return () => { window.removeEventListener("resize", fit); ro.disconnect(); };
  });
</script>

<div class="field">
  <div class="flabel">
    <label for="prompt">{editing ? "Instruction" : "Prompt"}</label>
    <!-- An instruction and a prompt are not the same thing; the hint follows
         the label rather than describing only one of them. -->
    <InfoHint text={editing ? HELP.instruction : HELP.prompt}
      label={editing ? "About the instruction" : "About the prompt"} />
    <button type="button" class="clear"
      title={editing ? "Clear instruction" : "Clear prompt"}
      disabled={!$request.prompt}
      onclick={() => ($request.prompt = "")}>Clear</button>
  </div>
  <textarea id="prompt" rows="3" bind:this={ta} bind:value={$request.prompt}
    placeholder={editing
      ? ($request.ref_images.length >= 2
        ? "add the car from Picture 2 to Picture 1"
        : 'make the cat blue · remove the person on the left · change the sign to say "OPEN"')
      : "a lovely cat, oil painting"}></textarea>
</div>
{#if showNeg}
  <div class="field neg" class:ignored={negIgnored}>
    <div class="flabel">
      <label for="neg">Negative prompt</label>
      <InfoHint text={HELP.negativePrompt} label="About the negative prompt" />
      {#if negIgnored}<span class="note">ignored at CFG 1</span>{/if}
      <button type="button" class="clear" title="Clear negative prompt"
        disabled={!$request.negative_prompt}
        onclick={() => ($request.negative_prompt = "")}>Clear</button>
    </div>
    <textarea id="neg" rows="2" bind:value={$request.negative_prompt} placeholder="blurry, low quality"></textarea>
  </div>
{/if}

<style>
  .field.neg { margin-top:10px; }
  /* Still editable — the text is kept for when CFG goes back up — but grayed,
     because at CFG 1 the engine does not use it. */
  .field.neg.ignored textarea { color:var(--text-faint); background:var(--bg); }
  .note { margin-left:8px; font-size:11px; color:var(--text-faint); }
  .flabel { display:flex; align-items:center; margin-bottom:5px; }
  .flabel label { font-size:11px; letter-spacing:.03em; text-transform:uppercase;
    font-weight:600; color:var(--text-muted); cursor:default; }
  .clear { margin-left:auto; font:inherit; font-size:10.5px; font-weight:550;
    color:var(--text-muted); cursor:pointer; padding:2px 6px; border-radius:5px;
    background:transparent; border:none; }
  .clear:hover:not(:disabled) { background:var(--card-hover); color:var(--text); }
  .clear:disabled { opacity:.35; cursor:default; }
  /* Pinned to 16px on purpose: this size reads well and should not scale
     with the app-wide root font bump (see html font-size in app.css). */
  textarea { width:100%; resize:none; box-sizing:border-box; overflow-y:auto;
    background:var(--card); border:1px solid var(--border); border-radius:var(--radius-sm);
    color:var(--text); font:inherit; font-size:16px; line-height:1.45; padding:9px 11px;
    scrollbar-width:thin; scrollbar-color:var(--border-strong) transparent; }
  textarea:focus { outline:none; border-color:var(--accent); box-shadow:0 0 0 3px var(--accent-soft); }
  textarea::placeholder { color:var(--text-muted); }
</style>
