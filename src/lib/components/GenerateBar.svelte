<script lang="ts">
  import { get } from "svelte/store";
  import { onMount } from "svelte";
  import { request, genStatus, history, currentImage, currentItem, settings, gpuDevices, livePreview, loras, engineInstalling, pendingRun, viewingLive, runOrigin } from "../stores";
  import { generate, cancelGeneration, imageSrc, listHistory, onProgress, onPreview, onLoraMissing, onCrashedAfterSave, onRunStarted, onRunFinished, currentRun, engineSelect, engineStatus } from "../api";
  import { userRunOwnsView } from "../runState";
  import { modelIsSet } from "../types";


  // Offer a way back only when the running engine is one we installed. A
  // downloaded build that runs happily and emits garbage is the one failure the
  // pre-install validation provably cannot catch, and a generation failing is
  // the only moment the user will connect the two. Never offered for the
  // built-in (nothing to revert to) or a custom build (their own choice).
  //
  // Resolved when a run fails rather than at mount: an engine installed from
  // Preferences during this session is exactly the case this exists for, and a
  // value read at startup would say "built-in" and hide the button.
  let revertable = false;
  let reverting = false;
  // Shown *under* the generation error rather than replacing it: the failure
  // the user was acting on is the context for this one.
  let revertError = "";

  async function revertEngine() {
    reverting = true;
    revertError = "";
    try {
      await engineSelect({ type: "builtin" });
      revertable = false;
      errorDismissed = true;
    } catch (e) {
      revertError = String(e);
    } finally {
      reverting = false;
    }
  }

  // Hides the error banner without touching `genStatus`, which stays "error"
  // until the next run and is read elsewhere. Reset when a run starts, so a new
  // failure is never swallowed by an earlier dismissal.
  let errorDismissed = false;

  // LoRAs the engine reported as missing during the last run. Deliberately NOT
  // cleared when the run ends: the image lands looking normal, so the note has
  // to outlive the run. Cleared when the next one starts.
  let missingLoras: string[] = [];
  // The engine crashed while closing, after the picture was saved. Kept after
  // the run like the LoRA note (the image looks normal, so the note has to
  // outlive the run); cleared when the next one starts.
  let crashedAfterSave = false;

  // Absolute path the engine writes the live draft to for the current run;
  // null when preview is off or no run is active. Set by the onPreview event.
  let previewPath: string | null = null;
  // Cache-buster for the fixed preview path's `?t=`. MUST be strictly
  // increasing for the whole session (and unique across sessions) — the
  // preview file path never changes, so any repeated `?t=` value serves a
  // stale frame the webview cached on an earlier run. Seed from the clock so
  // a persisted webview cache from a prior app launch can't collide either;
  // never reset it per-run.
  let previewTick = Date.now();

  async function run() {
    // Cleared before the guards below, not after: their banners ("Enter a
    // prompt.") have nothing to do with the engine, and a `true` left over from
    // an earlier failure would offer to switch engines beside one of them.
    revertable = false;
    revertError = "";
    const req = get(request);
    if (!modelIsSet(req.model)) { genStatus.set({ kind: "error", message: "Select a model first." }); return; }
    if (!req.prompt.trim()) { genStatus.set({ kind: "error", message: "Enter a prompt." }); return; }
    genStatus.set({ kind: "running", progress: null });
    runOrigin.set("user");
    errorDismissed = false;
    missingLoras = [];
    crashedAfterSave = false;
    previewPath = null;
    livePreview.set(null);
    // The pending tile appears now and is the selected one, so pressing
    // Generate still puts the run on screen without anyone clicking anything.
    pendingRun.set(req);
    viewingLive.set(true);
    try {
      const items = await generate(req);
      // Only jump to the result if they were still watching the run. Having
      // wandered off to an older image, being yanked away from it the moment
      // the run lands is the thing the pending tile exists to avoid — the new
      // thumbnails appear in the strip either way.
      if (items.length > 0 && get(viewingLive)) {
        currentImage.set(imageSrc(items[0].image_path));
        currentItem.set(items[0]);
      }
      history.set(await listHistory());
      if (userRunOwnsView(get(runOrigin))) genStatus.set({ kind: "idle" });
    } catch (e) {
      // Refused because an agent has just started: show its run, not an error.
      const now = await currentRun().catch(() => null);
      if (now?.origin === "agent") {
        agentStarted(now.request);
        return;
      }
      if (!userRunOwnsView(get(runOrigin))) return;
      genStatus.set({ kind: "error", message: String(e) });
      // Deliberately not awaited: `engine_status` can spend ten seconds probing
      // an engine that has stopped answering — exactly the case this button
      // exists for — and awaiting it would hold the live-draft cleanup below,
      // and the banner, behind that wait. (The wait itself no longer blocks the
      // window: the command is declared `async` on the Rust side for this.)
      // Best-effort: a status we can't read just leaves the banner as it was.
      // `fell_back` excluded — the built-in engine already ran, so switching to
      // it cannot change this outcome and the button would promise a fix it
      // can't deliver. Preferences is where that stale selection is reported.
      engineStatus()
        .then((s) => { revertable = s.selection.type === "downloaded" && !s.fell_back; })
        .catch(() => {});
    } finally {
      // An agent's run took over the view while this one was finishing (or
      // this one was refused because of it): its tile, progress and Cancel
      // stay. agentFinished hands the view back.
      if (!userRunOwnsView(get(runOrigin))) return;
      // Drop the live draft on every outcome (success, error, cancel-as-empty)
      // so the final image / prior view shows and no stale frame lingers.
      // previewTick is deliberately NOT reset — it must keep increasing across
      // runs or the next run's `?t=` values collide with this run's cache.
      previewPath = null;
      livePreview.set(null);
      // The tile goes with the run it stands for, on every outcome. Clearing
      // `viewingLive` with it hands the image area back to `currentImage` —
      // which is the result just set above, or whatever they had navigated to.
      pendingRun.set(null);
      viewingLive.set(false);
      runOrigin.set(null);
    }
  }

  // A coding agent's run, started through the local endpoint. Shown like the
  // user's own (pending tile, progress, Cancel) but it never moves the
  // selection and never writes notes or errors into the composer: those are
  // the agent's to report.
  function agentStarted(req: import("../types").GenerationRequest) {
    genStatus.set({ kind: "running", progress: null });
    runOrigin.set("agent");
    previewPath = null;
    livePreview.set(null);
    pendingRun.set(req);
  }
  async function agentFinished() {
    previewPath = null;
    livePreview.set(null);
    pendingRun.set(null);
    viewingLive.set(false);
    runOrigin.set(null);
    genStatus.set({ kind: "idle" });
    try { history.set(await listHistory()); } catch { /* the strip refreshes on the next run */ }
  }
  $: pct = $genStatus.kind === "running" && $genStatus.progress
    ? Math.round(($genStatus.progress.current_step / $genStatus.progress.total_steps) * 100) : 0;
  // Text label beside the bar: "Step N/M" once the engine reports a step, or
  // "Starting…" for the pre-first-step window (progress is null until then).
  $: stepLabel = $genStatus.kind === "running"
    ? ($runOrigin === "agent" ? "Agent run · " : "") +
      ($genStatus.progress
        ? `Step ${$genStatus.progress.current_step}/${$genStatus.progress.total_steps}`
        : "Starting…")
    : "";
  // Mirrors the Rust `resolve_backend` rule: CPU when the saved selection is a
  // cpu device, or when there's no valid selection and no real GPU is present.
  $: willRunOnCpu = (() => {
    const sel = $settings?.gpu_device ?? null;
    const devices = $gpuDevices;
    const match = sel ? devices.find((d) => d.index === sel.index && d.name === sel.name) : undefined;
    if (match) return match.kind === "cpu";
    return !devices.some((d) => d.kind !== "cpu");
  })();

  // Ctrl/Cmd+Enter triggers Generate from anywhere (ignored mid-run).
  function onKey(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
      e.preventDefault();
      if (get(genStatus).kind !== "running" && !get(engineInstalling)) run();
    }
  }

  onMount(() => {
    const un = onProgress((p) => {
      genStatus.update((s) => s.kind === "running" ? { kind: "running", progress: p } : s);
      // Refresh the live draft on each step; ?t busts the webview image cache so
      // the same fixed file path reloads. Steps before the first write 404 →
      // ImagePreview's onerror keeps the prior view.
      // Session-monotonic counter (NOT p.current_step, which restarts at 1 per
      // batch image, and NOT reset per-run — either would repeat a `?t=` value
      // on the fixed preview path and the webview would serve a stale frame).
      if (previewPath) livePreview.set(imageSrc(previewPath) + "?t=" + (++previewTick));
    });
    const unPreview = onPreview((path) => { previewPath = path; });
    const unLora = onLoraMissing((name) => {
      if (get(runOrigin) === "agent") return;
      // The engine only knows the pool filename; show the label the user gave
      // it. Falls back to the stem if the row has since been removed.
      const label = get(loras).find((l) => l.name === name)?.display_name ?? name;
      if (!missingLoras.includes(label)) missingLoras = [...missingLoras, label];
    });
    const unCrash = onCrashedAfterSave(() => { if (get(runOrigin) !== "agent") crashedAfterSave = true; });
    const unStarted = onRunStarted((e) => { if (e.origin === "agent") agentStarted(e.request); });
    const unFinished = onRunFinished((e) => { if (e.origin === "agent") agentFinished(); });
    // A window that loads while an agent is generating never saw it start.
    currentRun().then((r) => { if (r?.origin === "agent") agentStarted(r.request); }).catch(() => {});
    window.addEventListener("keydown", onKey);
    return () => { un.then((f) => f()); unPreview.then((f) => f()); unLora.then((f) => f()); unCrash.then((f) => f()); unStarted.then((f) => f()); unFinished.then((f) => f()); window.removeEventListener("keydown", onKey); };
  });
</script>

<!-- Messages stack above the Generate row, so the button stays put at the
     composer's bottom-right whatever is reported. On a small window the
     message area is what scrolls, never the button. -->
<div class="gb">
  <div class="msgs">
  {#if $engineInstalling}
    <div class="cpu-note" role="status">Installing an engine update — generation resumes when it finishes.</div>
  {/if}

  {#if $genStatus.kind === "running" && willRunOnCpu}
    <div class="cpu-note" role="status">Running on CPU — this will be much slower.</div>
  {/if}

  {#if crashedAfterSave}
    <div class="info-note" role="status">
      <span>Your picture is saved and fine. Right after saving it, the image engine
      crashed while closing — a known fault in some graphics drivers (seen with
      NVIDIA), not a problem with your picture. If it happens often, a graphics
      driver update may help.</span>
      <button class="error-x" aria-label="Dismiss" on:click={() => (crashedAfterSave = false)}>✕</button>
    </div>
  {/if}
  {#if missingLoras.length > 0}
    <div class="cpu-note" role="status">
      {missingLoras.length === 1 ? "This LoRA was not found" : "These LoRAs were not found"}:
      {missingLoras.join(", ")}. The image was generated without
      {missingLoras.length === 1 ? "it" : "them"}.
    </div>
  {/if}

  {#if $genStatus.kind === "error" && !errorDismissed}
    <div class="error" role="alert">
      <div class="errortext">
        <span>{$genStatus.message}</span>
        {#if revertError}<span class="reverterr">Could not switch to the built-in engine: {revertError}</span>{/if}
      </div>
      {#if revertable}
        <button class="revert" on:click={revertEngine} disabled={reverting}>Use built-in engine</button>
      {/if}
      <button class="error-x" aria-label="Dismiss error" on:click={() => (errorDismissed = true)}>✕</button>
    </div>
  {/if}
  </div>
  <div class="bar">
    {#if $genStatus.kind === "running"}
      <div class="progress"><div class="fill" style="width:{pct}%"></div></div>
      <span class="step" aria-live="polite">{stepLabel}</span>
      <button class="cancel" on:click={cancelGeneration}>Cancel</button>
    {:else}
      <!-- An engine install holds the same slot a generation claims, and for the
           whole download. Refusing here says why; the backend's refusal is
           written for the other holder and would tell the user to press a Cancel
           that stops nothing. -->
      <button class="generate" on:click={run} disabled={$engineInstalling}>
        <span class="bolt" aria-hidden="true">⚡</span>
        Generate
        <span class="kbd" aria-hidden="true">Ctrl ↵</span>
      </button>
    {/if}
  </div>
</div>

<style>
  .gb { height:100%; min-height:0; display:flex; flex-direction:column; justify-content:flex-end; }
  .msgs { flex:0 1 auto; min-height:0; overflow-y:auto;
    scrollbar-width:thin; scrollbar-color:var(--border-strong) transparent; }
  .bar { flex:0 0 auto; }
  .bar { display:flex; gap:.5rem; align-items:center; justify-content:flex-end; min-height:44px; }
  .generate { flex:0 0 auto; min-width:200px; padding:0 22px; height:44px; border:none; border-radius:var(--radius); cursor:pointer;
    background:var(--accent); color:var(--on-accent); font:inherit; font-size:14px; font-weight:600;
    display:flex; align-items:center; justify-content:center; gap:9px; }
  .generate:hover { background:var(--accent-bright); }
  .generate:disabled { opacity:.55; cursor:default; }
  .generate:disabled:hover { background:var(--accent); }
  .bolt { font-size:14px; }
  /* A pill tinted from the button's own text colour, so it reads on any accent
     (dark text on golden in dark mode, white on blue in light mode). */
  .kbd { font-size:11px; font-weight:600; opacity:.75; background:color-mix(in srgb, currentColor 14%, transparent);
    border-radius:5px; padding:2px 6px; }
  .cancel { height:40px; padding:0 .9rem; font:inherit; }
  .progress { flex:1; height:12px; background:var(--border-subtle); border-radius:6px; overflow:hidden; }
  .fill { height:100%; background:var(--accent); transition:width .15s linear; }
  .step { font-size:.72rem; opacity:.75; font-variant-numeric:tabular-nums; white-space:nowrap; }
  /* Engine errors can be many lines long. Cap the banner and let it scroll
     internally so it never grows the sticky footer enough to shove Generate
     up over the prompt/settings. overflow-wrap stops long tokens (paths,
     tensor names) forcing horizontal overflow. */
  .error { margin-bottom:.5rem; padding:.5rem; border-radius:6px; background:var(--danger-tint);
    color:var(--danger-soft); font-size:.8rem; white-space:pre-wrap; overflow-wrap:anywhere;
    max-height:min(7.5rem, 14vh); overflow-y:auto; scrollbar-width:thin; scrollbar-color:var(--danger) transparent;
    display:flex; align-items:flex-start; gap:.5rem; }
  .errortext { flex:1; min-width:0; display:flex; flex-direction:column; gap:.35rem; }
  .reverterr { opacity:.85; }
  /* Sticks to the top of a scrolled banner so it stays reachable on a long
     engine dump. */
  .error-x { position:sticky; top:0; flex:0 0 auto; width:18px; height:18px; display:grid;
    place-items:center; border:none; background:transparent; color:inherit; cursor:pointer;
    font-size:11px; line-height:1; padding:0; }
  .error-x:hover { opacity:.7; }
  /* Sticky for the same reason as the dismiss button: on a long engine dump the
     way out must not scroll off the top of the banner. */
  .revert { position:sticky; top:0; flex:0 0 auto; font:inherit; font-size:11px;
    padding:2px 8px; white-space:nowrap; cursor:pointer; }
  .revert:disabled { opacity:.5; cursor:default; }
  /* Informational, not a warning: the run succeeded. */
  .info-note { margin-bottom:.5rem; padding:.4rem .5rem; border-radius:6px; background:var(--card);
    border:1px solid var(--border); color:var(--text-muted); font-size:.75rem; line-height:1.4;
    display:flex; align-items:flex-start; gap:.5rem; }
  .info-note span { flex:1; }
  .cpu-note { margin-bottom:.5rem; padding:.4rem .5rem; border-radius:6px; background:var(--warn-tint);
    color:var(--warn); font-size:.75rem; }
</style>
