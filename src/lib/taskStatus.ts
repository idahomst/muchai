// The one-line task status in the bottom bar: a model or LoRA download, or an
// engine install. It replaced two floating toasts that sat over Generate.
// No runtime imports: tests/ui/taskStatus.test.mjs loads this file directly.

export type TaskTarget = "model" | "lora" | "engine";

export interface TaskInputs {
  download: {
    busy: boolean;
    label: string | null;
    kind: "model" | "lora" | null;
    progress: { downloaded: number; total: number | null } | null;
    queued: number;
    error: string | null;
  };
  engine: { installing: boolean; pct: number | null; error: string | null };
}

export type TaskLine =
  | { kind: "none" }
  | { kind: "running"; title: string; name: string; pct: number | null; queued: number; target: TaskTarget }
  | { kind: "failed" | "cancelled"; title: string; name: string; error: string; target: TaskTarget };

const NAME_MAX = 24;

/** Cap a model or LoRA name so the line keeps its size; the tooltip has it whole. */
export function shortName(name: string): string {
  return name.length <= NAME_MAX ? name : name.slice(0, NAME_MAX - 1).trimEnd() + "…";
}

// The backend's message for a user cancel (downloader.rs DownloadError::Cancelled),
// possibly followed by the queue note runDownload appends.
const CANCELLED = "Download cancelled.";

/** What the line shows. `title` is what the bar prints, with the name already
 *  cut by `shortName`; `name` is the whole name, for the tooltip. Something running beats an old failure; the engine
 *  install beats a download, since it holds the generation slot. */
export function taskLine(s: TaskInputs): TaskLine {
  const d = s.download;
  const target: TaskTarget = d.kind ?? "model";
  const name = d.label ?? (target === "lora" ? "LoRA" : "Model");
  if (s.engine.installing)
    return { kind: "running", title: "Engine update", name: "Engine update", pct: s.engine.pct, queued: 0, target: "engine" };
  if (d.busy) {
    const pct = d.progress?.total ? Math.round((d.progress.downloaded / d.progress.total) * 100) : null;
    return { kind: "running", title: shortName(name), name, pct, queued: d.queued, target };
  }
  if (s.engine.error) {
    return s.engine.error.startsWith(CANCELLED)
      ? { kind: "cancelled", title: "Engine update cancelled", name: "Engine", error: s.engine.error, target: "engine" }
      : { kind: "failed", title: "Engine update failed", name: "Engine", error: s.engine.error, target: "engine" };
  }
  if (d.error) {
    return d.error.startsWith(CANCELLED)
      ? { kind: "cancelled", title: "Download cancelled", name, error: d.error, target }
      : { kind: "failed", title: `Download failed: ${shortName(name)}`, name, error: d.error, target };
  }
  return { kind: "none" };
}
