//! What the agent endpoint needs from the app, as a trait, so the protocol,
//! the tools and the HTTP server can be tested without a running app.

use crate::types::{GalleryItem, GenDefaults, GenerationRequest, RunOrigin};
use serde::Serialize;
use std::path::PathBuf;

/// One installed, usable model (not broken, nothing missing).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub family: String,
    /// The family LoRAs are matched against (Krea 2 shares Flux.3's pool).
    pub pool_family: String,
    pub quant: Option<String>,
    pub edits_images: bool,
    pub recommended: GenDefaults,
    /// MuchAI's VRAM estimate in MB, if it has one.
    pub estimate_mb: Option<u64>,
    /// MuchAI's verdict on that estimate, in words.
    pub fit: String,
}

/// One LoRA in the user's pool.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LoraEntry {
    /// The id to pass to `muchai_generate`.
    pub name: String,
    pub display_name: String,
    /// Empty when MuchAI could not tell.
    pub family: String,
    pub base_model: String,
    pub trigger_words: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub engine: Option<String>,
    pub device: Option<String>,
    pub vram_total_mb: Option<u64>,
    pub vram_used_mb: Option<u64>,
    pub running: Option<RunOrigin>,
    pub gallery_dir: String,
    /// Sampler names as `muchai_generate` accepts them.
    pub samplers: Vec<String>,
}

/// A picture an agent wants to edit, as the composer sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct PictureInfo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    /// The output size MuchAI would pick to match this picture.
    pub suggested_width: u32,
    pub suggested_height: u32,
}

/// A finished agent run.
#[derive(Debug, Clone, PartialEq)]
pub struct GenOutcome {
    pub items: Vec<GalleryItem>,
    /// Where each image was copied (`copy_to`), in the order of `items`;
    /// `None` when there was no `copy_to` or that copy failed (see notices).
    pub copies: Vec<Option<String>>,
    pub notices: Vec<String>,
    pub seconds: f64,
}

pub trait Backend: Send + Sync {
    fn status(&self) -> Status;
    fn models(&self) -> Vec<ModelInfo>;
    fn loras(&self) -> Vec<LoraEntry>;
    fn inspect_picture(&self, path: &str) -> Result<PictureInfo, String>;
    /// Run one generation as an agent. Blocks until it ends. `progress` gets
    /// (step, total).
    fn generate(
        &self,
        req: GenerationRequest,
        copy_to: Option<PathBuf>,
        progress: &(dyn Fn(u32, u32) + Sync),
    ) -> Result<GenOutcome, String>;
    /// Cancel the current run if an agent started it.
    fn cancel(&self) -> Result<(), String>;
}

#[cfg(test)]
pub mod mock {
    use super::*;
    use crate::types::Sampler;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::Receiver;
    use std::sync::Mutex;

    /// Two models (one that edits), two LoRAs, one readable picture. With a
    /// `gate`, `generate` waits for a message before finishing, so a test can
    /// hold the run open.
    #[derive(Default)]
    pub struct MockBackend {
        pub busy: AtomicBool,
        pub cancels: AtomicUsize,
        pub generated: Mutex<Vec<GenerationRequest>>,
        pub gate: Mutex<Option<Receiver<()>>>,
        /// Set once `generate` has started (and is waiting on the gate).
        pub started: AtomicBool,
    }

    pub fn models() -> Vec<ModelInfo> {
        vec![
            ModelInfo {
                id: "qwen-image-2.1-q4km".into(),
                name: "Qwen-Image 2.1 Q4_K_M".into(),
                family: "qwen-image-2.1".into(),
                pool_family: "qwen-image-2.1".into(),
                quant: Some("Q4_K_M".into()),
                edits_images: true,
                recommended: GenDefaults {
                    steps: 20,
                    cfg_scale: 4.0,
                    sampler: Sampler::Euler,
                    width: 1024,
                    height: 1024,
                },
                estimate_mb: Some(17_000),
                fit: "too big".into(),
            },
            ModelInfo {
                id: "flux3-klein-q4".into(),
                name: "Flux.3 klein Q4".into(),
                family: "flux3".into(),
                pool_family: "flux3".into(),
                quant: Some("Q4_0".into()),
                edits_images: false,
                recommended: GenDefaults {
                    steps: 4,
                    cfg_scale: 1.0,
                    sampler: Sampler::Euler,
                    width: 1024,
                    height: 1024,
                },
                estimate_mb: Some(6_000),
                fit: "fits".into(),
            },
        ]
    }

    pub fn loras() -> Vec<LoraEntry> {
        vec![
            LoraEntry {
                name: "qwen-style".into(),
                display_name: "Qwen style".into(),
                family: "qwen-image-2.1".into(),
                base_model: "Qwen Image 2.1".into(),
                trigger_words: vec!["qstyle".into()],
            },
            LoraEntry {
                name: "flux-pixel".into(),
                display_name: "Flux pixel art".into(),
                family: "flux3".into(),
                base_model: "Flux.3".into(),
                trigger_words: vec![],
            },
        ]
    }

    impl Backend for MockBackend {
        fn status(&self) -> Status {
            Status {
                engine: Some("master-1204-682da3a".into()),
                device: Some("RTX 3060".into()),
                vram_total_mb: Some(12_288),
                vram_used_mb: Some(500),
                running: self.busy.load(Ordering::Acquire).then_some(RunOrigin::Agent),
                gallery_dir: "/g".into(),
                samplers: vec!["euler".into(), "euler_a".into()],
            }
        }
        fn models(&self) -> Vec<ModelInfo> {
            models()
        }
        fn loras(&self) -> Vec<LoraEntry> {
            loras()
        }
        fn inspect_picture(&self, path: &str) -> Result<PictureInfo, String> {
            match path {
                "/p/a.png" | "/p/b.png" | "/p/c.png" | "/p/d.png" => Ok(PictureInfo {
                    path: path.into(),
                    width: 1200,
                    height: 853,
                    suggested_width: 1216,
                    suggested_height: 864,
                }),
                _ => Err(format!("{path} does not exist.")),
            }
        }
        fn generate(
            &self,
            req: GenerationRequest,
            copy_to: Option<PathBuf>,
            progress: &(dyn Fn(u32, u32) + Sync),
        ) -> Result<GenOutcome, String> {
            if self
                .busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err("MuchAI is busy: another agent request is creating an image. Try again when it finishes.".into());
            }
            self.started.store(true, Ordering::Release);
            self.generated.lock().unwrap().push(req.clone());
            progress(1, 2);
            let gate = self.gate.lock().unwrap().take();
            if let Some(rx) = gate {
                let _ = rx.recv();
            }
            progress(2, 2);
            self.busy.store(false, Ordering::Release);
            let item = GalleryItem {
                id: "1-x".into(),
                image_path: "/g/1-x.png".into(),
                request: GenerationRequest { seed: 42, ..req },
                created_at_unix: 1,
                batch_id: "1-x".into(),
                batch_index: 0,
                batch_size: 1,
                origin: RunOrigin::Agent,
            };
            let copies = copy_to
                .map(|d| vec![Some(d.join("1-x.png").to_string_lossy().into_owned())])
                .unwrap_or_default();
            Ok(GenOutcome { items: vec![item], copies, notices: vec![], seconds: 1.5 })
        }
        fn cancel(&self) -> Result<(), String> {
            self.cancels.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
    }
}
