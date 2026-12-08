#!/usr/bin/env node
// WCAG contrast guard for the theme tokens in src/app.css.
//
// Reads the dark tokens (`:root { ... }`) and the light overrides
// (`:root[data-theme="light"] { ... }`, which inherit every token they do not
// set) and fails when any text colour drops below WCAG AA (4.5:1) on the
// backgrounds it is drawn on. Run: node scripts/check-contrast.mjs
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const css = readFileSync(fileURLToPath(new URL("../src/app.css", import.meta.url)), "utf8");
const AA = 4.5;

function block(selectorRe) {
  const m = css.match(selectorRe);
  if (!m) throw new Error(`no block matching ${selectorRe}`);
  const tokens = {};
  for (const [, name, value] of m[1].matchAll(/--([\w-]+)\s*:\s*([^;]+);/g)) tokens[name] = value.trim();
  return tokens;
}

const dark = block(/:root\s*\{([^}]*)\}/);
const light = { ...dark, ...block(/:root\[data-theme="light"\]\s*\{([^}]*)\}/) };

const HEX = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i;
const RGBA = /^rgba\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*([\d.]+)\s*\)$/i;

// A colour value as [r, g, b] in 0..255 plus alpha, or null if unparseable.
function parse(v) {
  if (!v) return null;
  if (HEX.test(v)) {
    const h = v.slice(1);
    const full = h.length === 3 ? [...h].map((c) => c + c).join("") : h;
    return { rgb: [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16)), a: 1 };
  }
  const m = v.match(RGBA);
  return m ? { rgb: [+m[1], +m[2], +m[3]], a: +m[4] } : null;
}
// Composite a translucent colour over an opaque one.
function over(top, base) {
  return top.rgb.map((c, i) => c * top.a + base[i] * (1 - top.a));
}
function luminance(rgb) {
  const [r, g, b] = rgb.map((c) => c / 255)
    .map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

// [foreground, background, base]: a translucent background is composited over
// its base (a token name or a literal hex) before measuring.
const PAIRS = [
  ...["text", "text-muted", "text-faint", "link", "warn", "danger", "success"].flatMap((fg) =>
    ["bg", "surface", "card"].map((bg) => [fg, bg])),
  ["accent", "bg"], ["accent", "surface"], ["accent", "card"],
  ["accent", "accent-soft", "card"],
  ["on-accent", "accent"], ["on-accent", "accent-bright"],
  // Labels on the dark scrim over an image: any pixel can sit underneath.
  ["on-overlay", "overlay", "matte"], ["on-overlay", "overlay", "#ffffff"],
];

let failed = 0;
for (const [theme, t] of [["dark", dark], ["light", light]]) {
  for (const [fg, bg, base] of PAIRS) {
    const label = `--${fg} on --${bg}${base ? ` over ${base.startsWith("#") ? base : `--${base}`}` : ""}`;
    const a = parse(t[fg]), b = parse(t[bg]);
    const under = base ? parse(base.startsWith("#") ? base : t[base]) : null;
    if (!a || !b || a.a !== 1 || (b.a !== 1 && !under) || (base && (!under || under.a !== 1))) {
      console.log(`FAIL ${theme.padEnd(5)} ${label}: missing or not a usable colour (${t[fg]} / ${t[bg]}${base ? ` / ${base}` : ""})`);
      failed++;
      continue;
    }
    const c = contrast(a.rgb, b.a === 1 ? b.rgb : over(b, under.rgb));
    const ok = c >= AA;
    if (!ok) failed++;
    console.log(`${ok ? "ok  " : "FAIL"} ${theme.padEnd(5)} ${label}: ${c.toFixed(2)}`);
  }
}
if (failed) {
  console.error(`\n${failed} pair(s) below WCAG AA ${AA}:1`);
  process.exit(1);
}
console.log("\nall pairs meet WCAG AA");
