<script lang="ts">
  import { get } from "svelte/store";
  import { catalogEntries, addUrlModel, addLocalModel, pickModelFile, openExternal,
           diskSpace, checkCatalogSpace, listReclaimable, trashDir, deleteModelEntry, openFolder,
           planUrlAdd } from "../api";
  import { settings, library, runDownload, downloadBusy, downloadProgress, downloadError, refreshLibrary, engineInstalling,
           catalogHighlightId, catalogQueue, activeCatalogId, runCatalogDownload, toggleQueuedCatalog, rememberCatalogNames } from "../stores";
  import { formatBytes, catalogTotalBytes } from "../modelFormat";
  import DownloadProgressBar from "./DownloadProgressBar.svelte";
  import { INSUFFICIENT_SPACE_PREFIX, ROLE_LABELS } from "../types";
  import type { RatedCatalogEntry, ReclaimableModel, UrlAddPlan } from "../types";

  let { vramTotalMb, vramShared = false, ramTotalMb, onClose }: { vramTotalMb: number | null; vramShared?: boolean; ramTotalMb: number | null; onClose: () => void } = $props();

  type Tab = "catalog" | "url" | "local";
  let tab = $state<Tab>("catalog");
  let catalogError = $state<string | null>(null);

  let catalog = $state<RatedCatalogEntry[]>([]);
  // Re-read whenever the library changes, so a model shows as installed the
  // moment its download finishes (queued ones included) or goes back to Add
  // once it is deleted.
  $effect(() => {
    void $library;
    catalogEntries(vramTotalMb, ramTotalMb).then((c) => { rememberCatalogNames(c); catalog = c; }).catch((e) => (catalogError = String(e)));
  });

  // Free space where models land. Null = probe failed; we then show nothing
  // rather than a scary blank number.
  let freeBytes = $state<number | null>(null);
  async function refreshFree() {
    freeBytes = await diskSpace().catch(() => null);
  }
  $effect(() => {
    refreshFree();
  });

  // Blocked state. `required` is known for catalog pre-flights and null when we
  // only learned about it from a download error (the error text carries the
  // numbers in that case).
  let blocked = $state<{ required: number | null } | null>(null);
  let reclaimable = $state<ReclaimableModel[]>([]);
  let confirmId = $state<string | null>(null);
  let trashNote = $state(false);
  let trashPath = $state<string | null>(null);
  // Separate from `catalogError`, which only renders inside the tab body — an
  // error raised while the blocked panel is open must be visible in the panel.
  let reclaimError = $state<string | null>(null);

  async function openBlocked(required: number | null) {
    blocked = { required };
    confirmId = null;
    reclaimError = null;
    trashNote = false;
    reclaimable = await listReclaimable().catch(() => []);
    trashPath = await trashDir().catch(() => null);
    await refreshFree();
  }

  /** Delete a model to reclaim its bytes, then re-measure. If free space did
   *  not actually grow, the trash is on the same filesystem and still holds
   *  the data — say so instead of leaving the user confused. */
  async function reclaim(m: ReclaimableModel) {
    const before = freeBytes;
    reclaimError = null;
    try {
      await deleteModelEntry(m.id);
    } catch (e) {
      reclaimError = String(e);
      confirmId = null;
      return;
    }
    confirmId = null;
    await refreshLibrary();
    reclaimable = await listReclaimable().catch(() => []);
    await refreshFree();
    if (before !== null && freeBytes !== null) {
      trashNote = freeBytes - before < m.size_bytes / 2;
    }
  }

  // Show what fit is rated against: VRAM if a GPU is present, else RAM (CPU path).
  const fitLabel = $derived(
    vramTotalMb
      ? vramShared
        ? `Shared memory budget: ${+(vramTotalMb / 1024).toFixed(1)} GB`
        : `Your VRAM: ${+(vramTotalMb / 1024).toFixed(1)} GB`
      : ramTotalMb
        ? `No GPU detected — fit vs. RAM: ${+(ramTotalMb / 1024).toFixed(1)} GB (CPU generation is slow)`
        : "Hardware unknown — fit not rated",
  );

  // Sort best→worst by fit so the most usable models surface first. Array.sort is
  // stable, so catalog (curated) order is preserved within each suitability tier.
  const RANK: Record<string, number> = { recommended: 0, tight: 1, too_big: 2, unknown: 3 };
  const sorted = $derived([...catalog].sort((a, b) => RANK[a.suitability] - RANK[b.suitability]));

  // A highlight set by "Edit this image" when no edit model is installed. Read
  // once into local state and cleared, so re-opening the dialog normally does
  // not resurrect it.
  let highlightId = $state<string | null>(null);
  $effect(() => {
    const id = get(catalogHighlightId);
    if (id === null) return;
    highlightId = id;
    catalogHighlightId.set(null);
  });

  // Scroll the highlighted row into view once the catalog has loaded. Guarded
  // on the row existing: a highlight naming an entry this build no longer
  // ships must be inert, not a crash.
  $effect(() => {
    if (!highlightId || catalog.length === 0) return;
    const el = document.getElementById(`catrow-${highlightId}`);
    el?.scrollIntoView({ block: "center" });
  });

  // "Best fit" is scarce — only the top 1–2 recommended picks earn it, and only
  // when we actually have a hardware budget to rate against.
  const bestFitIds = $derived(
    new Set(
      vramTotalMb || ramTotalMb
        ? sorted.filter((e) => e.suitability === "recommended").slice(0, 2).map((e) => e.id)
        : [],
    ),
  );

  // Compact per-row fit chip. Over-budget shows the download size so the reason
  // ("won't fit — it's 14 GB") is obvious at a glance.
  function compactFit(e: RatedCatalogEntry): { cls: string; text: string } {
    switch (e.suitability) {
      case "recommended": return { cls: "ok", text: "✓ fits" };
      case "tight": return { cls: "warn", text: "⚠ tight" };
      case "too_big": return { cls: "bad", text: `✗ ${formatBytes(catalogTotalBytes(e))}` };
      default: return { cls: "muted", text: "—" };
    }
  }

  let url = $state("");
  let urlName = $state("");
  let localPath = $state("");
  let localName = $state("");

  // What the pasted URL would produce — family, edit capability and every
  // companion file — computed from the filename alone. Debounced because it
  // re-runs on each keystroke, and cancelled on re-entry so a slow answer for
  // an old URL cannot overwrite a fast answer for the current one.
  let plan = $state<UrlAddPlan | null>(null);
  $effect(() => {
    const u = url;
    if (!u.startsWith("https://")) { plan = null; return; }
    let live = true;
    const t = setTimeout(() => {
      planUrlAdd(u)
        .then((p) => { if (live) plan = p; })
        .catch(() => { if (live) plan = null; });
    }, 250);
    return () => { live = false; clearTimeout(t); };
  });

  // Downloads run at the app level (stores.runDownload) so busy/progress/error
  // survive this dialog closing mid-download.
  async function run(fn: () => Promise<unknown>, label: string) {
    await settle(await runDownload(fn, label.trim() || null, "model"));
  }

  // Close on success, unless a queued download has already started: the user
  // is still watching that one.
  async function settle(result: unknown) {
    if (result !== null) {
      if (!get(downloadBusy)) onClose();
      return;
    }
    const err = get(downloadError);
    if (err?.includes(INSUFFICIENT_SPACE_PREFIX)) await openBlocked(null);
  }

  // While another download runs, Add queues the entry instead (and a second
  // click takes it back out). The space check waits for the entry's turn,
  // when the backend makes it against what is on disk by then.
  async function runCatalog(id: string) {
    if (get(downloadBusy)) {
      toggleQueuedCatalog(id);
      return;
    }
    const check = await checkCatalogSpace(id).catch(() => null);
    if (check && !check.ok) {
      await openBlocked(check.required_bytes);
      return;
    }
    await settle(await runCatalogDownload(id));
  }

  async function pickLocal() {
    const picked = await pickModelFile(get(settings)?.models_dir ?? undefined);
    if (picked) localPath = picked;
  }
</script>

<div class="modal-backdrop" onclick={(e) => { if (e.target === e.currentTarget) onClose(); }} role="presentation">
  <div class="modal" role="dialog" aria-modal="true" aria-label="Add a model">
    <div class="modal-head">
      <span class="modal-title">Add a model</span>
      <button class="modal-x" onclick={onClose} aria-label="Close">✕</button>
    </div>

    <div class="modal-body">
      {#if blocked}
        <div class="blocked">
          <p class="bhead">Not enough disk space</p>
          {#if blocked.required !== null}
            <p class="bsub">
              Needs {formatBytes(blocked.required)}{#if freeBytes !== null} · {formatBytes(freeBytes)} free{/if}
            </p>
          {:else if $downloadError}
            <p class="bsub">{$downloadError}</p>
          {/if}

          {#if reclaimError}<p class="err">{reclaimError}</p>{/if}

          <p class="microlabel">Delete a model to make room</p>
          {#if reclaimable.length === 0}
            <p class="bsub">No installed models to remove.</p>
          {/if}
          {#each reclaimable as m (m.id)}
            <div class="rrow">
              <span class="rname">{m.name}</span>
              <span class="rsize">{formatBytes(m.size_bytes)}</span>
              {#if confirmId === m.id}
                <span class="rconfirm">Move to trash?</span>
                <button class="btn btn-danger btn-sm" onclick={() => reclaim(m)}>Delete</button>
                <button class="btn btn-ghost btn-sm" onclick={() => (confirmId = null)}>Cancel</button>
              {:else}
                <button class="btn btn-ghost btn-sm" onclick={() => (confirmId = m.id)}>Delete</button>
              {/if}
            </div>
          {/each}

          {#if trashNote}
            <p class="tnote">
              Deleted models are in the Trash and still use disk space.
              {#if trashPath}
                <button type="button" class="src" onclick={() => openFolder(trashPath!)}>Open Trash ↗</button>
              {/if}
            </p>
          {/if}

          <div class="bfoot">
            <button class="btn btn-ghost" onclick={() => (blocked = null)}>Back</button>
          </div>
        </div>
      {:else}
        <div class="seg" role="group" aria-label="Model source">
          <button class="seg-item" class:on={tab === "catalog"} aria-pressed={tab === "catalog"} onclick={() => (tab = "catalog")}>Catalog</button>
          <button class="seg-item" class:on={tab === "url"} aria-pressed={tab === "url"} onclick={() => (tab = "url")}>URL</button>
          <button class="seg-item" class:on={tab === "local"} aria-pressed={tab === "local"} onclick={() => (tab = "local")}>Local file</button>
        </div>

        {#if catalogError}<p class="err">{catalogError}</p>{/if}
        {#if $downloadError}<p class="err">{$downloadError}</p>{/if}

        {#if tab === "catalog"}
          <p class="vramnote">
            {fitLabel}{#if freeBytes !== null} · Disk free: {formatBytes(freeBytes)}{/if}
          </p>
          {#if highlightId}
            <p class="hint">
              Editing an existing image needs a model trained for it. This one takes a
              picture plus an instruction like “make the sky stormy”.
            </p>
          {/if}
          <div class="catlist">
            {#each sorted as e (e.id)}
              {@const f = compactFit(e)}
              <div class="catrow" id="catrow-{e.id}" class:dim={e.suitability === "too_big"}
                   class:highlight={e.id === highlightId}>
                <div class="catmain">
                  <div class="catname">
                    {e.name}
                    {#if bestFitIds.has(e.id)}<span class="best">Best fit</span>{/if}
                  </div>
                  <div class="catmeta">
                    <span class="fam">{e.family}</span> · {formatBytes(catalogTotalBytes(e))} · {e.license}
                    {#if e.source_url}
                      · <button type="button" class="src" title={e.source_url} onclick={() => openExternal(e.source_url)}>Source ↗</button>
                    {/if}
                  </div>
                  {#if $activeCatalogId === e.id && $downloadBusy}
                    <div class="progress"><DownloadProgressBar progress={$downloadProgress} /></div>
                  {/if}
                </div>
                <div class="catadd">
                  <span class="vfit {f.cls}">{f.text}</span>
                  {#if $activeCatalogId === e.id && $downloadBusy}
                    <button class="btn btn-ghost btn-sm" disabled>Adding…</button>
                  {:else if e.installed}
                    <span class="installed" title="Already in your library. Pick it from the model menu.">✓ Installed</span>
                  {:else if $catalogQueue.includes(e.id)}
                    <button class="btn btn-ghost btn-sm" title="Starts when the current download finishes. Click to remove it from the queue." onclick={() => runCatalog(e.id)}>Queued ✕</button>
                  {:else}
                    <button class="btn btn-ghost btn-sm" disabled={$engineInstalling}
                      title={$downloadBusy ? "Starts when the current download finishes" : undefined}
                      onclick={() => runCatalog(e.id)}>{$downloadBusy ? "Queue" : "Add"}</button>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        {:else if tab === "url"}
          <div class="dlg-field">
            <p class="microlabel">URL (https)</p>
            <input class="dlg-input" bind:value={url} placeholder="https://…" />
          </div>
          <div class="dlg-field">
            <p class="microlabel">Name</p>
            <input class="dlg-input" bind:value={urlName} placeholder="My model" />
          </div>
          {#if plan}
            <div class="preview">
              <p class="pv-head">
                Recognised as <strong>{plan.family_name}</strong>{#if plan.edits_images} — edits an existing image{/if}
              </p>
              <ul class="pv-list">
                <li>
                  <span class="pv-role">{ROLE_LABELS.diffusion}</span>
                  <span class="pv-file" title={plan.filename}>‎{plan.filename}</span>
                  <span class="pv-note">this download</span>
                </li>
                {#each plan.rows as row}
                  <li>
                    <span class="pv-role">{ROLE_LABELS[row.role]}</span>
                    {#if row.fillable}
                      <span class="pv-file" title={row.filename}>‎{row.filename}</span>
                      <span class="pv-note">{row.have ? "already downloaded" : `+ ${formatBytes(row.size_bytes)}`}</span>
                    {:else}
                      <span class="pv-file none">no known file — add it afterwards</span>
                      <span class="pv-note"></span>
                    {/if}
                  </li>
                {/each}
              </ul>
            </div>
          {/if}
          <button class="btn btn-primary" disabled={$downloadBusy || $engineInstalling || !url.startsWith("https://")} onclick={() => run(() => addUrlModel(url, urlName), urlName)}>
            Download &amp; add
          </button>
          {#if $downloadBusy}<div class="progress"><DownloadProgressBar progress={$downloadProgress} /></div>{/if}
        {:else}
          <div class="dlg-field">
            <p class="microlabel">File</p>
            <div class="pick">
              <input class="dlg-input" readonly value={localPath} placeholder="Choose a .safetensors/.gguf…" />
              <button class="btn btn-ghost" onclick={pickLocal}>Browse…</button>
            </div>
          </div>
          <div class="dlg-field">
            <p class="microlabel">Name</p>
            <input class="dlg-input" bind:value={localName} placeholder="My model" />
          </div>
          <button class="btn btn-primary" disabled={$downloadBusy || $engineInstalling || !localPath} onclick={() => run(() => addLocalModel(localPath, localName, null), localName)}>
            Add (reference in place)
          </button>
          {#if $downloadBusy}<div class="progress"><DownloadProgressBar progress={$downloadProgress} /></div>{/if}
        {/if}
      {/if}
    </div>
  </div>
</div>

<style>
  .vramnote { font-size: 12px; color: var(--text-muted); margin: 0 0 14px; }
  .catlist { margin: 0 -6px; padding: 0 6px; }
  .catrow { display: flex; align-items: center; gap: 12px; padding: 11px 12px; border-radius: var(--radius-sm); }
  .catrow:hover { background: var(--card); }
  .catrow + .catrow { border-top: 1px solid var(--border); }
  .catrow:hover + .catrow { border-top-color: transparent; }
  .catrow.dim { opacity: .6; }
  .catmain { min-width: 0; flex: 1; }
  .catname { font-size: 13.5px; font-weight: 600; display: flex; align-items: center; gap: 8px; }
  .best { font-size: 9.5px; font-weight: 700; letter-spacing: .04em; color: var(--accent);
    background: var(--accent-soft); padding: 2px 6px; border-radius: 5px; text-transform: uppercase; }
  .catmeta { font-size: 11.5px; color: var(--text-muted); margin-top: 3px; }
  .catmeta .fam { color: var(--text); }
  .src { background: none; border: none; padding: 0; font: inherit; font-size: 11.5px; color: var(--link); cursor: pointer; }
  .src:hover { text-decoration: underline; }
  .catadd { margin-left: auto; display: flex; align-items: center; gap: 10px; flex: 0 0 auto; }
  .vfit { font-size: 11px; font-weight: 600; white-space: nowrap; }
  .installed { font-size: 12px; font-weight: 600; color: var(--text-muted); white-space: nowrap; padding: 0 6px; }
  .vfit.ok { color: var(--success); } .vfit.warn { color: var(--warn); }
  .vfit.bad { color: var(--danger); } .vfit.muted { color: var(--text-muted); }
  .pick { display: flex; gap: 8px; }
  .pick .dlg-input { flex: 1; }
  .err { color: var(--danger); font-size: 12px; margin: 0 0 10px; }
  .progress { margin-top: 12px; }
  .preview { border: 1px solid var(--border); border-radius: 8px; padding: 10px 12px; margin: 0 0 14px; }
  .pv-head { font-size: 12.5px; color: var(--text-muted); margin: 0 0 8px; }
  .pv-head strong { color: var(--text); font-weight: 600; }
  .pv-list { list-style: none; margin: 0; padding: 0; display: grid; gap: 6px; }
  .pv-list li { display: grid; grid-template-columns: 128px 1fr auto; align-items: center; gap: 12px; }
  .pv-role { font-size: 12px; color: var(--text-muted); }
  /* direction: rtl keeps the tail of a long filename visible, as in ModelEditor. */
  .pv-file { min-width: 0; font-size: 12px; font-family: var(--mono); white-space: nowrap;
    overflow: hidden; text-overflow: ellipsis; direction: rtl; text-align: left; }
  .pv-file.none { font-family: inherit; font-style: italic; color: var(--text-muted); direction: ltr; }
  .pv-note { font-size: 11.5px; color: var(--text-muted); white-space: nowrap; }

  .blocked { display: flex; flex-direction: column; gap: 10px; }
  .bhead { font-size: 15px; font-weight: 700; color: var(--danger); margin: 0; }
  .bsub { font-size: 12.5px; color: var(--text-muted); margin: 0; }
  .rrow { display: flex; align-items: center; gap: 10px; padding: 8px 0; border-top: 1px solid var(--border); }
  .rname { font-size: 13px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .rsize { font-family: var(--mono); font-size: 11.5px; color: var(--text-muted); margin-left: auto; }
  .rconfirm { font-size: 11.5px; color: var(--text-muted); }
  .tnote { font-size: 11.5px; color: var(--warn); margin: 0; }
  .bfoot { display: flex; justify-content: flex-end; margin-top: 4px; }

  .highlight { outline:2px solid var(--accent); outline-offset:2px;
    border-radius:var(--radius-sm); }
  .hint { margin:0 0 10px; font-size:12px; line-height:1.45; color:var(--text-muted); }
</style>
