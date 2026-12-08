<script lang="ts">
  import { get } from "svelte/store";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import { request, isEditingModel, refSuggestedSize } from "../stores";
  import { pickRefImage, pickRefImageDialog, imageSrc } from "../api";
  import type { RefImageInfo } from "../types";
  import { HELP } from "../helpText";
  import ChipPopover from "./ChipPopover.svelte";

  // The picture slot at the left of the composer: "Picture 1" once a picture
  // is attached, a "+" slot before that. Drop handling is window-wide (the
  // webview event below), so the composer only reports drag state upward.
  let { ondragstate }: { ondragstate?: (over: boolean) => void } = $props();

  let refs = $state<string[]>([]);
  request.subscribe((r) => (refs = r.ref_images));

  let canEdit = $state(false);
  isEditingModel.subscribe((v) => (canEdit = v));

  // Dimensions of the current reference, filled by the last successful pick.
  // Null after a reload (the request persists paths, not sizes) — the panel
  // still shows the file, just without the size line, rather than re-reading
  // every image at startup.
  let info = $state<RefImageInfo | null>(null);
  let error = $state<string | null>(null);
  // Picture menu (Replace / Remove) anchored to the thumbnail.
  let menuOpen = $state(false);
  let picAnchor = $state<HTMLElement>();
  let dragOver = $state(false);
  let busy = $state(false);

  const current = $derived(refs[0] ?? null);
  const filename = $derived(current ? (current.split(/[/\\]/).pop() ?? current) : "");

  // Drop the remembered dimensions when the path changes underneath us — a
  // replayed history item sets ref_images directly, and showing the previous
  // image's size next to a different filename is worse than showing none.
  $effect(() => {
    const path = current;
    if (info && info.path !== path) info = null;
  });

  async function accept(path: string) {
    busy = true;
    error = null;
    try {
      const got = await pickRefImage(path);
      info = got;
      // The suggested size is applied, not merely offered: a mismatched aspect
      // ratio is the single most common way an edit comes back stretched, and
      // the size chip's 🖼 marker and note make the change visible.
      request.update((r) => ({
        ...r,
        ref_images: [got.path],
        width: got.suggested_width,
        height: got.suggested_height,
      }));
      refSuggestedSize.set({ path: got.path, width: got.suggested_width, height: got.suggested_height });
    } catch (e) {
      error = String(e);
    } finally {
      busy = false;
    }
  }

  async function choose() {
    const dir = current ? current.replace(/[/\\][^/\\]*$/, "") : undefined;
    const picked = await pickRefImageDialog(dir);
    if (picked) await accept(picked);
  }

  function clear() {
    request.update((r) => ({ ...r, ref_images: [] }));
    refSuggestedSize.set(null);
    info = null;
    error = null;
    menuOpen = false;
  }

  // Tauri delivers native file drops as a webview event, not as a DOM drop —
  // the DOM event carries no usable path. The hover/cancel phases only drive
  // the highlight. Registered once and torn down with the component.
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
          const first = e.payload.paths[0];
          if (first) void accept(first);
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
</script>

{#if canEdit}
  <div class="pics">
    {#if current}
      <button class="slot pic" type="button" bind:this={picAnchor}
        aria-haspopup="dialog" aria-expanded={menuOpen}
        title="Picture 1 — {filename}" onclick={() => (menuOpen = !menuOpen)}>
        <img class="thumb" src={imageSrc(current)} alt="Reference 1" />
        <span class="cap">Picture 1</span>
      </button>
    {:else}
      <button class="slot add" class:over={dragOver} type="button" onclick={choose} disabled={busy}
        title="Add a picture to edit (or drop one on the window)" aria-label="Add a picture to edit">
        <span class="plus" aria-hidden="true">＋</span>
        <span class="cap">Picture</span>
      </button>
    {/if}
    {#if error}
      <div class="err" role="alert">
        <span>{error}</span>
        <button class="err-x" aria-label="Dismiss" onclick={() => (error = null)}>✕</button>
      </div>
    {/if}
  </div>

  {#if menuOpen && current && picAnchor}
    <ChipPopover anchor={picAnchor} label="Picture 1" onclose={() => (menuOpen = false)}>
      <div class="pname" title={current}>{filename}</div>
      {#if info}<div class="dims">{info.width}×{info.height}</div>{/if}
      <div class="acts">
        <button class="act" type="button" onclick={() => { menuOpen = false; void choose(); }} disabled={busy}>Replace…</button>
        <button class="act danger" type="button" onclick={clear}>Remove</button>
      </div>
      <p class="help">{HELP.refImage}</p>
    </ChipPopover>
  {/if}
{/if}

<style>
  .pics { flex:0 0 auto; display:flex; flex-direction:column; gap:6px; max-width:170px; }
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
