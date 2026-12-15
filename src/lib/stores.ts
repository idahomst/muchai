import { writable, derived, get } from "svelte/store";
import type { GenerationRequest, GalleryItem, SystemStats, AppConfig, ProgressUpdate, GpuDevice, LibraryEntry, DownloadProgress, LoraInfo, RunOrigin } from "./types";
import { defaultRequest } from "./types";
import { listLibrary, listLoras, addCatalogModel, setSettings } from "./api";

export const request = writable<GenerationRequest>(defaultRequest());
export const settings = writable<AppConfig | null>(null);
// The size a just-picked reference picture suggested, keyed by its path, so
// the size chip can say "this came from your picture" — and stop saying it
// once the size is changed or a different picture is attached.
export const refSuggestedSize = writable<{ path: string; width: number; height: number } | null>(null);
export const history = writable<GalleryItem[]>([]);
export const gpuDevices = writable<GpuDevice[]>([]);
export const currentImage = writable<string | null>(null); // converted asset src
// Live-preview frame during a run: a convertFileSrc()'d asset URL with a
// cache-busting ?t=<step> query, or null when no run is showing a draft.
// Takes visual precedence over currentImage while set (see ImagePreview).
export const livePreview = writable<string | null>(null);
export const currentItem = writable<GalleryItem | null>(null); // params behind the previewed image
export const sysStats = writable<SystemStats | null>(null);

/** The request being generated right now, or null between runs. Drives the
 *  pending tile at the head of the filmstrip — the thing that makes the live
 *  draft reachable again after the user has clicked away to an older image —
 *  and is what Parameters reads while that tile is selected. It has to be the
 *  whole request, not just the prompt: the left panel is editable mid-run, so
 *  reading the settings back out of `request` would describe the next run
 *  rather than the one on screen. */
export const pendingRun = writable<GenerationRequest | null>(null);

/** Whether the image area is showing the run in flight rather than a settled
 *  gallery image. Set when a run starts and when the pending tile is clicked;
 *  cleared by picking any other thumbnail, and when the run ends.
 *
 *  This exists so `livePreview` no longer decides on its own what the image
 *  area shows: a draft used to win unconditionally, which left the user able to
 *  browse Parameters mid-run while the image stayed stuck on the draft. */
export const viewingLive = writable(false);

export const library = writable<LibraryEntry[]>([]);

/** Families whose models take a reference image, from the backend recipe list.
 *  Loaded once at mount; empty until then, which correctly hides the reference
 *  panel rather than flashing it. */
export const editFamilies = writable<string[]>([]);

/** Whether the run that would start right now takes a reference image.
 *
 *  This must mirror `resolve_ref_images` in the backend exactly, because that
 *  is what actually decides. Four rules, in order:
 *
 *  1. The model's own `edits_images` override, which decides in both directions.
 *  2. Its family, from `listEditFamilies()`.
 *  3. A vision tower, which only an edit stack assembles.
 *  4. An ad-hoc request already carrying references — a replayed gallery item
 *     (`ParamsPanel` sets `model_id: null`) has no family and no manifest, and
 *     a replayed Kontext run has no vision tower either. Without this rule it
 *     would generate from scratch and silently ignore the reference.
 *
 *  Keyed off `request.model_id` rather than `selectedModelId` because
 *  `model_id` is the field the backend re-resolves the manifest from. */
export const isEditingModel = derived(
  [request, library, editFamilies],
  ([$request, $library, $editFamilies]) => {
    const id = $request.model_id;
    const entry = id ? $library.find((e) => e.id === id) : undefined;
    const hasVisionTower =
      $request.model.type === "multi_file" && ($request.model.llm_vision ?? "").trim() !== "";
    if (entry?.edits_images != null) return entry.edits_images;
    if (entry !== undefined && $editFamilies.includes(entry.family)) return true;
    if (hasVisionTower) return true;
    // No manifest to consult: the references are the only evidence left.
    return entry === undefined && $request.ref_images.length > 0;
  },
);

/** Catalog id the New-model dialog should scroll to and highlight when it
 *  opens — set when the user asks to edit an image with no edit model
 *  installed. Cleared by the dialog once it has consumed it. */
export const catalogHighlightId = writable<string | null>(null);

/** Set when "Edit this image" wants the model picker left open, because more
 *  than one edit model exists and the automatic choice should be visible
 *  rather than silent. The picker clears it after opening. */
export const revealModelPicker = writable(false);

/** Id of the currently-selected library entry (drives recommended-settings). */
export const selectedModelId = writable<string | null>(null);

/** Transient banner text shown when the persisted model can't be resolved
 *  (e.g. it was deleted since last launch). Cleared on dismiss or on select. */
export const modelNotice = writable<string | null>(null);

/** Reload the model library from disk. Call after any add/edit/delete. */
export async function refreshLibrary(): Promise<void> {
  library.set(await listLibrary());
}

/** Every registered LoRA, sorted by label. */
export const loras = writable<LoraInfo[]>([]);

/** Reload the LoRA pool from disk. Call after any add/edit/delete. */
export async function refreshLoras(): Promise<void> {
  loras.set(await listLoras());
}

// App-level model-download state. Held here (not in NewModelDialog) so progress
// keeps showing in the main UI even after the user closes the dialog — the
// download runs in the backend regardless of dialog lifetime.
/** Which tab of the writing area is showing. Not saved: each launch starts on
 *  the prompt. A store so "Edit this image" can switch back before focusing. */
export const promptTab = writable<"prompt" | "negative">("prompt");

export const downloadProgress = writable<DownloadProgress | null>(null);
export const downloadBusy = writable(false);
export const downloadError = writable<string | null>(null);
/** What is downloading (or last failed), for the status-bar line: a name and
 *  which dialog clicking the line opens. Kept after a failure so the line can
 *  say what failed; replaced by the next download. */
export const downloadLabel = writable<string | null>(null);
export const downloadKind = writable<"model" | "lora" | null>(null);

/** Run a model-download invoke as an app-level task: busy/progress/error live in
 *  stores so the UI survives the dialog closing mid-download. The `model:download:
 *  progress` event feeds `downloadProgress` (wired once at app mount). Resolves
 *  to what `fn` returned, or `null` if it failed — callers must test against
 *  `null`, not truthiness, since a task may legitimately resolve to nothing. */
export async function runDownload<T>(
  fn: () => Promise<T>,
  label: string | null = null,
  kind: "model" | "lora" = "model",
): Promise<T | null> {
  downloadLabel.set(label);
  downloadKind.set(kind);
  downloadBusy.set(true);
  downloadError.set(null);
  downloadProgress.set(null);
  let failed = false;
  try {
    const result = await fn();
    await refreshLibrary();
    return result;
  } catch (e) {
    failed = true;
    // A failure or a cancel stops the queue: carrying on would bury this
    // error under the next download's progress.
    const dropped = get(catalogQueue).length;
    catalogQueue.set([]);
    downloadError.set(
      dropped > 0
        ? `${String(e)} (${dropped} queued model${dropped === 1 ? " was" : "s were"} not downloaded.)`
        : String(e),
    );
    return null;
  } finally {
    downloadBusy.set(false);
    downloadProgress.set(null);
    if (!failed) startNextQueued();
  }
}

/** Catalog entries waiting for the download in flight. Downloads run one at a
 *  time: the backend has a single cancel flag, and two entries of one family
 *  would fetch the same shared encoder into the same file. App-level, like
 *  `downloadBusy`, so the queue keeps going after the dialog closes. */
export const catalogQueue = writable<string[]>([]);

/** The catalog entry downloading now, so its row can show the progress bar. */
export const activeCatalogId = writable<string | null>(null);

/** Catalog names by id, remembered when the Add-model list loads, so a queued
 *  entry that starts after the dialog closed still shows its name. */
const catalogNames = new Map<string, string>();
export function rememberCatalogNames(entries: { id: string; name: string }[]): void {
  for (const e of entries) catalogNames.set(e.id, e.name);
}

/** Download one catalog entry as an app-level task. */
export async function runCatalogDownload(id: string): Promise<LibraryEntry | null> {
  activeCatalogId.set(id);
  try {
    return await runDownload(() => addCatalogModel(id), catalogNames.get(id) ?? null, "model");
  } finally {
    // The next queued entry may already have taken the slot.
    activeCatalogId.update((v) => (v === id ? null : v));
  }
}

/** Add a catalog entry to the queue, or take it back out if it is there. */
export function toggleQueuedCatalog(id: string): void {
  if (get(activeCatalogId) === id) return;
  catalogQueue.update((q) => (q.includes(id) ? q.filter((x) => x !== id) : [...q, id]));
}

/** Synchronous up to the point `runDownload` sets `downloadBusy`, so nothing
 *  else can claim the slot in between. */
function startNextQueued(): void {
  const [next, ...rest] = get(catalogQueue);
  if (next === undefined || get(downloadBusy) || get(engineInstalling)) return;
  catalogQueue.set(rest);
  void runCatalogDownload(next);
}

/** Tag of an engine update waiting to be noticed, or null. Set by the once-a-day
 *  background check at launch — never by a manual check, which would light a dot
 *  on the section the user is already looking at. Cleared once they have opened
 *  the Engine section. Drives the dot on the gear icon. */
export const engineUpdateTag = writable<string | null>(null);

/** An engine install in flight, and its percentage (null until the first
 *  progress event). App-level for the same reason `downloadBusy` is: the
 *  install runs in the backend regardless of the dialog's lifetime, and it
 *  holds the generation slot while it does, so closing Preferences must not be
 *  what makes it invisible and uncancellable. */
export const engineInstalling = writable(false);
export const enginePct = writable<number | null>(null);

/** The last engine check or install failure, or null. A store rather than panel
 *  state for the same reason: an install that fails after Preferences closed
 *  would otherwise write its error into a component nobody can see, and the
 *  user would find only the old engine still selected, with no explanation.
 *  Cleared when the panel is destroyed unless an install is still running. */
export const engineError = writable<string | null>(null);

export type GenStatus =
  | { kind: "idle" }
  | { kind: "running"; progress: ProgressUpdate | null }
  | { kind: "error"; message: string };

export const genStatus = writable<GenStatus>({ kind: "idle" });

/** Who started the run in flight: the user here, or a coding agent through the
 *  local endpoint. null when nothing is running. An agent's run shows its
 *  progress and Cancel like the user's own, labelled "Agent run". */
export const runOrigin = writable<RunOrigin | null>(null);

/** Show or hide the image-details overlay (persisted as `params_expanded`).
 *  Optimistic; rolls back and rethrows if the config cannot be written. */
export async function toggleParamsExpanded(): Promise<void> {
  const prev = get(settings);
  if (!prev) return;
  const next = { ...prev, params_expanded: !prev.params_expanded };
  settings.set(next);
  try {
    await setSettings(next);
  } catch (e) {
    settings.set(prev);
    throw e;
  }
}
