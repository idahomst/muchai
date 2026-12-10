use crate::command_builder::{build_args, EngineOptions};
use crate::progress_parser::{
    parse_image_seed_line, parse_images_saved_line, parse_lora_warning_line, parse_progress_line,
    parse_resolved_seed_line,
};
use crate::types::{GenerationRequest, ProgressUpdate};
use std::io::{BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GenError {
    #[error("engine binary not found at {0}")]
    BinaryNotFound(String),
    #[error("failed to start engine: {0}")]
    Spawn(String),
    #[error("engine exited with code {code:?}{}", if *.oom { " (out of memory)" } else { "" })]
    NonZero { code: Option<i32>, stderr_tail: String, oom: bool },
    /// The run was killed by `cancel_generation` (user pressed Cancel). This is
    /// not a failure — callers treat it as a clean no-op, not an error.
    #[error("generation cancelled")]
    Cancelled,
    /// The engine saved every image and then crashed while shutting down — on
    /// NVIDIA, inside the graphics driver's own exit code. The images are fine;
    /// callers treat this as success and tell the user what happened.
    #[error("engine crashed after saving its images")]
    CrashedAfterSave { seeds: Vec<i64>, stderr_tail: String },
}

/// Whether a failed exit still delivered the run: the process was killed by a
/// signal (a crash, not the engine reporting an error) *after* announcing that
/// all of the requested images were saved.
pub fn saved_then_crashed(killed_by_signal: bool, saved: Option<(u32, u32)>, expected: u32) -> bool {
    match saved {
        Some((done, total)) => killed_by_signal && done == total && done >= expected.max(1),
        None => false,
    }
}

/// Slot holding the running child so a separate `cancel` call can kill it.
pub type ChildSlot = Arc<Mutex<Option<Child>>>;

/// Read `r` and invoke `on_segment` for each chunk separated by '\n' OR '\r'.
///
/// stable-diffusion.cpp redraws its sampling bar in place with carriage returns
/// ("\r ...1/4... \r ...2/4... \r ...4/4... \n") and only emits a newline when
/// the phase finishes. `BufReader::lines()` splits on '\n' alone, so it would
/// collapse every per-step redraw into one line delivered at the very end,
/// making the step counter jump straight to the final value. Splitting on '\r'
/// too surfaces each step as it happens. Empty segments (e.g. a "\r\n" pair, or
/// a leading "\r") are dropped. Trailing ANSI erase codes like "\x1b[K" are left
/// in the segment; the progress/seed parsers ignore them.
fn read_segments<R: Read>(r: R, mut on_segment: impl FnMut(String)) {
    let mut reader = BufReader::new(r);
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => match byte[0] {
                b'\n' | b'\r' => {
                    if !buf.is_empty() {
                        on_segment(String::from_utf8_lossy(&buf).into_owned());
                        buf.clear();
                    }
                }
                b => buf.push(b),
            },
            Err(_) => break,
        }
    }
    if !buf.is_empty() {
        on_segment(String::from_utf8_lossy(&buf).into_owned());
    }
}

fn looks_like_oom(s: &str) -> bool {
    let l = s.to_lowercase();
    l.contains("out of memory") || l.contains("cuda error") || l.contains("oom")
}

/// The `LD_LIBRARY_PATH` an engine process should see, given the one MuchAI
/// inherited and the AppImage mount it runs from (`APPDIR`). `None` means
/// unset it.
///
/// `sd-cli` finds its `.so` siblings through its own `RUNPATH` of `$ORIGIN`,
/// and the loader searches `LD_LIBRARY_PATH` *before* `RUNPATH`. linuxdeploy's
/// `AppRun` prepends the bundle's `usr/lib` directories to it — and that
/// `usr/lib` carries the built-in engine's `libstable-diffusion.so`, `libggml`
/// and `libwebp`, pulled in as dependencies. So every engine MuchAI spawned
/// from the AppImage loaded the *built-in* engine's libraries: a downloaded
/// `master-995-fd21ecf` died with "undefined symbol: sd_add_rpc_servers"
/// before printing its banner, and a downloaded build whose ABI happened to
/// match would have run the old library while reporting the old commit.
///
/// Empty entries go too: the loader reads one as the current directory, and a
/// stray trailing `:` from a shell profile is enough to put one there.
/// Everything else the user set is kept — a Vulkan loader or driver path is a
/// legitimate thing for the engine to inherit.
pub(crate) fn engine_library_path(
    current: &std::ffi::OsStr,
    appdir: Option<&Path>,
) -> Option<std::ffi::OsString> {
    let kept: Vec<std::path::PathBuf> = std::env::split_paths(current)
        .filter(|p| !p.as_os_str().is_empty())
        .filter(|p| !appdir.is_some_and(|a| p.starts_with(a)))
        .collect();
    if kept.is_empty() {
        return None;
    }
    std::env::join_paths(kept).ok()
}

/// A `Command` for the engine binary, with the library search path it must
/// see. Every place that spawns `sd-cli` goes through here; see
/// `engine_library_path` for why.
pub(crate) fn engine_command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    if let Some(current) = std::env::var_os("LD_LIBRARY_PATH") {
        let appdir = std::env::var_os("APPDIR").map(std::path::PathBuf::from);
        match engine_library_path(&current, appdir.as_deref()) {
            Some(path) => cmd.env("LD_LIBRARY_PATH", path),
            None => cmd.env_remove("LD_LIBRARY_PATH"),
        };
    }
    cmd
}

/// How many times to wait out an "executable file busy" refusal, and how long
/// to wait each time. A sixth of a second in the worst case, against a window
/// that is milliseconds wide.
const BUSY_RETRIES: u32 = 8;
const BUSY_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// Start a process, waiting out a kernel that says the executable is busy.
///
/// Linux refuses to `exec` a file that is open for writing *anywhere* in the
/// process, and MuchAI writes its own engine: the installer extracts `sd-cli`
/// and probes it moments later. A `fork` on any other thread during that window
/// inherits the writable descriptor and keeps the engine "busy" until that
/// child execs — so the failure has nothing to do with the file, and retrying
/// is not papering over anything. Not waiting throws away a verified 45 MB
/// download, or fails a generation, with an error the user cannot act on.
///
/// Both callers spawn the same binary this crate just wrote, so the retry lives
/// here rather than being duplicated at each spawn site.
pub(crate) fn retrying_while_busy<T>(
    mut start: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut attempts = 0;
    loop {
        match start() {
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && attempts < BUSY_RETRIES =>
            {
                attempts += 1;
                std::thread::sleep(BUSY_RETRY_PAUSE);
            }
            other => return other,
        }
    }
}

/// The backend selection and per-run engine options, bundled because the
/// caller always decides both together (see `commands::generate`) — and
/// because `run_generation` already sits at clippy's argument-count limit,
/// so a new parameter must come in bundled with an existing one rather than
/// added loose.
pub struct RunOptions<'a> {
    pub backend: Option<&'a str>,
    pub opts: EngineOptions,
}

/// Run one generation: spawn `binary` with args from `req`, stream stdout+stderr,
/// call `on_progress` for each parsed progress line, and map the exit status.
/// The engine writes the PNG to `output_path` itself. `slot` receives the child
/// handle so it can be cancelled.
/// On success, returns the actual seed of each generated image, ordered by the
/// engine's 1-based image index (so element 0 is the first image). May be empty
/// if the engine didn't announce seeds; callers then derive seeds themselves.
/// `on_notice` is called for each engine warning the user needs to see — today
/// only the missing-LoRA warning, which is otherwise invisible because the run
/// still succeeds.
pub fn run_generation<F: FnMut(ProgressUpdate), N: FnMut(String)>(
    binary: &Path,
    req: &GenerationRequest,
    output_path: &Path,
    run_opts: RunOptions,
    slot: &ChildSlot,
    mut on_progress: F,
    mut on_notice: N,
) -> Result<Vec<i64>, GenError> {
    if !binary.exists() {
        return Err(GenError::BinaryNotFound(binary.display().to_string()));
    }
    let args = build_args(req, &output_path.to_string_lossy(), run_opts.backend, run_opts.opts);

    let mut child = retrying_while_busy(|| {
        engine_command(binary).args(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()
    })
    .map_err(|e| GenError::Spawn(e.to_string()))?;

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    // Store the child so `cancel` can kill it; we still own the pipe handles.
    *slot.lock().unwrap() = Some(child);

    // Merge both streams into one channel of lines.
    let (tx, rx) = mpsc::channel::<String>();
    let tx2 = tx.clone();
    let h_out = std::thread::spawn(move || {
        read_segments(stdout, |line| {
            let _ = tx.send(line);
        });
    });
    let h_err_lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let h_err_lines2 = h_err_lines.clone();
    let h_err = std::thread::spawn(move || {
        read_segments(stderr, |line| {
            h_err_lines2.lock().unwrap().push(line.clone());
            let _ = tx2.send(line);
        });
    });

    let mut seeds: Vec<(u32, i64)> = Vec::new();
    let mut base_seed: Option<i64> = None;
    let mut saved: Option<(u32, u32)> = None;
    for line in rx {
        if let Some(update) = parse_progress_line(&line) {
            on_progress(update);
        } else if let Some(s) = parse_image_seed_line(&line) {
            seeds.push((s.index, s.seed));
        } else if let Some(b) = parse_resolved_seed_line(&line) {
            base_seed = Some(b);
        } else if let Some(name) = parse_lora_warning_line(&line) {
            on_notice(name);
        } else if let Some(tally) = parse_images_saved_line(&line) {
            saved = Some(tally);
        }
    }
    let _ = h_out.join();
    let _ = h_err.join();

    // Take the child back and wait for the exit status.
    // Slot is empty only if a cancel (Task 11) already took and killed the child;
    // that path owns wait()/reap, so we just report cancellation here. Cancel is
    // user-initiated, so it's a distinct outcome — not an engine failure.
    let mut child = slot.lock().unwrap().take().ok_or(GenError::Cancelled)?;
    let status = child.wait().map_err(|e| GenError::Spawn(e.to_string()))?;

    #[cfg(unix)]
    let killed_by_signal = std::os::unix::process::ExitStatusExt::signal(&status).is_some();
    #[cfg(not(unix))]
    let killed_by_signal = false;
    let delivered = saved_then_crashed(killed_by_signal, saved, req.batch_count.max(1));

    if status.success() || delivered {
        seeds.sort_by_key(|(i, _)| *i);
        let mut per_image: Vec<i64> = seeds.into_iter().map(|(_, s)| s).collect();
        // Fallback: some engine builds omit the per-image "generating image:
        // i/N - seed S" lines (notably for a single image), leaving us with
        // fewer seeds than images. When that happens but the engine echoed its
        // resolved base seed, derive each image's seed as base + index — sd.cpp
        // assigns batch seeds sequentially from the base. This keeps every run
        // reproducible, single or batch.
        let batch = req.batch_count.max(1) as usize;
        if per_image.len() < batch {
            if let Some(base) = base_seed {
                per_image = (0..batch).map(|i| base + i as i64).collect();
            }
        }
        if delivered && !status.success() {
            let tail = h_err_lines.lock().unwrap();
            let joined = tail.iter().rev().take(20).rev().cloned().collect::<Vec<_>>().join("\n");
            return Err(GenError::CrashedAfterSave { seeds: per_image, stderr_tail: joined });
        }
        Ok(per_image)
    } else {
        let tail = h_err_lines.lock().unwrap();
        let joined = tail.iter().rev().take(20).rev().cloned().collect::<Vec<_>>().join("\n");
        Err(GenError::NonZero {
            code: status.code(),
            oom: looks_like_oom(&joined),
            stderr_tail: joined,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_after_every_image_was_saved_counts_as_saved() {
        // The NVIDIA case: SIGSEGV in the driver during exit, after "1/1 images saved".
        assert!(saved_then_crashed(true, Some((1, 1)), 1));
        assert!(saved_then_crashed(true, Some((4, 4)), 4));
    }

    #[test]
    fn anything_short_of_that_is_still_a_failure() {
        assert!(!saved_then_crashed(true, None, 1), "crashed before saving");
        assert!(!saved_then_crashed(true, Some((2, 4)), 4), "only some images saved");
        assert!(!saved_then_crashed(true, Some((1, 1)), 4), "fewer images than asked for");
        assert!(!saved_then_crashed(false, Some((1, 1)), 1), "a plain non-zero exit is the engine's own error");
    }
    use std::ffi::OsStr;
    use std::sync::OnceLock;

    /// What linuxdeploy's `AppRun` hands every child of the AppImage when the
    /// session had no `LD_LIBRARY_PATH` of its own: ten bundle directories and
    /// a trailing empty entry.
    const APPRUN_PATH: &str = "/tmp/.mount_muchaiX/usr/lib/:/tmp/.mount_muchaiX/usr/lib/x86_64-linux-gnu/:\
                               /tmp/.mount_muchaiX/usr/lib64/:/tmp/.mount_muchaiX/lib/:";

    #[test]
    fn appimage_library_dirs_are_kept_from_the_engine() {
        // The live failure: the bundle's own `usr/lib` carries the built-in
        // engine's `libstable-diffusion.so`, and a downloaded `sd-cli` loaded
        // that one instead of its sibling — "undefined symbol" and no banner.
        let current = format!("{APPRUN_PATH}/usr/local/cuda/lib64");
        let got = engine_library_path(OsStr::new(&current), Some(Path::new("/tmp/.mount_muchaiX")));
        assert_eq!(got.as_deref(), Some(OsStr::new("/usr/local/cuda/lib64")));
    }

    #[test]
    fn nothing_left_after_stripping_means_unset() {
        let got = engine_library_path(OsStr::new(APPRUN_PATH), Some(Path::new("/tmp/.mount_muchaiX")));
        assert_eq!(got, None);
    }

    #[test]
    fn an_empty_entry_is_dropped_even_outside_an_appimage() {
        // `export LD_LIBRARY_PATH=/x:$LD_LIBRARY_PATH` with nothing to append
        // leaves a trailing `:`, which the loader reads as "the current
        // directory" — ahead of the engine's own `$ORIGIN`.
        let got = engine_library_path(OsStr::new("/usr/local/cuda/lib64:"), None);
        assert_eq!(got.as_deref(), Some(OsStr::new("/usr/local/cuda/lib64")));
    }

    #[test]
    fn unrelated_entries_survive_untouched() {
        // Component-wise prefix: a sibling mount sharing the string prefix of
        // APPDIR is not inside it.
        let current = "/opt/vulkan/lib:/tmp/.mount_muchaiX2/lib";
        let got = engine_library_path(OsStr::new(current), Some(Path::new("/tmp/.mount_muchaiX")));
        assert_eq!(got.as_deref(), Some(OsStr::new(current)));
    }

    // Serialize fake-engine write+spawn across tests to avoid the
    // fork/exec ETXTBSY ("Text file busy") race: when tests run on parallel
    // threads, one test's concurrent fork can inherit the still-open writable
    // fd to another test's just-written sd-cli script, and the kernel refuses
    // to exec it. Holding this lock for each test body eliminates that overlap.
    fn spawn_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn write_fake_engine(script: &str, name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("muchai-eng-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sd-cli");
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    #[test]
    fn streams_progress_and_succeeds() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        // Realistic sampling bars: each carries an iteration-rate suffix, which
        // is what the parser keys on to tell sampling from model-loading bars.
        let bin = write_fake_engine(
            "#!/bin/sh\nprintf '  |==>| 1/3 - 2.00s/it\\n'\nprintf '  |====>| 2/3 - 1.90s/it\\n'\nprintf '  |======>| 3/3 - 1.85it/s\\n'\nexit 0\n",
            "ok",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let updates = Arc::new(Mutex::new(Vec::new()));
        let u2 = updates.clone();
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            move |p| u2.lock().unwrap().push(p),
            |_| {},
        );
        assert!(res.is_ok());
        let got = updates.lock().unwrap();
        assert_eq!(
            *got,
            vec![
                ProgressUpdate { current_step: 1, total_steps: 3 },
                ProgressUpdate { current_step: 2, total_steps: 3 },
                ProgressUpdate { current_step: 3, total_steps: 3 },
            ]
        );
    }

    /// `run_generation` has its own spawn site, so `engine_install`'s probe test
    /// does not cover it: dropping the retry from here alone would leave that
    /// one green. This is the test that notices.
    #[test]
    fn waits_out_a_busy_engine_binary() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let bin = write_fake_engine("#!/bin/sh\nexit 0\n", "busy");

        // Hold the executable open for writing, which is what makes the kernel
        // refuse to exec it. The hold has to sit strictly between one attempt
        // and the whole budget: long enough that the first attempt still lands
        // inside it when this thread is competing for a core, short enough that
        // the retries outlast it. 80 ms against a 160 ms budget.
        let held = std::fs::OpenOptions::new().write(true).open(&bin).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            drop(held);
        });

        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            |_| {},
        );
        assert!(res.is_ok(), "a momentarily busy engine must be waited out, got {res:?}");
        releaser.join().unwrap();
    }

    #[test]
    fn splits_carriage_return_redraws() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        // The engine redraws the sampling bar in place with '\r' and only prints
        // a trailing '\n' when the phase finishes. All three steps arrive on ONE
        // physical line; read_segments must split on '\r' so each step surfaces.
        let bin = write_fake_engine(
            "#!/bin/sh\nprintf '  |=>| 1/3 - 2.00s/it\\r  |===>| 2/3 - 1.90s/it\\r  |=====>| 3/3 - 1.85it/s\\n'\nexit 0\n",
            "cr",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let updates = Arc::new(Mutex::new(Vec::new()));
        let u2 = updates.clone();
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            move |p| u2.lock().unwrap().push(p),
            |_| {},
        );
        assert!(res.is_ok());
        let got = updates.lock().unwrap();
        assert_eq!(
            *got,
            vec![
                ProgressUpdate { current_step: 1, total_steps: 3 },
                ProgressUpdate { current_step: 2, total_steps: 3 },
                ProgressUpdate { current_step: 3, total_steps: 3 },
            ]
        );
    }

    #[test]
    fn ignores_loading_bars() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        // A model-loading bar (byte-rate suffix, tensor counts as N/M) must NOT
        // be reported as sampling progress; only the real sampling bar counts.
        let bin = write_fake_engine(
            "#!/bin/sh\nprintf '  |####| 686/686 - 2.02GB/s\\n'\nprintf '  |==>| 1/4 - 2.00s/it\\n'\nexit 0\n",
            "loading",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let updates = Arc::new(Mutex::new(Vec::new()));
        let u2 = updates.clone();
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            move |p| u2.lock().unwrap().push(p),
            |_| {},
        );
        assert!(res.is_ok());
        let got = updates.lock().unwrap();
        assert_eq!(*got, vec![ProgressUpdate { current_step: 1, total_steps: 4 }]);
    }

    #[test]
    fn derives_seed_from_base_when_per_image_line_absent() {
        // A single-image run where the engine only echoes its resolved base seed
        // (no "generating image: 1/1 - seed S" line) must still report that seed.
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let bin = write_fake_engine(
            "#!/bin/sh\necho '  seed: 1648302913,'\necho '  |#####| 1/1'\nexit 0\n",
            "baseseed",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            |_| {},
        );
        assert_eq!(res.unwrap(), vec![1648302913]);
    }

    #[test]
    fn a_segfault_after_images_saved_is_reported_as_crashed_after_save() {
        // The NVIDIA exit crash, end to end: the engine announces the saved
        // image, then dies by SIGSEGV. The run must not come back as a failure.
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let bin = write_fake_engine(
            "#!/bin/sh\necho '  seed: 7,'\necho '[I] 1/1 images saved --- main.cpp:571'\nkill -SEGV $$\n",
            "exitcrash",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            |_| {},
        );
        match res {
            Err(GenError::CrashedAfterSave { seeds, .. }) => assert_eq!(seeds, vec![7]),
            other => panic!("expected CrashedAfterSave, got {other:?}"),
        }
    }

    #[test]
    fn a_segfault_before_saving_is_still_a_failure() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let bin = write_fake_engine("#!/bin/sh\necho 'sampling'\nkill -SEGV $$\n", "earlycrash");
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            |_| {},
        );
        assert!(matches!(res, Err(GenError::NonZero { .. })), "got {res:?}");
    }

    #[test]
    fn maps_oom_failure() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let bin = write_fake_engine(
            "#!/bin/sh\necho 'CUDA error: out of memory' 1>&2\nexit 2\n",
            "oom",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            |_| {},
        );
        match res {
            Err(GenError::NonZero { oom, code, .. }) => {
                assert!(oom);
                assert_eq!(code, Some(2));
            }
            other => panic!("expected OOM NonZero, got {other:?}"),
        }
    }

    #[test]
    fn missing_binary_errors() {
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let res = run_generation(
            Path::new("/no/such/sd-cli"),
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            |_| {},
        );
        assert!(matches!(res, Err(GenError::BinaryNotFound(_))));
    }

    #[test]
    fn reports_a_missing_lora_warning() {
        // The engine warns, then exits 0 with an unmodified image. The run must
        // still succeed AND the notice must reach the caller.
        let _guard = spawn_lock().lock().unwrap_or_else(|e| e.into_inner());
        let bin = write_fake_engine(
            "#!/bin/sh\necho \"[WARN ] can not found lora '/tmp/loras/film-grain.safetensors'\"\nexit 0\n",
            "loramissing",
        );
        let slot: ChildSlot = Arc::new(Mutex::new(None));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let n2 = notices.clone();
        let res = run_generation(
            &bin,
            &GenerationRequest::default(),
            Path::new("/tmp/ignored.png"),
            RunOptions { backend: None, opts: EngineOptions::default() },
            &slot,
            |_| {},
            move |n| n2.lock().unwrap().push(n),
        );
        assert!(res.is_ok());
        assert_eq!(*notices.lock().unwrap(), vec!["film-grain".to_string()]);
    }
}
