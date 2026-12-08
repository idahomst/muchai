// Shared placement for popovers anchored to a button: the model and LoRA
// pickers (PickerPopover) and the chip popovers (ChipPopover). No runtime
// imports, so tests/ui/popover.test.mjs can load it directly.

/**
 * Move a popover to the end of <body> so it is a top-level layer, and drop it
 * on teardown. Scoped styles still apply — the node keeps its Svelte scoping
 * attribute and the stylesheet lives in <head>. Needed because any ancestor
 * with `overflow:hidden` would clip it, and any ancestor with `opacity < 1`
 * creates a stacking context that captures a `position:fixed` descendant.
 */
export function portal(node: HTMLElement): { destroy(): void } {
  document.body.appendChild(node);
  return { destroy() { node.remove(); } };
}

/**
 * Below the anchor and left-aligned with it, clamped into the window. Flips
 * above only when it would cross the bottom margin *and* there is room above —
 * otherwise a short window would push it off the top instead of the bottom.
 * A box of unknown height (h = 0, first paint) always goes below.
 */
export function placeBelow(
  anchor: { left: number; top: number; bottom: number; width: number },
  box: { w: number; h: number },
  view: { w: number; h: number },
  gap = 6,
  margin = 16,
): { x: number; y: number } {
  let left = anchor.left;
  if (left + box.w + margin > view.w) left = view.w - box.w - margin;
  const x = Math.max(margin, left);
  const below = anchor.bottom + gap;
  const above = anchor.top - box.h - gap;
  const y = box.h > 0 && below + box.h + margin > view.h && above > margin ? above : below;
  return { x, y };
}
