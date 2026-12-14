import { test } from "node:test";
import assert from "node:assert/strict";
import { taskLine, shortName } from "../../src/lib/taskStatus.ts";

const idle = {
  download: { busy: false, label: null, kind: null, progress: null, queued: 0, error: null },
  engine: { installing: false, pct: null, error: null },
};
const dl = (d) => ({ ...idle, download: { ...idle.download, ...d } });
const eng = (e) => ({ ...idle, engine: { ...idle.engine, ...e } });

test("nothing running, nothing failed: no line", () => {
  assert.deepEqual(taskLine(idle), { kind: "none" });
});

test("a running model download shows its name, percent and queue", () => {
  assert.deepEqual(
    taskLine(dl({ busy: true, label: "Qwen-Image 2.1 Turbo", kind: "model",
      progress: { downloaded: 42, total: 100 }, queued: 2 })),
    { kind: "running", title: "Qwen-Image 2.1 Turbo", name: "Qwen-Image 2.1 Turbo", pct: 42, queued: 2, target: "model" },
  );
});

test("an unknown total gives no percent; a missing name falls back by kind", () => {
  assert.deepEqual(
    taskLine(dl({ busy: true, kind: "lora", progress: { downloaded: 5, total: null } })),
    { kind: "running", title: "LoRA", name: "LoRA", pct: null, queued: 0, target: "lora" },
  );
  assert.equal(taskLine(dl({ busy: true, kind: "model" })).title, "Model");
});

test("a failure is red with the full error; a cancel is neutral", () => {
  assert.deepEqual(
    taskLine(dl({ label: "Krea 2 Turbo", kind: "model", error: "HTTP 503 from huggingface.co" })),
    { kind: "failed", title: "Download failed: Krea 2 Turbo", name: "Krea 2 Turbo", error: "HTTP 503 from huggingface.co", target: "model" },
  );
  assert.deepEqual(
    taskLine(dl({ label: "Krea 2 Turbo", kind: "model", error: "Download cancelled. (1 queued model was not downloaded.)" })),
    { kind: "cancelled", title: "Download cancelled", name: "Krea 2 Turbo", error: "Download cancelled. (1 queued model was not downloaded.)", target: "model" },
  );
});

test("an engine install shows as Engine and wins over a download error", () => {
  assert.deepEqual(
    taskLine({ ...eng({ installing: true, pct: 7 }), download: { ...idle.download, error: "x", kind: "model" } }),
    { kind: "running", title: "Engine update", name: "Engine update", pct: 7, queued: 0, target: "engine" },
  );
  assert.deepEqual(
    taskLine(eng({ error: "glibc 2.43 needed" })),
    { kind: "failed", title: "Engine update failed", name: "Engine", error: "glibc 2.43 needed", target: "engine" },
  );
});

test("a running download wins over an old engine error", () => {
  assert.equal(taskLine({ ...dl({ busy: true, kind: "model", label: "A" }), engine: { ...idle.engine, error: "old" } }).target, "model");
});

test("a long name is cut in the title and kept whole for the tooltip", () => {
  const long = "Flux.3 klein UD-Q4_K_XL with extras";
  const r = taskLine(dl({ busy: true, kind: "model", label: long }));
  assert.equal(r.title, "Flux.3 klein UD-Q4_K_XL…");
  assert.equal(r.name, long);
  assert.equal(taskLine(dl({ kind: "model", label: long, error: "e" })).title, "Download failed: Flux.3 klein UD-Q4_K_XL…");
});

test("long names are cut to 24 characters with an ellipsis", () => {
  assert.equal(shortName("Z-Image Turbo"), "Z-Image Turbo");
  const long = "Flux.3 klein UD-Q4_K_XL with extras";
  assert.equal(shortName(long), "Flux.3 klein UD-Q4_K_XL…");
  assert.equal(shortName(long).length, 24);
});
