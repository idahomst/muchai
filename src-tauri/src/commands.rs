use crate::engine::{self, ChildSlot, GenError};
use crate::types::{
    AppConfig, DownloadProgress, EngineSelection, GalleryItem, GenerationRequest, GpuDevice,
    ProgressUpdate, RunOrigin,
};
use crate::recipes::{self, ComponentRole};
use crate::types::ModelRef;
use crate::{
    catalog, completion, config, downloader, engine_install, engine_release, fit, gallery, hf,
    library, loras, manifest, models, types,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager, State};

/// One detected role → absolute path, for the folder auto-detect flow.
#[derive(serde::Serialize)]
pub struct DetectedSlot {
    pub role: ComponentRole,
    pub path: String,
}

/// Result of point-at-a-folder detection: best-matching family + pre-filled slots.
#[derive(serde::Serialize)]
pub struct DetectionResult {
    pub family: String,
    pub name: String,
    pub slots: Vec<DetectedSlot>,
}

pub struct AppState {
    pub config: Mutex<AppConfig>,
    pub child: ChildSlot,
    pub download_cancel: Arc<AtomicBool>,
    pub gpu_devices: Arc<Mutex<Option<Vec<GpuDevice>>>>,
    pub engine_version: Arc<Mutex<Option<Option<String>>>>,
    /// Set for the whole of a `generate` call — see [`RunGuard`].
    pub generating: Arc<AtomicBool>,
    /// Who holds `generating` while a run is in flight; `None` otherwise.
    pub run_origin: Arc<Mutex<Option<RunOrigin>>>,
    /// The request of the run in flight, so a window that loads mid-run (or a
    /// refused Generate) can show an agent's run it never saw start.
    pub run_request: Mutex<Option<GenerationRequest>>,
    /// The latest system-stats tick, for the agent endpoint's status tool.
    pub last_stats: Arc<Mutex<Option<crate::types::SystemStats>>>,
    /// The agent endpoint's listener while it runs, and why it is not running
    /// when switching it on failed.
    pub mcp: Mutex<Option<crate::mcp::server::McpServer>>,
    pub mcp_error: Mutex<Option<String>>,
    /// The token every request is checked against; shared with the listener
    /// so a new token applies to the very next request.
    pub mcp_token: Arc<Mutex<String>>,
}

/// Holds the single-flight claim on generation, releasing it on drop.
///
/// Generation shares three singletons: the one `child` slot (so Cancel kills
/// whichever run registered last), the one fixed live-preview path (so two runs
/// interleave frames, and the first to finish deletes the other's draft), and
/// one un-tagged stream of `generation:*` events. A second concurrent run
/// corrupts all three. The Generate button already gates this in the UI; the
/// guard makes it the backend's own invariant, so any future caller — a queue,
/// a shortcut, a local API — is turned away instead of quietly breaking it.
///
/// Drop-based release rather than an explicit clear: `generate` has many `?`
/// early returns, and a leaked flag would refuse every later run for the rest
/// of the session.
struct RunGuard(Arc<AtomicBool>, Option<Arc<Mutex<Option<RunOrigin>>>>);

impl RunGuard {
    /// `Some` when this call claimed the slot, `None` when a run is already active.
    fn claim(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag.clone(), None))
    }

    /// Claim for a generation run and record who started it, so the app can
    /// show an agent's run and refuse an agent's cancel of the user's run.
    /// On refusal the message names whoever holds the slot.
    fn claim_run(
        flag: &Arc<AtomicBool>,
        origin_slot: &Arc<Mutex<Option<RunOrigin>>>,
        origin: RunOrigin,
    ) -> Result<Self, String> {
        match Self::claim(flag) {
            Some(mut guard) => {
                *origin_slot.lock().unwrap() = Some(origin);
                guard.1 = Some(origin_slot.clone());
                Ok(guard)
            }
            None => Err(busy_message(*origin_slot.lock().unwrap(), origin)),
        }
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        // Clear the origin first: a reader that sees the flag free must not
        // still see the old holder.
        if let Some(slot) = &self.1 {
            // A poisoned lock still holds the value; clear it regardless.
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.0.store(false, Ordering::Release);
    }
}

/// The refusal a second run gets, naming who is already generating.
fn busy_message(holder: Option<RunOrigin>, requester: RunOrigin) -> String {
    match (holder, requester) {
        (Some(RunOrigin::Agent), RunOrigin::User) => {
            "An agent is creating an image. Wait for it to finish, or press Cancel.".into()
        }
        (Some(RunOrigin::Agent), RunOrigin::Agent) => {
            "MuchAI is busy: another agent request is creating an image. Try again when it finishes.".into()
        }
        (Some(RunOrigin::User), RunOrigin::Agent) | (None, RunOrigin::Agent) => {
            "MuchAI is busy: an image the user started in the app is being created. Try again when it finishes.".into()
        }
        (_, RunOrigin::User) => {
            "A generation is already running. Wait for it to finish, or press Cancel.".into()
        }
    }
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(crate) fn engine_binary_name() -> &'static str {
    if cfg!(windows) { "sd-cli.exe" } else { "sd-cli" }
}

/// Last path segment (handles both `/` and `\` separators), for family
/// heuristics. Returns the whole string when there is no separator.
fn basename(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// Directory holding `sd-cli` and its sibling `.so` files. Bundled apps resolve
/// it from the Tauri resource dir (`<resources>/engine`); dev falls back to the
/// source tree. `RUNPATH=$ORIGIN` then loads the siblings next to `sd-cli`.
fn engine_dir(app: &AppHandle) -> Option<PathBuf> {
    if let Ok(res) = app.path().resource_dir() {
        let d = res.join("engine");
        if d.join(engine_binary_name()).exists() {
            return Some(d);
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries/engine");
    if dev.join(engine_binary_name()).exists() {
        return Some(dev);
    }
    None
}

/// Load the bundled catalog from the Tauri resource dir, with a dev fallback to
/// the source tree. Missing/malformed → empty catalog (never fatal).
fn load_bundled_catalog(app: &AppHandle) -> Vec<catalog::CatalogEntry> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(res) = app.path().resource_dir() {
        candidates.push(res.join("catalog.json"));
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/catalog.json"));
    for path in candidates {
        if let Ok(s) = std::fs::read_to_string(&path) {
            return catalog::load_catalog_from_str(&s);
        }
    }
    Vec::new()
}

#[tauri::command]
pub fn catalog_entries(
    app: AppHandle,
    state: State<'_, AppState>,
    vram_total_mb: Option<u64>,
    ram_total_mb: Option<u64>,
) -> Vec<catalog::RatedCatalogEntry> {
    let models_dir = state.config.lock().unwrap().models_dir.clone();
    let installed = library::installed_catalog_ids(std::path::Path::new(&models_dir));
    let mut rated = catalog::rated_catalog_entries(load_bundled_catalog(&app), vram_total_mb, ram_total_mb);
    for r in &mut rated {
        r.installed = installed.contains(&r.entry.id);
    }
    rated
}

/// One installed model's VRAM-fit rating for the selector popover. Estimate is
/// `None` when component files are missing (broken entry).
#[derive(serde::Serialize)]
pub struct LibraryFit {
    pub id: String,
    pub estimate_mb: Option<u64>,
    pub verdict: fit::FitVerdict,
}

/// Rate every installed library model against the detected VRAM budget. Thin
/// glue over `models::sum_memory_bytes` + `fit::estimate_and_verdict`.
///
/// Deliberately *memory* bytes, not file bytes: an fp8 checkpoint occupies
/// roughly twice its file size once loaded, and rating it by file size showed
/// models as "tight" that cannot physically fit.
#[tauri::command]
pub fn rate_library(state: State<AppState>, vram_total_mb: Option<u64>) -> Vec<LibraryFit> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    library::scan_library(&models_dir)
        .iter()
        .map(|e| rate_entry(e, vram_total_mb))
        .collect()
}

/// One library entry's VRAM rating; shared with the agent endpoint.
pub(crate) fn rate_entry(e: &library::LibraryEntry, vram_total_mb: Option<u64>) -> LibraryFit {
    let bytes = models::sum_memory_bytes(&e.model.component_paths());
    let (estimate_mb, verdict) = fit::estimate_and_verdict(bytes, vram_total_mb);
    LibraryFit { id: e.id.clone(), estimate_mb, verdict }
}

/// The settings a library entry should start from: its own override, else its
/// family's defaults. The same answer `recommended_settings` gives the composer.
pub(crate) fn entry_recommended(e: &library::LibraryEntry) -> Option<types::GenDefaults> {
    if e.recommended_settings.is_some() {
        return e.recommended_settings;
    }
    recommended_for_family(&e.family, &basename(&model_file(&e.model)))
}

/// The diffusion model file of a model reference.
pub(crate) fn model_file(m: &ModelRef) -> String {
    match m {
        ModelRef::SingleFile { path } => path.clone(),
        ModelRef::MultiFile(c) => c.diffusion_model.clone(),
    }
}

/// Can this model take pictures to edit? The rule `resolve_ref_images` applies.
pub(crate) fn entry_edits_images(e: &library::LibraryEntry) -> bool {
    let has_vision_tower = match &e.model {
        ModelRef::MultiFile(c) => c.llm_vision.as_deref().is_some_and(|s| !s.trim().is_empty()),
        ModelRef::SingleFile { .. } => false,
    };
    recipes::edits_images(e.edits_images, Some(&e.family), has_vision_tower)
}

/// The built-in engine and its version: the engine agent runs use.
pub(crate) fn builtin_engine_version(app: &AppHandle, state: &AppState) -> Option<String> {
    let cfg = state.config.lock().unwrap().clone();
    let builtin = AppConfig { engine: EngineSelection::Builtin, ..cfg.clone() };
    let binary = resolve_binary(app, &builtin);
    if cfg.engine == EngineSelection::Builtin {
        cached_engine_version(state, binary.as_deref())
    } else {
        binary.as_deref().and_then(crate::devices::engine_version)
    }
}

/// A tag is used directly as a directory name under the engine store, so it
/// must be a single, ordinary path component. A hand-edited config could
/// otherwise supply `../models` or `/etc` — `Path::join` discards the base
/// entirely when handed an absolute path — and point the spawn at anything.
pub(crate) fn is_valid_engine_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag != "."
        && tag != ".."
        && tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Liveness test for a candidate engine binary.
///
/// `Path::exists()` is too weak here: it accepts a directory (the user picks
/// the folder instead of the binary in the file dialog) and a file that lost
/// its `+x` bit (zip extraction, or a store on a `noexec` mount). Both would
/// be *returned* rather than falling back, and the user would get
/// "Permission denied" from `Command::new` — a message that points at the
/// wrong problem. Folding both into the fallback means the app self-heals
/// instead.
fn is_runnable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// Pure resolution of an `EngineSelection` to a binary path, given the built-in
/// engine's directory and the writable engine store. Extracted from
/// `resolve_binary` so every branch is testable without a Tauri handle.
///
/// `Downloaded` and `Custom` deliberately fall back to the built-in engine when
/// their target is gone. A user stuck on a bad build who cannot reach
/// Preferences can delete one directory and the app returns to the shipped
/// engine by itself, instead of refusing to start.
fn resolve_engine_path(
    sel: &EngineSelection,
    builtin_dir: Option<&Path>,
    engines_root: &Path,
) -> Option<PathBuf> {
    let builtin = || {
        builtin_dir
            .map(|d| d.join(engine_binary_name()))
            .filter(|p| is_runnable(p))
    };
    let target = match sel {
        EngineSelection::Builtin => None,
        EngineSelection::Downloaded { tag } if is_valid_engine_tag(tag) => {
            Some(engines_root.join(tag).join(engine_binary_name()))
        }
        EngineSelection::Downloaded { .. } => None,
        EngineSelection::Custom { path } => Some(PathBuf::from(path)),
    };
    target.filter(|p| is_runnable(p)).or_else(builtin)
}

/// Resolve the engine binary the app should spawn, honouring the configured
/// `EngineSelection`.
fn resolve_binary(app: &AppHandle, cfg: &AppConfig) -> Option<PathBuf> {
    let builtin = engine_dir(app);
    resolve_engine_path(&cfg.engine, builtin.as_deref(), &config::engines_dir())
}

#[tauri::command]
pub fn get_settings(state: State<AppState>) -> AppConfig {
    state.config.lock().unwrap().clone()
}

#[tauri::command]
pub fn list_gpu_devices(app: AppHandle, state: State<AppState>) -> Vec<GpuDevice> {
    if let Some(cached) = state.gpu_devices.lock().unwrap().as_ref() {
        return cached.clone();
    }
    let cfg = state.config.lock().unwrap().clone();
    let devices = match resolve_binary(&app, &cfg) {
        Some(bin) => crate::devices::enumerate(&bin),
        None => Vec::new(),
    };
    *state.gpu_devices.lock().unwrap() = Some(devices.clone());
    devices
}

/// The running engine's commit, probed once per selection.
///
/// `devices::engine_version` spawns the binary and waits up to ten seconds for
/// its banner, on the caller's thread — and `engine_status` is a synchronous
/// command that the About dialog and the Engine panel both call. Caching it is
/// what keeps opening About from costing a subprocess every time. Only a change
/// of engine can change the answer, and that path drops the cache through
/// [`invalidate_engine_caches`].
fn cached_engine_version(state: &AppState, binary: Option<&Path>) -> Option<String> {
    if let Some(cached) = state.engine_version.lock().unwrap().as_ref() {
        return cached.clone();
    }
    let version = binary.and_then(crate::devices::engine_version);
    *state.engine_version.lock().unwrap() = Some(version.clone());
    version
}

/// Merge an incoming settings payload with the current backend state, keeping
/// the backend-owned fields from `current`. Pure so it is unit-testable.
///
/// The UI loads the config once at mount and sends the whole struct back on
/// every preference change, so any field the backend writes afterwards is
/// clobbered by the next theme toggle unless it is preserved here. Each of
/// these has its own command and none has a control in the settings payload:
/// `last_request` belongs to generation, `engine` to `engine_select` and the
/// installer, `engine_last_check` to the update check. Losing the last two is
/// not cosmetic — a reverted `engine` silently drops the user back to the
/// built-in binary, and a reverted `engine_last_check` makes the once-a-day
/// check run on every launch.
///
/// `engine_seen_tag` is deliberately *not* preserved: dismissing the update
/// badge is a UI act, and the panel records it through this same command.
fn merged_settings(current: &AppConfig, incoming: AppConfig) -> AppConfig {
    AppConfig {
        last_request: current.last_request.clone(),
        engine: current.engine.clone(),
        engine_last_check: current.engine_last_check,
        mcp_enabled: current.mcp_enabled,
        mcp_port: current.mcp_port,
        mcp_token: current.mcp_token.clone(),
        ..incoming
    }
}

/// Did the user point MuchAI at a different engine binary?
///
/// `EngineSelection` derives `PartialEq`; this exists to name the concept at
/// `engine_select`, the one command that can switch binaries, and to keep the
/// reason documented where the caches are dropped.
fn engine_changed(before: &EngineSelection, after: &EngineSelection) -> bool {
    before != after
}

/// Drop everything cached *about the engine binary* after a switch.
///
/// A different build may enumerate devices in a different order — the cached
/// list must go or `--backend vulkanN` would address the wrong GPU — and it
/// certainly reports a different commit, which the About dialog shows.
fn invalidate_engine_caches(state: &AppState) {
    *state.gpu_devices.lock().unwrap() = None;
    *state.engine_version.lock().unwrap() = None;
}

#[tauri::command]
pub fn set_settings(
    app: AppHandle,
    state: State<AppState>,
    config: AppConfig,
) -> Result<(), String> {
    // Merge AND persist under the lock so the preserved backend-owned fields
    // reflect the latest state and no concurrent mutator can slip a write in
    // between our merge and save. Matches the sibling mutators, which all
    // persist while still holding the lock.
    //
    // No engine-cache invalidation here: `merged_settings` keeps the current
    // selection, so this command cannot change which binary runs. Switching is
    // `engine_select`'s job, and that is where the caches are dropped.
    let gallery_dir = {
        let mut cfg = state.config.lock().unwrap();
        *cfg = merged_settings(&cfg, config);
        config::save_config_to(&config::config_file_path(), &cfg).map_err(|e| e.to_string())?;
        cfg.gallery_dir.clone()
    };
    // Keep the asset-protocol scope in sync so images in a newly chosen gallery
    // dir can be displayed without restarting the app.
    let _ = app.asset_protocol_scope().allow_directory(&gallery_dir, true);
    Ok(())
}

#[tauri::command]
pub fn list_history(state: State<AppState>) -> Vec<GalleryItem> {
    let dir = state.config.lock().unwrap().gallery_dir.clone();
    gallery::list_items(std::path::Path::new(&dir))
}

#[tauri::command]
pub fn delete_image(image_path: String) -> Result<(), String> {
    gallery::delete_to_trash(std::path::Path::new(&image_path))
}

/// Fixed path for the live-preview draft the engine overwrites during a run.
/// In the OS temp dir (tmpfs on Linux) so the tiny, constantly-rewritten file
/// is RAM-backed and cleared on reboot. Safe as a fixed (non-unique) path
/// because generation is single-flight — enforced by [`RunGuard`].
pub fn preview_path() -> PathBuf {
    std::env::temp_dir().join("muchai-preview").join("preview.png")
}

#[tauri::command]
pub fn cancel_generation(state: State<AppState>) {
    // The user may cancel any run, theirs or an agent's. "Nothing is running"
    // is not worth reporting to the Cancel button.
    let _ = cancel_run(&state, RunOrigin::User);
}

/// Stop the current run on behalf of `requester`.
///
/// The user can stop anything. An agent can stop only an agent's run: the
/// user's own image is never thrown away by a tool call.
pub fn cancel_run(state: &AppState, requester: RunOrigin) -> Result<(), String> {
    // Read the holder and take the child under the child lock, so the run
    // cannot change hands between the check and the kill.
    let mut child = state.child.lock().unwrap();
    let holder = *state.run_origin.lock().unwrap();
    match (holder, requester) {
        (None, RunOrigin::Agent) => return Err("Nothing is running.".into()),
        (Some(RunOrigin::User), RunOrigin::Agent) => {
            return Err(
                "The current run was started in the app; it can only be cancelled there.".into(),
            )
        }
        _ => {}
    }
    if let Some(mut c) = child.take() {
        let _ = c.kill();
    }
    drop(child);
    // Remove the live-preview draft immediately so a cancelled run leaves
    // nothing behind. The run's own cleanup (in `generate_core`) also deletes
    // it, but cancel may win the race. Best-effort.
    let _ = std::fs::remove_file(preview_path());
    if holder.is_none() {
        return Err("Nothing is running.".into());
    }
    Ok(())
}

/// The run in flight, as the app shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CurrentRun {
    pub origin: RunOrigin,
    pub request: GenerationRequest,
}

fn current_run_of(state: &AppState) -> Option<CurrentRun> {
    let origin = (*state.run_origin.lock().unwrap())?;
    let request = state.run_request.lock().unwrap().clone()?;
    Some(CurrentRun { origin, request })
}

/// What is generating right now, if anything: for a window that loads in the
/// middle of an agent's run, or whose Generate was refused because one began.
#[tauri::command]
pub fn current_run(state: State<AppState>) -> Option<CurrentRun> {
    current_run_of(&state)
}

/// Which engine a run uses. Agent runs always use the built-in engine: it is
/// the one this MuchAI build was tested with, whatever the user switched to.
fn engine_for(origin: RunOrigin, selected: &EngineSelection) -> EngineSelection {
    match origin {
        RunOrigin::User => selected.clone(),
        RunOrigin::Agent => EngineSelection::Builtin,
    }
}

/// Only the user's own runs become "last used settings": an agent's run must
/// not change what the composer shows at the next launch.
/// The seed the engine is given. A random seed (-1) is picked here: the
/// engine no longer reports the seed it chooses, and an image whose seed is
/// unknown can never be made again. Kept within 0..=i32::MAX, which every
/// engine build accepts.
pub(crate) fn concrete_seed(seed: i64) -> i64 {
    if seed >= 0 {
        return seed;
    }
    let b = uuid::Uuid::new_v4().into_bytes();
    (u32::from_le_bytes([b[0], b[1], b[2], b[3]]) & 0x7fff_ffff) as i64
}

fn persists_last_request(origin: RunOrigin) -> bool {
    origin == RunOrigin::User
}

/// What a finished run produced, plus plain-language notes about it (a LoRA
/// the engine skipped, a driver crash after saving) for callers that are not
/// listening to the app's events.
pub struct RunOutcome {
    pub items: Vec<GalleryItem>,
    pub notices: Vec<String>,
}

/// Text shown when the engine crashed while closing, after every image was
/// saved. Mirrors the composer's note.
const CRASHED_AFTER_SAVE_NOTICE: &str = "The picture is saved and fine. Right after saving it, the image engine crashed while closing — a known fault in some graphics drivers (seen with NVIDIA), not a problem with the picture.";

/// Whether this run's reference images may reach the engine, or why not.
///
/// Edit-capability is asked two ways, because one is not enough:
///
/// 1. `family` — the resolved manifest family. Sufficient, not authoritative:
///    the two questions are OR-ed, so a family that is not an edit family does
///    not veto a model that carries a vision tower. A user who hand-assembles
///    an edit stack under family `custom` still gets their reference through.
/// 2. The model itself carrying a `llm_vision` component. `family` is `None`
///    for an ad-hoc request, and `ParamsPanel.load()` deliberately replays a
///    gallery item as ad-hoc. Without this fallback a replayed edit would run
///    as text-to-image and *succeed*, silently ignoring the reference — the
///    worst failure mode available, since the output looks fine.
///
/// A vision tower is a sound signal: it is the component that makes reading a
/// reference physically possible, and only an edit recipe assembles one.
///
/// A non-edit model is never an error: the user's reference is preserved and
/// simply not passed, so switching to a text-to-image model to try a variation
/// and switching back does not cost them the image they chose. Discarding a
/// user's input to keep internal state tidy is the wrong trade — the same rule
/// the LoRA selection follows.
///
/// An ad-hoc request carries no family and no manifest, so the first two layers
/// cannot speak for it. A replayed gallery item is exactly that (`ParamsPanel`
/// sets `model_id: null` to keep the frozen ModelRef), and a replayed Kontext
/// run has no vision tower either — it would generate from scratch and ignore
/// the reference, which is the failure mode that looks like success. So a
/// non-empty `ref_images` on an ad-hoc request is itself the evidence: there is
/// no other way that list gets populated. A mismatched model then fails loudly
/// at the engine, which beats a wrong picture that looks right.
fn resolve_ref_images(
    family: Option<&str>,
    edits_override: Option<bool>,
    model: &ModelRef,
    ref_images: &[String],
) -> Result<bool, String> {
    let has_vision_tower = match model {
        ModelRef::MultiFile(c) => {
            c.llm_vision.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false)
        }
        ModelRef::SingleFile { .. } => false,
    };
    let ad_hoc_with_refs = family.is_none() && edits_override.is_none() && !ref_images.is_empty();
    let is_edit =
        recipes::edits_images(edits_override, family, has_vision_tower) || ad_hoc_with_refs;
    if !is_edit {
        return Ok(false);
    }
    // An edit-capable model may also generate from scratch (Qwen-Image 2.1 does
    // both), so the reference is optional: none means an ordinary run.
    if ref_images.is_empty() {
        return Ok(false);
    }
    for (i, p) in ref_images.iter().enumerate() {
        if !std::path::Path::new(p).exists() {
            // Numbered as on the composer's thumbnails, so the user knows which
            // picture to replace.
            return Err(format!("Picture {} is no longer at {p}. Choose it again.", i + 1));
        }
    }
    Ok(true)
}

#[tauri::command]
pub async fn generate(
    app: AppHandle,
    state: State<'_, AppState>,
    request: GenerationRequest,
) -> Result<Vec<GalleryItem>, String> {
    generate_core(&app, &state, request, RunOrigin::User, Box::new(|_| {}))
        .await
        .map(|o| o.items)
}

/// One generation run, for the app (`User`) or a coding agent (`Agent`).
///
/// Emits `generation:started` once the run holds the slot and
/// `generation:finished` on every exit after that, so the app can show an
/// agent's run as it happens.
pub async fn generate_core(
    app: &AppHandle,
    state: &AppState,
    request: GenerationRequest,
    origin: RunOrigin,
    on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
) -> Result<RunOutcome, String> {
    // Claimed first, before any work: everything below assumes it is the only
    // run in flight. Released when `_run` drops on any exit path.
    let _run = RunGuard::claim_run(&state.generating, &state.run_origin, origin)?;
    *state.run_request.lock().unwrap() = Some(request.clone());
    let _ = app.emit(
        "generation:started",
        serde_json::json!({ "origin": origin, "request": &request }),
    );
    let result = run_claimed(app, state, request, origin, on_progress).await;
    *state.run_request.lock().unwrap() = None;
    let _ = app.emit(
        "generation:finished",
        serde_json::json!({
            "origin": origin,
            "ok": result.is_ok(),
            "error": result.as_ref().err(),
        }),
    );
    result
}

/// The body of a run; the caller holds the generation slot.
async fn run_claimed(
    app: &AppHandle,
    state: &AppState,
    request: GenerationRequest,
    origin: RunOrigin,
    on_progress: Box<dyn Fn(ProgressUpdate) + Send>,
) -> Result<RunOutcome, String> {
    let mut cfg = state.config.lock().unwrap().clone();
    // An agent always runs the built-in engine (see `engine_for`). The device
    // list is cached per engine, so a run on a different engine than the
    // selected one enumerates afresh: another build may number the GPUs
    // differently, and `--backend vulkanN` must never land on the wrong one.
    let other_engine = engine_for(origin, &cfg.engine) != cfg.engine;
    cfg.engine = engine_for(origin, &cfg.engine);
    // Single source of truth: for a managed model, re-read its components from
    // model.json here — the last stop before the engine — so a stale snapshot
    // (frontend store, persisted last_request, or a hand-edited manifest) can
    // never send wrong component paths. Ad-hoc models keep their literal ref.
    // The seed as asked for: a random choice stays random for the next run.
    let asked_seed = request.seed;
    let request = {
        let mut r = request;
        r.model = library::resolve_request_model(std::path::Path::new(&cfg.models_dir), &r)?;
        r.seed = concrete_seed(r.seed);
        r
    };
    if let ModelRef::MultiFile(c) = &request.model {
        let missing = crate::types::missing_components(c);
        if !missing.is_empty() {
            let roles: Vec<String> = missing.iter().map(|(r, _)| format!("{r:?}")).collect();
            return Err(format!(
                "This model is missing component files ({}). Re-assemble or re-download it.",
                roles.join(", ")
            ));
        }
    }
    // LoRAs are validated here, before anything expensive happens, for the same
    // reason the component check above is: the engine's own failure mode is a
    // warning and a wrong-looking-but-successful image.
    let lora_dir =
        loras::resolve_selection(std::path::Path::new(&cfg.models_dir), &request.loras)?;
    // Reference images are decided here for the same reason: a reference given
    // to a model that would ignore it produces a confident, unrelated image.
    // The family and the per-model override are re-read from model.json
    // alongside the components above.
    let facts =
        library::resolve_request_edit_facts(std::path::Path::new(&cfg.models_dir), &request);
    let ref_images = resolve_ref_images(
        facts.family.as_deref(),
        facts.edits_images,
        &request.model,
        &request.ref_images,
    )?;
    // Validate the saved device against the enumerated list (cached) and map it
    // to a backend; a stale/absent selection falls back to the engine default
    // when a real GPU exists, or to the CPU backend when none does.
    let binary = resolve_binary(app, &cfg)
        .ok_or_else(|| "stable-diffusion engine not found. Set its path in Settings.".to_string())?;
    let backend = {
        let devices = if other_engine {
            crate::devices::enumerate(&binary)
        } else {
            // Enumerate on demand (and cache) if the picker never warmed the
            // list, so a stored selection is always validated before mapping
            // to a backend.
            let mut guard = state.gpu_devices.lock().unwrap();
            guard.get_or_insert_with(|| crate::devices::enumerate(&binary)).clone()
        };
        crate::devices::resolve_backend(cfg.gpu_device.clone(), &devices)
    };

    let gallery_dir = PathBuf::from(&cfg.gallery_dir);
    std::fs::create_dir_all(&gallery_dir).map_err(|e| e.to_string())?;
    // Prefix the id with the Unix second the run started so file names sort in
    // creation order in any file manager; the uuid keeps them unique within a
    // second. The same value lands in the sidecar's `created_at_unix`.
    let started_at = now_unix();
    let id = format!("{started_at}-{}", uuid::Uuid::new_v4());
    let ext = request.output_format.extension();
    let image_path = gallery_dir.join(format!("{id}.{ext}"));

    let slot = state.child.clone();
    let app2 = app.clone();
    let app3 = app.clone();
    let req = request.clone();
    let img = image_path.clone();
    let backend_owned = backend;
    // Live preview: when enabled, the engine writes a rough draft to a fixed
    // file every 2 steps; the frontend reloads it on each progress tick.
    let preview = if cfg.live_preview { Some(preview_path()) } else { None };
    if let Some(p) = &preview {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Tell the frontend where the draft will appear (file arrives ~step 2).
        let _ = app.emit("generation:preview", p.to_string_lossy().to_string());
    }
    let engine_opts = crate::command_builder::EngineOptions {
        preview_path: preview.as_ref().map(|p| p.to_string_lossy().into_owned()),
        lora_dir,
        ref_images,
    };
    let notices: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let notices2 = notices.clone();

    // Run the (blocking) engine on a worker thread so the async command yields.
    let joined = tauri::async_runtime::spawn_blocking(move || {
        engine::run_generation(
            &binary,
            &req,
            &img,
            engine::RunOptions { backend: backend_owned.as_deref(), opts: engine_opts },
            &slot,
            |p| {
                on_progress(p);
                let _ = app2.emit("generation:progress", p);
            },
            |name| {
                notices2.lock().unwrap().push(format!(
                    "The engine could not find the LoRA \"{name}\" and made the image without it."
                ));
                let _ = app3.emit("generation:lora_missing", name);
            },
        )
    })
    .await;

    // The engine has exited, so no more preview writes: remove the draft file
    // regardless of outcome (success, error, cancel, or a worker-thread panic).
    // Done before the `?` below so a JoinError can't leak the draft. Best-effort.
    if let Some(p) = &preview {
        let _ = std::fs::remove_file(p);
    }

    let result = joined.map_err(|e| e.to_string())?;

    // A crash after every image was saved (the NVIDIA driver failing during
    // exit) delivered the run: keep the images, and tell the user plainly
    // what happened instead of reporting a failure that did not happen.
    let (result, crash_tail) = match result {
        Err(GenError::CrashedAfterSave { seeds, stderr_tail }) => (Ok(seeds), Some(stderr_tail)),
        other => (other, None),
    };

    match result {
        Ok(seeds) => {
            // For batch_count > 1 the engine writes "{id}_0.png", "{id}_1.png", …;
            // for a single image it writes "{id}.png". Discover whichever exist so
            // every produced image becomes its own selectable, reproducible item.
            let batch = request.batch_count.max(1) as usize;
            let mut produced: Vec<(usize, PathBuf)> = Vec::new();
            for i in 0..batch {
                let p = gallery_dir.join(format!("{id}_{i}.{ext}"));
                if p.exists() {
                    produced.push((i, p));
                }
            }
            if produced.is_empty() && image_path.exists() {
                produced.push((0, image_path.clone()));
            }
            if produced.is_empty() {
                // The engine claimed it saved the images, yet none are there:
                // then the crash is the story, so report it as the failure.
                if let Some(tail) = crash_tail {
                    return Err(format!("Image generation failed (the engine crashed):\n{}", tail.trim()));
                }
                return Err("Engine finished but no image file was found.".to_string());
            }

            let produced_len = produced.len();
            let multi = produced_len > 1;
            let mut items = Vec::with_capacity(produced.len());
            for (i, path) in produced {
                // Prefer the engine-reported seed; otherwise derive it (base + i,
                // the base is never -1 here: `concrete_seed` picked it).
                let seed = seeds.get(i).copied().unwrap_or(if request.seed >= 0 {
                    request.seed + i as i64
                } else {
                    -1
                });
                let mut req_i = request.clone();
                req_i.seed = seed;
                req_i.batch_count = 1; // each item is one concrete image
                // Gallery items are frozen historical snapshots: their `model`
                // is the fully-resolved ref that actually generated the image.
                // Clear `model_id` so replaying one never re-resolves against a
                // since-changed (or deleted) manifest.
                req_i.model_id = None;
                // References the run did not use (a non-edit model, or an edit
                // model run from scratch) are leftovers in the form, not part of
                // how this image was made. Recording them would label it
                // "Editing …" and make a replay look like an edit.
                if !ref_images {
                    req_i.ref_images.clear();
                }
                let item = GalleryItem {
                    id: if multi { format!("{id}_{i}") } else { id.clone() },
                    image_path: path.to_string_lossy().into_owned(),
                    request: req_i,
                    created_at_unix: started_at,
                    batch_id: id.clone(),
                    batch_index: i as u32,
                    batch_size: produced_len as u32,
                    origin,
                };
                gallery::write_sidecar(&path, &item).map_err(|e| e.to_string())?;
                items.push(item);
            }
            // persist last-used request (the original, with its batch settings)
            if persists_last_request(origin) {
                let mut c = state.config.lock().unwrap();
                c.last_request = request.clone();
                c.last_request.seed = asked_seed;
                let _ = config::save_config_to(&config::config_file_path(), &c);
            }
            let mut notices = std::mem::take(&mut *notices.lock().unwrap());
            if crash_tail.is_some() {
                notices.push(CRASHED_AFTER_SAVE_NOTICE.to_string());
                let _ = app.emit("generation:crashed_after_save", ());
            }
            Ok(RunOutcome { items, notices })
        }
        // User pressed Cancel: not a failure. Return no images so the frontend
        // drops back to idle (keeping the current preview) instead of showing a
        // red error, ready for the next run.
        Err(GenError::Cancelled) => Ok(RunOutcome { items: Vec::new(), notices: Vec::new() }),
        Err(GenError::NonZero { oom: true, .. }) => Err(
            "Out of GPU memory. Try a smaller width/height or batch count.".to_string(),
        ),
        // Surface the engine's own stderr so failures are diagnosable instead
        // of an opaque "exited with code N".
        Err(GenError::NonZero { code, stderr_tail, .. }) => {
            let tail = stderr_tail.trim();
            if let Some(hint) = lora_shape_hint(tail, &request.loras) {
                return Err(format!("{hint}\n\n{tail}"));
            }
            if let Some(hint) = gpu_hang_hint(tail, request.width, request.height) {
                return Err(format!("{hint}\n\n{tail}"));
            }
            if tail.is_empty() {
                Err(format!("Image generation failed (engine exited with code {code:?})."))
            } else {
                Err(format!("Image generation failed (code {code:?}):\n{tail}"))
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

#[tauri::command]
pub async fn pick_model_file(app: AppHandle, start_dir: Option<String>) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let mut dialog = app
        .dialog()
        .file()
        .add_filter("Models", &["safetensors", "gguf", "ckpt"]);
    // Open in the caller-supplied folder (e.g. the model's own dir when editing)
    // so the user isn't dumped in the process CWD. Ignore a missing/invalid dir.
    if let Some(dir) = start_dir {
        let p = PathBuf::from(&dir);
        if p.is_dir() {
            dialog = dialog.set_directory(&p);
        }
    }
    let file = dialog.blocking_pick_file();
    file.and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
}

/// A reference image the user has chosen: where it is, how big it is, and the
/// output size MuchAI will suggest for editing it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RefImageInfo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub suggested_width: u32,
    pub suggested_height: u32,
}

/// Read a candidate reference image's header and describe it. Pure enough to
/// test: no dialog, no app handle, no scope grant.
///
/// Only the first 1 MB is read, so pointing this at a 400 MB file is cheap.
/// The cap bounds the read, not the open: `File::open` on a FIFO still blocks
/// until a writer appears. That is acceptable here because the path comes from
/// the user's own file picker or drop, not from anything remote.
pub(crate) fn inspect_ref_image(path: &str) -> Result<RefImageInfo, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| format!("Could not read {path}: {e}"))?;
    let mut head = Vec::new();
    f.take(1024 * 1024)
        .read_to_end(&mut head)
        .map_err(|e| format!("Could not read {path}: {e}"))?;
    let (width, height) = crate::imagedim::dimensions(&head)
        .ok_or_else(|| "That file isn't an image MuchAI can read. Use a PNG, JPEG or WebP.".to_string())?;
    let (suggested_width, suggested_height) = crate::imagedim::suggest_size(width, height);
    Ok(RefImageInfo {
        path: path.to_string(),
        width,
        height,
        suggested_width,
        suggested_height,
    })
}

/// Inspect a reference image and grant the webview permission to display that
/// one file.
///
/// `allow_file`, not `allow_directory`: a reference can live anywhere, and
/// granting its folder would expose every other file in it — someone editing
/// one holiday photo would hand the webview the whole album.
#[tauri::command]
pub async fn pick_ref_image(app: AppHandle, path: String) -> Result<RefImageInfo, String> {
    let info = inspect_ref_image(&path)?;
    let _ = app.asset_protocol_scope().allow_file(&info.path);
    Ok(info)
}

/// The OS file dialog for choosing a reference image. `None` when cancelled.
/// Inspection is a separate call so the ✎ button can reuse it with a path it
/// already has.
#[tauri::command]
pub async fn pick_ref_image_dialog(app: AppHandle, start_dir: Option<String>) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let mut dialog = app
        .dialog()
        .file()
        .add_filter("Images", &["png", "jpg", "jpeg", "webp"]);
    if let Some(dir) = start_dir {
        let p = PathBuf::from(&dir);
        if p.is_dir() {
            dialog = dialog.set_directory(&p);
        }
    }
    let file = dialog.blocking_pick_file();
    file.and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
}

/// Open a folder (or file) in the OS file manager / default app. Runs the
/// opener via its Rust API so it isn't subject to the JS command's path scope
/// (the gallery dir is user-chosen and trusted).
#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    tauri_plugin_opener::open_path(path, None::<&str>).map_err(|e| e.to_string())
}

/// Open an external URL in the user's default browser (e.g. a catalog entry's
/// source page, so we honestly surface where a model is downloaded from).
/// https-only, to avoid opening arbitrary local/file schemes.
#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("only https URLs may be opened".into());
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn pick_gallery_dir(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let dir = app.dialog().file().blocking_pick_folder();
    dir.and_then(|d| d.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn list_library(state: State<AppState>) -> Vec<crate::library::LibraryEntry> {
    let models_dir = state.config.lock().unwrap().models_dir.clone();
    crate::library::scan_library(std::path::Path::new(&models_dir))
}

#[tauri::command]
pub fn delete_model(path: String) -> Result<(), String> {
    let p = PathBuf::from(&path);
    if !p.is_file() {
        return Err("That model file no longer exists.".into());
    }
    // Move to the OS trash (recoverable from the file manager) rather than
    // unlinking, mirroring image deletion via gallery::delete_to_trash.
    trash::delete(&p).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cancel_download(state: State<AppState>) {
    state.download_cancel.store(true, Ordering::SeqCst);
}

/// Infer a model family from a diffusion filename. Falls back to the sd15/sdxl
/// name heuristic when no family keyword matches.
fn infer_single_file_family(filename: &str) -> String {
    let lower = filename.to_lowercase();
    // Separators are dropped before matching. Vendors write the same model as
    // "flux2", "flux-2" and "flux_2", and testing the raw string filed a real
    // `flux-2-klein-4b-Q8.gguf` under `flux1` — it missed the "flux2" needle
    // and hit "flux" instead. That mislabelled model then hid every flux2 LoRA.
    let squashed: String = lower.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    for (needle, family) in [
        // Every edit-capable family must be tested before the base family
        // whose name is a prefix of theirs, or "flux"/"qwen" claims them first
        // and the model silently loses its edit capability.
        ("kontext", "flux1-kontext"),
        ("qwenimageedit", "qwen-image-edit"),
        ("qwenedit", "qwen-image-edit"),
        ("qwenimage21turbo", "qwen-image-2.1-turbo"),
        ("qwenimage21", "qwen-image-2.1"),
        ("flux2", "flux2"),
        ("flux3", "flux3"),
        // Before "flux": no Krea 2 file says "flux", but FLUX.1 Krea dev
        // files say "krea" — hence "krea2", never plain "krea".
        ("krea2", "krea2"),
        ("flux", "flux1"),
        ("qwen", "qwen-image"),
        ("zimage", "z-image"),
        ("sd3", "sd3"),
    ] {
        if squashed.contains(needle) {
            return family.to_string();
        }
    }
    if lower.contains("xl") { "sdxl".into() } else { "sd15".into() }
}

/// Translate a tensor-shape abort into something actionable, when a LoRA was in
/// play and is therefore the likely cause.
///
/// The engine dies on `GGML_ASSERT(ggml_can_mul_mat(a, b))` deep in the graph
/// and prints a C source path — unreadable, and it names no LoRA. A LoRA
/// trained for a different size of the same architecture reaches this: MuchAI's
/// family granularity cannot tell FLUX.2 klein 4B from klein 9B, so the user is
/// allowed to try the combination and needs to be told what went wrong.
///
/// Pure, and deliberately silent when nothing was selected — a shape mismatch
/// with no LoRA is a different bug and must not be misattributed.
fn lora_shape_hint(stderr_tail: &str, selection: &[types::LoraSelection]) -> Option<String> {
    if selection.is_empty() || !stderr_tail.contains("ggml_can_mul_mat") {
        return None;
    }
    let names: Vec<&str> = selection.iter().map(|s| s.name.as_str()).collect();
    Some(format!(
        "This model and LoRA don't fit together — the LoRA was trained for a \
         differently-sized version of this model. Turn off {} and try again, or \
         switch to the model it was made for.",
        names.join(", ")
    ))
}

/// Recognise a GPU *reset*, which reads nothing like an out-of-memory failure but
/// is what a too-large canvas actually produces on a slow device.
///
/// The kernel watchdogs every submission: when one compute dispatch runs longer
/// than `amdgpu.lockup_timeout` (or the NVIDIA/Intel equivalent) the driver kills
/// the queue and every later call fails with "device lost". Measured on an AMD
/// Radeon 8060S (Strix Halo), Z-Image-Turbo at 2048x2048: `ring comp_1.1.1
/// timeout` in dmesg, `vk::DeviceLostError` from the engine, exit code None
/// (SIGABRT from the uncaught throw). At 1024x1024 the same model is fine — the
/// dispatch is 4x smaller and lands inside the watchdog.
///
/// This is a wall-clock limit, not a capacity one, so neither Low-VRAM nor the
/// always-on `--diffusion-fa`/`--vae-tiling` pair can help: they cap buffer size,
/// not how long one dispatch runs.
fn gpu_hang_hint(stderr_tail: &str, width: u32, height: u32) -> Option<String> {
    let l = stderr_tail.to_lowercase();
    if !(l.contains("devicelost") || l.contains("device lost") || l.contains("context is lost")) {
        return None;
    }
    Some(format!(
        "The GPU driver reset the device mid-run. At {width}x{height} a single \
         operation takes longer than the kernel's watchdog allows, so it was \
         killed — this is a time limit, not a memory one, and Low-VRAM won't \
         change it. Generate at a smaller size (1024x1024 is a safe starting \
         point) and upscale, or raise the watchdog: on AMD, boot with \
         `amdgpu.lockup_timeout=10000,600000,10000,10000`."
    ))
}

/// Pick the auth token for a download URL by host. HuggingFace → `hf_token`;
/// Civitai → `civitai_token`; anything else → no token (empty string).
/// Bearer auth is applied by `downloader::download_to` only when non-empty.
fn token_for_url(url: &str, hf_token: &str, civitai_token: &str) -> String {
    let u = url.to_lowercase();
    if u.contains("huggingface.co") || u.contains("hf.co") {
        hf_token.to_string()
    } else if u.contains("civitai.com") || u.contains("civitai.red") {
        civitai_token.to_string()
    } else {
        String::new()
    }
}

/// Engine flags (`vae_format`/`prediction`) for a family, derived from its
/// recipe. Unknown families and recipes that declare no flags (e.g. z-image)
/// yield empty defaults.
fn flags_for_family(family: &str) -> manifest::ManifestFlags {
    recipes::recipe_for(family)
        .map(|r| manifest::ManifestFlags {
            vae_format: r.vae_format.map(str::to_string),
            prediction: r.prediction.map(str::to_string),
            sigmas: r.sigmas.map(str::to_string),
        })
        .unwrap_or_default()
}

/// Every catalog id: folder names a user's own model must not take.
fn catalog_ids(app: &AppHandle) -> Vec<String> {
    load_bundled_catalog(app).into_iter().map(|e| e.id).collect()
}

/// Why a catalog entry must not install into `model_dir`, or `None` when it may:
/// the folder is free, empty, or holds this same entry's earlier install. Model
/// folders are named after the model, so a user's own model can sit on a
/// catalog id, and an install there would overwrite it — or, on a failed or
/// cancelled download, delete it.
/// Why a catalog model must not be added: it is already installed. Adding it
/// again would download its files over the ones in use and rewrite its
/// `model.json`, losing edits made to it.
fn already_installed(installed: &std::collections::HashSet<String>, catalog_id: &str) -> Option<String> {
    installed.contains(catalog_id).then(|| "This model is already installed.".to_string())
}

/// Clean up after a catalog install that failed or was cancelled. Only a
/// folder this install created goes: one that was already there holds a model
/// (or the part of one) the user had before, and deleting it would lose it.
fn discard_failed_install(model_dir: &std::path::Path, existed_before: bool) {
    if !existed_before {
        let _ = std::fs::remove_dir_all(model_dir);
    }
}

fn catalog_folder_conflict(model_dir: &std::path::Path, catalog_id: &str) -> Option<String> {
    let empty = std::fs::read_dir(model_dir).map(|mut d| d.next().is_none()).unwrap_or(true);
    if empty {
        return None;
    }
    match manifest::load_from(model_dir) {
        Ok(m) if matches!(&m.source, manifest::ManifestSource::Catalog { catalog_id: c, .. } if c == catalog_id) => None,
        _ => Some(format!(
            "The folder \"{catalog_id}\" in your models directory already holds another model. \
             Rename or remove that model first."
        )),
    }
}

/// Download every file a catalog entry needs (diffusion + any pooled/override
/// shared components) and write its `model.json`. Shared components already
/// present in the pool (from a prior install) are skipped, not re-downloaded.
/// On any download failure the freshly-created per-model folder is removed;
/// the shared pool is left untouched since other models may depend on it.
#[tauri::command]
pub async fn add_catalog_model(
    app: AppHandle,
    state: State<'_, AppState>,
    catalog_id: String,
) -> Result<library::LibraryEntry, String> {
    let (models_dir, hf_token, civitai_token) = {
        let cfg = state.config.lock().unwrap();
        (PathBuf::from(&cfg.models_dir), cfg.hf_token.clone().unwrap_or_default(), cfg.civitai_token.clone().unwrap_or_default())
    };
    if models_dir.as_os_str().is_empty() {
        return Err("models directory is not set".into());
    }
    let entry = load_bundled_catalog(&app)
        .into_iter()
        .find(|e| e.id == catalog_id)
        .ok_or_else(|| format!("unknown catalog entry {catalog_id}"))?;

    if safe_child_dir(&models_dir, &entry.id).is_none() {
        return Err("invalid model id".into());
    }
    if let Some(why) = already_installed(&library::installed_catalog_ids(&models_dir), &entry.id) {
        return Err(why);
    }
    let plan = catalog::plan_entry_downloads(&entry, &models_dir);
    let model_dir = plan.model_dir.clone();
    if let Some(why) = catalog_folder_conflict(&model_dir, &entry.id) {
        return Err(why);
    }
    let existed_before = std::fs::read_dir(&model_dir).map(|mut d| d.next().is_some()).unwrap_or(false);
    let file_count = plan.files.len() as u32;

    let cancel = state.download_cancel.clone();
    // The UI triggers at most one download at a time; this reset assumes that
    // single-flight invariant (concurrent downloads would share one cancel flag).
    cancel.store(false, Ordering::SeqCst);
    let app2 = app.clone();
    let files = plan.files.clone();

    let dl = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        for (i, file) in files.iter().enumerate() {
            // A file already in place is complete (downloads land under a
            // .part name and are renamed at the end): an interrupted install
            // fetches only what it is missing.
            if file.dest.exists() {
                continue;
            }
            let token = token_for_url(&file.url, &hf_token, &civitai_token);
            let name = file.dest.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            // Throttle: emit at most every ~4 MiB (or on completion) so multi-GB
            // downloads don't flood the frontend with ~100k IPC events.
            let mut last_emit: u64 = 0;
            let app3 = app2.clone();
            let name2 = name.clone();
            downloader::download_to(
                &file.url,
                &token,
                &file.dest,
                move |downloaded, total| {
                    if downloaded.saturating_sub(last_emit) >= 4 << 20 || Some(downloaded) == total {
                        last_emit = downloaded;
                        let _ = app3.emit(
                            "model:download:progress",
                            DownloadProgress {
                                downloaded,
                                total,
                                file_index: Some(i as u32),
                                file_count: Some(file_count),
                                file_name: Some(name2.clone()),
                            },
                        );
                    }
                },
                &cancel,
            )
            .map_err(|e| e.message())?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Err(e) = dl {
        discard_failed_install(&model_dir, existed_before);
        return Err(e);
    }

    let mut components = manifest::ManifestComponents::default();
    for file in &plan.files {
        components.set_role(file.role, manifest::relativize(&model_dir, &file.dest.to_string_lossy()));
    }
    // Seed engine flags from the family recipe so vae_format/prediction are
    // applied on install (e.g. sd3, flux1/2, qwen-image). Unknown families and
    // recipes with no flags (e.g. z-image) fall back to empty defaults.
    let flags = flags_for_family(&entry.family);
    let man = manifest::ModelManifest {
        schema_version: manifest::MANIFEST_SCHEMA_VERSION,
        id: entry.id.clone(),
        name: entry.name.clone(),
        family: entry.family.clone(),
        source: manifest::ManifestSource::Catalog {
            catalog_id: entry.id.clone(),
            url: entry.source_url.clone(),
        },
        components,
        flags,
        recommended_settings: None,
        edits_images: None,
    };
    manifest::save_to(&model_dir, &man).map_err(|e| e.to_string())?;

    Ok(library::entry_from_manifest(&model_dir, &man))
}

/// Fill every required role a model is missing that its recipe can supply.
/// A component already in `shared/<pool_family>/` is wired into the manifest
/// and never re-downloaded; anything absent is fetched into the pool. Mutates
/// `man` in place — the caller saves it.
///
/// Roles no `SharedComponent` covers (in practice the diffusion model itself)
/// are left alone rather than guessed at. They stay visible in the entry's
/// `incomplete` list, which is where the user is offered a file picker.
///
/// One routine, two callers (`add_url_model` and `complete_model`) so that an
/// add and a repair cannot drift apart.
async fn fill_required_components(
    app: &AppHandle,
    models_dir: &Path,
    hf_token: String,
    civitai_token: String,
    cancel: Arc<AtomicBool>,
    model_dir: &Path,
    man: &mut manifest::ModelManifest,
) -> Result<(), String> {
    let rows = completion::plan_completion(&man.family, &man.components, models_dir);
    let Some(recipe) = recipes::recipe_for(&man.family) else {
        return Ok(());
    };
    let pool = models_dir.join("shared").join(recipe.pool_family);

    // role, url, destination in the pool, already-on-disk
    let mut fill: Vec<(ComponentRole, String, PathBuf, bool)> = Vec::new();
    for row in rows {
        let (Some(filename), true) = (row.filename.clone(), row.fillable) else {
            continue; // nothing can supply this role automatically
        };
        let url = match recipe.shared.iter().find(|s| s.role == row.role) {
            Some(s) => s.url.to_string(),
            None => continue,
        };
        fill.push((row.role, url, pool.join(filename), row.have));
    }

    let pending: Vec<(String, PathBuf)> = fill
        .iter()
        .filter(|(_, _, _, have)| !have)
        .map(|(_, url, dest, _)| (url.clone(), dest.clone()))
        .collect();

    if !pending.is_empty() {
        // The UI triggers at most one download at a time; this reset assumes
        // that single-flight invariant, the same way add_catalog_model does.
        cancel.store(false, Ordering::SeqCst);
        let app2 = app.clone();
        let file_count = pending.len() as u32;
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            for (i, (url, dest)) in pending.iter().enumerate() {
                let token = token_for_url(url, &hf_token, &civitai_token);
                let name =
                    dest.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                // Same ~4 MiB throttle as every other download here: a multi-GB
                // fetch would otherwise emit ~100k IPC events.
                let mut last_emit: u64 = 0;
                let app3 = app2.clone();
                downloader::download_to(
                    url,
                    &token,
                    dest,
                    move |downloaded, total| {
                        if downloaded.saturating_sub(last_emit) >= 4 << 20
                            || Some(downloaded) == total
                        {
                            last_emit = downloaded;
                            let _ = app3.emit(
                                "model:download:progress",
                                DownloadProgress {
                                    downloaded,
                                    total,
                                    file_index: Some(i as u32),
                                    file_count: Some(file_count),
                                    file_name: Some(name.clone()),
                                },
                            );
                        }
                    },
                    &cancel,
                )
                .map_err(|e| e.message())?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;
    }

    // Wire every fillable role in — including the ones that were already
    // pooled, which is the entire point of asking before downloading.
    for (role, _url, dest, _have) in fill {
        man.components.set_role(role, manifest::relativize(model_dir, &dest.to_string_lossy()));
    }
    // A model added before its family had a recipe carries no engine flags at
    // all, which for FLUX.1 means no `--vae-format flux`. Seed them only when
    // both are unset, so an explicit choice in the editor is never overwritten.
    if man.flags.vae_format.is_none() && man.flags.prediction.is_none() {
        man.flags = flags_for_family(&man.family);
    }
    Ok(())
}

/// What pasting this URL would produce, answered before a byte is fetched.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UrlAddPlan {
    pub filename: String,
    pub family: String,
    /// The recipe's display name, or the family id when it has no recipe.
    pub family_name: String,
    pub edits_images: bool,
    /// Required roles the diffusion file alone will not cover, each already
    /// marked with whether the shared pool can supply it for free.
    pub rows: Vec<completion::CompletionRow>,
}

/// Pure half of `plan_url_add`: everything is derived from the filename in the
/// URL and from what is already in the pool. No network access.
fn url_add_plan(url: &str, models_dir: &Path) -> Result<UrlAddPlan, String> {
    if !url.starts_with("https://") {
        return Err("URL must be https".into());
    }
    let filename = downloader::derive_filename(None, url);
    let family = infer_single_file_family(&filename);
    let mut components = manifest::ManifestComponents::default();
    components.set_role(ComponentRole::Diffusion, filename.clone());
    let rows = completion::plan_completion(&family, &components, models_dir);
    let family_name =
        recipes::recipe_for(&family).map(|r| r.name.to_string()).unwrap_or_else(|| family.clone());
    Ok(UrlAddPlan {
        filename,
        family_name,
        edits_images: recipes::is_edit_family(&family),
        family,
        rows,
    })
}

/// Preview a URL add: what family MuchAI recognises, whether it edits images,
/// and which companion files it would have to fetch. Shown while Cancel is
/// still available — after the download it would be theatre.
#[tauri::command]
pub fn plan_url_add(state: State<'_, AppState>, url: String) -> Result<UrlAddPlan, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    url_add_plan(&url, &models_dir)
}

/// Download a single user-supplied URL into its own `models_dir/<id>/` folder,
/// infer its family from the filename, and write a manifest. Mirrors
/// `add_catalog_model`'s download/error-cleanup shape for the one file the user
/// named; whatever else the inferred family requires is then filled in from the
/// shared pool by `fill_required_components`.
#[tauri::command]
pub async fn add_url_model(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    name: String,
) -> Result<library::LibraryEntry, String> {
    if !url.starts_with("https://") {
        return Err("URL must be https".into());
    }
    let (models_dir, hf_token, civitai_token) = {
        let cfg = state.config.lock().unwrap();
        (PathBuf::from(&cfg.models_dir), cfg.hf_token.clone().unwrap_or_default(), cfg.civitai_token.clone().unwrap_or_default())
    };
    // Second copies for the completion pass below; the first pair is moved into
    // the diffusion download's blocking closure.
    let (hf_token2, civitai_token2) = (hf_token.clone(), civitai_token.clone());
    if models_dir.as_os_str().is_empty() {
        return Err("models directory is not set".into());
    }
    let filename = downloader::derive_filename(None, &url);
    let id = crate::model_names::new_model_folder(&models_dir, &name, &filename, &catalog_ids(&app));
    let model_dir = safe_child_dir(&models_dir, &id).ok_or_else(|| "invalid model id".to_string())?;
    std::fs::create_dir_all(&model_dir).map_err(|e| e.to_string())?;

    let dest = model_dir.join(&filename);

    let cancel = state.download_cancel.clone();
    // The UI triggers at most one download at a time; this reset assumes that
    // single-flight invariant (concurrent downloads would share one cancel flag).
    cancel.store(false, Ordering::SeqCst);
    let app2 = app.clone();
    let url2 = url.clone();
    let dest2 = dest.clone();
    let name_for_event = filename.clone();

    let dl = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let token = token_for_url(&url2, &hf_token, &civitai_token);
        let mut last_emit: u64 = 0;
        downloader::download_to(
            &url2,
            &token,
            &dest2,
            move |downloaded, total| {
                if downloaded.saturating_sub(last_emit) >= 4 << 20 || Some(downloaded) == total {
                    last_emit = downloaded;
                    let _ = app2.emit(
                        "model:download:progress",
                        DownloadProgress {
                            downloaded,
                            total,
                            file_index: Some(0),
                            file_count: Some(1),
                            file_name: Some(name_for_event.clone()),
                        },
                    );
                }
            },
            &cancel,
        )
        .map_err(|e| e.message())
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Err(e) = dl {
        let _ = std::fs::remove_dir_all(&model_dir);
        return Err(e);
    }

    let family = infer_single_file_family(&filename);
    let mut components = manifest::ManifestComponents::default();
    components.set_role(
        ComponentRole::Diffusion,
        manifest::relativize(&model_dir, &dest.to_string_lossy()),
    );
    let mut man = manifest::ModelManifest {
        schema_version: manifest::MANIFEST_SCHEMA_VERSION,
        id: id.clone(),
        name: if name.trim().is_empty() { filename.clone() } else { name },
        family: family.clone(),
        source: manifest::ManifestSource::Url { url },
        components,
        // Seeded from the recipe, like a catalog install: a FLUX.1 model with
        // no `--vae-format flux` generates noise, and the family knows.
        flags: flags_for_family(&family),
        recommended_settings: None,
        edits_images: None,
    };
    // Fill in whatever the family needs and the pool can supply. A failure here
    // is deliberately not fatal: the diffusion model is already on disk (often
    // several GB of it), and destroying that download because a companion file
    // could not be fetched is the wrong trade. The entry is saved as-is, shows
    // as incomplete, and offers "Complete this model".
    let _ = fill_required_components(
        &app,
        &models_dir,
        hf_token2,
        civitai_token2,
        state.download_cancel.clone(),
        &model_dir,
        &mut man,
    )
    .await;
    manifest::save_to(&model_dir, &man).map_err(|e| e.to_string())?;
    Ok(library::entry_from_manifest(&model_dir, &man))
}

/// Fill an existing model's unfilled required components from its family
/// recipe, reusing anything already in the shared pool. Returns the refreshed
/// entry — whose `incomplete` list names anything that still could not be
/// filled automatically, which the editor turns into a file picker.
///
/// Unlike the add path, a failure here IS returned: the user pressed a button
/// and is owed the reason.
#[tauri::command]
pub async fn complete_model(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<library::LibraryEntry, String> {
    let (models_dir, hf_token, civitai_token) = {
        let cfg = state.config.lock().unwrap();
        (PathBuf::from(&cfg.models_dir), cfg.hf_token.clone().unwrap_or_default(), cfg.civitai_token.clone().unwrap_or_default())
    };
    let model_dir =
        safe_model_dir(&models_dir, &id).ok_or_else(|| "invalid model id".to_string())?;
    let mut man = manifest::load_from(&model_dir)?;
    fill_required_components(
        &app,
        &models_dir,
        hf_token,
        civitai_token,
        state.download_cancel.clone(),
        &model_dir,
        &mut man,
    )
    .await?;
    manifest::save_to(&model_dir, &man).map_err(|e| e.to_string())?;
    Ok(library::entry_from_manifest(&model_dir, &man))
}

/// Discover a HuggingFace model's downloadable variants, each with a size + fit
/// verdict against the given VRAM. Repo URLs enumerate the tree; a direct file
/// URL yields a single-row picker (size unknown until download).
#[tauri::command]
pub async fn list_hf_variants(
    url: String,
    token: String,
    vram_total_mb: Option<u64>,
) -> Result<Vec<hf::RatedHfVariant>, String> {
    let parsed = hf::parse_hf_url(&url)
        .ok_or_else(|| "Not a HuggingFace URL. Paste a huggingface.co repo or file link.".to_string())?;
    match parsed {
        hf::HfUrl::File { repo, path } => {
            let name = hf::basename(&path);
            let family = crate::recipes::detect_best(std::slice::from_ref(&name)).map(|(r, _)| r.family.to_string());
            let variant = hf::HfVariant {
                label: hf::precision_label(&name).unwrap_or_else(|| hf::stem(&path)),
                family,
                path,
                size_bytes: 0, // unknown until download; verdict → size-only
            };
            Ok(vec![hf::rate_variant(&repo, &variant, vram_total_mb)])
        }
        hf::HfUrl::Repo(repo) => {
            // Network I/O runs off the main thread (mirrors download_model /
            // download_multifile) so a slow or hung HF request can't freeze the UI.
            let repo_for_fetch = repo.clone();
            let entries = tauri::async_runtime::spawn_blocking(move || hf::fetch_tree(&repo_for_fetch, &token))
                .await
                .map_err(|e| e.to_string())??;
            let variants = hf::classify_variants(&entries);
            if variants.is_empty() {
                return Err("No downloadable diffusion model found in that repo. Paste a direct file URL instead.".into());
            }
            Ok(variants.iter().map(|v| hf::rate_variant(&repo, v, vram_total_mb)).collect())
        }
    }
}

/// Pick a folder (used for adding watched model folders / changing the primary).
#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let dir = app.dialog().file().blocking_pick_folder();
    dir.and_then(|d| d.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn list_recipes() -> Vec<recipes::RecipeInfo> {
    recipes::recipe_infos()
}

/// Gen defaults for a family + its diffusion filename (schnell/dev detection).
/// `None` for families without a preset (custom/unknown) — the UI hides the button.
fn recommended_for_family(family: &str, diffusion_filename: &str) -> Option<types::GenDefaults> {
    crate::recipes::family_defaults(family, Some(diffusion_filename))
}

/// Resolve a model's recommended settings: a manifest-level override wins;
/// otherwise fall back to the family default (schnell/dev detection via the
/// diffusion filename). `None` when neither applies (custom/unknown family).
fn resolve_recommended(man: &manifest::ModelManifest) -> Option<types::GenDefaults> {
    if man.recommended_settings.is_some() {
        return man.recommended_settings;
    }
    recommended_for_family(&man.family, &basename(&man.components.diffusion_model))
}

#[tauri::command]
pub fn recommended_settings(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<Option<types::GenDefaults>, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    let model_dir = models_dir.join(&id);
    let man = manifest::load_from(&model_dir).map_err(|e| e.to_string())?;
    Ok(resolve_recommended(&man))
}

/// Run filename detection over the files in a folder; return the best-matching
/// family with pre-filled absolute-path slots. Falls back to "custom" (no slots)
/// when nothing matches — never a dead end.
#[tauri::command]
pub fn detect_folder(dir: String) -> DetectionResult {
    let dir = PathBuf::from(&dir);
    let mut entries: Vec<PathBuf> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            // Accept every recognized model extension (safetensors/ckpt/gguf) so a
            // .gguf diffusion model is auto-detected too. `recipes::detect` matches
            // on filename substrings, so it is already extension-agnostic.
            if p.is_file() && models::is_model_file(&p) {
                entries.push(p);
            }
        }
    }
    let names: Vec<String> = entries
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();

    match recipes::detect_best(&names) {
        Some((recipe, detected)) => {
            let slots = detected
                .assignments
                .iter()
                .filter_map(|(role, fname)| {
                    entries
                        .iter()
                        .find(|p| p.file_name().map(|n| n.to_string_lossy() == *fname.as_str()).unwrap_or(false))
                        .map(|p| DetectedSlot { role: *role, path: p.to_string_lossy().into_owned() })
                })
                .collect();
            DetectionResult { family: recipe.family.to_string(), name: recipe.name.to_string(), slots }
        }
        None => DetectionResult {
            family: "custom".into(),
            name: "Custom (assign files manually)".into(),
            slots: Vec::new(),
        },
    }
}

/// Pure id guard, no filesystem check: `id` must be non-blank, not the shared
/// pool name, and free of path separators, and the resulting path must land
/// directly under `models_dir`. Used to validate an id *before* its folder
/// exists (e.g. a fresh catalog install), unlike `safe_model_dir` below.
fn safe_child_dir(models_dir: &std::path::Path, id: &str) -> Option<PathBuf> {
    if id.trim().is_empty() || id == "shared" || id.contains('/') || id.contains('\\') {
        return None;
    }
    let folder = models_dir.join(id);
    (folder.parent() == Some(models_dir)).then_some(folder)
}

/// The per-model folder `<models_dir>/<id>`, but only when `id` names a safe,
/// direct child that actually exists as a directory: non-blank, not the shared
/// pool, and free of path separators. Returns `None` otherwise so callers can
/// never trash the shared pool or escape `models_dir` via a crafted id. Used
/// by the delete path, which only ever targets an already-existing folder
/// (see `safe_child_dir` above for the pre-existence variant used before a
/// fresh download creates the folder).
fn safe_model_dir(models_dir: &std::path::Path, id: &str) -> Option<PathBuf> {
    safe_child_dir(models_dir, id).filter(|f| f.is_dir())
}

/// Register a model from a diffusion file already on disk, referenced in
/// place (its absolute path is stored, never copied/moved). Creates a fresh
/// per-model folder under `models_dir` holding only `model.json`.
#[tauri::command]
pub fn add_local_model(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    diffusion_path: String,
    name: String,
    family: Option<String>,
) -> Result<library::LibraryEntry, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    if models_dir.as_os_str().is_empty() {
        return Err("models directory is not set".into());
    }
    let src = PathBuf::from(&diffusion_path);
    if !src.is_file() {
        return Err(format!("no such file: {diffusion_path}"));
    }
    let filename = basename(&diffusion_path);
    let id = crate::model_names::new_model_folder(&models_dir, &name, &filename, &catalog_ids(&app));
    let model_dir = safe_child_dir(&models_dir, &id).ok_or_else(|| "invalid model id".to_string())?;
    std::fs::create_dir_all(&model_dir).map_err(|e| e.to_string())?;

    let fam = family.unwrap_or_else(|| infer_single_file_family(&filename));
    let mut components = manifest::ManifestComponents::default();
    // Referenced-local: store the ABSOLUTE path (not relativized).
    components.set_role(ComponentRole::Diffusion, diffusion_path.clone());
    let man = manifest::ModelManifest {
        schema_version: manifest::MANIFEST_SCHEMA_VERSION,
        id: id.clone(),
        name: if name.trim().is_empty() { filename } else { name },
        family: fam,
        source: manifest::ManifestSource::Local { original_path: diffusion_path },
        components,
        flags: manifest::ManifestFlags::default(),
        recommended_settings: None,
        edits_images: None,
    };
    manifest::save_to(&model_dir, &man).map_err(|e| e.to_string())?;
    Ok(library::entry_from_manifest(&model_dir, &man))
}

/// Save the full editable surface of a model's manifest: name, family, engine
/// flags, component paths, the optional recommended-settings override, and the
/// optional edit-capability override (`None` = let the family decide).
/// Component paths arrive absolute from the UI and are relativized against the
/// model folder (in-folder files become relative; pooled/external stay absolute).
#[tauri::command]
pub fn edit_model(
    state: tauri::State<'_, AppState>,
    id: String,
    name: String,
    family: String,
    flags: manifest::ManifestFlags,
    components: manifest::ManifestComponents,
    recommended_settings: Option<types::GenDefaults>,
    edits_images: Option<bool>,
) -> Result<library::LibraryEntry, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    let model_dir = models_dir.join(&id);
    let mut man = manifest::load_from(&model_dir).map_err(|e| e.to_string())?;

    // Relativize each provided path; drop empty optional roles to None.
    let opt = |o: &Option<String>| {
        o.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| manifest::relativize(&model_dir, s))
    };
    let normalized = manifest::ManifestComponents {
        diffusion_model: manifest::relativize(&model_dir, components.diffusion_model.trim()),
        vae: opt(&components.vae),
        clip_l: opt(&components.clip_l),
        clip_g: opt(&components.clip_g),
        t5xxl: opt(&components.t5xxl),
        llm: opt(&components.llm),
        llm_vision: opt(&components.llm_vision),
    };

    man.set_editable(name, family, flags, normalized, recommended_settings, edits_images);
    manifest::save_to(&model_dir, &man).map_err(|e| e.to_string())?;
    Ok(library::entry_from_manifest(&model_dir, &man))
}

/// Delete a library entry: moves its per-model folder to trash. Pooled
/// `shared/<family>` components referenced by other models are left intact.
#[tauri::command]
pub fn delete_model_entry(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    let model_dir = safe_model_dir(&models_dir, &id).ok_or_else(|| "invalid model id".to_string())?;
    if !model_dir.is_dir() {
        return Err(format!("no such model: {id}"));
    }
    // Trash the whole model folder. Pooled shared/<family> components are left intact.
    trash::delete(&model_dir).map_err(|e| e.to_string())
}

/// Free bytes on the filesystem holding the models directory, or `None` when
/// the probe failed. Drives the passive "Disk free" line in the Add dialog.
#[tauri::command]
pub fn disk_space(state: State<AppState>) -> Option<u64> {
    let models_dir = state.config.lock().unwrap().models_dir.clone();
    crate::diskspace::available_bytes(std::path::Path::new(&models_dir))
}

/// The auto memory budget for this machine, ignoring any override — what the
/// Preferences field shows as its placeholder. Deliberately not read from
/// `sysStats.gpu`: that total already reflects an override once one is set, and is
/// absent on a discrete-only or CPU-only machine, where the field is still shown.
#[tauri::command]
pub fn auto_uma_budget_mb() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    crate::sysmon::budget::uma_budget_mb(sys.total_memory() / 1024 / 1024, None)
}

/// Pre-flight for a catalog install: what it needs vs. what is free.
/// `free_bytes` is `None` when the probe failed, in which case `ok` is `true` —
/// an unmeasurable disk must not block the user.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SpaceCheck {
    pub required_bytes: u64,
    pub free_bytes: Option<u64>,
    pub ok: bool,
}

#[tauri::command]
pub fn check_catalog_space(
    app: AppHandle,
    state: State<'_, AppState>,
    catalog_id: String,
) -> Result<SpaceCheck, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    let entry = load_bundled_catalog(&app)
        .into_iter()
        .find(|e| e.id == catalog_id)
        .ok_or_else(|| format!("unknown catalog entry {catalog_id}"))?;
    let plan = catalog::plan_entry_downloads(&entry, &models_dir);
    let required_bytes = catalog::required_bytes(&plan);
    let free_bytes = crate::diskspace::available_bytes(&models_dir);
    let ok = free_bytes.is_none_or(|free| crate::diskspace::fits(free, required_bytes));
    Ok(SpaceCheck { required_bytes, free_bytes, ok })
}

/// Installed models with their on-disk footprint — exactly what
/// `delete_model_entry` reclaims (its own folder; pooled `shared/<family>`
/// components are never removed by a model delete, so they are not counted
/// against any model). Sorted largest first.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReclaimableModel {
    pub id: String,
    pub name: String,
    pub size_bytes: u64,
}

#[tauri::command]
pub fn list_reclaimable(state: State<AppState>) -> Vec<ReclaimableModel> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    let mut out: Vec<ReclaimableModel> = library::scan_library(&models_dir)
        .into_iter()
        .map(|e| {
            let size_bytes = crate::diskspace::dir_size(&models_dir.join(&e.id));
            ReclaimableModel { id: e.id, name: e.name, size_bytes }
        })
        .collect();
    out.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));
    out
}

/// The trash folder that a model delete on this models directory actually
/// writes to, when it exists. Deleting a model moves it to the trash, which on
/// a same-filesystem trash frees no space until emptied — the blocked panel
/// offers to open this folder when it observes that.
#[tauri::command]
pub fn trash_dir(state: State<AppState>) -> Option<String> {
    let models_dir = state.config.lock().unwrap().models_dir.clone();
    crate::diskspace::trash_dir_for(std::path::Path::new(&models_dir))
        .map(|p| p.to_string_lossy().into_owned())
}

/// A freshly-added LoRA plus the detector's opinion of its base family.
///
/// `candidates` exists because a URL can only be inspected after it has been
/// downloaded. When `lora.family` came back empty, the detector was either
/// silent or torn between the entries in `candidates`, and the dialog asks the
/// user — seeding the dropdown from `candidates` when it isn't empty.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AddedLora {
    pub lora: loras::LoraInfo,
    pub candidates: Vec<String>,
}

/// Pick the family to store from a detector result: only an unambiguous single
/// candidate is trusted. Anything else stays empty and the user is asked.
fn settled_family(candidates: &[String]) -> String {
    match candidates {
        [only] => only.clone(),
        _ => String::new(),
    }
}

/// The agent endpoint as Preferences shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct McpStatus {
    pub enabled: bool,
    pub port: u16,
    pub token: String,
    pub listening: bool,
    pub error: Option<String>,
}

fn mcp_status_of(state: &AppState) -> McpStatus {
    let cfg = state.config.lock().unwrap();
    McpStatus {
        enabled: cfg.mcp_enabled,
        port: cfg.mcp_port,
        token: cfg.mcp_token.clone(),
        listening: state.mcp.lock().unwrap().is_some(),
        error: state.mcp_error.lock().unwrap().clone(),
    }
}

/// Change the endpoint's settings, save them, and bring the listener in line.
fn mcp_update(app: &AppHandle, state: &AppState, change: impl FnOnce(&mut AppConfig)) -> McpStatus {
    let restart = {
        let mut cfg = state.config.lock().unwrap();
        let before = (cfg.mcp_enabled, cfg.mcp_port);
        change(&mut cfg);
        if cfg.mcp_enabled && cfg.mcp_token.is_empty() {
            cfg.mcp_token = crate::mcp::token::new_token();
        }
        *state.mcp_token.lock().unwrap() = cfg.mcp_token.clone();
        let _ = config::save_config_to(&config::config_file_path(), &cfg);
        crate::mcp::app_backend::needs_restart(before, (cfg.mcp_enabled, cfg.mcp_port))
    };
    // A new token needs no restart: the listener reads it on every request.
    if restart {
        crate::mcp::app_backend::apply(app, state);
    }
    mcp_status_of(state)
}

/// Start the endpoint at launch (it was left on). Makes a token if a
/// hand-edited config has none.
pub fn mcp_start(app: &AppHandle) {
    let state = app.state::<AppState>();
    mcp_update(app, &state, |_| {});
    crate::mcp::app_backend::apply(app, &state);
}

#[tauri::command]
pub fn mcp_status(state: State<AppState>) -> McpStatus {
    mcp_status_of(&state)
}

#[tauri::command]
pub fn mcp_set_enabled(app: AppHandle, state: State<AppState>, on: bool) -> McpStatus {
    mcp_update(&app, &state, |c| c.mcp_enabled = on)
}

#[tauri::command]
pub fn mcp_set_port(app: AppHandle, state: State<AppState>, port: u16) -> Result<McpStatus, String> {
    if !crate::mcp::app_backend::valid_port(port) {
        return Err("Choose a port from 1024 to 65535.".into());
    }
    Ok(mcp_update(&app, &state, |c| c.mcp_port = port))
}

#[tauri::command]
pub fn mcp_new_token(app: AppHandle, state: State<AppState>) -> McpStatus {
    mcp_update(&app, &state, |c| c.mcp_token = crate::mcp::token::new_token())
}

#[tauri::command]
pub fn list_loras(state: State<AppState>) -> Vec<loras::LoraInfo> {
    let models_dir = state.config.lock().unwrap().models_dir.clone();
    loras::list(std::path::Path::new(&models_dir))
}

/// Every family a LoRA can be filed under. **Not** `list_recipes` — that
/// returns multi-file download recipes, which omits `sd15` and `sdxl` (they are
/// single-file heuristics, see `commands::infer_single_file_family`) and
/// includes `custom` (not a base family). Between them those two omissions
/// cover most LoRAs published anywhere.
#[tauri::command]
pub fn list_families() -> Vec<String> {
    recipes::FAMILIES.iter().map(|s| s.to_string()).collect()
}

/// Families whose models take a reference image. The frontend decides whether
/// to show the reference panel from this, rather than from a hardcoded copy
/// that would drift the first time a second edit family is added.
#[tauri::command]
pub fn list_edit_families() -> Vec<String> {
    recipes::edit_families()
}

/// Base families a safetensors file's tensor names are consistent with. Empty
/// means "can't tell" — the caller asks the user.
#[tauri::command]
pub fn detect_lora_family(path: String) -> Vec<String> {
    crate::lora_detect::detect_family(std::path::Path::new(&path))
}

#[tauri::command]
pub async fn pick_lora_file(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let file = app
        .dialog()
        .file()
        .add_filter("LoRAs", &["safetensors"])
        .blocking_pick_file();
    file.and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
}

/// Register a LoRA the user already has on disk. Symlinked into the pool, so
/// nothing is duplicated.
#[tauri::command]
pub fn add_local_lora(
    state: State<'_, AppState>,
    path: String,
    name: String,
    family: String,
) -> Result<loras::LoraInfo, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    if models_dir.as_os_str().is_empty() {
        return Err("models directory is not set".into());
    }
    let src = PathBuf::from(&path);
    if !src.is_file() {
        return Err(format!("no such file: {path}"));
    }
    let pool = loras::pool_dir(&models_dir);
    std::fs::create_dir_all(&pool).map_err(|e| e.to_string())?;

    let filename = basename(&path);
    let label = if name.trim().is_empty() {
        loras::strip_weight_ext(&filename).to_string()
    } else {
        name.trim().to_string()
    };
    let index = loras::load_index(&models_dir);
    let pool_name = loras::unique_name(&models_dir, &index, &loras::sanitize_name(&label));
    let dest = loras::weight_path(&models_dir, &pool_name);
    loras::link_into_pool(&src, &dest).map_err(|e| e.to_string())?;

    let size_bytes = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
    let entry = loras::LoraEntry {
        id: loras::new_lora_id(),
        name: pool_name,
        display_name: label,
        family: family.trim().to_string(),
        // A file on disk carries no provenance — only Civitai reports one.
        base_model: String::new(),
        source: loras::LoraSource::Local { original_path: path },
        trigger_words: Vec::new(),
        size_bytes,
    };
    match loras::add(&models_dir, entry) {
        Ok(info) => Ok(info),
        Err(e) => {
            // The index is the source of truth; a weight file it doesn't list
            // would be an orphan nobody can select or delete.
            let _ = std::fs::remove_file(&dest);
            Err(e)
        }
    }
}

/// Download a LoRA from a pasted URL. Civitai links are resolved through its
/// API first, which is the only way to learn a LoRA's trigger words — and, for
/// a model-page link, the only way to learn what file to fetch at all.
#[tauri::command]
pub async fn add_url_lora(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    name: String,
) -> Result<AddedLora, String> {
    if !url.starts_with("https://") {
        return Err("URL must be https".into());
    }
    let (models_dir, hf_token, civitai_token) = {
        let cfg = state.config.lock().unwrap();
        (
            PathBuf::from(&cfg.models_dir),
            cfg.hf_token.clone().unwrap_or_default(),
            cfg.civitai_token.clone().unwrap_or_default(),
        )
    };
    if models_dir.as_os_str().is_empty() {
        return Err("models directory is not set".into());
    }

    // Resolve Civitai metadata off the async runtime — it's blocking I/O.
    let meta = match crate::civitai::parse_civitai_url(&url) {
        Some(r) => {
            let tok = civitai_token.clone();
            let v = tauri::async_runtime::spawn_blocking(move || crate::civitai::fetch_version(r, &tok))
                .await
                .map_err(|e| e.to_string())??;
            Some(v)
        }
        None => None,
    };
    let download_url = meta.as_ref().map(|m| m.download_url.clone()).unwrap_or_else(|| url.clone());
    let trigger_words = meta.as_ref().map(|m| m.trigger_words.clone()).unwrap_or_default();

    // Label priority: what the user typed, then Civitai's name, then the
    // filename the URL implies (which for a Civitai download link is a bare id).
    let label = if !name.trim().is_empty() {
        name.trim().to_string()
    } else if let Some(m) = &meta {
        m.display_name.clone()
    } else {
        loras::strip_weight_ext(&downloader::derive_filename(None, &download_url)).to_string()
    };

    let pool = loras::pool_dir(&models_dir);
    std::fs::create_dir_all(&pool).map_err(|e| e.to_string())?;
    let index = loras::load_index(&models_dir);
    let pool_name = loras::unique_name(&models_dir, &index, &loras::sanitize_name(&label));
    let dest = loras::weight_path(&models_dir, &pool_name);

    let cancel = state.download_cancel.clone();
    // The UI triggers at most one download at a time; this reset assumes that
    // single-flight invariant (concurrent downloads would share one cancel flag).
    cancel.store(false, Ordering::SeqCst);
    let app2 = app.clone();
    let dl_url = download_url.clone();
    let dest2 = dest.clone();
    let name_for_event = format!("{pool_name}.safetensors");

    let dl = tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let token = token_for_url(&dl_url, &hf_token, &civitai_token);
        let mut last_emit: u64 = 0;
        downloader::download_to(
            &dl_url,
            &token,
            &dest2,
            move |downloaded, total| {
                if downloaded.saturating_sub(last_emit) >= 4 << 20 || Some(downloaded) == total {
                    last_emit = downloaded;
                    let _ = app2.emit(
                        "model:download:progress",
                        DownloadProgress {
                            downloaded,
                            total,
                            file_index: Some(0),
                            file_count: Some(1),
                            file_name: Some(name_for_event.clone()),
                        },
                    );
                }
            },
            &cancel,
        )
        .map_err(|e| e.message())
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Err(e) = dl {
        // Only the one file — the pool is shared, so never remove the directory.
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }

    // A Civitai link that needs a token answers HTTP 200 with a web page, so
    // the download "succeeds" and an HTML file lands as <name>.safetensors.
    // Nothing downstream would notice — the entry looks healthy and pre-flight
    // passes — until the engine fails to load it mid-run.
    if let Err(e) = loras::verify_weights_file(&dest) {
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }

    let candidates = crate::lora_detect::detect_family(&dest);
    let size_bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    let entry = loras::LoraEntry {
        id: loras::new_lora_id(),
        name: pool_name,
        display_name: label,
        family: settled_family(&candidates),
        base_model: meta.as_ref().map(|m| m.base_model.clone()).unwrap_or_default(),
        source: loras::LoraSource::Url { url },
        trigger_words,
        size_bytes,
    };
    match loras::add(&models_dir, entry) {
        Ok(lora) => Ok(AddedLora { lora, candidates }),
        Err(e) => {
            let _ = std::fs::remove_file(&dest);
            Err(e)
        }
    }
}

/// Change a LoRA's label, family and base-model note. Its pool name — the engine
/// tag, and the key stored in every gallery item — is deliberately immutable.
///
/// `base_model` is editable because Civitai only fills it at add-time: a LoRA
/// added from a local file, or added before the field existed, otherwise had no
/// way to be annotated short of deleting it and re-adding from the source URL.
#[tauri::command]
pub fn edit_lora(
    state: State<'_, AppState>,
    id: String,
    display_name: String,
    family: String,
    base_model: String,
) -> Result<loras::LoraInfo, String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    loras::rename(&models_dir, &id, &display_name, &family, &base_model)
}

#[tauri::command]
pub fn delete_lora(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let models_dir = {
        let cfg = state.config.lock().unwrap();
        PathBuf::from(&cfg.models_dir)
    };
    loras::remove(&models_dir, &id)
}

/// True when the configured selection can't be honoured, so the built-in
/// engine is running in its place.
///
/// Asks [`resolve_engine_path`] with no built-in directory: what comes back is
/// then exactly "the selection on its own merits", which means this shares the
/// spawn path's rules rather than restating them — including
/// `is_valid_engine_tag`, which a hand-rolled `root.join(tag).exists()` here
/// would have skipped, and the `+x` check that `exists()` cannot make.
fn fell_back_to_builtin(sel: &EngineSelection, engines_root: &Path) -> bool {
    !matches!(sel, EngineSelection::Builtin)
        && resolve_engine_path(sel, None, engines_root).is_none()
}

/// The release tag of the engine that will actually run, after any fallback.
///
/// `None` only for a custom build, whose provenance we cannot know — and which
/// is therefore never compared against upstream or offered an update.
/// A free function over `&AppConfig` rather than something reached through
/// `State`, so every caller shares it without cloning a state handle. Takes no
/// `AppHandle`: whichever way a selection fails the fallback is the built-in
/// engine, and the built-in engine's tag is a compile-time constant.
pub(crate) fn current_tag(cfg: &AppConfig, engines_root: &Path) -> Option<String> {
    let builtin = || Some(engine_release::BUILTIN_ENGINE_TAG.to_string());
    if fell_back_to_builtin(&cfg.engine, engines_root) {
        return builtin();
    }
    match &cfg.engine {
        EngineSelection::Builtin => builtin(),
        EngineSelection::Downloaded { tag } => Some(tag.clone()),
        EngineSelection::Custom { .. } => None,
    }
}

/// What the Engine preferences panel needs to render, in one round trip.
#[derive(serde::Serialize)]
pub struct EngineStatus {
    /// The active selection, echoed so the UI never has to guess.
    pub selection: EngineSelection,
    /// Tag of the running engine: the built-in constant, the selected tag, or
    /// `None` for a custom binary whose provenance we can't know.
    pub tag: Option<String>,
    /// Commit reported by `--version`, or `None` if the engine won't run.
    pub commit: Option<String>,
    /// Absolute path actually in use, after any fallback.
    pub path: Option<String>,
    /// True when the selection couldn't be honoured and we fell back to builtin.
    pub fell_back: bool,
    /// Installed downloaded engines, newest first, for the picker.
    pub installed: Vec<String>,
    /// False off Linux x86_64. Upstream publishes assets we don't select for,
    /// and offering an unrunnable binary is worse than offering nothing. The
    /// panel says so rather than showing a Check button that can't succeed.
    pub supported: bool,
}

/// Can this build install an engine at all? MuchAI ships Linux x86_64 Vulkan;
/// asset selection is written for exactly that and nothing else.
pub const UPDATES_SUPPORTED: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));

/// Off the UI thread (`async`) even though the body is synchronous: a cold
/// `cached_engine_version` spawns the engine and waits up to ten seconds for its
/// banner, and the engine that has stopped answering is exactly the one the user
/// is asking about when the revert button needs to appear. A sync command body
/// runs on the thread that pumps the UI, so that wait would freeze the window.
#[tauri::command(async)]
pub fn engine_status(app: AppHandle, state: State<AppState>) -> EngineStatus {
    let cfg = state.config.lock().unwrap().clone();
    let root = config::engines_dir();
    let path = resolve_binary(&app, &cfg);

    EngineStatus {
        tag: current_tag(&cfg, &root),
        commit: cached_engine_version(&state, path.as_deref()),
        path: path.map(|p| p.to_string_lossy().into_owned()),
        fell_back: fell_back_to_builtin(&cfg.engine, &root),
        selection: cfg.engine,
        installed: engine_install::installed_tags(&root),
        supported: UPDATES_SUPPORTED,
    }
}

/// An available upgrade, or `None` when the newest release is not newer than
/// what is running.
#[derive(Debug, serde::Serialize)]
pub struct EngineUpdate {
    pub tag: String,
    pub asset_size: u64,
    /// Tag we compared against, so the UI can say "from X to Y".
    pub current_tag: Option<String>,
}

/// Turn a fetched release into an answer for the update card, recording the
/// attempt on the way.
///
/// Takes the fetch's *result* rather than performing it, so that every
/// decision here — what counts as a check, what counts as an update, and what
/// a custom engine is told — is testable without a network. Shared with the
/// startup check in `lib.rs`, which needs the same three answers.
pub(crate) fn record_check(
    config: &Mutex<AppConfig>,
    config_path: &Path,
    engines_root: &Path,
    fetched: Result<Option<engine_release::EngineRelease>, String>,
) -> Result<Option<EngineUpdate>, String> {
    // A check that never reached GitHub is not a check: report it, and leave
    // `engine_last_check` alone so the next start tries again. Reaching GitHub
    // and finding nothing we can run *is* a check, though — the round trip
    // happened — so the stamp goes in before that case is split off. Otherwise
    // an upstream that renamed the Linux asset would make every launch wait out
    // the check and spend an API call, for as long as that lasted.
    let fetched = fetched?;

    let current = {
        let mut cfg = config.lock().unwrap();
        // Recorded whether or not there turns out to be an update, so a daily
        // check that finds nothing still counts as a check. Best-effort: a
        // config that won't save is not a reason to withhold the answer.
        cfg.engine_last_check = Some(now_unix());
        let _ = config::save_config_to(config_path, &cfg);
        current_tag(&cfg, engines_root)
    };

    let Some(release) = fetched else { return Ok(None) };

    let newer = match &current {
        Some(cur) => engine_release::is_newer(&release.tag, cur),
        // A custom binary has no tag to compare — never nag about it.
        None => false,
    };
    Ok(newer.then_some(EngineUpdate {
        tag: release.tag,
        asset_size: release.asset.size,
        current_tag: current,
    }))
}

#[tauri::command]
pub async fn engine_check_update(state: State<'_, AppState>) -> Result<Option<EngineUpdate>, String> {
    if !UPDATES_SUPPORTED {
        return Ok(None);
    }
    // Network I/O runs off the main thread (mirrors `list_hf_variants`): a
    // sync command body executes on the thread that pumps the UI, so a GitHub
    // request that hangs to its 30-second read timeout would freeze the app.
    let fetched = tauri::async_runtime::spawn_blocking(engine_release::fetch_latest_release)
        .await
        .map_err(|e| e.to_string())?;
    record_check(&state.config, &config::config_file_path(), &config::engines_dir(), fetched)
}

/// The two revisions the changelog spans: what is running, and what the update
/// card is about.
///
/// Both are reduced to bare commit SHAs, because that is what upstream's
/// `/compare` endpoint understands — handed a `master-797-…` tag it answers
/// 404, and `fetch_changelog` cannot tell that 404 from "GitHub doesn't know
/// this revision", so the card would quietly degrade to a single headline
/// instead of showing the range. `None` on the left means exactly that second
/// case: a custom build with no rev upstream has heard of.
/// `None` when the right-hand side names nothing we will ask about.
fn changelog_range(
    cfg: &AppConfig,
    engines_root: &Path,
    to_tag: String,
) -> Option<(Option<String>, String)> {
    let from = current_tag(cfg, engines_root);
    let from_sha = from.as_deref().and_then(engine_release::parse_tag).map(|t| t.sha);
    // Anything that is not one of our tags is passed through only when it is
    // already a bare sha. `to_tag` arrives over IPC and is interpolated into
    // upstream's `/compare` URL: an arbitrary string would be steering the
    // request rather than naming a revision in it.
    let to_sha = match engine_release::parse_tag(&to_tag) {
        Some(t) => t.sha,
        None if is_bare_sha(&to_tag) => to_tag,
        None => return None,
    };
    Some((from_sha, to_sha))
}

/// A bare git revision: hex, and long enough for GitHub to resolve.
fn is_bare_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

#[tauri::command]
pub async fn engine_changelog(
    state: State<'_, AppState>,
    to_tag: String,
) -> Result<Vec<engine_release::ChangeEntry>, String> {
    let (from_sha, to_sha) = {
        let cfg = state.config.lock().unwrap();
        changelog_range(&cfg, &config::engines_dir(), to_tag)
    }
    .ok_or_else(|| "That isn't an engine release we can look up.".to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        engine_release::fetch_changelog(from_sha.as_deref(), &to_sha)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Refusal when an engine swap is asked for mid-generation.
const ENGINE_BUSY: &str = "Can't update the engine while an image is generating.";

/// Run `work` with the generation slot claimed for the whole of it.
///
/// Swapping the engine while a generation is running would pull the binary out
/// from under a live child process, so the same guard the generate path uses
/// turns this away instead. Extracted so that "the claim is *held across* the
/// install" is a testable property: `let _ = RunGuard::claim(..)` reads almost
/// identically and drops the guard immediately.
fn while_not_generating<T>(
    flag: &Arc<AtomicBool>,
    work: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _guard = RunGuard::claim(flag).ok_or_else(|| ENGINE_BUSY.to_string())?;
    work()
}

/// Adopt a freshly installed engine as the active selection, persisting it.
///
/// Takes the install's *result* rather than performing it, so the ordering it
/// encodes — nothing is written until the install has returned `Ok` — is
/// testable without a network. A config written before the install would name
/// an engine that may never arrive, and the next start would fall back to the
/// built-in one with no explanation.
///
/// Memory follows disk here for the same reason it does in [`apply_selection`]:
/// a save that fails after the in-memory switch leaves this session running the
/// new engine while the caller reports the whole install as failed, the next
/// launch reverts to the old one, and the device cache still describes it.
fn adopt_installed_engine(
    config: &Mutex<AppConfig>,
    config_path: &Path,
    tag: &str,
    installed: Result<String, String>,
) -> Result<String, String> {
    let commit = installed?;
    let mut cfg = config.lock().unwrap();
    let candidate = AppConfig {
        engine: EngineSelection::Downloaded { tag: tag.to_string() },
        // Installing a release is the strongest possible form of having seen it.
        engine_seen_tag: Some(tag.to_string()),
        ..cfg.clone()
    };
    config::save_config_to(config_path, &candidate).map_err(|e| e.to_string())?;
    *cfg = candidate;
    Ok(commit)
}

/// Install an engine and make it the selection: the whole of `engine_apply_update`
/// except marshalling, with the download injected so the composition is testable.
///
/// The composition is the point, and it is why this is one function rather than
/// three calls in the command body. Install, config write and prune all sit
/// inside a single claim of the generation slot, because each of the tempting
/// arrangements is broken in a way that reads fine:
///
/// * claiming the slot only around the install lets `prune` delete the engine a
///   generation started moments ago — it would have resolved the *old* tag from
///   the not-yet-written config;
/// * claiming it as a pre-flight check and releasing it (`while_not_generating(f,
///   || Ok(()))?`) leaves the entire 45 MB download and validation probe
///   unguarded while looking like it guards them;
/// * writing the config before the install names an engine that may never
///   arrive, so the next start falls back with no explanation.
///
/// All three pass every test that only exercises the pieces separately, so this
/// function is the unit the tests must name.
fn install_and_adopt(
    state: &AppState,
    config_path: &Path,
    engines_root: &Path,
    tag: &str,
    install: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    while_not_generating(&state.generating, || {
        let commit = adopt_installed_engine(&state.config, config_path, tag, install())?;
        // Under the same claim as the write, not back on the command's thread
        // after the guard released: between those two points a generation could
        // resolve the engine that was just installed while still reading the old
        // one's cached device list.
        invalidate_engine_caches(state);
        // Keep the two newest, never touching whatever is now selected. Inside
        // the guard and after the config write, so there is no instant at which
        // a generation could start against a tag this is about to delete.
        engine_install::prune(engines_root, 2, tag);
        Ok(commit)
    })
}

/// Byte progress while an engine archive downloads. Its own channel, so the
/// engine bar and the model bar cannot cross-talk. Named rather than inlined
/// because the listener is in another language in another file with nothing but
/// this string joining them — see the test that pins the pair.
const DOWNLOAD_PROGRESS_EVENT: &str = "engine:download:progress";

#[tauri::command]
pub async fn engine_apply_update(
    app: AppHandle,
    state: State<'_, AppState>,
    tag: String,
) -> Result<String, String> {
    let root = config::engines_dir();
    // `State` cannot cross into the blocking thread, but `AppHandle` can, and it
    // can look the same state back up there. That matters: the config write has
    // to happen under the guard, so it cannot be left behind on this thread.
    let app_state = app.clone();
    // The engine archive is a public GitHub asset — no token, unlike the
    // HuggingFace and Civitai paths that share this downloader. Resetting the
    // shared cancel flag assumes the same single-flight invariant `add_url_model`
    // documents, and stretches it: this is the first sharer reachable from
    // Preferences, which the model-download panel knows nothing about. Starting
    // a model download and an engine update together would have each cancel the
    // other, so the UI refuses both directions — the Engine panel's install
    // button is disabled while `downloadBusy`, and every model/LoRA download
    // button is disabled while `engineInstalling`. Nothing here enforces it.
    let cancel = state.download_cancel.clone();
    cancel.store(false, Ordering::SeqCst);
    let (root2, tag2) = (root.clone(), tag.clone());
    let config_path = config::config_file_path();

    // ~45 MB of download plus a validation probe, off the main thread for the
    // same reason `add_url_model` does it: a sync command body runs on the
    // thread that pumps the UI, which would freeze the very progress bar these
    // events feed. Everything that must not race a generation goes inside, under
    // one claim of the slot — see `install_and_adopt`.
    let commit = tauri::async_runtime::spawn_blocking(move || {
        let state = app_state.state::<AppState>();
        let (root3, tag3) = (root2.clone(), tag2.clone());
        install_and_adopt(&state, &config_path, &root3, &tag3, || {
            let release = engine_release::fetch_latest_release()?
                .filter(|r| r.tag == tag2)
                .ok_or_else(|| "That engine release is no longer available.".to_string())?;
            std::fs::create_dir_all(&root2)
                .map_err(|e| format!("Couldn't create {}: {e}", root2.display()))?;
            let free = crate::diskspace::available_bytes(&root2).unwrap_or(u64::MAX);
            let mut last_emit: u64 = 0;
            engine_install::install_release(
                &root2,
                &release,
                free,
                move |downloaded, total| {
                    // Same 4 MiB throttle as model downloads: ~45 MB at one
                    // event per read would be thousands of IPC messages for a
                    // progress bar.
                    if downloaded.saturating_sub(last_emit) >= 4 << 20 || Some(downloaded) == total
                    {
                        last_emit = downloaded;
                        let _ = app.emit(
                            DOWNLOAD_PROGRESS_EVENT,
                            DownloadProgress {
                                downloaded,
                                total,
                                file_index: None,
                                file_count: None,
                                file_name: None,
                            },
                        );
                    }
                },
                &cancel,
            )
        })
    })
    .await
    .map_err(|e| e.to_string())??;

    Ok(commit)
}

/// Switch the engine, writing before believing. Returns whether anything moved,
/// so the caller knows if the caches have to go.
///
/// The write comes first on purpose. Mutating memory and then failing the save
/// leaves this session running one engine and the next launch running another,
/// with the device cache still describing the old binary — and the user's retry
/// would then see `engine_changed == false` and be told it worked. A failure
/// here has to leave the selection exactly as it was.
fn apply_selection(
    cfg: &mut AppConfig,
    selection: EngineSelection,
    config_path: &Path,
) -> Result<bool, String> {
    if !engine_changed(&cfg.engine, &selection) {
        return Ok(false);
    }
    let candidate = AppConfig { engine: selection, ..cfg.clone() };
    config::save_config_to(config_path, &candidate).map_err(|e| e.to_string())?;
    *cfg = candidate;
    Ok(true)
}

#[tauri::command]
pub fn engine_select(state: State<AppState>, selection: EngineSelection) -> Result<(), String> {
    let mut cfg = state.config.lock().unwrap();
    let changed = apply_selection(&mut cfg, selection, &config::config_file_path())?;
    drop(cfg);
    if changed {
        invalidate_engine_caches(&state);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory of this test's own.
    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("muchai-cmd-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Put a runnable stand-in for `sd-cli` in `dir` and return its path.
    /// Never executed — `is_runnable` only stats it — but it must carry the
    /// `+x` bit, which is exactly what `is_runnable` checks for.
    fn fake_engine_at(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(engine_binary_name());
        std::fs::write(&p, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }

    #[test]
    fn auto_uma_budget_is_never_below_the_floor() {
        // The exact figure depends on the machine's RAM — budget.rs pins the table
        // down. What matters here is that the command reads real memory and honours
        // the floor even if sysinfo reports nothing. The floor alone would still
        // pass if sysinfo reported 0 memory, so an upper bound is asserted too:
        // read RAM independently (a second sysinfo probe, not the command's own
        // conversion) and check the budget never exceeds it, which would catch a
        // units bug — a stray or missing /1024/1024, or raw bytes passed as MB —
        // that a floor-only check can't.
        let mb = super::auto_uma_budget_mb();
        assert!(mb >= crate::sysmon::budget::MIN_BUDGET_MB, "got {mb} MB");

        let mut sys = sysinfo::System::new();
        sys.refresh_memory();
        let ram_total_mb = sys.total_memory() / 1024 / 1024;
        assert!(mb <= ram_total_mb, "got {mb} MB, machine has {ram_total_mb} MB");
    }

    fn test_state() -> AppState {
        AppState {
            config: Mutex::new(crate::config::default_config()),
            child: Arc::new(Mutex::new(None)),
            download_cancel: Arc::new(AtomicBool::new(false)),
            gpu_devices: Arc::new(Mutex::new(None)),
            engine_version: Arc::new(Mutex::new(None)),
            generating: Arc::new(AtomicBool::new(false)),
            run_origin: Arc::new(Mutex::new(None)),
            run_request: Mutex::new(None),
            last_stats: Arc::new(Mutex::new(None)),
            mcp: Mutex::new(None),
            mcp_error: Mutex::new(None),
            mcp_token: Arc::new(Mutex::new(String::new())),
        }
    }

    fn a_release(tag: &str, size: u64) -> engine_release::EngineRelease {
        engine_release::EngineRelease {
            tag: tag.to_string(),
            asset: engine_release::ReleaseAsset {
                name: "sd-bin-Linux-Ubuntu-24.04-x86_64-vulkan.zip".into(),
                url: "https://example.invalid/a.zip".into(),
                size,
                sha256: None,
            },
        }
    }

    #[test]
    fn switching_engines_drops_both_engine_caches() {
        let state = test_state();
        *state.gpu_devices.lock().unwrap() = Some(Vec::new());
        *state.engine_version.lock().unwrap() = Some(Some("b290693".into()));

        invalidate_engine_caches(&state);

        assert!(
            state.gpu_devices.lock().unwrap().is_none(),
            "another build may enumerate GPUs in another order — `--backend vulkanN` would address the wrong one"
        );
        assert!(
            state.engine_version.lock().unwrap().is_none(),
            "About must not keep reporting the previous engine's commit"
        );
    }

    /// About and the Engine panel both read the commit through `engine_status`,
    /// and probing it spawns the engine with a ten-second ceiling. Both halves
    /// matter: a hit must not re-probe, and a *failed* probe must be remembered
    /// too — an engine that won't answer is exactly the one we must not ask
    /// again every time the dialog opens.
    #[test]
    fn the_engine_commit_is_probed_once_per_selection() {
        let state = test_state();
        *state.engine_version.lock().unwrap() = Some(Some("b290693".into()));
        assert_eq!(
            cached_engine_version(&state, None),
            Some("b290693".to_string()),
            "a cached commit must be returned without touching the binary"
        );

        let state = test_state();
        assert_eq!(cached_engine_version(&state, None), None);
        assert_eq!(
            *state.engine_version.lock().unwrap(),
            Some(None),
            "an engine that would not answer must be remembered as such, not retried on every open"
        );
    }

    #[test]
    fn a_failed_save_leaves_the_engine_selection_alone() {
        let base = scratch("selectfail");
        // A file where a directory would have to be: `save_config_to` creates
        // the parent, so this is a write that cannot succeed.
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let mut cfg = crate::config::default_config();
        cfg.engine = EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() };

        let r = apply_selection(&mut cfg, EngineSelection::Builtin, &blocker.join("config.json"));

        assert!(r.is_err(), "a config that could not be written must be reported");
        assert_eq!(
            cfg.engine,
            EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() },
            "an in-memory switch that never reached disk runs one engine now and another at the next launch"
        );
    }

    #[test]
    fn selecting_the_engine_already_in_use_writes_nothing() {
        let base = scratch("selectsame");
        let path = base.join("config.json");
        let mut cfg = crate::config::default_config();
        cfg.engine = EngineSelection::Builtin;

        let changed = apply_selection(&mut cfg, EngineSelection::Builtin, &path).unwrap();

        assert!(!changed, "re-picking the running engine must not drop the device cache");
        assert!(!path.exists(), "nothing changed, so nothing should have been written");
    }

    #[test]
    fn a_selection_that_cannot_be_honoured_reports_falling_back() {
        let base = scratch("fellback");
        let root = base.join("engines");
        fake_engine_at(&root.join("master-797-5ef4a75"));
        // A perfectly runnable engine that lives *outside* the store — what a
        // hand-edited config would aim a traversing tag at.
        let custom = fake_engine_at(&base.join("outside"));
        let custom = custom.to_string_lossy().into_owned();

        assert!(!fell_back_to_builtin(&EngineSelection::Builtin, &root));
        assert!(!fell_back_to_builtin(
            &EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() },
            &root
        ));
        assert!(!fell_back_to_builtin(&EngineSelection::Custom { path: custom }, &root));

        // Pruned, and moved: both fall back, and the panel must say so.
        assert!(fell_back_to_builtin(
            &EngineSelection::Downloaded { tag: "master-791-b8bf676".into() },
            &root
        ));
        assert!(fell_back_to_builtin(
            &EngineSelection::Custom { path: "/nowhere/sd-cli".into() },
            &root
        ));

        // The tag guard has to apply here too. `../outside/sd-cli` exists and
        // is runnable, but `resolve_binary` refuses the tag and runs the
        // built-in engine — so an unguarded `root.join(tag).exists()` here
        // would report a selection as honoured that isn't.
        assert!(
            fell_back_to_builtin(&EngineSelection::Downloaded { tag: "../outside".into() }, &root),
            "a traversing tag must be refused here exactly as the spawn path refuses it"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn current_tag_names_the_engine_that_will_actually_run() {
        let base = scratch("curtag");
        let root = base.join("engines");
        fake_engine_at(&root.join("master-797-5ef4a75"));
        let custom = fake_engine_at(&base.join("mine")).to_string_lossy().into_owned();
        let mut cfg = crate::config::default_config();

        cfg.engine = EngineSelection::Builtin;
        assert_eq!(
            current_tag(&cfg, &root).as_deref(),
            Some(engine_release::BUILTIN_ENGINE_TAG)
        );

        cfg.engine = EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() };
        assert_eq!(current_tag(&cfg, &root).as_deref(), Some("master-797-5ef4a75"));

        // Selected but pruned: the built-in engine is what runs, so it is what
        // upstream gets compared against. Reporting the missing tag would hide
        // an update the user can and should take.
        cfg.engine = EngineSelection::Downloaded { tag: "master-791-b8bf676".into() };
        assert_eq!(
            current_tag(&cfg, &root).as_deref(),
            Some(engine_release::BUILTIN_ENGINE_TAG)
        );

        // A custom build's provenance is unknowable, so it is never compared.
        cfg.engine = EngineSelection::Custom { path: custom };
        assert_eq!(current_tag(&cfg, &root), None);

        // …unless it has gone, in which case the built-in engine is running.
        cfg.engine = EngineSelection::Custom { path: "/nowhere/sd-cli".into() };
        assert_eq!(
            current_tag(&cfg, &root).as_deref(),
            Some(engine_release::BUILTIN_ENGINE_TAG)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_changelog_is_asked_for_in_commit_shas_not_tags() {
        let base = scratch("chlog");
        let root = base.join("engines");
        std::fs::create_dir_all(&root).unwrap();
        let mut cfg = crate::config::default_config(); // Builtin → master-1204-682da3a

        let (from, to) = changelog_range(&cfg, &root, "master-797-5ef4a75".into()).unwrap();
        assert_eq!(
            from.as_deref(),
            Some("682da3a"),
            "the range starts at the running engine's commit, not its tag"
        );
        assert_eq!(to, "5ef4a75", "a tag has to be reduced too — /compare 404s on a tag name");

        // Not one of our tags: passed through, because it may already be a sha.
        let (_, to) = changelog_range(&cfg, &root, "deadbee".into()).unwrap();
        assert_eq!(to, "deadbee");

        // …but only when it really is one. This value goes into the /compare
        // URL, and any JS in the webview can call the command that supplies it.
        for junk in ["master", "5ef4a75/../../repos/x/y", "not a sha", "?q=x", "deadbe"] {
            assert!(
                changelog_range(&cfg, &root, junk.into()).is_none(),
                "{junk} names no revision — it would be steering the request"
            );
        }

        // A self-compiled engine: upstream has no revision to compare from, so
        // the card shows the headline rather than a made-up range.
        let custom = fake_engine_at(&base.join("mine")).to_string_lossy().into_owned();
        cfg.engine = EngineSelection::Custom { path: custom };
        let (from, _) = changelog_range(&cfg, &root, "master-797-5ef4a75".into()).unwrap();
        assert_eq!(from, None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_generation_slot_is_held_for_the_whole_install() {
        let flag = Arc::new(AtomicBool::new(false));

        // The point of the guard is that it is *held across* the work. A
        // `let _ = RunGuard::claim(..)` reads almost identically and drops it
        // at the end of the statement; this is what tells them apart.
        let held = while_not_generating(&flag, || Ok(flag.load(Ordering::Acquire))).unwrap();
        assert!(held, "the generation slot must stay claimed while the install runs");
        assert!(!flag.load(Ordering::Acquire), "and be released once it returns");

        // Released on the failure path too, or one bad download would refuse
        // every generation for the rest of the session.
        let _ = while_not_generating(&flag, || Err::<(), String>("boom".into()));
        assert!(!flag.load(Ordering::Acquire), "a failed install must not leak the claim");

        // A generation already in flight turns the install away rather than
        // pulling the binary out from under a live child process.
        flag.store(true, Ordering::Release);
        let refused = while_not_generating(&flag, || -> Result<(), String> {
            panic!("the install must not start while a generation is running")
        });
        assert!(refused.is_err(), "a busy engine must be reported, not silently skipped");
        assert!(
            flag.load(Ordering::Acquire),
            "the refusal must leave the other run's claim standing"
        );
    }

    #[test]
    fn the_engine_selection_is_persisted_only_after_the_install_succeeded() {
        let base = scratch("adopt");
        let cfg_path = base.join("config.json");
        let config = Mutex::new(crate::config::default_config());
        let tag = "master-797-5ef4a75";

        let err = adopt_installed_engine(&config, &cfg_path, tag, Err("download failed".into()))
            .unwrap_err();
        assert_eq!(err, "download failed", "the install's own error has to reach the user");
        assert_eq!(
            config.lock().unwrap().engine,
            EngineSelection::Builtin,
            "a failed install must not switch the engine"
        );
        assert!(!cfg_path.exists(), "…nor write anything to the config at all");

        let commit =
            adopt_installed_engine(&config, &cfg_path, tag, Ok("5ef4a75".into())).unwrap();
        assert_eq!(commit, "5ef4a75", "the installed engine's commit is the command's answer");
        let saved = crate::config::load_config_from(&cfg_path);
        assert_eq!(
            saved.engine,
            EngineSelection::Downloaded { tag: tag.into() },
            "the switch must survive a restart"
        );
        assert_eq!(
            saved.engine_seen_tag.as_deref(),
            Some(tag),
            "installing a release also marks it seen, so the update badge clears"
        );
        assert_eq!(
            config.lock().unwrap().engine,
            saved.engine,
            "in-memory and on-disk selections must agree"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The pieces above each hold up alone, and that is not enough: an
    /// `engine_apply_update` that claims the slot as a pre-flight check and
    /// releases it, or writes the config before installing, passes every one of
    /// them. This test names the composition, so those two arrangements fail.
    #[test]
    fn the_install_runs_guarded_and_nothing_is_committed_until_it_returns() {
        let base = scratch("install-adopt");
        let engines = base.join("engines");
        let cfg_path = base.join("config.json");
        let state = test_state();
        let (config, flag) = (&state.config, &state.generating);
        let tag = "master-797-5ef4a75";
        // Both engine caches populated as a running session would have them.
        *state.gpu_devices.lock().unwrap() = Some(Vec::new());
        *state.engine_version.lock().unwrap() = Some(Some("b290693".into()));

        // Two older installs, one of which is the tag being installed now.
        for t in ["master-100-aaaaaaa", "master-200-bbbbbbb", tag] {
            std::fs::create_dir_all(engines.join(t)).unwrap();
        }

        let observed = Arc::new(Mutex::new(None));
        let seen = observed.clone();
        let commit = install_and_adopt(&state, &cfg_path, &engines, tag, || {
            // Observed from *inside* the download: this is the window that a
            // pre-flight-only claim leaves open, and the window in which a
            // config written too early would already name the new engine.
            *seen.lock().unwrap() =
                Some((flag.load(Ordering::SeqCst), cfg_path.exists(), config.lock().unwrap().engine.clone()));
            Ok("5ef4a75".to_string())
        })
        .unwrap();

        let (held, wrote_config, selection) = observed.lock().unwrap().take().unwrap();
        assert!(held, "the generation slot must be claimed for the whole install, not just checked");
        assert!(!wrote_config, "nothing may be written to disk until the install has returned Ok");
        assert_eq!(selection, EngineSelection::Builtin, "…nor may the in-memory selection move early");

        assert_eq!(commit, "5ef4a75");
        assert_eq!(
            crate::config::load_config_from(&cfg_path).engine,
            EngineSelection::Downloaded { tag: tag.into() },
            "the new engine is the selection once the install succeeded"
        );
        assert!(
            !flag.load(Ordering::SeqCst),
            "and the slot is released again, or every later generation is refused"
        );
        // Pruning is inside the same claim, so it cannot delete an engine a
        // generation resolved from the config a moment before it was rewritten.
        assert!(engines.join(tag).exists(), "the engine just installed must survive its own prune");
        assert!(
            !engines.join("master-100-aaaaaaa").exists(),
            "the oldest engine should have been pruned as part of the install"
        );
        // Dropping the caches belongs to the install, not to the command that
        // calls it: leaving it to the caller puts it after the guard released.
        assert!(
            state.gpu_devices.lock().unwrap().is_none()
                && state.engine_version.lock().unwrap().is_none(),
            "a new engine may enumerate GPUs differently and certainly reports another commit"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// The install succeeded and the config write did not — a full disk, or a
    /// read-only config. The engine that is *running* has to stay the one on
    /// disk, or the caller reports a failure while the session quietly uses the
    /// new build and the next launch reverts.
    #[test]
    fn a_config_write_that_fails_after_an_install_does_not_switch_the_engine() {
        let base = scratch("adoptfail");
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let config = Mutex::new(crate::config::default_config());

        let err = adopt_installed_engine(
            &config,
            &blocker.join("config.json"),
            "master-797-5ef4a75",
            Ok("5ef4a75".into()),
        )
        .unwrap_err();

        assert!(!err.is_empty(), "a config that could not be written must be reported");
        assert_eq!(
            config.lock().unwrap().engine,
            EngineSelection::Builtin,
            "an engine the next launch won't run must not be the one this session runs"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn an_update_is_offered_only_when_it_is_newer_than_what_runs() {
        let base = scratch("check");
        let root = base.join("engines");
        std::fs::create_dir_all(&root).unwrap();
        let cfg_path = base.join("config.json");
        let config = Mutex::new(crate::config::default_config()); // Builtin → master-1204

        // A release with nothing we can run is "no update", not an error — and
        // it still counts as a check. GitHub answered; there was simply nothing
        // for this platform. Were it not stamped, an upstream that renamed the
        // Linux asset would make every single launch wait out a check and spend
        // an API call for as long as that lasted.
        assert!(record_check(&config, &cfg_path, &root, Ok(None)).unwrap().is_none());
        assert!(
            config.lock().unwrap().engine_last_check.is_some(),
            "reaching GitHub and finding no usable asset is still a completed check"
        );

        let up = record_check(&config, &cfg_path, &root, Ok(Some(a_release("master-1210-abc1234", 45020326))))
            .unwrap()
            .expect("build 1210 is newer than the built-in 1204");
        assert_eq!(up.tag, "master-1210-abc1234");
        assert_eq!(up.asset_size, 45020326, "the card sizes the download from this");
        assert_eq!(
            up.current_tag.as_deref(),
            Some(engine_release::BUILTIN_ENGINE_TAG),
            "the card says \"from X to Y\", so X has to come back too"
        );

        // The build we already run is not an update…
        config.lock().unwrap().engine_last_check = None;
        let _ = std::fs::remove_file(&cfg_path);
        let same = record_check(
            &config,
            &cfg_path,
            &root,
            Ok(Some(a_release(engine_release::BUILTIN_ENGINE_TAG, 1))),
        )
        .unwrap();
        assert!(same.is_none(), "the running build must never be offered as an update");
        // …but looking is still looking. Without this the daily check would run
        // again on every start until upstream happened to publish something.
        assert!(
            config.lock().unwrap().engine_last_check.is_some(),
            "a check that finds nothing is still a check"
        );
        assert!(
            crate::config::load_config_from(&cfg_path).engine_last_check.is_some(),
            "and it has to be persisted, or a restart forgets it"
        );

        // A self-compiled engine has no tag to compare — never nagged, however
        // new upstream gets.
        let custom = fake_engine_at(&base.join("mine")).to_string_lossy().into_owned();
        config.lock().unwrap().engine = EngineSelection::Custom { path: custom };
        let none =
            record_check(&config, &cfg_path, &root, Ok(Some(a_release("master-999-fffffff", 1))))
                .unwrap();
        assert!(none.is_none(), "a custom build must never be told it is out of date");

        // A failed fetch is not a check: it surfaces, and it does not stamp.
        config.lock().unwrap().engine_last_check = None;
        let err = record_check(&config, &cfg_path, &root, Err("GitHub returned HTTP 500.".into()))
            .unwrap_err();
        assert_eq!(err, "GitHub returned HTTP 500.", "a failed check must be reported, not swallowed");
        assert!(
            config.lock().unwrap().engine_last_check.is_none(),
            "a check that never reached GitHub must not count as one"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn engine_change_is_detected_across_all_selection_variants() {
        use crate::types::EngineSelection::*;
        assert!(engine_changed(&Builtin, &Downloaded { tag: "master-797-5ef4a75".into() }));
        assert!(engine_changed(
            &Downloaded { tag: "master-791-b8bf676".into() },
            &Downloaded { tag: "master-797-5ef4a75".into() }
        ));
        assert!(engine_changed(&Custom { path: "/a".into() }, &Custom { path: "/b".into() }));
        assert!(!engine_changed(&Builtin, &Builtin));
        assert!(!engine_changed(
            &Downloaded { tag: "master-797-5ef4a75".into() },
            &Downloaded { tag: "master-797-5ef4a75".into() }
        ));
    }

    #[test]
    fn agent_runs_use_the_builtin_engine() {
        let downloaded = EngineSelection::Downloaded { tag: "master-1-abc".into() };
        assert_eq!(engine_for(RunOrigin::Agent, &downloaded), EngineSelection::Builtin);
        let custom = EngineSelection::Custom { path: "/x/sd-cli".into() };
        assert_eq!(engine_for(RunOrigin::Agent, &custom), EngineSelection::Builtin);
        assert_eq!(engine_for(RunOrigin::User, &downloaded), downloaded);
        assert_eq!(engine_for(RunOrigin::User, &custom), custom);
    }

    #[test]
    fn agent_cannot_cancel_a_user_run() {
        let state = test_state();
        state.generating.store(true, Ordering::Release);
        *state.run_origin.lock().unwrap() = Some(RunOrigin::User);
        let err = cancel_run(&state, RunOrigin::Agent).unwrap_err();
        assert!(err.contains("started in the app"), "{err}");
    }

    #[test]
    fn user_can_cancel_an_agent_run() {
        let state = test_state();
        state.generating.store(true, Ordering::Release);
        *state.run_origin.lock().unwrap() = Some(RunOrigin::Agent);
        assert!(cancel_run(&state, RunOrigin::User).is_ok());
        assert!(cancel_run(&state, RunOrigin::Agent).is_ok(), "an agent may cancel its own run");
    }

    #[test]
    fn cancel_with_nothing_running_says_so() {
        let state = test_state();
        assert_eq!(cancel_run(&state, RunOrigin::Agent).unwrap_err(), "Nothing is running.");
    }

    #[test]
    fn a_failed_catalog_install_keeps_a_folder_that_was_already_there() {
        let root = std::env::temp_dir().join(format!("muchai-failinst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let old = root.join("installed");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("model.gguf"), b"x").unwrap();
        discard_failed_install(&old, true);
        assert!(old.join("model.gguf").exists(), "an installed model must survive a failed re-add");
        let fresh = root.join("fresh");
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::write(fresh.join("half.gguf"), b"x").unwrap();
        discard_failed_install(&fresh, false);
        assert!(!fresh.exists(), "a folder this install created is cleaned up");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_installed_catalog_model_is_not_added_again() {
        let mut installed = std::collections::HashSet::new();
        installed.insert("flux3-klein-q4".to_string());
        assert_eq!(
            already_installed(&installed, "flux3-klein-q4").as_deref(),
            Some("This model is already installed.")
        );
        assert_eq!(already_installed(&installed, "flux3-klein-q8"), None);
    }

    #[test]
    fn a_random_seed_is_picked_before_the_engine_runs() {
        // The engine no longer reports the seed it picks for -1, so MuchAI
        // must choose it, or the image can never be reproduced.
        assert_eq!(concrete_seed(7), 7);
        assert_eq!(concrete_seed(0), 0);
        let picks: Vec<i64> = (0..8).map(|_| concrete_seed(-1)).collect();
        assert!(picks.iter().all(|&s| (0..=i32::MAX as i64).contains(&s)), "{picks:?}");
        assert!(picks.iter().any(|&s| s != picks[0]), "not random: {picks:?}");
    }

    #[test]
    fn only_user_runs_persist_last_request() {
        assert!(persists_last_request(RunOrigin::User));
        assert!(!persists_last_request(RunOrigin::Agent));
    }

    #[test]
    fn current_run_reports_the_running_request_and_who_started_it() {
        let state = test_state();
        assert!(current_run_of(&state).is_none());
        let req = GenerationRequest { prompt: "an apple".into(), ..Default::default() };
        let guard = RunGuard::claim_run(&state.generating, &state.run_origin, RunOrigin::Agent).unwrap();
        *state.run_request.lock().unwrap() = Some(req.clone());
        let run = current_run_of(&state).expect("a run is in flight");
        assert_eq!((run.origin, run.request.prompt.as_str()), (RunOrigin::Agent, "an apple"));
        drop(guard);
        *state.run_request.lock().unwrap() = None;
        assert!(current_run_of(&state).is_none());
    }

    #[test]
    fn busy_message_names_the_holder() {
        let m = busy_message(Some(RunOrigin::Agent), RunOrigin::User);
        assert!(m.contains("An agent is creating an image"), "{m}");
        assert!(m.contains("Cancel"), "{m}");
        let m = busy_message(Some(RunOrigin::User), RunOrigin::Agent);
        assert!(m.contains("the user started in the app"), "{m}");
    }

    #[test]
    fn claim_records_and_clears_origin() {
        let flag = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(Mutex::new(None));
        let held = RunGuard::claim_run(&flag, &slot, RunOrigin::Agent).expect("free slot");
        assert_eq!(*slot.lock().unwrap(), Some(RunOrigin::Agent));
        let err = RunGuard::claim_run(&flag, &slot, RunOrigin::User).err().expect("busy");
        assert!(err.contains("An agent"), "{err}");
        drop(held);
        assert_eq!(*slot.lock().unwrap(), None);
        assert!(RunGuard::claim_run(&flag, &slot, RunOrigin::User).is_ok());
    }

    #[test]
    fn merged_settings_keeps_backend_owned_mcp_fields() {
        let mut current = crate::config::default_config();
        current.mcp_enabled = false;
        current.mcp_port = 47860;
        current.mcp_token = "current".into();
        let mut incoming = crate::config::default_config();
        incoming.mcp_enabled = true;
        incoming.mcp_port = 1;
        incoming.mcp_token = "x".into();
        let merged = merged_settings(&current, incoming);
        assert_eq!((merged.mcp_enabled, merged.mcp_port, merged.mcp_token.as_str()), (false, 47860, "current"));
    }

    #[test]
    fn run_guard_claims_a_free_slot() {
        let flag = Arc::new(AtomicBool::new(false));
        assert!(RunGuard::claim(&flag).is_some());
    }

    #[test]
    fn run_guard_refuses_a_second_concurrent_claim() {
        let flag = Arc::new(AtomicBool::new(false));
        let _held = RunGuard::claim(&flag).expect("first claim must succeed");
        assert!(RunGuard::claim(&flag).is_none(), "a second run must be turned away");
    }

    #[test]
    fn run_guard_releases_on_drop() {
        let flag = Arc::new(AtomicBool::new(false));
        drop(RunGuard::claim(&flag).expect("first claim must succeed"));
        assert!(
            RunGuard::claim(&flag).is_some(),
            "the flag must be free again once the run ends"
        );
    }

    #[test]
    fn run_guard_releases_on_unwind() {
        // Every early `?` return in `generate` drops the guard; so does a panic
        // in the command body. Both are the same Drop path, and if it ever
        // stopped running the app would wedge with Generate permanently refused.
        let flag = Arc::new(AtomicBool::new(false));
        let f = flag.clone();
        let caught = std::panic::catch_unwind(move || {
            let _held = RunGuard::claim(&f).expect("first claim must succeed");
            panic!("boom");
        });
        assert!(caught.is_err());
        assert!(RunGuard::claim(&flag).is_some(), "a panic must not wedge the flag");
    }

    #[test]
    fn infers_family_from_filename() {
        assert_eq!(infer_single_file_family("flux1-schnell-Q4_K_M.gguf"), "flux1");
        assert_eq!(infer_single_file_family("sd_xl_base_1.0.safetensors"), "sdxl");
        assert_eq!(infer_single_file_family("v1-5-pruned-emaonly.safetensors"), "sd15");
        assert_eq!(infer_single_file_family("qwen-image-Q4.gguf"), "qwen-image");
    }

    #[test]
    fn a_separator_does_not_turn_flux2_into_flux1() {
        // Regression: this exact filename was filed as `flux1`, and the wrong
        // family then hid every flux2 LoRA from the picker.
        for name in ["flux-2-klein-4b-Q8.gguf", "flux_2_klein_9b.safetensors", "FLUX.2-dev.gguf"] {
            assert_eq!(infer_single_file_family(name), "flux2", "{name}");
        }
        assert_eq!(infer_single_file_family("z-image-turbo-Q2_K.gguf"), "z-image");
    }

    /// The needle list is ordered, and both of these families are named as a
    /// suffix of a family that would otherwise claim them first. This is the
    /// same class of bug as the flux2 regression above.
    #[test]
    fn an_edit_variant_is_not_filed_under_its_base_family() {
        // The real file the user downloaded.
        assert_eq!(infer_single_file_family("flux1-kontext-dev-Q5_K_M.gguf"), "flux1-kontext");
        assert_eq!(infer_single_file_family("flux-kontext-dev-fp8.safetensors"), "flux1-kontext");
        assert_eq!(
            infer_single_file_family("Qwen-Image-Edit-2511-Q3_K_S.gguf"),
            "qwen-image-edit"
        );
        assert_eq!(infer_single_file_family("qwen_image_edit_2509.safetensors"), "qwen-image-edit");
        // The base families keep their own files.
        assert_eq!(infer_single_file_family("flux1-dev-Q4_K_S.gguf"), "flux1");
        assert_eq!(infer_single_file_family("qwen-image-Q4.gguf"), "qwen-image");
    }

    /// Same ordered-needle trap: "flux" and "qwen" would claim both first.
    #[test]
    fn the_newer_families_are_not_filed_under_their_predecessors() {
        for name in ["flux-3-image-klein-UD-Q4_K_XL.gguf", "FLUX.3-image-klein.safetensors", "flux3_klein.gguf"] {
            assert_eq!(infer_single_file_family(name), "flux3", "{name}");
        }
        for name in ["qwen-image-2.1-Q8_0.gguf", "Qwen_Image_2.1-Q4_K_M.gguf"] {
            assert_eq!(infer_single_file_family(name), "qwen-image-2.1", "{name}");
        }
        assert_eq!(infer_single_file_family("qwen-image-2512-Q2_K.gguf"), "qwen-image");
    }

    /// The URL / local-file path, not only the folder scan: a Turbo file filed
    /// as plain 2.1 runs without its sigma schedule, and a Krea 2 file falling
    /// through to `sd15` is saved as a single checkpoint that cannot run.
    /// Folders are named after the model now, so a user's model can sit where a
    /// catalog entry would install. A catalog add must not overwrite it — nor
    /// delete it when the download fails or is cancelled.
    #[test]
    fn a_catalog_install_refuses_a_folder_that_is_not_its_own() {
        let root = scratch("catalog-conflict");
        assert_eq!(catalog_folder_conflict(&root.join("sdxl-base-1.0"), "sdxl-base-1.0"), None, "free");

        let write = |dir: &std::path::Path, source: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("model.json"), format!(
                r#"{{"schema_version":1,"id":"x","name":"X","family":"sdxl","source":{source},
                   "components":{{"diffusion_model":"m.safetensors"}},"flags":{{}}}}"#
            )).unwrap();
        };
        let mine = root.join("sdxl-base-1.0");
        write(&mine, r#"{"kind":"local","original_path":"/a/m.safetensors"}"#);
        let err = catalog_folder_conflict(&mine, "sdxl-base-1.0").expect("a user's model must be refused");
        assert!(err.contains("sdxl-base-1.0"), "{err}");

        let reinstall = root.join("z-image-turbo-q4k");
        write(&reinstall, r#"{"kind":"catalog","catalog_id":"z-image-turbo-q4k","url":"https://h/x"}"#);
        assert_eq!(catalog_folder_conflict(&reinstall, "z-image-turbo-q4k"), None, "its own earlier install");

        let stray = root.join("qwen-image-2.1-q8");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("notes.txt"), b"mine").unwrap();
        assert!(catalog_folder_conflict(&stray, "qwen-image-2.1-q8").is_some(), "unknown contents are not ours");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn turbo_and_krea2_files_are_inferred_as_their_own_families() {
        for name in ["qwen-image-2.1-turbo-Q4_K_M.gguf", "Qwen_Image_2.1_Turbo-Q8_0.gguf"] {
            assert_eq!(infer_single_file_family(name), "qwen-image-2.1-turbo", "{name}");
        }
        for name in ["krea2_turbo-Q4_K_M.gguf", "Krea-2-Turbo-Q8_0.gguf"] {
            assert_eq!(infer_single_file_family(name), "krea2", "{name}");
        }
        assert_eq!(infer_single_file_family("flux1-krea-dev-Q4_K_S.gguf"), "flux1");
    }

    /// The exact URL the user pasted. Everything here is known from the
    /// filename and the pool — no network, no download.
    #[test]
    fn a_pasted_kontext_url_is_recognised_before_anything_downloads() {
        let root = scratch("urlplan");
        let pool = root.join("shared").join("flux1");
        std::fs::create_dir_all(&pool).unwrap();
        for f in ["clip_l.safetensors", "t5xxl_fp8_e4m3fn.safetensors", "ae.safetensors"] {
            std::fs::write(pool.join(f), b"x").unwrap();
        }
        let plan = url_add_plan(
            "https://huggingface.co/unsloth/FLUX.1-Kontext-dev-GGUF/resolve/main/flux1-kontext-dev-Q5_K_M.gguf?download=true",
            &root,
        )
        .unwrap();
        assert_eq!(plan.filename, "flux1-kontext-dev-Q5_K_M.gguf");
        assert_eq!(plan.family, "flux1-kontext");
        assert_eq!(plan.family_name, "FLUX.1 Kontext (edits images)");
        assert!(plan.edits_images);
        assert_eq!(plan.rows.len(), 3, "clip_l, t5xxl, vae");
        assert!(plan.rows.iter().all(|r| r.have), "the flux1 pool already has all three");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_pool_makes_the_plan_name_every_download() {
        let root = scratch("urlplanempty");
        let plan = url_add_plan("https://e/flux1-kontext-dev-Q5_K_M.gguf", &root).unwrap();
        assert_eq!(plan.rows.len(), 3);
        assert!(plan.rows.iter().all(|r| !r.have && r.fillable));
        let total: u64 = plan.rows.iter().map(|r| r.size_bytes).sum();
        assert_eq!(total, 4_893_934_904 + 246_144_152 + 335_304_388);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_single_file_family_has_nothing_to_plan() {
        let root = scratch("urlplansd15");
        let plan = url_add_plan("https://e/v1-5-pruned-emaonly.safetensors", &root).unwrap();
        assert_eq!(plan.family, "sd15");
        assert!(!plan.edits_images);
        assert!(plan.rows.is_empty(), "sd15 has no recipe and needs no companions");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_non_https_url_is_refused_by_the_planner_too() {
        let root = scratch("urlplanhttp");
        assert!(url_add_plan("http://e/x.gguf", &root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A URL-added FLUX.1 model used to arrive with no engine flags at all, so
    /// it ran without `--vae-format flux` and produced noise. The family knows.
    #[test]
    fn flags_are_seeded_from_the_family_recipe() {
        let f = flags_for_family("flux1-kontext");
        assert_eq!(f.vae_format.as_deref(), Some("flux"));
        assert_eq!(f.prediction.as_deref(), Some("flux_flow"));
        // Unknown families stay empty rather than inventing a flag.
        assert_eq!(flags_for_family("sd15"), manifest::ManifestFlags::default());
    }

    #[test]
    fn a_device_lost_abort_is_reported_as_a_watchdog_reset() {
        // Verbatim tail from a Radeon 8060S run at 2048x2048.
        let tail = "radv/amdgpu: The CS has been cancelled because the context is lost. \
                    This context is innocent.\nterminate called after throwing an instance \
                    of 'vk::DeviceLostError'\n  what():  vk::Queue::submit: ErrorDeviceLost";
        let hint = gpu_hang_hint(tail, 2048, 2048).expect("hint");
        assert!(hint.contains("2048x2048"), "names the size that caused it: {hint}");
        assert!(hint.contains("lockup_timeout"), "offers the watchdog knob: {hint}");
        // An unrelated failure must not be blamed on the watchdog.
        assert_eq!(gpu_hang_hint("failed to load model", 2048, 2048), None);
    }

    #[test]
    fn a_shape_abort_is_blamed_on_the_lora_only_when_one_was_selected() {
        let abort = "ggml/src/ggml.c:3243: GGML_ASSERT(ggml_can_mul_mat(a, b)) failed";
        let sel = vec![types::LoraSelection { name: "klein4b-style".into(), weight: 1.0 }];
        let hint = lora_shape_hint(abort, &sel).expect("hint");
        assert!(hint.contains("klein4b-style"), "must name what to turn off: {hint}");
        // No LoRA in the run — the same abort means something else entirely.
        assert_eq!(lora_shape_hint(abort, &[]), None);
        // A LoRA is selected but the engine failed for an unrelated reason.
        assert_eq!(lora_shape_hint("failed to load model", &sel), None);
    }

    #[test]
    fn only_an_unambiguous_detection_settles_the_family() {
        let c = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(settled_family(&c(&["sdxl"])), "sdxl");
        // Torn or silent both mean "ask the user", not "guess the first one".
        assert_eq!(settled_family(&c(&["sdxl", "sd15"])), "");
        assert_eq!(settled_family(&c(&[])), "");
    }

    /// `npm run check` can't see across the Rust↔TS boundary, so the field
    /// names the frontend reads are pinned here. Renaming one without updating
    /// `src/lib/types.ts` would otherwise surface as `undefined` at runtime.
    #[test]
    fn lora_payloads_keep_the_field_names_the_frontend_reads() {
        let added = AddedLora {
            lora: loras::LoraInfo {
                id: "lora-1".into(),
                name: "film-grain".into(),
                display_name: "Film Grain".into(),
                family: "sdxl".into(),
                base_model: "SDXL 1.0".into(),
                trigger_words: vec!["film grain".into()],
                size_bytes: 42,
                broken: false,
            },
            candidates: vec!["sdxl".into()],
        };
        let v: serde_json::Value = serde_json::to_value(&added).unwrap();
        assert!(v.get("candidates").is_some());
        let l = v.get("lora").expect("lora");
        for key in ["id", "name", "display_name", "family", "trigger_words", "size_bytes", "broken"]
        {
            assert!(l.get(key).is_some(), "LoraInfo lost the `{key}` field");
        }
    }

    /// The same boundary as the LoRA pin above, for the engine payloads — and
    /// checked in both directions, because a rename on either side compiles,
    /// passes clippy, passes `svelte-check` and passes every other test here,
    /// then produces `undefined` at runtime: the fallback warning never shows,
    /// the download size renders as `NaN B`, and every changelog line is
    /// filtered out as noise.
    #[test]
    fn engine_payloads_keep_the_field_names_the_frontend_reads() {
        let types_ts = include_str!("../../src/lib/types.ts");
        let pin = |value: serde_json::Value, keys: &[&str], what: &str| {
            for key in keys {
                assert!(value.get(key).is_some(), "{what} lost the `{key}` field");
                assert!(
                    types_ts.contains(&format!("{key}:")),
                    "types.ts stopped reading {what}.{key}"
                );
            }
        };

        pin(
            serde_json::to_value(EngineStatus {
                selection: EngineSelection::Builtin,
                tag: Some("master-782-b290693".into()),
                commit: Some("b290693".into()),
                path: Some("/usr/lib/muchai/sd-cli".into()),
                fell_back: false,
                installed: vec!["master-797-5ef4a75".into()],
                supported: true,
            })
            .unwrap(),
            &["selection", "tag", "commit", "path", "fell_back", "installed", "supported"],
            "EngineStatus",
        );
        pin(
            serde_json::to_value(EngineUpdate {
                tag: "master-797-5ef4a75".into(),
                asset_size: 45_000_000,
                current_tag: Some("master-782-b290693".into()),
            })
            .unwrap(),
            &["tag", "asset_size", "current_tag"],
            "EngineUpdate",
        );
        pin(
            serde_json::to_value(engine_release::ChangeEntry {
                subject: "fix: qwen vae".into(),
                noteworthy: true,
            })
            .unwrap(),
            &["subject", "noteworthy"],
            "ChangeEntry",
        );
    }

    #[test]
    fn catalog_install_backfills_engine_flags_from_recipe() {
        // Families whose recipe declares engine flags must carry them on install,
        // so a freshly catalog-installed model generates with the right flags
        // without the user editing the manifest.
        let sd3 = flags_for_family("sd3");
        assert_eq!(sd3.vae_format.as_deref(), Some("sd3"));
        assert_eq!(sd3.prediction.as_deref(), Some("sd3_flow"));

        let turbo = flags_for_family("qwen-image-2.1-turbo");
        assert_eq!(turbo.sigmas.as_deref(), Some("qwen-image-2.1-turbo"), "catalog installs carry the schedule");
        assert_eq!(flags_for_family("qwen-image-2.1").sigmas, None);
        let flux2 = flags_for_family("flux2");
        assert_eq!(flux2.vae_format.as_deref(), Some("flux2"));
        // flux2 pins the VAE format but leaves prediction to the engine — see
        // the recipe comment; an explicit override crashed every generation.
        assert_eq!(flux2.prediction, None);

        let qwen = flags_for_family("qwen-image");
        assert_eq!(qwen.vae_format.as_deref(), Some("auto"));
        assert_eq!(qwen.prediction, None);

        // z-image intentionally declares no flags; unknown families fall back to
        // empty defaults too.
        assert_eq!(flags_for_family("z-image"), manifest::ManifestFlags::default());
        assert_eq!(flags_for_family("not-a-family"), manifest::ManifestFlags::default());
    }

    #[test]
    fn token_for_url_selects_by_host() {
        assert_eq!(token_for_url("https://huggingface.co/x/y.gguf", "HF", "CV"), "HF");
        assert_eq!(token_for_url("https://civitai.com/api/download/1", "HF", "CV"), "CV");
        assert_eq!(token_for_url("https://civitai.red/api/download/1", "HF", "CV"), "CV");
        assert_eq!(token_for_url("https://example.com/a.safetensors", "HF", "CV"), "");
    }

    #[test]
    fn safe_model_dir_guards_shared_and_separators() {
        let root = std::env::temp_dir().join(format!("muchai-safedir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::create_dir_all(root.join("good")).unwrap();

        // Valid id → the real per-model folder.
        assert_eq!(safe_model_dir(&root, "good"), Some(root.join("good")));
        // Dangerous ids → refused, even though <root>/shared exists on disk.
        assert!(safe_model_dir(&root, "shared").is_none(), "must never target the shared pool");
        assert!(safe_model_dir(&root, "a/b").is_none(), "no forward-slash escape");
        assert!(safe_model_dir(&root, "a\\b").is_none(), "no backslash escape");
        assert!(safe_model_dir(&root, "").is_none());
        assert!(safe_model_dir(&root, "   ").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn set_settings_preserves_the_fields_the_backend_owns() {
        // Current backend state: a meaningful last_request, an engine installed
        // and selected since the UI loaded, and a check already made today.
        let mut current = crate::config::default_config();
        current.last_request.prompt = "backend-owned prompt".into();
        current.engine = EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() };
        current.engine_last_check = Some(1_800_000_000);
        current.engine_seen_tag = Some("master-797-5ef4a75".into());

        // Incoming payload from the UI: preference fields changed, but the rest
        // is the snapshot taken at mount, before any of the above happened.
        let mut incoming = crate::config::default_config();
        incoming.theme = crate::types::Theme::Light;
        incoming.live_preview = false;
        incoming.last_request = crate::types::GenerationRequest::default(); // stale

        let merged = merged_settings(&current, incoming);

        // Preference fields adopt the incoming values…
        assert_eq!(merged.theme, crate::types::Theme::Light);
        assert!(!merged.live_preview);
        // …but nothing the backend owns is rolled back by a theme toggle. A
        // reverted engine would silently drop the user back to the built-in
        // binary; a reverted timestamp would make the daily check run at every
        // launch, which is the whole point of recording it.
        assert_eq!(merged.last_request.prompt, "backend-owned prompt");
        assert_eq!(merged.engine, EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() });
        assert_eq!(merged.engine_last_check, Some(1_800_000_000));
        // The badge is dismissed through this command, so this one field does
        // come from the UI.
        assert_eq!(merged.engine_seen_tag, None);
    }

    #[test]
    fn detect_folder_picks_up_gguf_diffusion() {
        // A FLUX folder whose diffusion model is a .gguf; encoders + VAE are
        // .safetensors. Detection must find the family and fill the diffusion slot
        // with the .gguf file.
        let root = std::env::temp_dir().join(format!("muchai-detect-gguf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for f in ["flux1-schnell-Q4_0.gguf", "t5xxl_fp16.safetensors", "clip_l.safetensors", "ae.safetensors"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }

        let result = detect_folder(root.to_string_lossy().into_owned());
        assert_eq!(result.family, "flux1");
        let diffusion = result
            .slots
            .iter()
            .find(|s| s.role == ComponentRole::Diffusion)
            .expect("diffusion slot must be filled");
        assert!(diffusion.path.ends_with("flux1-schnell-Q4_0.gguf"), "got {}", diffusion.path);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn recommended_settings_uses_manifest_family() {
        let defaults = recommended_for_family("flux1", "flux1-schnell-Q4_K_M.gguf").unwrap();
        assert_eq!(defaults.steps, 4);
        let dev = recommended_for_family("flux1", "flux1-dev.safetensors").unwrap();
        assert_eq!(dev.steps, 20);
        assert!(recommended_for_family("custom", "whatever.safetensors").is_none());
    }

    #[test]
    fn preview_path_is_under_temp_muchai_preview() {
        let p = super::preview_path();
        assert!(p.ends_with("muchai-preview/preview.png"), "got {p:?}");
        assert!(p.starts_with(std::env::temp_dir()), "must live under the OS temp dir");
    }

    /// Make an on-disk file pass [`is_runnable`]: `std::fs::write` does not set
    /// the executable bit, and `is_runnable` requires it on unix.
    #[cfg(unix)]
    fn make_executable(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    fn make_executable(_p: &Path) {}

    /// Build a temp tree with a fake built-in engine and one downloaded engine.
    /// Returns (root, builtin_dir, engines_root). Both binaries are executable
    /// so they pass [`is_runnable`].
    fn engine_fixture(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("muchai-resolve-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let builtin = root.join("resources/engine");
        let engines = root.join("engines");
        std::fs::create_dir_all(&builtin).unwrap();
        std::fs::create_dir_all(engines.join("master-797-5ef4a75")).unwrap();
        let builtin_bin = builtin.join(engine_binary_name());
        let dl_bin = engines.join("master-797-5ef4a75").join(engine_binary_name());
        std::fs::write(&builtin_bin, b"builtin").unwrap();
        std::fs::write(&dl_bin, b"dl").unwrap();
        make_executable(&builtin_bin);
        make_executable(&dl_bin);
        (root, builtin, engines)
    }

    #[test]
    fn resolves_builtin_downloaded_and_custom() {
        use crate::types::EngineSelection;
        let (root, builtin, engines) = engine_fixture("ok");
        let custom = root.join("mine/sd-cli");
        std::fs::create_dir_all(custom.parent().unwrap()).unwrap();
        std::fs::write(&custom, b"mine").unwrap();
        make_executable(&custom);

        assert_eq!(
            resolve_engine_path(&EngineSelection::Builtin, Some(&builtin), &engines),
            Some(builtin.join(engine_binary_name()))
        );
        assert_eq!(
            resolve_engine_path(
                &EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() },
                Some(&builtin),
                &engines
            ),
            Some(engines.join("master-797-5ef4a75").join(engine_binary_name()))
        );
        assert_eq!(
            resolve_engine_path(
                &EngineSelection::Custom { path: custom.to_string_lossy().into_owned() },
                Some(&builtin),
                &engines
            ),
            Some(custom)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_downloaded_tag_falls_back_to_builtin() {
        use crate::types::EngineSelection;
        let (root, builtin, engines) = engine_fixture("gone");

        let got = resolve_engine_path(
            &EngineSelection::Downloaded { tag: "master-999-deadbee".into() },
            Some(&builtin),
            &engines,
        );

        assert_eq!(got, Some(builtin.join(engine_binary_name())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_custom_path_falls_back_to_builtin() {
        use crate::types::EngineSelection;
        let (root, builtin, engines) = engine_fixture("nocustom");

        let got = resolve_engine_path(
            &EngineSelection::Custom { path: "/nonexistent/sd-cli".into() },
            Some(&builtin),
            &engines,
        );

        assert_eq!(got, Some(builtin.join(engine_binary_name())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_path_pointing_at_a_directory_falls_back_to_builtin() {
        use crate::types::EngineSelection;
        let (root, builtin, engines) = engine_fixture("customdir");

        // The user picked the containing folder instead of the binary inside
        // it in the file dialog. `exists()` would accept this; `is_runnable`
        // must not, since `Command::new` on a directory fails at spawn time.
        let dir = root.join("mine");
        std::fs::create_dir_all(&dir).unwrap();

        let got = resolve_engine_path(
            &EngineSelection::Custom { path: dir.to_string_lossy().into_owned() },
            Some(&builtin),
            &engines,
        );

        assert_eq!(got, Some(builtin.join(engine_binary_name())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[cfg(unix)]
    fn downloaded_binary_without_exec_bit_falls_back_to_builtin() {
        use crate::types::EngineSelection;
        let (root, builtin, engines) = engine_fixture("noexec");

        // A binary that exists but lost its `+x` bit (zip extraction dropping
        // the mode bit, or a store mounted `noexec`) must fall back rather
        // than being returned and failing at spawn time.
        let tag = "master-noexec-0000000";
        let dl_dir = engines.join(tag);
        std::fs::create_dir_all(&dl_dir).unwrap();
        std::fs::write(dl_dir.join(engine_binary_name()), b"dl").unwrap();
        // Deliberately not made executable.

        let got = resolve_engine_path(
            &EngineSelection::Downloaded { tag: tag.into() },
            Some(&builtin),
            &engines,
        );

        assert_eq!(got, Some(builtin.join(engine_binary_name())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_builtin_and_no_target_resolves_to_none() {
        use crate::types::EngineSelection;
        let engines = PathBuf::from("/nonexistent/engines");
        assert_eq!(resolve_engine_path(&EngineSelection::Builtin, None, &engines), None);
        assert_eq!(
            resolve_engine_path(
                &EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() },
                None,
                &engines
            ),
            None
        );
        assert_eq!(
            resolve_engine_path(
                &EngineSelection::Custom { path: "/nonexistent/sd-cli".into() },
                None,
                &engines
            ),
            None
        );
    }

    #[test]
    fn invalid_engine_tag_falls_back_to_builtin_without_escaping_the_store() {
        use crate::types::EngineSelection;
        let (root, builtin, engines) = engine_fixture("tagvalidation");

        // `<engines>/../models` resolves to `<root>/models` (the fixture's
        // `engines` root is `<root>/engines`). Put a real, runnable binary
        // there so this tag is a live escape target: only `is_valid_engine_tag`
        // rejecting it — not the ordinary missing-target fallback — makes the
        // assertion below hold. Without the guard, this tag would resolve to
        // this binary instead of falling back.
        let escape = root.join("models").join(engine_binary_name());
        std::fs::create_dir_all(escape.parent().unwrap()).unwrap();
        std::fs::write(&escape, b"evil").unwrap();
        make_executable(&escape);

        for bad in ["../models", "/etc", ""] {
            let got = resolve_engine_path(
                &EngineSelection::Downloaded { tag: bad.into() },
                Some(&builtin),
                &engines,
            );
            assert_eq!(
                got,
                Some(builtin.join(engine_binary_name())),
                "tag {bad:?} must fall back to builtin"
            );
        }

        // A valid tag that simply doesn't exist still falls back cleanly, and a
        // valid tag that does exist resolves inside engines_root.
        let valid = resolve_engine_path(
            &EngineSelection::Downloaded { tag: "master-797-5ef4a75".into() },
            Some(&builtin),
            &engines,
        )
        .unwrap();
        assert!(valid.starts_with(&engines), "valid tag must resolve under engines_root");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_valid_engine_tag_rejects_path_traversal_and_absolute_paths() {
        assert!(is_valid_engine_tag("master-797-5ef4a75"));
        assert!(is_valid_engine_tag("v1.2.3"));
        assert!(!is_valid_engine_tag(""));
        assert!(!is_valid_engine_tag("."));
        assert!(!is_valid_engine_tag(".."));
        assert!(!is_valid_engine_tag("../models"));
        assert!(!is_valid_engine_tag("/etc"));
        assert!(!is_valid_engine_tag("release/1.2"));
    }

    /// The progress bar's entire contract is this string, written once in Rust
    /// and once in TypeScript, and a drift is silent: the install still
    /// succeeds, the bar just never moves. There is no test runner on the
    /// frontend, so this is the only thing that can notice. Matched at the
    /// `listen(...)` call rather than anywhere in the file, so a comment
    /// mentioning the old name cannot keep the assertion alive on its own.
    #[test]
    fn the_frontend_listens_for_the_progress_event_the_installer_emits() {
        let api = include_str!("../../src/lib/api.ts");
        assert!(
            api.contains(&format!("(\"{DOWNLOAD_PROGRESS_EVENT}\"")),
            "no listener for {DOWNLOAD_PROGRESS_EVENT} in api.ts"
        );
    }

    #[test]
    fn inspecting_a_reference_image_reports_its_size_and_a_suggestion() {
        let png = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/refimg/png_3000x2000.png");
        let info = inspect_ref_image(png).expect("a real png inspects");
        assert_eq!((info.width, info.height), (3000, 2000));
        assert_eq!((info.suggested_width, info.suggested_height), (1248, 832));
        assert_eq!(info.path, png, "the path is echoed back verbatim");
    }

    #[test]
    fn a_missing_reference_image_is_an_error_not_a_panic() {
        let err = inspect_ref_image("/nope/definitely-not-here.png").unwrap_err();
        assert!(err.contains("read"), "the message names what failed: {err}");
    }

    #[test]
    fn a_file_that_is_not_an_image_is_refused_by_content_not_by_extension() {
        let txt = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/refimg/not_an_image.txt");
        let err = inspect_ref_image(txt).unwrap_err();
        assert!(
            err.contains("PNG") && err.contains("JPEG") && err.contains("WebP"),
            "the message must tell the user which formats work: {err}"
        );
    }

    fn plain_model() -> ModelRef {
        ModelRef::SingleFile { path: "/m/sd15.safetensors".into() }
    }

    fn model_with_vision_tower() -> ModelRef {
        ModelRef::MultiFile(crate::types::ModelComponents {
            diffusion_model: "/m/qwen-edit.gguf".into(),
            llm: Some("/m/shared/qwen2.5-vl.gguf".into()),
            llm_vision: Some("/m/shared/mmproj.gguf".into()),
            ..Default::default()
        })
    }

    /// A reference image that really exists on disk, in a directory of this
    /// test's own. Returns the directory too, so the caller can remove it.
    fn a_present_reference(name: &str) -> (PathBuf, Vec<String>) {
        let dir = scratch(name);
        let img = dir.join("cat.png");
        std::fs::write(&img, b"x").unwrap();
        (dir, vec![img.to_string_lossy().into_owned()])
    }

    #[test]
    fn an_edit_family_with_a_present_reference_enables_the_flag() {
        let (dir, refs) = a_present_reference("refpresent");
        assert_eq!(
            resolve_ref_images(Some("qwen-image-edit"), None, &plain_model(), &refs),
            Ok(true)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_edit_family_without_a_reference_generates_from_scratch() {
        assert_eq!(
            resolve_ref_images(Some("qwen-image-edit"), None, &plain_model(), &[]),
            Ok(false)
        );
    }

    #[test]
    fn a_kontext_model_without_a_reference_is_an_ordinary_run() {
        assert_eq!(
            resolve_ref_images(Some("flux1-kontext"), None, &plain_model(), &[]),
            Ok(false)
        );
    }

    #[test]
    fn a_reference_that_has_moved_is_blocked_and_named() {
        let refs = vec!["/gone/cat.png".to_string()];
        let err =
            resolve_ref_images(Some("qwen-image-edit"), None, &plain_model(), &refs).unwrap_err();
        assert!(err.contains("/gone/cat.png"), "the message names the file: {err}");
        assert!(err.contains("Choose it again"), "{err}");
    }

    #[test]
    fn a_moved_second_picture_is_named_by_its_number() {
        // With several pictures attached, the number is what the user sees on
        // the thumbnail; the path alone leaves them guessing which one.
        let (dir, mut refs) = a_present_reference("refsecond");
        refs.push("/gone/car.png".to_string());
        let err =
            resolve_ref_images(Some("qwen-image-edit"), None, &plain_model(), &refs).unwrap_err();
        assert!(err.contains("Picture 2"), "{err}");
        assert!(err.contains("/gone/car.png"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_non_edit_family_neither_errors_nor_passes_the_reference() {
        // The reference does not even have to exist: it is never looked at.
        let refs = vec!["/gone/cat.png".to_string()];
        // `None` is deliberately not in this list any more: an ad-hoc request
        // carrying references is an edit by rule 4, tested on its own below.
        for family in [Some("qwen-image"), Some("flux2"), Some("sd15")] {
            assert_eq!(
                resolve_ref_images(family, None, &plain_model(), &refs),
                Ok(false),
                "{family:?} must silently ignore a reference, never reject it"
            );
            assert_eq!(resolve_ref_images(family, None, &plain_model(), &[]), Ok(false));
        }
        // An ad-hoc request with no references is still an ordinary run.
        assert_eq!(resolve_ref_images(None, None, &plain_model(), &[]), Ok(false));
    }

    #[test]
    fn an_ad_hoc_request_carrying_references_is_treated_as_an_edit() {
        // A replayed Kontext run: no family, no manifest, no vision tower. The
        // references are the only evidence left that this was an edit, and
        // ignoring them produces a confident, unrelated image.
        let (dir, refs) = a_present_reference("refadhoc");
        assert_eq!(resolve_ref_images(None, None, &plain_model(), &refs), Ok(true));
        // Without references it stays an ordinary from-scratch run.
        assert_eq!(resolve_ref_images(None, None, &plain_model(), &[]), Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_per_model_override_decides_in_both_directions() {
        let (dir, refs) = a_present_reference("refoverride");
        // Forced on against a family that is not an editor.
        assert_eq!(
            resolve_ref_images(Some("flux1"), Some(true), &plain_model(), &refs),
            Ok(true)
        );
        // Forced off against one that is: the reference is kept, not passed.
        assert_eq!(
            resolve_ref_images(Some("flux1-kontext"), Some(false), &plain_model(), &refs),
            Ok(false)
        );
        // Forced off against a vision tower, which layer 3 would otherwise claim.
        assert_eq!(
            resolve_ref_images(Some("custom"), Some(false), &model_with_vision_tower(), &refs),
            Ok(false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replayed_edit_is_still_an_edit_even_without_a_family() {
        // ParamsPanel.load() replays a gallery item as ad-hoc: model_id null,
        // so no family. Without the vision-tower fallback this run would
        // succeed and quietly ignore the reference.
        let (dir, refs) = a_present_reference("refreplay");
        assert_eq!(resolve_ref_images(None, None, &model_with_vision_tower(), &refs), Ok(true));
        // Without a reference it is an ordinary run.
        assert_eq!(resolve_ref_images(None, None, &model_with_vision_tower(), &[]), Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_blank_vision_tower_path_does_not_count_as_one() {
        let model = ModelRef::MultiFile(crate::types::ModelComponents {
            diffusion_model: "/m/x.gguf".into(),
            llm_vision: Some("   ".into()),
            ..Default::default()
        });
        // A named family that does not edit, so only the tower could make this
        // an edit — and a blank path is not a tower. (With no family at all,
        // rule 4 would claim the reference; that is the ad-hoc case.)
        assert_eq!(
            resolve_ref_images(Some("flux1"), None, &model, &["/gone/cat.png".to_string()]),
            Ok(false)
        );
    }
}
