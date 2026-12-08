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
/// `filename` without its extension when no name was given; made unique, and
/// never one of `reserved` (the catalog's ids, where its entries install).
pub fn new_model_folder(models_dir: &Path, name: &str, filename: &str, reserved: &[String]) -> String {
    let base = if name.trim().is_empty() {
        Path::new(filename).file_stem().and_then(|s| s.to_str()).unwrap_or(filename)
    } else {
        name
    };
    let base = slugify(base);
    let free = |c: &str| !models_dir.join(c).exists() && !reserved.iter().any(|r| r == c);
    if free(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|c| free(c))
        .expect("an unbounded counter always finds a free name")
}

/// `model-<uuid>`: the folder names the app used to generate.
fn is_uuid_folder(name: &str) -> bool {
    name.strip_prefix("model-")
        .map(|rest| rest.len() == 36 && uuid::Uuid::parse_str(rest).is_ok())
        .unwrap_or(false)
}

/// File in the models directory recording every rename until the history
/// that points at the old folders has followed. Deleted by `finish_migration`.
const JOURNAL: &str = ".folder-renames.json";

/// What a migration run did, or still has pending.
#[derive(Debug, Default, PartialEq)]
pub struct Migration {
    /// `(old_id, new_id)` for every folder renamed and not yet finished:
    /// this run's renames plus any an interrupted run left in the journal.
    pub moved: Vec<(String, String)>,
    /// Every gallery sidecar pointing at a moved folder was updated (or there
    /// is no gallery yet).
    pub sidecars_done: bool,
}

/// Rename every `model-<uuid>` folder to a readable one, then point gallery
/// sidecars at the new folders, by id and by file path.
///
/// Per folder: the rename is written to the journal first, then the manifest's
/// `id`, then the folder renamed (both undone if the rename fails). A folder
/// that fails is logged and left as it was; the others still move. Renames stay
/// in the journal until the caller has also updated what it owns (the restored
/// request) and calls `finish_migration`, so an interrupted run is finished on
/// the next start. Never panics: this runs at startup.
pub fn migrate_uuid_folders(models_dir: &Path, gallery_dir: &Path) -> Migration {
    let mut moved = read_journal(models_dir);
    let mut olds: Vec<String> = std::fs::read_dir(models_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|n| is_uuid_folder(n))
                .collect()
        })
        .unwrap_or_default();
    olds.sort();

    for old in olds {
        match migrate_one(models_dir, &old, &mut moved) {
            Ok(()) => {}
            Err(e) => eprintln!("model folder migration: leaving {old} as it is: {e}"),
        }
    }
    let sidecars_done = moved.is_empty() || rewrite_sidecars(gallery_dir, models_dir, &moved);
    Migration { moved, sidecars_done }
}

/// Forget the journal: everything pointing at the old folders has followed.
pub fn finish_migration(models_dir: &Path) {
    let _ = std::fs::remove_file(models_dir.join(JOURNAL));
}

fn read_journal(models_dir: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(models_dir.join(JOURNAL))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write_journal(models_dir: &Path, moved: &[(String, String)]) -> Result<(), String> {
    let s = serde_json::to_string_pretty(moved).map_err(|e| e.to_string())?;
    std::fs::write(models_dir.join(JOURNAL), s).map_err(|e| e.to_string())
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

fn migrate_one(models_dir: &Path, old: &str, moved: &mut Vec<(String, String)>) -> Result<(), String> {
    let old_dir = models_dir.join(old);
    if !old_dir.join(crate::manifest::MANIFEST_FILENAME).is_file() {
        return Ok(());
    }
    let mut man = crate::manifest::load_from(&old_dir)?;
    let original = man.clone();
    let new = unique_dir_name(models_dir, &slugify(&man.name));
    // Journal first: a crash after the rename must still leave a record.
    moved.push((old.to_string(), new.clone()));
    let undo_journal = |moved: &mut Vec<(String, String)>| {
        moved.pop();
        let _ = write_journal(models_dir, moved);
    };
    if let Err(e) = write_journal(models_dir, moved) {
        moved.pop();
        return Err(e);
    }
    man.id = new.clone();
    if let Err(e) = crate::manifest::save_to(&old_dir, &man) {
        undo_journal(moved);
        return Err(e.to_string());
    }
    if let Err(e) = std::fs::rename(&old_dir, models_dir.join(&new)) {
        let _ = crate::manifest::save_to(&old_dir, &original);
        undo_journal(moved);
        return Err(e.to_string());
    }
    Ok(())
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

/// Point every top-level `*.json` sidecar at the moved folders: a
/// `request.model_id` naming one, and file paths in `request.model` inside one.
/// Edited as untyped JSON so fields this build does not know survive; sidecars
/// that need no change are not rewritten at all.
/// True when every sidecar that needed it was written; a gallery that does not
/// exist yet needs nothing.
fn rewrite_sidecars(gallery_dir: &Path, models_dir: &Path, moved: &[(String, String)]) -> bool {
    let entries = match std::fs::read_dir(gallery_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            eprintln!("model folder migration: cannot read the gallery {}: {e}", gallery_dir.display());
            return false;
        }
    };
    let mut ok = true;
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
            ok = false;
        }
    }
    ok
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
        assert_eq!(new_model_folder(&models, "My Fox", "fox-Q8_0.gguf", &[]), "my-fox");
        assert_eq!(new_model_folder(&models, "  ", "z-image-turbo-Q8_0.gguf", &[]), "z-image-turbo-q8-0");
        std::fs::create_dir_all(models.join("my-fox")).unwrap();
        assert_eq!(new_model_folder(&models, "My Fox", "fox.gguf", &[]), "my-fox-2");
        // A catalog id is kept free even before that entry is installed.
        let reserved = vec!["sdxl-base-1.0".to_string()];
        assert_eq!(new_model_folder(&models, "SDXL Base 1.0", "x.safetensors", &reserved), "sdxl-base-1.0-2");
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

        let moved = migrate_uuid_folders(&models, &gallery).moved;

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

        let mut moved = migrate_uuid_folders(&models, &gallery).moved;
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

        assert!(migrate_uuid_folders(&models, &gallery).moved.is_empty());
        for d in ["flux3-klein-q4", "shared", "loras", UUID_B] {
            assert!(models.join(d).is_dir(), "{d} must be left alone");
        }
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn migration_is_idempotent() {
        let (models, gallery) = (tmp("mig-idem-m"), tmp("mig-idem-g"));
        write_model(&models, UUID_A, "Once");
        let first = migrate_uuid_folders(&models, &gallery);
        assert_eq!(first.moved.len(), 1);
        assert!(first.sidecars_done);
        finish_migration(&models);
        assert!(migrate_uuid_folders(&models, &gallery).moved.is_empty());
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

    /// Folders moved, then the run stopped before history followed (crash, or
    /// a gallery on an unmounted drive). The next start must finish the job
    /// from the journal, though no `model-<uuid>` folder is left to find.
    #[test]
    fn an_interrupted_migration_is_finished_on_the_next_start() {
        let (models, gallery) = (tmp("mig-resume-m"), tmp("mig-resume-g"));
        write_model(&models, UUID_A, "Fox");
        let unreadable = models.join("gallery-is-a-file");
        std::fs::write(&unreadable, b"").unwrap();

        let first = migrate_uuid_folders(&models, &unreadable);
        assert_eq!(first.moved, vec![(UUID_A.to_string(), "fox".to_string())]);
        assert!(!first.sidecars_done, "an unreadable gallery is not done");

        let side = write_sidecar(&gallery, "a", UUID_A);
        let again = migrate_uuid_folders(&models, &gallery);
        assert_eq!(again.moved, first.moved, "the journal still lists the rename");
        assert!(again.sidecars_done);
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&side).unwrap()).unwrap();
        assert_eq!(v["request"]["model_id"], "fox");

        finish_migration(&models);
        assert!(migrate_uuid_folders(&models, &gallery).moved.is_empty());
        let _ = (std::fs::remove_dir_all(&models), std::fs::remove_dir_all(&gallery));
    }

    #[test]
    fn a_gallery_that_does_not_exist_yet_counts_as_done() {
        let models = tmp("mig-nogal-m");
        write_model(&models, UUID_A, "Fox");
        let m = migrate_uuid_folders(&models, &models.join("no-gallery-here"));
        assert!(m.sidecars_done);
        let _ = std::fs::remove_dir_all(&models);
    }

    #[test]
    fn migration_tolerates_a_missing_models_dir() {
        let missing = std::env::temp_dir().join("muchai-names-does-not-exist-xyz");
        assert!(migrate_uuid_folders(&missing, &missing).moved.is_empty());
    }
}
