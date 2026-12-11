//! The five tools an agent sees, and how their arguments become a run.

use crate::mcp::backend::{Backend, LoraEntry, ModelInfo, PictureInfo};
use crate::types::{GenerationRequest, LoraSelection, OutputFormat, Sampler};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Pictures one run may take, as in the composer.
pub const MAX_PICTURES: usize = 3;
/// Images one agent call may make.
pub const MAX_BATCH: u32 = 4;

/// The tool definitions, as `tools/list` returns them. The descriptions are
/// the agent's only documentation, so they carry what it needs to choose well.
pub fn tool_list() -> Value {
    json!([
        {
            "name": "muchai_status",
            "description": "MuchAI's state: the image engine's version, the GPU it runs on, VRAM total/used, whether an image is being made right now (and whether by the user in the app or by an agent), the gallery folder, and the sampler names muchai_generate accepts. Call it first if a generate comes back busy.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "muchai_list_models",
            "description": "The image models installed in MuchAI, with id, family, quantization, whether the model can edit pictures (edits_images), its recommended settings (steps, cfg, sampler, width, height), whether it uses a negative prompt (false when the recommended CFG is 1), and a VRAM estimate with a fit verdict. The estimate is conservative: MuchAI offloads to system RAM, and models marked too big often run fine. Choose by speed and quality, not by the verdict. Smaller step counts are faster; 'turbo'/'klein' models need only a few steps.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "muchai_list_loras",
            "description": "The LoRAs (style or subject add-ons) in MuchAI. Pass a LoRA's `name` to muchai_generate. Put its trigger_words in the prompt or it may have little effect. A LoRA works only with models of its family; give model_id to list just the ones that fit that model.",
            "inputSchema": {
                "type": "object",
                "properties": {"model_id": {"type": "string", "description": "Only LoRAs that fit this model."}},
                "additionalProperties": false
            }
        },
        {
            "name": "muchai_generate",
            "description": "Make images with a local model, or edit pictures. Blocks until done (seconds to minutes; progress is reported) and returns the saved file paths. Images are always saved to MuchAI's gallery; give copy_to (an existing absolute folder, e.g. the project's assets folder) to also copy them there. Settings you leave out come from the model's recommended settings. To edit, give pictures (absolute paths, up to 3, PNG/JPEG/WebP) with a model whose edits_images is true: Picture 1 is the picture being edited and sets the output size unless width/height are given; refer to the others in the prompt as 'Picture 2', 'Picture 3' (e.g. 'add the car from Picture 2 to Picture 1'). One image is made at a time across MuchAI; if it is busy, try again later.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "model_id": {"type": "string", "description": "An id from muchai_list_models."},
                    "prompt": {"type": "string"},
                    "negative_prompt": {"type": "string", "description": "Ignored when cfg is 1."},
                    "width": {"type": "integer", "minimum": 64, "maximum": 2048, "multipleOf": 16},
                    "height": {"type": "integer", "minimum": 64, "maximum": 2048, "multipleOf": 16},
                    "steps": {"type": "integer", "minimum": 1, "maximum": 150},
                    "cfg": {"type": "number", "minimum": 1, "maximum": 30},
                    "sampler": {"type": "string", "description": "A name from muchai_status."},
                    "seed": {"type": "integer", "description": "-1 = random."},
                    "batch": {"type": "integer", "minimum": 1, "maximum": MAX_BATCH, "description": "Images to make, each with the next seed."},
                    "loras": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "description": "A name from muchai_list_loras."},
                                "strength": {"type": "number", "minimum": 0, "maximum": 2, "description": "Default 1."}
                            },
                            "required": ["name"]
                        }
                    },
                    "pictures": {"type": "array", "items": {"type": "string"}, "maxItems": MAX_PICTURES, "description": "Absolute paths of pictures to edit; Picture 1 is the base."},
                    "format": {"type": "string", "enum": ["png", "jpg"]},
                    "copy_to": {"type": "string", "description": "An existing absolute folder to copy the images into."}
                },
                "required": ["model_id", "prompt"],
                "additionalProperties": false
            }
        },
        {
            "name": "muchai_cancel",
            "description": "Stop the image an agent is making. It cannot stop an image the user started in the app.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        }
    ])
}

fn int(args: &Value, key: &str, lo: i64, hi: i64) -> Result<Option<i64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_i64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(Some(n)),
            _ => Err(format!("{key} must be a whole number from {lo} to {hi}.")),
        },
    }
}

fn size(args: &Value, key: &str) -> Result<Option<u32>, String> {
    let v = int(args, key, 64, 2048)
        .map_err(|_| format!("{key} must be from 64 to 2048 and a multiple of 16."))?;
    match v {
        Some(n) if n % 16 != 0 => Err(format!("{key} must be from 64 to 2048 and a multiple of 16.")),
        other => Ok(other.map(|n| n as u32)),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{key} must be a string.")),
    }
}

fn absolute(p: &str, what: &str) -> Result<(), String> {
    if Path::new(p).is_absolute() {
        Ok(())
    } else {
        Err(format!("{what} must be an absolute path; got \"{p}\"."))
    }
}

/// Does a LoRA of `lora_family` fit `model`? Unknown families on either side
/// are let through, as the composer does: the family is a guess.
fn lora_fits(lora_family: &str, model: &ModelInfo) -> bool {
    lora_family.is_empty()
        || model.pool_family.is_empty()
        || model.pool_family == "custom"
        || lora_family == model.pool_family
        || lora_family == model.family
}

fn names_or_none(names: Vec<&str>) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

/// Turn `muchai_generate` arguments into a request, checking everything an
/// agent can get wrong before anything runs. Returns the request and the
/// `copy_to` folder.
pub fn build_request(
    args: &Value,
    models: &[ModelInfo],
    loras: &[LoraEntry],
    inspect: &dyn Fn(&str) -> Result<PictureInfo, String>,
) -> Result<(GenerationRequest, Option<PathBuf>), String> {
    if !args.is_object() {
        return Err("Arguments must be an object.".into());
    }
    let model_id = text(args, "model_id")?.ok_or("model_id is required.")?;
    let model = models.iter().find(|m| m.id == model_id).ok_or_else(|| {
        format!(
            "Unknown model_id \"{model_id}\". Installed models: {}.",
            names_or_none(models.iter().map(|m| m.id.as_str()).collect())
        )
    })?;
    let prompt = text(args, "prompt")?.filter(|p| !p.trim().is_empty()).ok_or("prompt is required.")?;
    let rec = model.recommended;

    let mut req = GenerationRequest {
        prompt: prompt.to_string(),
        negative_prompt: text(args, "negative_prompt")?.unwrap_or("").to_string(),
        steps: rec.steps,
        cfg_scale: rec.cfg_scale,
        sampler: rec.sampler,
        width: rec.width,
        height: rec.height,
        model_id: Some(model.id.clone()),
        ..GenerationRequest::default()
    };

    // Pictures: Picture 1 is the base and sets the size unless one is given.
    let pictures: Vec<String> = match args.get("pictures") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|p| p.as_str().map(str::to_string).ok_or("pictures must be a list of paths."))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("pictures must be a list of paths.".into()),
    };
    if !pictures.is_empty() {
        if !model.edits_images {
            return Err(format!(
                "Model \"{}\" cannot edit pictures. Models that can: {}.",
                model.id,
                names_or_none(models.iter().filter(|m| m.edits_images).map(|m| m.id.as_str()).collect())
            ));
        }
        if pictures.len() > MAX_PICTURES {
            return Err(format!("Up to {MAX_PICTURES} pictures; got {}.", pictures.len()));
        }
        let mut first = None;
        for (i, p) in pictures.iter().enumerate() {
            absolute(p, &format!("Picture {}", i + 1))?;
            let info = inspect(p).map_err(|e| format!("Picture {} ({p}): {e}", i + 1))?;
            first.get_or_insert(info);
        }
        if let Some(base) = first {
            req.width = base.suggested_width;
            req.height = base.suggested_height;
        }
        req.ref_images = pictures;
    }

    if let Some(w) = size(args, "width")? {
        req.width = w;
    }
    if let Some(h) = size(args, "height")? {
        req.height = h;
    }
    if let Some(s) = int(args, "steps", 1, 150)? {
        req.steps = s as u32;
    }
    if let Some(v) = args.get("cfg").filter(|v| !v.is_null()) {
        match v.as_f64() {
            Some(c) if (1.0..=30.0).contains(&c) => req.cfg_scale = c as f32,
            _ => return Err("cfg must be a number from 1 to 30.".into()),
        }
    }
    if let Some(s) = text(args, "sampler")? {
        req.sampler = serde_json::from_value::<Sampler>(json!(s))
            .map_err(|_| format!("Unknown sampler \"{s}\". muchai_status lists the names."))?;
    }
    if let Some(s) = int(args, "seed", -1, i64::MAX)? {
        req.seed = s;
    }
    if let Some(b) = int(args, "batch", 1, MAX_BATCH as i64)? {
        req.batch_count = b as u32;
    }
    if let Some(f) = text(args, "format")? {
        req.output_format = match f {
            "png" => OutputFormat::Png,
            "jpg" | "jpeg" => OutputFormat::Jpeg,
            other => return Err(format!("format must be \"png\" or \"jpg\"; got \"{other}\".")),
        };
    }

    // LoRAs: known names, of a family that fits the model.
    if let Some(list) = args.get("loras").filter(|v| !v.is_null()) {
        let list = list.as_array().ok_or("loras must be a list of {name, strength}.")?;
        let fitting = || names_or_none(loras.iter().filter(|l| lora_fits(&l.family, model)).map(|l| l.name.as_str()).collect());
        for item in list {
            let name = item.get("name").and_then(Value::as_str).ok_or("Each LoRA needs a name.")?;
            let lora = loras.iter().find(|l| l.name == name).ok_or_else(|| {
                format!("Unknown LoRA \"{name}\". LoRAs that fit this model: {}.", fitting())
            })?;
            if !lora_fits(&lora.family, model) {
                return Err(format!(
                    "LoRA \"{name}\" is for {} models, but \"{}\" is a {} model. LoRAs that fit it: {}.",
                    lora.family, model.id, model.family, fitting()
                ));
            }
            let weight = match item.get("strength").filter(|v| !v.is_null()) {
                None => 1.0,
                Some(v) => match v.as_f64() {
                    Some(s) if (0.0..=2.0).contains(&s) => s as f32,
                    _ => return Err(format!("strength of LoRA \"{name}\" must be from 0 to 2.")),
                },
            };
            req.loras.push(LoraSelection { name: name.to_string(), weight });
        }
    }

    let copy_to = match text(args, "copy_to")? {
        Some(p) => {
            absolute(p, "copy_to")?;
            Some(PathBuf::from(p))
        }
        None => None,
    };
    Ok((req, copy_to))
}

/// What a tool call produced: a sentence or JSON text for the agent to read,
/// the same data as structured content, and whether it is an error.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub text: String,
    pub structured: Option<Value>,
    pub is_error: bool,
}

impl ToolResult {
    fn ok(v: Value) -> Self {
        Self { text: serde_json::to_string_pretty(&v).unwrap_or_default(), structured: Some(v), is_error: false }
    }
    fn err(msg: impl Into<String>) -> Self {
        Self { text: msg.into(), structured: None, is_error: true }
    }
}

/// Is `name` one of the tools? Unknown names are a protocol error, not a
/// tool error.
pub fn is_tool(name: &str) -> bool {
    tool_list().as_array().unwrap().iter().any(|t| t["name"] == name)
}

pub fn call_tool(
    b: &dyn Backend,
    name: &str,
    args: &Value,
    progress: &(dyn Fn(u32, u32) + Sync),
) -> ToolResult {
    match name {
        "muchai_status" => {
            let s = b.status();
            let mut v = serde_json::to_value(&s).unwrap_or(Value::Null);
            // Plain words for who holds the slot.
            v["running"] = match s.running {
                None => Value::Null,
                Some(crate::types::RunOrigin::User) => json!("user (started in the app)"),
                Some(crate::types::RunOrigin::Agent) => json!("agent"),
            };
            ToolResult::ok(v)
        }
        "muchai_list_models" => {
            let models: Vec<Value> = b
                .models()
                .into_iter()
                .map(|m| {
                    let mut v = serde_json::to_value(&m).unwrap_or(Value::Null);
                    v["negative_prompt_used"] = json!(m.recommended.cfg_scale > 1.0);
                    v
                })
                .collect();
            ToolResult::ok(json!({ "models": models }))
        }
        "muchai_list_loras" => {
            let all = b.loras();
            let list: Vec<LoraEntry> = match text(args, "model_id") {
                Err(e) => return ToolResult::err(e),
                Ok(None) => all,
                Ok(Some(id)) => {
                    let models = b.models();
                    let Some(model) = models.iter().find(|m| m.id == id) else {
                        return ToolResult::err(format!(
                            "Unknown model_id \"{id}\". Installed models: {}.",
                            names_or_none(models.iter().map(|m| m.id.as_str()).collect())
                        ));
                    };
                    all.into_iter().filter(|l| lora_fits(&l.family, model)).collect()
                }
            };
            ToolResult::ok(json!({ "loras": list }))
        }
        "muchai_generate" => {
            let built = build_request(args, &b.models(), &b.loras(), &|p| b.inspect_picture(p));
            let (req, copy_to) = match built {
                Ok(r) => r,
                Err(e) => return ToolResult::err(e),
            };
            let model = req.model_id.clone().unwrap_or_default();
            match b.generate(req, copy_to, progress) {
                Err(e) => ToolResult::err(e),
                Ok(out) if out.items.is_empty() => ToolResult::err("The run was cancelled; no image was made."),
                Ok(out) => {
                    let images: Vec<Value> = out
                        .items
                        .iter()
                        .enumerate()
                        .map(|(i, it)| {
                            let mut v = json!({
                                "path": it.image_path,
                                "seed": it.request.seed,
                                "width": it.request.width,
                                "height": it.request.height,
                            });
                            if let Some(Some(c)) = out.copies.get(i) {
                                v["copy"] = json!(c);
                            }
                            v
                        })
                        .collect();
                    ToolResult::ok(json!({
                        "images": images,
                        "model": model,
                        "seconds": (out.seconds * 10.0).round() / 10.0,
                        "notices": out.notices,
                    }))
                }
            }
        }
        "muchai_cancel" => match b.cancel() {
            Ok(()) => ToolResult::ok(json!({ "cancelled": true })),
            Err(e) => ToolResult::err(e),
        },
        other => ToolResult::err(format!("Unknown tool \"{other}\".")),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::backend::mock::{self, MockBackend};
    use serde_json::json;

    fn build(args: Value) -> Result<(GenerationRequest, Option<PathBuf>), String> {
        let b = MockBackend::default();
        build_request(&args, &mock::models(), &mock::loras(), &|p| b.inspect_picture(p))
    }

    const QWEN: &str = "qwen-image-2.1-q4km";

    #[test]
    fn defaults_come_from_the_model() {
        let (r, copy) = build(json!({"model_id": QWEN, "prompt": "a cat"})).unwrap();
        assert_eq!((r.steps, r.cfg_scale, r.width, r.height), (20, 4.0, 1024, 1024));
        assert_eq!((r.seed, r.batch_count), (-1, 1));
        assert_eq!(r.model_id.as_deref(), Some(QWEN));
        assert_eq!(r.prompt, "a cat");
        assert!(copy.is_none());
    }

    #[test]
    fn given_values_override_defaults() {
        let (r, copy) = build(json!({
            "model_id": QWEN, "prompt": "a cat", "negative_prompt": "blur",
            "steps": 8, "cfg": 2.5, "sampler": "euler_a", "seed": 7, "batch": 2,
            "format": "jpg", "loras": [{"name": "qwen-style", "strength": 0.6}],
            "copy_to": "/tmp/out"
        }))
        .unwrap();
        assert_eq!((r.steps, r.cfg_scale, r.seed, r.batch_count), (8, 2.5, 7, 2));
        assert_eq!(r.negative_prompt, "blur");
        assert_eq!(r.sampler, crate::types::Sampler::EulerA);
        assert_eq!(r.output_format, crate::types::OutputFormat::Jpeg);
        assert_eq!(r.loras, vec![crate::types::LoraSelection { name: "qwen-style".into(), weight: 0.6 }]);
        assert_eq!(copy, Some(PathBuf::from("/tmp/out")));
    }

    #[test]
    fn picture_one_sets_the_size() {
        let (r, _) = build(json!({"model_id": QWEN, "prompt": "x", "pictures": ["/p/a.png"]})).unwrap();
        assert_eq!((r.width, r.height), (1216, 864));
        assert_eq!(r.ref_images, vec!["/p/a.png".to_string()]);
    }

    #[test]
    fn explicit_size_beats_picture() {
        let (r, _) = build(json!({"model_id": QWEN, "prompt": "x", "pictures": ["/p/a.png"],
            "width": 512, "height": 768}))
        .unwrap();
        assert_eq!((r.width, r.height), (512, 768));
    }

    #[test]
    fn unknown_model_lists_valid_ids() {
        let e = build(json!({"model_id": "nope", "prompt": "x"})).unwrap_err();
        assert!(e.contains("nope") && e.contains(QWEN) && e.contains("flux3-klein-q4"), "{e}");
    }

    #[test]
    fn missing_prompt_is_refused() {
        let e = build(json!({"model_id": QWEN})).unwrap_err();
        assert!(e.contains("prompt"), "{e}");
    }

    #[test]
    fn wrong_family_lora_is_refused() {
        let e = build(json!({"model_id": QWEN, "prompt": "x",
            "loras": [{"name": "flux-pixel", "strength": 1.0}]}))
        .unwrap_err();
        assert!(e.contains("flux-pixel") && e.contains("qwen-image-2.1"), "{e}");
        assert!(e.contains("qwen-style"), "the error lists the LoRAs that do fit: {e}");
    }

    #[test]
    fn unknown_lora_is_refused() {
        let e = build(json!({"model_id": QWEN, "prompt": "x", "loras": [{"name": "zzz"}]})).unwrap_err();
        assert!(e.contains("zzz") && e.contains("qwen-style"), "{e}");
    }

    #[test]
    fn lora_of_unknown_family_is_allowed() {
        let mut loras = mock::loras();
        loras[1].family = String::new();
        let b = MockBackend::default();
        let args = json!({"model_id": QWEN, "prompt": "x", "loras": [{"name": "flux-pixel"}]});
        let (r, _) = build_request(&args, &mock::models(), &loras, &|p| b.inspect_picture(p)).unwrap();
        assert_eq!(r.loras[0].weight, 1.0, "strength defaults to 1");
    }

    #[test]
    fn pictures_to_a_model_that_cannot_edit_are_refused() {
        let e = build(json!({"model_id": "flux3-klein-q4", "prompt": "x", "pictures": ["/p/a.png"]})).unwrap_err();
        assert!(e.contains("cannot edit") && e.contains(QWEN), "{e}");
    }

    #[test]
    fn more_than_three_pictures_are_refused() {
        let e = build(json!({"model_id": QWEN, "prompt": "x",
            "pictures": ["/p/a.png", "/p/b.png", "/p/c.png", "/p/d.png"]}))
        .unwrap_err();
        assert!(e.contains("3"), "{e}");
    }

    #[test]
    fn relative_picture_path_is_refused() {
        let e = build(json!({"model_id": QWEN, "prompt": "x", "pictures": ["p/a.png"]})).unwrap_err();
        assert!(e.contains("absolute"), "{e}");
        let e = build(json!({"model_id": QWEN, "prompt": "x", "copy_to": "out"})).unwrap_err();
        assert!(e.contains("absolute"), "{e}");
    }

    #[test]
    fn missing_picture_error_names_picture_number() {
        let e = build(json!({"model_id": QWEN, "prompt": "x", "pictures": ["/p/a.png", "/p/missing.png"]})).unwrap_err();
        assert!(e.contains("Picture 2"), "{e}");
    }

    #[test]
    fn out_of_range_values_are_refused() {
        for bad in [
            json!({"width": 50}),
            json!({"width": 1000}),
            json!({"height": 4096}),
            json!({"steps": 0}),
            json!({"steps": 151}),
            json!({"batch": 5}),
            json!({"batch": 0}),
            json!({"cfg": 31}),
            json!({"cfg": 0.5}),
            json!({"sampler": "warp"}),
            json!({"format": "gif"}),
            json!({"steps": "many"}),
        ] {
            let mut args = json!({"model_id": QWEN, "prompt": "x"});
            args.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
            assert!(build(args.clone()).is_err(), "{args} must be refused");
        }
    }

    #[test]
    fn list_loras_filters_by_model_family() {
        let b = MockBackend::default();
        let r = call_tool(&b, "muchai_list_loras", &json!({"model_id": QWEN}), &|_, _| {});
        assert!(!r.is_error, "{}", r.text);
        let names: Vec<_> = r.structured.as_ref().unwrap()["loras"].as_array().unwrap().iter()
            .map(|l| l["name"].as_str().unwrap().to_string()).collect();
        assert_eq!(names, vec!["qwen-style"]);
        let all = call_tool(&b, "muchai_list_loras", &json!({}), &|_, _| {});
        assert_eq!(all.structured.unwrap()["loras"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn list_models_marks_negative_prompt_use() {
        let b = MockBackend::default();
        let r = call_tool(&b, "muchai_list_models", &json!({}), &|_, _| {});
        let m = &r.structured.unwrap()["models"];
        assert_eq!(m[0]["negative_prompt_used"], true);
        assert_eq!(m[1]["negative_prompt_used"], false, "CFG 1 ignores the negative prompt");
    }

    #[test]
    fn generate_reports_images_and_passes_progress() {
        let b = MockBackend::default();
        let steps = std::sync::Mutex::new(Vec::new());
        let r = call_tool(&b, "muchai_generate",
            &json!({"model_id": QWEN, "prompt": "x", "copy_to": "/tmp/out"}),
            &|s, t| steps.lock().unwrap().push((s, t)));
        assert!(!r.is_error, "{}", r.text);
        let s = r.structured.unwrap();
        assert_eq!(s["images"][0]["path"], "/g/1-x.png");
        assert_eq!(s["images"][0]["copy"], "/tmp/out/1-x.png");
        assert_eq!(s["images"][0]["seed"], 42);
        assert_eq!(*steps.lock().unwrap(), vec![(1, 2), (2, 2)]);
    }

    #[test]
    fn backend_errors_become_tool_errors() {
        let b = MockBackend::default();
        b.busy.store(true, std::sync::atomic::Ordering::Release);
        let r = call_tool(&b, "muchai_generate", &json!({"model_id": QWEN, "prompt": "x"}), &|_, _| {});
        assert!(r.is_error && r.text.contains("busy"), "{}", r.text);
    }

    #[test]
    fn tools_list_has_five_prefixed_tools() {
        let list = tool_list();
        let names: Vec<_> = list.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["muchai_status", "muchai_list_models", "muchai_list_loras", "muchai_generate", "muchai_cancel"]);
        for t in list.as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object");
            assert!(t["description"].as_str().unwrap().len() > 20);
        }
    }
}
