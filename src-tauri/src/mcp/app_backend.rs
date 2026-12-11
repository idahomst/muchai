//! The real `Backend`: the running app behind the agent endpoint.

use crate::commands::{self, AppState};
use crate::fit::FitVerdict;
use crate::mcp::backend::{Backend, GenOutcome, LoraEntry, ModelInfo, PictureInfo, Status};
use crate::types::{GenDefaults, GenerationRequest, RunOrigin, Sampler};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, Manager};

/// Does a settings change, (enabled, port) before and after, need the
/// listener restarted? A new token does not: it is read on every request.
pub fn needs_restart(before: (bool, u16), after: (bool, u16)) -> bool {
    before.0 != after.0 || (after.0 && before.1 != after.1)
}

/// Ports below 1024 need root on Linux.
pub fn valid_port(p: u16) -> bool {
    p >= 1024
}

/// `copy_to` must name a folder that already exists: MuchAI does not create
/// folders in someone's project on an agent's say-so.
pub fn check_copy_to(p: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(p);
    if !path.is_absolute() {
        return Err(format!("copy_to must be an absolute path; got \"{p}\"."));
    }
    if !path.exists() {
        return Err(format!("copy_to folder {p} does not exist. Create it first."));
    }
    if !path.is_dir() {
        return Err(format!("copy_to {p} is not a folder."));
    }
    Ok(path)
}

/// The quantization in a model file name ("Q4_K_M", "Q8_0", "FP8", "BF16"),
/// for the agent to weigh speed against quality.
pub fn quant_from_filename(name: &str) -> Option<String> {
    let stem = Path::new(name).file_stem()?.to_string_lossy().to_uppercase();
    let bytes = stem.as_bytes();
    for i in 0..bytes.len() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_boundary && bytes[i] == b'Q' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let end = stem[i..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .map_or(stem.len(), |n| i + n);
            return Some(stem[i..end].to_string());
        }
    }
    ["FP8", "BF16", "FP16", "FP32"]
        .into_iter()
        .find(|q| stem.split(|c: char| !c.is_ascii_alphanumeric()).any(|t| t == *q))
        .map(str::to_string)
}

pub fn fit_words(v: FitVerdict) -> &'static str {
    match v {
        FitVerdict::Fits => "fits in VRAM",
        FitVerdict::Tight => "tight in VRAM",
        FitVerdict::WontFit => "estimated too big for VRAM (often runs anyway, offloaded to RAM)",
        FitVerdict::Unknown => "unknown",
    }
}

pub struct AppBackend {
    pub app: AppHandle,
}

impl AppBackend {
    fn state(&self) -> tauri::State<'_, AppState> {
        self.app.state::<AppState>()
    }

    fn models_dir(&self) -> PathBuf {
        PathBuf::from(&self.state().config.lock().unwrap().models_dir)
    }
}

/// Settings for a model with no recommendation of its own.
fn fallback_defaults() -> GenDefaults {
    let d = GenerationRequest::default();
    GenDefaults { steps: d.steps, cfg_scale: d.cfg_scale, sampler: d.sampler, width: d.width, height: d.height }
}

impl Backend for AppBackend {
    fn status(&self) -> Status {
        let state = self.state();
        let (gallery_dir, device) = {
            let cfg = state.config.lock().unwrap();
            let device = match &cfg.gpu_device {
                Some(g) => Some(g.name.clone()),
                None => Some("engine default".to_string()),
            };
            (cfg.gallery_dir.clone(), device)
        };
        let gpu = state.last_stats.lock().unwrap().as_ref().and_then(|s| s.gpu.clone());
        let running = *state.run_origin.lock().unwrap();
        Status {
            engine: commands::builtin_engine_version(&self.app, &state),
            device,
            vram_total_mb: gpu.as_ref().and_then(|g| g.vram_total_mb),
            vram_used_mb: gpu.as_ref().and_then(|g| g.vram_used_mb),
            running,
            gallery_dir,
            samplers: Sampler::ALL
                .iter()
                .filter_map(|s| serde_json::to_value(s).ok()?.as_str().map(str::to_string))
                .collect(),
        }
    }

    fn models(&self) -> Vec<ModelInfo> {
        let vram = self
            .state()
            .last_stats
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.gpu.as_ref()?.vram_total_mb);
        crate::library::scan_library(&self.models_dir())
            .into_iter()
            .filter(|e| !e.broken && e.incomplete.is_empty())
            .map(|e| {
                let rating = commands::rate_entry(&e, vram);
                ModelInfo {
                    pool_family: crate::recipes::recipe_for(&e.family)
                        .map(|r| r.pool_family.to_string())
                        .unwrap_or_default(),
                    quant: quant_from_filename(&commands::model_file(&e.model)),
                    edits_images: commands::entry_edits_images(&e),
                    recommended: commands::entry_recommended(&e).unwrap_or_else(fallback_defaults),
                    estimate_mb: rating.estimate_mb,
                    fit: fit_words(rating.verdict).to_string(),
                    id: e.id,
                    name: e.name,
                    family: e.family,
                }
            })
            .collect()
    }

    fn loras(&self) -> Vec<LoraEntry> {
        crate::loras::list(&self.models_dir())
            .into_iter()
            .filter(|l| !l.broken)
            .map(|l| LoraEntry {
                name: l.name,
                display_name: l.display_name,
                family: l.family,
                base_model: l.base_model,
                trigger_words: l.trigger_words,
            })
            .collect()
    }

    fn inspect_picture(&self, path: &str) -> Result<PictureInfo, String> {
        let info = commands::inspect_ref_image(path)?;
        // The app shows an edit's pictures in the image details.
        let _ = self.app.asset_protocol_scope().allow_file(&info.path);
        Ok(PictureInfo {
            path: info.path,
            width: info.width,
            height: info.height,
            suggested_width: info.suggested_width,
            suggested_height: info.suggested_height,
        })
    }

    fn generate(
        &self,
        req: GenerationRequest,
        copy_to: Option<PathBuf>,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<GenOutcome, String> {
        let copy_to = copy_to.map(|p| check_copy_to(&p.to_string_lossy())).transpose()?;
        let started = std::time::Instant::now();

        // The run happens on the async runtime; this thread relays its
        // progress to the agent until it ends.
        enum Msg {
            Progress(u32, u32),
            Done(Result<commands::RunOutcome, String>),
        }
        let (tx, rx) = std::sync::mpsc::channel::<Msg>();
        let app = self.app.clone();
        let tx_progress = tx.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            let on_progress = Box::new(move |p: crate::types::ProgressUpdate| {
                let _ = tx_progress.send(Msg::Progress(p.current_step, p.total_steps));
            });
            let result = commands::generate_core(&app, &state, req, RunOrigin::Agent, on_progress).await;
            let _ = tx.send(Msg::Done(result));
        });
        let outcome = loop {
            match rx.recv() {
                Ok(Msg::Progress(s, t)) => progress(s, t),
                Ok(Msg::Done(r)) => break r?,
                Err(_) => return Err("The run ended unexpectedly.".into()),
            }
        };

        let mut notices = outcome.notices;
        let copies = outcome
            .items
            .iter()
            .map(|item| {
                let dir = copy_to.as_ref()?;
                let src = Path::new(&item.image_path);
                let dest = dir.join(src.file_name()?);
                match std::fs::copy(src, &dest) {
                    Ok(_) => Some(dest.to_string_lossy().into_owned()),
                    Err(e) => {
                        notices.push(format!("Could not copy {} to {}: {e}", src.display(), dir.display()));
                        None
                    }
                }
            })
            .collect();
        Ok(GenOutcome {
            items: outcome.items,
            copies,
            notices,
            seconds: started.elapsed().as_secs_f64(),
        })
    }

    fn cancel(&self) -> Result<(), String> {
        commands::cancel_run(&self.state(), RunOrigin::Agent)
    }
}

/// Bring the listener in line with the settings: stop it, then start it again
/// if the endpoint is on. A failure (port taken) is kept for Preferences to
/// show; the app carries on either way.
pub fn apply(app: &AppHandle, state: &AppState) {
    if let Some(old) = state.mcp.lock().unwrap().take() {
        old.stop();
    }
    let (enabled, port) = {
        let cfg = state.config.lock().unwrap();
        (cfg.mcp_enabled, cfg.mcp_port)
    };
    let mut error = None;
    if enabled {
        let backend = Arc::new(AppBackend { app: app.clone() });
        match crate::mcp::server::start(port, state.mcp_token.clone(), backend) {
            Ok(server) => *state.mcp.lock().unwrap() = Some(server),
            Err(e) => error = Some(e),
        }
    }
    *state.mcp_error.lock().unwrap() = error;
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_to_must_be_an_existing_absolute_folder() {
        let dir = std::env::temp_dir().join(format!("muchai-copyto-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(check_copy_to(dir.to_str().unwrap()), Ok(dir.clone()));
        let e = check_copy_to("relative/out").unwrap_err();
        assert!(e.contains("absolute"), "{e}");
        let e = check_copy_to(dir.join("nope").to_str().unwrap()).unwrap_err();
        assert!(e.contains("does not exist"), "{e}");
        let file = dir.join("f.txt");
        std::fs::write(&file, "x").unwrap();
        let e = check_copy_to(file.to_str().unwrap()).unwrap_err();
        assert!(e.contains("not a folder"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_switching_or_a_new_port_restarts_the_listener() {
        assert!(!needs_restart((true, 27860), (true, 27860)), "a new token is read per request");
        assert!(needs_restart((false, 27860), (true, 27860)));
        assert!(needs_restart((true, 27860), (false, 27860)));
        assert!(needs_restart((true, 27860), (true, 27861)));
        assert!(!needs_restart((false, 27860), (false, 27861)), "nothing to restart while off");
    }

    #[test]
    fn port_bounds() {
        assert!(!valid_port(80));
        assert!(!valid_port(1023));
        assert!(valid_port(1024));
        assert!(valid_port(47860));
        assert!(valid_port(65535));
    }

    #[test]
    fn quant_is_read_from_the_file_name() {
        assert_eq!(quant_from_filename("qwen-image-2.1-Q4_K_M.gguf").as_deref(), Some("Q4_K_M"));
        assert_eq!(quant_from_filename("flux-3-klein-4b-Q4_0.gguf").as_deref(), Some("Q4_0"));
        assert_eq!(quant_from_filename("z_image_turbo-q8_0.gguf").as_deref(), Some("Q8_0"));
        assert_eq!(quant_from_filename("flux1-dev-fp8.safetensors").as_deref(), Some("FP8"));
        assert_eq!(quant_from_filename("model_bf16.safetensors").as_deref(), Some("BF16"));
        assert_eq!(quant_from_filename("sd_xl_base_1.0.safetensors"), None);
    }

    #[test]
    fn fit_verdict_in_words() {
        use crate::fit::FitVerdict::*;
        assert_eq!(fit_words(Fits), "fits in VRAM");
        assert_eq!(fit_words(WontFit), "estimated too big for VRAM (often runs anyway, offloaded to RAM)");
        assert_eq!(fit_words(Unknown), "unknown");
    }
}
