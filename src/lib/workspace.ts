// Pure helpers for the workspace layout (top bars, composer, history column).
// No runtime imports: tests/ui/*.test.mjs load this file directly with Node's
// built-in type stripping, which cannot resolve extension-less or $lib paths.

/** The image area never shrinks below this; the prompt's cap gives way first. */
export const MIN_IMAGE_PX = 180;
/** The prompt box never caps below one line. Reached only when the window is
 *  small and the composer is carrying messages (an engine error, notices):
 *  the prompt scrolls inside itself rather than the page scrolling. */
export const MIN_PROMPT_PX = 40;

/** At CFG 1 (or below) the engine ignores the negative prompt. It stays
 *  visible and editable, only grayed, so the user sees it has no effect. */
export function negativeIgnored(cfg: number): boolean {
  return cfg <= 1;
}

/** Tooltip for the Negative prompt tab: whether text is waiting behind it (the
 *  tab also shows a dot) and, at CFG 1, why it is grayed. */
export function negativeTabTitle(text: string, cfg: number): string | undefined {
  const set = text.trim() !== "";
  if (negativeIgnored(cfg))
    return set ? "Has text, but ignored at CFG 1 — raise CFG to use it" : "Ignored at CFG 1 — raise CFG to use it";
  return set ? "Has text" : undefined;
}

export function sizeLabel(w: number, h: number): string {
  return `${w} × ${h}`;
}

export function seedLabel(seed: number): string {
  return seed === -1 ? "Seed random" : `Seed ${seed}`;
}

/** 6 → "6", 4.5 → "4.5", 0.75 → "0.75" (no float noise, no trailing zeros). */
export function numLabel(n: number): string {
  return String(Number(n.toFixed(2)));
}

/** Whether the size still equals the one a just-picked picture suggested. */
export function sizeFromPicture(
  w: number,
  h: number,
  suggested: { width: number; height: number } | null,
): boolean {
  return suggested !== null && suggested.width === w && suggested.height === h;
}

/**
 * Tallest the prompt may grow: 40% of the window, but never so tall that the
 * image drops under MIN_IMAGE_PX, and never under MIN_PROMPT_PX. `fixedPx` is
 * everything else stacked vertically (bars, composer chrome, status bar).
 */
export function promptCap(viewportH: number, fixedPx: number): number {
  return Math.max(MIN_PROMPT_PX, Math.min(0.4 * viewportH, viewportH - fixedPx - MIN_IMAGE_PX));
}

export const SIZE_PRESETS: { label: string; width: number; height: number }[] = [
  { label: "Square", width: 1024, height: 1024 },
  { label: "Landscape", width: 1152, height: 896 },
  { label: "Portrait", width: 896, height: 1152 },
  { label: "Wide", width: 1344, height: 768 },
  { label: "Tall", width: 768, height: 1344 },
  { label: "Small", width: 512, height: 512 },
];

/** A seed as it is being typed: its value as soon as it parses (truncated to
 *  an integer), or null while the field is empty or half-typed ("-"). */
export function parseSeed(raw: string): number | null {
  if (raw.trim() === "") return null;
  const n = Number(raw);
  return Number.isNaN(n) ? null : Math.trunc(n);
}
