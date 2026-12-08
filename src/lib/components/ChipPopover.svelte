<script lang="ts">
  import { onDestroy } from "svelte";
  import type { Snippet } from "svelte";
  import { portal, placeBelow } from "../popover";

  // A small non-modal panel anchored to a chip: holds the control behind one
  // setting (a stepper, a select, a slider). Same rules as PickerPopover:
  // portalled to <body>, Escape and an outside pointerdown close it, Escape
  // stops there so a dialog behind never also reacts. Ctrl+Enter is left
  // alone and keeps bubbling to GenerateBar's window listener.
  let { anchor, onclose, label, children }:
    { anchor: HTMLElement; onclose: () => void; label: string; children: Snippet } = $props();

  let boxEl = $state<HTMLElement>();
  let x = $state(0);
  let y = $state(0);

  function place() {
    if (!anchor || !boxEl) return;
    ({ x, y } = placeBelow(anchor.getBoundingClientRect(),
      { w: boxEl.offsetWidth, h: boxEl.offsetHeight },
      { w: window.innerWidth, h: window.innerHeight }));
  }

  $effect(() => {
    void boxEl;
    place();
    // Focus the first control inside, so the keyboard lands where the chip
    // pointed. Microtask: the snippet's nodes exist only after this pass.
    queueMicrotask(() => {
      const first = boxEl?.querySelector<HTMLElement>("input, select, button, textarea, [tabindex]");
      first?.focus();
    });
    window.addEventListener("resize", place);
    const ro = boxEl ? new ResizeObserver(place) : null;
    if (boxEl) ro?.observe(boxEl);
    return () => { window.removeEventListener("resize", place); ro?.disconnect(); };
  });

  $effect(() => {
    const onDown = (e: PointerEvent) => {
      const t = e.target as Node;
      if (boxEl?.contains(t) || anchor?.contains(t)) return;
      onclose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.stopPropagation(); onclose(); }
    };
    document.addEventListener("pointerdown", onDown, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onDown, true);
      document.removeEventListener("keydown", onKey);
    };
  });

  // Focus goes back to the chip that opened it, unless the user already moved
  // it somewhere else on purpose (clicked another control).
  onDestroy(() => {
    const active = document.activeElement;
    if (!active || active === document.body || boxEl?.contains(active)) anchor?.focus();
  });
</script>

<div class="cpop" bind:this={boxEl} use:portal role="dialog" aria-label={label}
  style="left:{x}px; top:{y}px;">
  {@render children()}
</div>

<style>
  /* Same layer as PickerPopover: above toasts (40/41), below modals (50). */
  .cpop { position:fixed; z-index:45; box-sizing:border-box; min-width:220px; max-width:min(420px, calc(100vw - 32px));
    padding:12px; border-radius:var(--radius); background:var(--dialog-bg);
    border:1px solid var(--border-strong); color:var(--text); font-size:13px;
    box-shadow:0 16px 40px var(--overlay), 0 2px 8px var(--overlay-soft); }
</style>
