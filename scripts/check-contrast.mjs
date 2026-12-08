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

function luminance(hex) {
  const h = hex.replace("#", "");
  const full = h.length === 3 ? [...h].map((c) => c + c).join("") : h;
  const [r, g, b] = [0, 2, 4].map((i) => parseInt(full.slice(i, i + 2), 16) / 255)
    .map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function contrast(a, b) {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (hi + 0.05) / (lo + 0.05);
}

const PAIRS = [
  ...["text", "text-muted", "text-faint", "link", "warn"].flatMap((fg) =>
    ["bg", "surface", "card"].map((bg) => [fg, bg])),
  ["accent", "bg"], ["accent", "surface"],
  ["on-accent", "accent"], ["on-accent", "accent-bright"],
];

let failed = 0;
for (const [theme, t] of [["dark", dark], ["light", light]]) {
  for (const [fg, bg] of PAIRS) {
    const a = t[fg], b = t[bg];
    if (!a || !b || !/^#[0-9a-f]{3,6}$/i.test(a) || !/^#[0-9a-f]{3,6}$/i.test(b)) {
      console.log(`FAIL ${theme.padEnd(5)} --${fg} on --${bg}: missing or not a hex colour (${a} / ${b})`);
      failed++;
      continue;
    }
    const c = contrast(a, b);
    const ok = c >= AA;
    if (!ok) failed++;
    console.log(`${ok ? "ok  " : "FAIL"} ${theme.padEnd(5)} --${fg} on --${bg}: ${c.toFixed(2)}`);
  }
}
if (failed) {
  console.error(`\n${failed} pair(s) below WCAG AA ${AA}:1`);
  process.exit(1);
}
console.log("\nall pairs meet WCAG AA");
