<script lang="ts">
  import { get } from "svelte/store";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import { request, isEditingModel, refSuggestedSize } from "../stores";
  import { pickRefImage, pickRefImageDialog, imageSrc } from "../api";
  import type { RefImageInfo } from "../types";
  import { HELP } from "../helpText";
  import {
    MAX_PICTURES, addPictures, removePicture, movePicture, replaceFile, baseChanged,
    isHistoryDrag, draggedHistoryPath,
  } from "../pictures";
  import ChipPopover from "./ChipPopover.svelte";

  // The picture row at the left of the composer: "Picture 1", "Picture 2", …
  // and a "+" slot while there is room. Picture 1 is the base being edited and
  // decides the output size; the engine numbers the pictures in this order, so
  // the caption is exactly what the user writes in the instruction. Drop
  // handling is window-wide (the webview event below), so the composer only
  // reports drag state upward.
  let { ondragstate }: { ondragstate?: (over: boolean) => void } = $props();

  let refs = $state<string[]>([]);
  request.subscribe((r) => (refs = r.ref_images));

  let canEdit = $state(false);
  isEditingModel.subscribe((v) => (canEdit = v));

  // What each attached file looked like when inspected: dimensions for the
  // menu, and the suggested size for when it becomes Picture 1.
  let infos = $state<Record<string, RefImageInfo>>({});
  let error = $state<string | null>(null);
  // Which picture's menu is open, and the thumbnails it anchors to.
  let menuIndex = $state<number | null>(null);
  let anchors = $state<Record<number, HTMLElement>>({});
  let dragOver = $state(false);
  let busy = $state(false);

  const basename = (p: string) => p.split(/[/\\]/).pop() ?? p;

  // A restored request (or a replayed history item) brings paths this session
  // never inspected. Inspecting them opens the asset scope for the thumbnails
  // and fills in the dimensions. Failures stay quiet here; a missing file is
  // reported, by name, when the run is attempted.
  $effect(() => {
    for (const p of refs) {
      if (infos[p]) continue;
      pickRefImage(p).then((got) => { infos[got.path] = got; infos[p] = got; }).catch(() => {});
    }
  });

  // A model that cannot edit hides the row; a menu left open would pop back
  // later, out of context.
  $effect(() => { if (!canEdit) menuIndex = null; });

  /** Validate new files (and open their asset scope). Returns the accepted
   *  paths in order; a failure is reported and that file skipped. */
  async function inspect(paths: string[]): Promise<string[]> {
    const ok: string[] = [];
    for (const p of paths) {
      try {
        const got = await pickRefImage(p);
        infos[got.path] = got;
        ok.push(got.path);
      } catch (e) {
        error = String(e);
      }
    }
    return ok;
  }

  /** Every change to the list goes through here. When Picture 1 becomes a
   *  different file, the size follows it — applied, not merely offered: a
   *  mismatched aspect ratio is the most common way an edit comes back
   *  stretched, and the size chip's 🖼 marker makes the change visible. */
  async function setPictures(next: string[]) {
    const prev = get(request).ref_images;
    request.update((r) => ({ ...r, ref_images: next }));
    if (next.length === 0) { refSuggestedSize.set(null); return; }
    if (!baseChanged(prev, next)) return;
    try {
      const got = infos[next[0]] ?? (await pickRefImage(next[0]));
      infos[next[0]] = got;
      if (get(request).ref_images[0] !== next[0]) return; // changed again meanwhile
      request.update((r) => ({ ...r, width: got.suggested_width, height: got.suggested_height }));
      refSuggestedSize.set({ path: next[0], width: got.suggested_width, height: got.suggested_height });
    } catch (e) {
      error = String(e);
    }
  }

  async function add(paths: string[]) {
    busy = true;
    error = null;
    try {
      const ok = await inspect(paths);
      const { list, refused, duplicates } = addPictures(get(request).ref_images, ok);
      if (refused > 0) error = `Up to ${MAX_PICTURES} pictures.`;
      else if (duplicates > 0 && duplicates === ok.length) error = "That picture is already attached.";
      await setPictures(list);
    } finally {
      busy = false;
    }
  }

  function startDir(): string | undefined {
    const last = refs[refs.length - 1];
    return last ? last.replace(/[/\\][^/\\]*$/, "") : undefined;
  }

  async function choose() {
    const picked = await pickRefImageDialog(startDir());
    if (picked) await add([picked]);
  }

  async function replace(index: number) {
    menuIndex = null;
    const target = get(request).ref_images[index];
    if (!target) return;
    const picked = await pickRefImageDialog(startDir());
    if (!picked) return;
    busy = true;
    error = null;
    try {
      const [path] = await inspect([picked]);
      if (!path) return;
      const list = get(request).ref_images;
      if (!list.includes(target)) return; // removed while the dialog was open
      const next = replaceFile(list, target, path);
      if (next === list) { error = "That picture is already attached."; return; }
      await setPictures(next);
    } finally {
      busy = false;
    }
  }

  function remove(index: number) {
    menuIndex = null;
    error = null;
    void setPictures(removePicture(get(request).ref_images, index));
  }

  function move(index: number, delta: -1 | 1) {
    menuIndex = null;
    void setPictures(movePicture(get(request).ref_images, index, delta));
  }

  // Tauri delivers native file drops as a webview event, not as a DOM drop —
  // the DOM event carries no usable path. The hover/cancel phases only drive
  // the highlight. Several dropped files are added in order. Registered once
  // and torn down with the component.
  $effect(() => {
    let un: (() => void) | null = null;
    let disposed = false;
    getCurrentWebview()
      .onDragDropEvent((e) => {
        if (!get(isEditingModel)) return;
        if (e.payload.type === "over") dragOver = true;
        else if (e.payload.type === "leave") dragOver = false;
        else if (e.payload.type === "drop") {
          dragOver = false;
          if (e.payload.paths.length > 0) void add(e.payload.paths);
        }
      })
      .then((f) => {
        if (disposed) f();
        else un = f;
      })
      .catch(() => {});
    return () => {
      disposed = true;
      un?.();
    };
  });

  $effect(() => { ondragstate?.(dragOver); });

  // A thumbnail dragged in from the history column (an in-page drag, unlike
  // the file-manager drop above). Counted, because entering a child slot
  // fires a leave on the row before the enter on the slot.
  let historyDepth = 0;
  function historyEnter(e: DragEvent) {
    if (!isHistoryDrag(e.dataTransfer)) return;
    e.preventDefault();
    historyDepth++;
    dragOver = true;
  }
  function historyOver(e: DragEvent) {
    if (!isHistoryDrag(e.dataTransfer)) return;
    e.preventDefault(); // allows the drop
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
  }
  function historyLeave(e: DragEvent) {
    if (!isHistoryDrag(e.dataTransfer)) return;
    historyDepth = Math.max(0, historyDepth - 1);
    if (historyDepth === 0) dragOver = false;
  }
  function historyDrop(e: DragEvent) {
    const path = draggedHistoryPath(e.dataTransfer);
    historyDepth = 0;
    dragOver = false;
    if (!path) return;
    e.preventDefault();
    if (busy) return;
    void add([path]);
  }
</script>

{#if canEdit}
  <div class="pics" role="group" aria-label="Pictures to edit"
    ondragenter={historyEnter} ondragover={historyOver} ondragleave={historyLeave} ondrop={historyDrop}>
    <div class="slots">
      {#each refs as p, i (p)}
        <button class="slot pic" type="button" bind:this={anchors[i]}
          aria-haspopup="dialog" aria-expanded={menuIndex === i}
          title="Picture {i + 1} — {basename(p)}" onclick={() => (menuIndex = menuIndex === i ? null : i)}>
          <!-- Only once inspected: that call opens the asset scope, and an <img>
               requested before it stays broken (restored pictures outside the
               gallery folder). -->
          {#if infos[p]}<img class="thumb" src={imageSrc(p)} alt="Reference {i + 1}" />{/if}
          <span class="cap">Picture {i + 1}</span>
        </button>
      {/each}
      {#if refs.length < MAX_PICTURES}
        <button class="slot add" class:over={dragOver} type="button" onclick={choose} disabled={busy}
          title={refs.length === 0
            ? "Add a picture to edit (or drop one here, from your files or the history column)"
            : `Add another picture — refer to it as Picture ${refs.length + 1}`}
          aria-label={refs.length === 0 ? "Add a picture to edit" : "Add another picture"}>
          <span class="plus" aria-hidden="true">＋</span>
          <span class="cap">{refs.length === 0 ? "Picture" : `Picture ${refs.length + 1}`}</span>
        </button>
      {/if}
    </div>
    {#if error}
      <div class="err" role="alert">
        <span>{error}</span>
        <button class="err-x" aria-label="Dismiss" onclick={() => (error = null)}>✕</button>
      </div>
    {/if}
  </div>

  {#if menuIndex !== null && refs[menuIndex] && anchors[menuIndex]}
    {@const i = menuIndex}
    {@const p = refs[i]}
    <ChipPopover anchor={anchors[i]} label="Picture {i + 1}" onclose={() => (menuIndex = null)}>
      <div class="pname" title={p}>Picture {i + 1} · {basename(p)}</div>
      {#if infos[p]}<div class="dims">{infos[p].width}×{infos[p].height}</div>{/if}
      {#if i === 0}
        <div class="dims">The picture being edited — the output size follows it.</div>
      {/if}
      <div class="acts">
        <button class="act" type="button" onclick={() => void replace(i)} disabled={busy}>Replace…</button>
        <button class="act danger" type="button" onclick={() => remove(i)}>Remove</button>
      </div>
      {#if refs.length > 1}
        <div class="acts">
          <button class="act" type="button" onclick={() => move(i, -1)} disabled={i === 0}>◀ Earlier</button>
          <button class="act" type="button" onclick={() => move(i, 1)} disabled={i === refs.length - 1}>Later ▶</button>
        </div>
      {/if}
      <p class="help">{HELP.refImage}</p>
    </ChipPopover>
  {/if}
{/if}

<style>
  /* Starts level with the prompt box, below the composer's tab row. */
  .pics { margin-top:calc(var(--tabs-row, 0px) + var(--tabs-gap, 0px)); flex:0 0 auto; display:flex; flex-direction:column; gap:6px; max-width:236px; }
  .slots { display:flex; flex-wrap:wrap; gap:8px; }
  .slot { width:72px; height:72px; position:relative; padding:0; cursor:pointer; overflow:hidden;
    border-radius:var(--radius-sm); font:inherit; color:var(--text-muted); background:var(--card); }
  .slot.add { border:1px dashed var(--border-strong); display:flex; flex-direction:column;
    align-items:center; justify-content:center; gap:2px; }
  .slot.add:hover:not(:disabled) { background:var(--card-hover); color:var(--text); }
  .slot.add.over { border-color:var(--accent); background:var(--accent-soft); color:var(--text); }
  .slot.add:disabled { opacity:.5; cursor:default; }
  .plus { font-size:18px; line-height:1; }
  .slot.pic { border:1px solid var(--border-strong); }
  .slot.pic:hover, .slot.pic[aria-expanded="true"] { border-color:var(--accent); }
  .thumb { width:100%; height:100%; object-fit:cover; display:block; }
  .cap { font-size:10.5px; font-weight:600; }
  /* Caption over the picture, on the image scrim: fixed white, never themed. */
  .slot.pic .cap { position:absolute; left:0; right:0; bottom:0; padding:2px 0; text-align:center;
    background:var(--overlay); color:var(--on-overlay); }
  .err { display:flex; align-items:flex-start; gap:6px; padding:6px 8px; border-radius:var(--radius-sm);
    font-size:11.5px; line-height:1.35; background:var(--warn-tint); color:var(--warn); }
  .err span { flex:1; overflow-wrap:anywhere; }
  .err-x { flex:0 0 auto; border:none; background:transparent; color:inherit; cursor:pointer; font-size:10px; }

  .pname { font-size:12.5px; font-weight:550; overflow-wrap:anywhere; }
  .dims { font-size:11.5px; color:var(--text-muted); margin-top:2px; }
  .acts { display:flex; gap:8px; margin-top:10px; }
  .act { font:inherit; font-size:12px; padding:5px 10px; cursor:pointer; border-radius:var(--radius-sm);
    border:1px solid var(--border); background:var(--card); color:var(--text); }
  .act:hover:not(:disabled) { background:var(--card-hover); }
  .act.danger { color:var(--danger); }
  .act:disabled { opacity:.5; cursor:default; }
  .help { margin:10px 0 0; font-size:12px; line-height:1.45; color:var(--text-muted); max-width:320px; }
</style>
