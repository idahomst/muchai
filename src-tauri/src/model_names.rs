//! Readable model folder names.
//!
//! A model's folder name is its id. Catalog installs already use the catalog
//! id (`flux3-klein-q4/`); models added by URL or from a local file used to get
//! `model-<uuid>/`, unreadable in a file manager. They are now named after the
//! model, and `migrate_uuid_folders` renames the old ones once at startup.

use std::path::Path;

/// Folder names under the models directory that are not models.
const RESERVED: [&str; 2] = ["shared", "loras"];
const MAX_LEN: usize = 64;

/// A folder name for a model called `name`: lowercase ASCII letters, digits and
/// dots, everything else a single dash; never empty, never a reserved folder.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trim = |s: &str| s.trim_matches(|c| c == '-' || c == '.').to_string();
    let mut out = trim(&out);
    if out.len() > MAX_LEN {
        out = trim(&out[..MAX_LEN]);
    }
    if out.is_empty() {
        return "model".to_string();
    }
    if RESERVED.contains(&out.as_str()) {
        out.push_str("-model");
    }
    out
}

/// `base`, or `base-2`, `base-3`, … — the first that is not yet a folder (or
/// file) under `models_dir`.
pub fn unique_dir_name(models_dir: &Path, base: &str) -> String {
    if !models_dir.join(base).exists() {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| !models_dir.join(c).exists())
        .expect("an unbounded counter always finds a free name")
}

/// The folder (and id) for a model being added: named after `name`, or after
/// `filename` without its extension when no name was given; made unique.
pub fn new_model_folder(models_dir: &Path, name: &str, filename: &str) -> String {
    let base = if name.trim().is_empty() {
        Path::new(filename).file_stem().and_then(|s| s.to_str()).unwrap_or(filename)
    } else {
        name
    };
    unique_dir_name(models_dir, &slugify(base))
}

/// `model-<uuid>`: the folder names the app used to generate.
fn is_uuid_folder(name: &str) -> bool {
    name.strip_prefix("model-")
        .map(|rest| rest.len() == 36 && uuid::Uuid::parse_str(rest).is_ok())
        .unwrap_or(false)
}

/// Rename every `model-<uuid>` folder to a readable one, once. Returns the
/// `(old_id, new_id)` pairs that moved.
///
/// Per folder: the manifest's `id` is rewritten first, then the folder renamed
/// (the manifest is restored if the rename fails). Then every gallery sidecar
/// that pointed at a moved folder, by id or by file path, is updated. A folder
/// that fails is logged and left as it was; the others still move. Never
/// panics: this runs at startup.
pub fn migrate_uuid_folders(models_dir: &Path, gallery_dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(models_dir) else { return Vec::new() };
    let mut olds: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .filter(|n| is_uuid_folder(n))
        .collect();
    olds.sort();

    let mut moved = Vec::new();
    for old in olds {
        match migrate_one(models_dir, &old) {
            Ok(Some(new)) => moved.push((old, new)),
            Ok(None) => {}
            Err(e) => eprintln!("model folder migration: leaving {old} as it is: {e}"),
        }
    }
    if !moved.is_empty() {
        rewrite_sidecars(gallery_dir, models_dir, &moved);
    }
    moved
}

/// Make a saved request follow renamed folders: its `model_id`, and the file
/// paths in its `model` (a request run from history has no id, only paths).
/// True when anything changed.
pub fn remap_request(
    req: &mut crate::types::GenerationRequest,
    models_dir: &Path,
    moved: &[(String, String)],
) -> bool {
    let mut changed = remap_id(&mut req.model_id, moved);
    if let Ok(mut v) = serde_json::to_value(&req.model) {
        if remap_value_paths(&mut v, models_dir, moved) {
            if let Ok(m) = serde_json::from_value(v) {
                req.model = m;
                changed = true;
            }
        }
    }
    changed
}

/// `path` re-rooted from a moved folder to its new name, if it lies inside one.
/// Compared by path component, so `model-<uuid>-x/` is not inside `model-<uuid>/`.
fn remap_path(path: &str, models_dir: &Path, moved: &[(String, String)]) -> Option<String> {
    let p = Path::new(path);
    moved.iter().find_map(|(old, new)| {
        let rest = p.strip_prefix(models_dir.join(old)).ok()?;
        Some(models_dir.join(new).join(rest).to_string_lossy().into_owned())
    })
}

/// Apply `remap_path` to every string inside `v`. True when any changed.
fn remap_value_paths(v: &mut serde_json::Value, models_dir: &Path, moved: &[(String, String)]) -> bool {
    use serde_json::Value;
    match v {
        Value::String(s) => match remap_path(s, models_dir, moved) {
            Some(n) => {
                *s = n;
                true
            }
            None => false,
        },
        Value::Array(a) => a.iter_mut().fold(false, |c, x| remap_value_paths(x, models_dir, moved) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| remap_value_paths(x, models_dir, moved) | c),
        _ => false,
    }
}

/// Point a saved model id at its folder's new name. True when it changed.
pub fn remap_id(id: &mut Option<String>, moved: &[(String, String)]) -> bool {
    let Some(cur) = id.as_deref() else { return false };
    match moved.iter().find(|(old, _)| old == cur) {
        Some((_, new)) => {
            *id = Some(new.clone());
            true
        }
        None => false,
    }
}

fn migrate_one(models_dir: &Path, old: &str) -> Result<Option<String>, String> {
    let old_dir = models_dir.join(old);
    if !old_dir.join(crate::manifest::MANIFEST_FILENAME).is_file() {
        return Ok(None);
    }
    let mut man = crate::manifest::load_from(&old_dir)?;
    let original = man.clone();
    let new = unique_dir_name(models_dir, &slugify(&man.name));
    man.id = new.clone();
    crate::manifest::save_to(&old_dir, &man).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&old_dir, models_dir.join(&new)) {
        let _ = crate::manifest::save_to(&old_dir, &original);
        return Err(e.to_string());
    }
    Ok(Some(new))
}

/// Point every top-level `*.json` sidecar at the moved folders: a
/// `request.model_id` naming one, and file paths in `request.model` inside one.
/// Edited as untyped JSON so fields this build does not know survive; sidecars
/// that need no change are not rewritten at all.
fn rewrite_sidecars(gallery_dir: &Path, models_dir: &Path, moved: &[(String, String)]) {
    let Ok(entries) = std::fs::read_dir(gallery_dir) else { return };
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        let mut changed = false;
        let old_id = v["request"]["model_id"].as_str().map(str::to_string);
        if let Some((_, new)) = moved.iter().find(|(old, _)| Some(old) == old_id.as_ref()) {
            v["request"]["model_id"] = serde_json::Value::String(new.clone());
            changed = true;
        }
        if let Some(model) = v.get_mut("request").and_then(|r| r.get_mut("model")) {
            changed |= remap_value_paths(model, models_dir, moved);
        }
        if !changed {
            continue;
        }
        let written = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
            .and_then(|s| std::fs::write(&path, s).map_err(|e| e.to_string()));
        if let Err(e) = written {
            eprintln!("model folder migration: could not update {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest;

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("muchai-names-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const UUID_A: &str = "model-b852e22c-b9f8-4f77-a83c-98482a7c8eec";
    const UUID_B: &str = "model-0f6c8a10-1111-4222-8333-944455556666";

    fn write_model(models: &Path, folder: &str, name: &str) {
        let dir = models.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let json = format!(
            r#"{{"schema_version":1,"id":"{folder}","name":"{name}","family":"z-image",
               "source":{{"kind":"url","url":"https://h/x.gguf"}},
               "components":{{"diffusion_model":"x.gguf"}},"flags":{{}}}}"#
        );
        std::fs::write(dir.join("model.json"), json).unwrap();
    }

    fn write_sidecar(gallery: &Path, stem: &str, model_id: &str) -> std::path::PathBuf {
        let p = gallery.join(format!("{stem}.json"));
        let json = format!(
            "{{\n  \"id\": \"{stem}\",\n  \"image_path\": \"/g/{stem}.png\",\n  \"request\": {{\"model_id\": \"{model_id}\", \"prompt\": \"fox\"}},\n  \"created_at_unix\": 1,\n  \"extra_future_field\": 7\n}}"
        );
        std::fs::write(&p, json).unwrap();
        p
    }

    #[test]
    fn slugify_makes_readable_folder_names() {
        assert_eq!(slugify("Z-Image-Turbo-Q8_0"), "z-image-turbo-q8-0");
        assert_eq!(slugify("Qwen Image 2.1 (Q4)"), "qwen-image-2.1-q4");
        assert_eq!(slugify("  --Ünïcode__ name--  "), "n-code-name");
        assert_eq!(slugify("???"), "model");
        assert_eq!(slugify(""), "model");
        assert_eq!(slugify("shared"), "shared-model");
        assert_eq!(slugify("LoRAs"), "loras-model");
        assert_eq!(slugify(".."), "model", "a dot-only name must not become a path component");
        assert_eq!(slugify(&"a".repeat(100)).len(), 64);
    }

    #[test]
    fn a_new_model_folder_comes_from_its_name_or_else_its_file() {
        let models = tmp("new-folder");
        assert_eq!(new_model_folder(&models, "My Fox", "fox-Q8_0.gguf"), "my-fox");
        assert_eq!(new_model_folder(&models, "  ", "z-image-turbo-Q8_0.gguf"), "z-image-turbo-q8-0");
        std::fs::create_dir_all(models.join("my-fox")).unwrap();
        assert_eq!(new_model_folder(&models, "My Fox", "fox.gguf"), "my-fox-2");
        let _ = std::fs::remove_dir_all(&models);
    }

    #[test]
    fn unique_dir_name_adds_a_counter_when_taken() {
        let models = tmp("unique");
        assert_eq!(unique_dir_name(&models, "x"), "x");
        std::fs::create_dir_all(models.join("x")).unwrap();
        assert_eq!(unique_dir_name(&models, "x"), "x-2");
        std::fs::create_dir_all(models.join("x-2")).unwrap();
        assert_eq!(unique_dir_name(&models, "x"), "x-3");
        let _ = std::fs::remove_dir_all(&models);
    }

    #[test]
    fn migration_renames_folder_and_rewrites_manifest_id() {
        let (models, gallery) = (tmp("mig-m"), tmp("mig-g"));
        write_model(&models, UUID_A, "Z-Image-Turbo-Q8_0");
        std::fs::write(models.join(UUID_A).join("x.gguf"), b"weights").unwrap();

        let moved = migrate_uuid_folders(&models, &gallery);

        assert_eq!(moved, vec![(UUID_A.to_string(), "z-image-turbo-q8-0".to_string())]);
        let dir = models.join("z-image-turbo-q8-0");
        assert!(!models.join(UUID_A).exists());
        assert_eq!(std::fs::read(dir.join("x.gguf")).unwrap(), b"weights");
        assert_eq!(manifest::load_from(&dir).unwrap().id, "z-image-turbo-q8-0");
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn migration_never_overwrites_an_existing_folder() {
        let (models, gallery) = (tmp("mig-clash-m"), tmp("mig-clash-g"));
        write_model(&models, "flux", "Flux"); // already readable, not migrated
        write_model(&models, UUID_A, "Flux");
        write_model(&models, UUID_B, "Flux");

        let mut moved = migrate_uuid_folders(&models, &gallery);
        moved.sort();

        let mut new_names: Vec<String> = moved.into_iter().map(|(_, n)| n).collect();
        new_names.sort();
        assert_eq!(new_names, vec!["flux-2".to_string(), "flux-3".to_string()]);
        assert_eq!(manifest::load_from(&models.join("flux")).unwrap().id, "flux", "untouched");
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn migration_rewrites_gallery_sidecars() {
        let (models, gallery) = (tmp("mig-side-m"), tmp("mig-side-g"));
        write_model(&models, UUID_A, "Fox Model");
        let mine = write_sidecar(&gallery, "a", UUID_A);
        let other = write_sidecar(&gallery, "b", "flux3-klein-q4");
        let other_before = std::fs::read(&other).unwrap();

        migrate_uuid_folders(&models, &gallery);

        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&mine).unwrap()).unwrap();
        assert_eq!(v["request"]["model_id"], "fox-model");
        assert_eq!(v["request"]["prompt"], "fox", "the rest of the request is kept");
        assert_eq!(v["extra_future_field"], 7, "fields this build does not know survive");
        assert_eq!(std::fs::read(&other).unwrap(), other_before, "unrelated sidecars are byte-identical");
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    /// A history item loaded with "Load" is saved with `model_id: null` and the
    /// literal file paths of the model, so the paths must follow the folder.
    #[test]
    fn migration_rewrites_model_paths_in_sidecars() {
        let (models, gallery) = (tmp("mig-path-m"), tmp("mig-path-g"));
        write_model(&models, UUID_A, "Fox Model");
        let m = models.display();
        let side = gallery.join("c.json");
        std::fs::write(&side, format!(
            r#"{{"id":"c","image_path":"/g/c.png","created_at_unix":1,
                "request":{{"model_id":null,"model":{{"type":"multi_file",
                  "diffusion_model":"{m}/{UUID_A}/x.gguf",
                  "vae":"{m}/shared/z-image/ae.safetensors"}}}}}}"#
        )).unwrap();

        migrate_uuid_folders(&models, &gallery);

        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&side).unwrap()).unwrap();
        assert_eq!(v["request"]["model"]["diffusion_model"], format!("{m}/fox-model/x.gguf"));
        assert_eq!(v["request"]["model"]["vae"], format!("{m}/shared/z-image/ae.safetensors"));
        assert!(v["request"]["model_id"].is_null());
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn remap_request_follows_the_id_and_the_paths() {
        use crate::types::{GenerationRequest, ModelComponents, ModelRef};
        let models = Path::new("/m");
        let moved = vec![(UUID_A.to_string(), "fox".to_string())];
        let mut req = GenerationRequest::default();
        req.model = ModelRef::MultiFile(ModelComponents {
            diffusion_model: format!("/m/{UUID_A}/x.gguf"),
            llm: Some("/m/shared/z-image/q.gguf".into()),
            ..Default::default()
        });
        assert!(remap_request(&mut req, models, &moved));
        match &req.model {
            ModelRef::MultiFile(c) => {
                assert_eq!(c.diffusion_model, "/m/fox/x.gguf");
                assert_eq!(c.llm.as_deref(), Some("/m/shared/z-image/q.gguf"));
            }
            other => panic!("{other:?}"),
        }
        let mut single = GenerationRequest::default();
        single.model = ModelRef::SingleFile { path: format!("/m/{UUID_A}-not-it/x.gguf") };
        assert!(!remap_request(&mut single, models, &moved), "a prefix match must stop at a path separator");
    }

    #[test]
    fn migration_skips_folders_without_manifest_and_non_uuid_folders() {
        let (models, gallery) = (tmp("mig-skip-m"), tmp("mig-skip-g"));
        write_model(&models, "flux3-klein-q4", "FLUX.3 klein");
        std::fs::create_dir_all(models.join("shared/flux1")).unwrap();
        std::fs::create_dir_all(models.join("loras")).unwrap();
        std::fs::create_dir_all(models.join(UUID_B)).unwrap(); // no manifest

        assert!(migrate_uuid_folders(&models, &gallery).is_empty());
        for d in ["flux3-klein-q4", "shared", "loras", UUID_B] {
            assert!(models.join(d).is_dir(), "{d} must be left alone");
        }
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn migration_is_idempotent() {
        let (models, gallery) = (tmp("mig-idem-m"), tmp("mig-idem-g"));
        write_model(&models, UUID_A, "Once");
        assert_eq!(migrate_uuid_folders(&models, &gallery).len(), 1);
        assert!(migrate_uuid_folders(&models, &gallery).is_empty());
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn remap_id_follows_a_renamed_folder() {
        let moved = vec![(UUID_A.to_string(), "fox".to_string())];
        let mut id = Some(UUID_A.to_string());
        assert!(remap_id(&mut id, &moved));
        assert_eq!(id.as_deref(), Some("fox"));
        let mut other = Some("flux3-klein-q4".to_string());
        assert!(!remap_id(&mut other, &moved));
        assert_eq!(other.as_deref(), Some("flux3-klein-q4"));
        let mut none = None;
        assert!(!remap_id(&mut none, &moved));
    }

    #[test]
    fn migration_tolerates_a_missing_models_dir() {
        let missing = std::env::temp_dir().join("muchai-names-does-not-exist-xyz");
        assert!(migrate_uuid_folders(&missing, &missing).is_empty());
    }
}
