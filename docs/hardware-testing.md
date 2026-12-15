# Hardware testing notebook

MuchAI is tested on several machines by separate Claude Code sessions that share
this repo through git. Each session runs checks on its own hardware and records
the result here. Pull before you start, commit and push when you finish.

The engine is whatever `scripts/build-engine.sh` pins (`ENGINE_TAG`); it is
built from source in an `ubuntu:24.04` container (needs Docker). Engines
change between test runs, so every result heading names the one it ran on.

## Machines

| Machine | GPU | Memory | Distro | Notes |
| --- | --- | --- | --- | --- |
| Laptop | AMD Radeon 8060S (RADV, Strix Halo) | 124 GB unified | CachyOS (rolling) | `uma: 1`; Vulkan via RADV |
| Desktop | NVIDIA RTX 3060 | dedicated VRAM | Linux Mint Debian Edition | release AppImages are built here |
| Desktop (iGPU) | Intel iGPU | shared | same PC | **hung the GPU driver and froze the PC** on a test generation |

## Safety rules

- Ask the user before any generation on a machine you have not tested before.
- Start tiny: 256x256, 4 steps. Raise size and steps only after that works.
- Never run a generation on the Intel iGPU without explicit permission.
- A segfault or hang is a result, not something to retry in a loop.

## Smoke test

Run from the repo root after `./scripts/build-engine.sh`. Replace the paths
with models installed on that machine (`~/.local/share/muchai/models/`).

```
src-tauri/binaries/engine/sd-cli \
  --diffusion-model <model.gguf> --vae <vae> --llm <text-encoder> \
  --vae-tiling --flash-attn auto,diffusion=on \
  -p "a red apple on a table" -W 256 -H 256 --steps 4 --cfg-scale 1.0 \
  --sampling-method euler_a -v -o /tmp/smoke.png
```

On a machine with more than one GPU, add `--backend vulkanN` for the GPU under
test. Without it the engine picks its own device; on the desktop `Vulkan0` is
the Intel iGPU (see the safety rules). `sd-cli --list-devices` prints the names.

Record: exit code, the `auto-fit` lines, the `ggml_vulkan` device line, time
for sampling, and whether the image looks right. For a crash, add the top of
`coredumpctl gdb <pid> -A "-batch -ex bt"`.

## Current release: 1.9.0

What this release changes, and so what the checklist's "release-specific"
items mean right now:

- 1.9.0: download and engine-install progress moved from a floating box over
  Generate into the status bar (with Cancel); Prompt and Negative prompt are
  two tabs above one box; a history picture can be dragged onto the picture
  slots to edit it.

- 1.8.1: the Add-a-model catalog marks installed models and never fetches
  one twice (adding one again used to download over it, and a cancel then
  deleted its folder); switching the agent endpoint off frees its port at
  once.

- Engine `master-1204-682da3a`, built from source by `scripts/build-engine.sh`
  (upstream's own Linux builds now need glibc 2.43). This engine no longer
  prints the seed it picks for `--seed -1`, so MuchAI picks it.
- Catalog: Krea 2 Turbo (Q4_K_M, Q8_0) and Qwen-Image 2.1 Turbo (Q4_K_M,
  Q8_0) added; Z-Image Turbo and FLUX.2 klein 9B now from unsloth. Model
  folders are named after the model (`model-<uuid>` folders are migrated).
- New layout: model and LoRA chips on top, settings chips under them, the
  composer under the picture, history on the right.
- Up to 3 pictures in one edit; Picture 1 is the base.
- Agent endpoint (MCP over HTTP) on `127.0.0.1:27860`, off by default.
- A driver crash after `N/N images saved` is reported as a saved run, not a
  failure.
- Antwerp Blue & Golden Yellow palette.

Qwen-Image 2.1 files used so far (install under
`~/.local/share/muchai/models/`):

| Role | File | Source |
| --- | --- | --- |
| Diffusion | `qwen-image-2.1-Q8_0.gguf` (7.1 GB) | `unsloth/Qwen-Image-2.1-GGUF` |
| VAE | `qwen_image_2.1_vae_bf16.safetensors` | `Comfy-Org/Qwen-Image-2.1`, `vae/` |
| Text encoder (GGUF) | `Qwen3VL-8B-Instruct-Q8_0.gguf` (8.1 GB) | `Qwen/Qwen3-VL-8B-Instruct-GGUF` |
| Vision (reference image) | `mmproj-Qwen3VL-8B-Instruct-F16.gguf` | `Qwen/Qwen3-VL-8B-Instruct-GGUF` |
| Text encoder (int8, crashes on RADV) | `qwen3vl_8b_int8_convrot.safetensors` | `Comfy-Org/Qwen-Image-2.1`, `text_encoders/` |

Flux.3 klein files (pooled under `shared/flux3/`):

| Role | File | Source |
| --- | --- | --- |
| Diffusion | `flux-3-image-klein-UD-Q4_K_XL.gguf` (3.9 GB) | `unsloth/flux-3-image-klein-GGUF` |
| VAE | `flux2-vae.safetensors` | `Comfy-Org/flux2-dev`, `split_files/vae/` |
| Text encoder | `Qwen3VL-4B-Instruct-Q8_0.gguf` (4.3 GB) | `Qwen/Qwen3-VL-4B-Instruct-GGUF` |

No vision file: Flux.3 reads the reference image through the VAE.

When the next release starts, replace this section; keep the results below.

## Results

### Laptop, AMD 8060S (2026-10-26, engine master-995-fd21ecf)

- Qwen-Image 2.1 Q8_0 + bf16 VAE + **GGUF** Qwen3-VL-8B Q8_0 encoder: works.
  256x256/4 steps 5 s; 512x512/8 steps 13 s.
- Same model with the int8 safetensors encoder
  (`qwen3vl_8b_int8_convrot.safetensors`): **segfault** in
  `ggml_vk_tensors_overlap` <- `ggml_backend_vk_graph_compute` during the
  first text-encoder graph. Works with `--backend te=cpu`. Use a GGUF encoder.
- `[W] auto-fit: no GPU devices; using the default backend`
  (`backend_fit.cpp:444`): auto-fit does not see the UMA device. Runs still
  work. Upstream issue, not reported yet.
- `[W] conv3d direct auto: Vulkan0 -> off (probe output check failed)`:
  harmless.
- AppImage build needs `NO_STRIP=1` (linuxdeploy's strip cannot read
  `.relr.dyn` on rolling distros); `scripts/build-appimage.sh` sets it.

### Desktop, RTX 3060 (2026-10-26, engine master-1015-e41fbcf)

RTX 3060 12 GB (`Vulkan1`, NVIDIA 615.71.10), 31 GB RAM. Every run used
`--backend vulkan1`. Command and full log of each run are in
`test-reports/desktop-rtx3060-*.log`.

- `./scripts/fetch-engine.sh`: exit 0, checksum OK, reports `commit e41fbcf`.
- Qwen-Image 2.1 Q8_0 + bf16 VAE + GGUF Qwen3-VL-8B Q8_0 encoder. Auto-fit,
  same on every run:
  ```
  DiT          params   7286 MiB, compute reserve  2048 MiB -> compute Vulkan1, params Vulkan1
  Conditioner  params   8300 MiB, compute reserve  2048 MiB -> compute Vulkan1, params cpu
  VAE          params    644 MiB, compute reserve  1024 MiB -> compute Vulkan1, params cpu
  auto-fit: --backend "vulkan1" --params-backend "te=cpu,vae=cpu"
  ```
  (Conditioner is 9405 MiB on the reference-image run, with the mmproj.)

  | Run | Exit | Sampling | Wall | Image |
  | --- | --- | --- | --- | --- |
  | 256x256, 4 steps | 0 | 4.64 s | 13.8 s | apple, soft (expected at 4 steps) |
  | 512x512, 8 steps | 0 | 10.84 s | 18.7 s | clean apple |
  | 512x512, 8 steps, `--ref-image` (the 512 apple) + `--llm_vision` mmproj F16, "make the apple green" | 0 | 12.66 s | 23.2 s | same apple, green |

- Same model with the int8 safetensors encoder
  (`qwen3vl_8b_int8_convrot.safetensors`), 256x256 / 4 steps: **exit 135,
  SIGBUS** after 36 s, in the first text-encoder graph:
  `ggml_vk_tensor_subbuffer` <- `ggml_vk_op_f32` <- `ggml_vk_add` <-
  `ggml_vk_build_graph` <- `ggml_backend_vk_graph_compute` <- ... <-
  `LLMEmbedder::encode_prompt` (full trace:
  `test-reports/desktop-rtx3060-int8enc-sigbus-backtrace.txt`). It also fails on
  the laptop (SIGSEGV, also in `ggml_backend_vk_graph_compute`), so it is not
  specific to RADV. `--backend te=cpu` was not tried here.
- Qwen-Image 2.1 at the new recipe defaults (20 steps, CFG 6.0, euler),
  512x512, no vision file: exit 0, sampling 80.50 s, wall 88.4 s, clean apple
  (`desktop-rtx3060-qwen-image-2.1-defaults-512x512-20steps-cfg6.log`).
- Flux.3 klein UD-Q4_K_XL + flux2 VAE + Qwen3-VL-4B Q8_0, `--cfg-scale 1.0`,
  `euler`, no vision file. Engine prints `Version: Flux.3 Image Klein` and
  `running in Flux.3 FLOW mode`; auto-fit put everything on `Vulkan1`.

  | Run | Exit | Sampling | Wall | Image |
  | --- | --- | --- | --- | --- |
  | 256x256, 4 steps | 0 | 1.82 s | 4.8 s | apple |
  | 512x512, 16 steps | 0 | 11.71 s | 14.6 s | clean apple |
  | 512x512, 16 steps, `--ref-image` (the 512 apple), "make the apple green" | 0 | 24.31 s | 27.8 s | same apple, green |

- Not run: the gallery check with a non-edit model, and the AppImage check. Both
  need the app's window. Not downloaded or run: Flux.3 Q8_0, Qwen-Image 2.1
  Q4_K_M.

### Desktop, RTX 3060 (2026-10-27, engine master-1017-be48649)

Same machine, models and command lines as the 1015 runs above
(`test-reports/desktop-rtx3060-1017-*.log`). `--help` is unchanged apart from
the version line. All seven runs exit 0 and give the expected image.

| Run | Sampling | Wall |
| --- | --- | --- |
| Flux.3 klein 256x256, 4 steps | 2.14 s | 4.6 s |
| Flux.3 klein 512x512, 16 steps | 11.70 s | 14.2 s |
| Flux.3 klein 512x512, 16 steps, edit with `--ref-image` | 31.82 s (rerun: 24.79 s) | 35.0 s |
| Flux.3 klein 1024x1024, 16 steps | 55.24 s | 60.6 s |
| Qwen-Image 2.1 256x256, 4 steps, CFG 1 | 3.79 s | 9.8 s |
| Qwen-Image 2.1 512x512, 8 steps, CFG 1 | 10.80 s | 17.9 s |
| Qwen-Image 2.1 512x512, 8 steps, edit with `--ref-image` + mmproj | 12.62 s | 21.6 s |

Flux.3 at 1024x1024 stays entirely on `Vulkan1` (auto-fit: `--backend "vulkan1"`).

The user tested the 1.7.1 AppImage built on engine 1015: Flux.3 klein and
Qwen-Image 2.1 both generate and edit in the app.

### Desktop, RTX 3060 (2026-12-08, engine master-1204-682da3a, self-built)

First engine built by `scripts/build-engine.sh` (ubuntu:24.04 container,
6 min 39 s on the i7-12700; highest GLIBC symbol needed: 2.38). `--help`
dropped 32 flags MuchAI never emitted (PhotoMaker, IP-Adapter, PuLID,
`--skip-layers`/`--slg-scale`, `--high-noise-*`, `--increase-ref-index`,
`--timestep-shift`, ...) and gained `--max-ram`, `--autodl`, the DGL
`--script` options and others; every flag MuchAI emits is still declared.
Every run used `--backend vulkan1`, 256x256, 4 steps, Euler
(`test-reports/desktop-rtx3060-1204-*.log`).

| Run | encode | sample | Wall | Exit |
| --- | --- | --- | --- | --- |
| Z-Image Turbo Q8_0 (user-added model), CFG 1 | 2.29 s | 6.75 s | 10.8 s | 0 |
| Flux.3 klein UD-Q4_K_XL, CFG 1 | 1.64 s | 4.05 s | 6.8 s | 0 |
| Qwen-Image 2.1 Q4_K_M edit (`-r` + mmproj), CFG 4, 1st run | | | 18 s | **139** |
| same, 2nd run | 3.61 s | 3.35 s | | 0 |
| Qwen-Image 2.1 Q4_K_M text-to-image, CFG 4 | | | | 0 |
| same edit, CFG 1; and twice with an empty `__GL_SHADER_DISK_CACHE_PATH` | | | | 0 |

All images look right (apple prompts; the edit turned the apple green).

The one crash (exit 139, SIGSEGV) came **after** `1/1 images saved`: the log
ends with `NVVM compilation failed: 3`, and `coredumpctl` puts it in the NVIDIA
driver's SPIR-V compiler thread (`libnvidia-glvkspirv.so.620.70.10` <-
`libnvidia-glcore.so`), during process exit. The same command on the old
engine (`master-1017-be48649`) exited 0. Not reproduced in 4 reruns,
including 2 with a cold shader cache. MuchAI now treats a crash (killed by a
signal) after "N/N images saved" as a saved run and shows a plain note that the
driver crashed while closing; a crash before that line is still a failure.

### Desktop, RTX 3060 (2026-12-08, engine master-1204-682da3a): new catalog models

Krea 2 Turbo Q4_K_M (vantagewithai) with the Flux.3 pool's
`Qwen3VL-4B-Instruct-Q8_0.gguf` and `wan_2.1_vae.safetensors`; Qwen-Image 2.1
Turbo Q4_K_M (unsloth) with the Qwen-Image 2.1 pool, `--sigmas
qwen-image-2.1-turbo`. Both Euler, CFG 1, 8 steps, `--backend vulkan1`
(`test-reports/desktop-rtx3060-1204-{qturbo,krea,krea1024,qtedit}.log`).

| Run | encode | sample | decode | Wall | Exit |
| --- | --- | --- | --- | --- | --- |
| Qwen 2.1 Turbo 256x256, 1st run | 5.24 s | 3.39 s | 0.78 s | 14.3 s | **139** |
| Qwen 2.1 Turbo 256x256, 10 reruns (5 cold shader cache) | | | | | 0 |
| Qwen 2.1 Turbo 512x512 edit (`-r` + mmproj) | 4.27 s | 10.14 s | 2.08 s | 18.5 s | 0 |
| Krea 2 Turbo 256x256 | 1.75 s | 8.00 s | | 11.5 s | 0 |
| Krea 2 Turbo 1024x1024 | 1.87 s | 67.96 s | 4.58 s | 75.8 s | 0 |

All images right (apple; green-apple edit; lighthouse at sunset). Krea 2 at
1024x1024 stays entirely on `Vulkan1` (DiT 7090 MiB, encoder 4076 MiB, VAE
242 MiB).

The exit-139 run is the second NVIDIA driver crash at process exit, again
after `1/1 images saved`: the crashing thread is the driver's own shader
compiler (`libnvidia-gpucomp.so.620.70.10`, started from
`libnvidia-glcore`/`libnvidia-glvkspirv`) while the main thread is in the
driver's exit teardown (`libGLX_nvidia.so.0`). Both crashes were the first
run of a model on this engine (the second while a `-j8` engine build loaded
the CPU); 0 of 10 reruns crashed.

### Desktop, RTX 3060 (2026-12-10, engine master-1204-682da3a): two-picture edit

Qwen-Image 2.1 Q4_K_M with `--llm_vision` (mmproj F16) and two `--ref-image`
(Picture 1 = apple on a table, Picture 2 = pear on white, both 512x512 from
Flux.3 klein, 4 steps, CFG 1, seed 42). Prompt "add the pear from Picture 2 next
to the apple in Picture 1", 512x512, 8 steps, CFG 4, Euler, seed 42,
`--backend vulkan1` (`test-reports/desktop-rtx3060-1204-multiref*.log`, command
on the first line).

| Run | vae_encode | encode_prompt | sample | decode | Wall | Exit |
| --- | --- | --- | --- | --- | --- | --- |
| Flux.3 klein, apple | | | | | 11.3 s | 0 |
| Flux.3 klein, pear | | | | | 6.0 s | 0 |
| Qwen 2.1 edit, 2 pictures | 1.79 s + 0.43 s | 5.55 s + 0.79 s | 23.34 s | 3.76 s | 36.8 s | 0 |

The engine tags the pictures `<image1>`, `<image2>` in the prompt (log line
`parse '<|im_start|>system...`). Result: Picture 1's table and background are
kept and a pear is added beside the apple, so "Picture 2" was followed; the
model drew two pears and enlarged the apple (8 steps, Q4).

### Desktop, RTX 3060 (2026-12-11, engine master-1204-682da3a): agent endpoint

`npm run tauri dev` under Xvfb, endpoint on (Preferences → Agents), built-in
engine, `--backend vulkan1` from Preferences
(`test-reports/desktop-rtx3060-1204-mcp.log`).

| Check | Result |
| --- | --- |
| No token / with `Origin` header | 401 / 403 |
| `muchai_list_models`, `muchai_status`, `muchai_list_loras` | 5 models, RTX 3060, 12288 MB, engine 682da3a; z-image LoRAs only for z-image |
| curl `muchai_generate`, Flux.3 klein, 256x256, 4 steps, seed 11 | isError false, 4.7 s, 5 progress events, copied to `copy_to`, sidecar `origin: agent`, `last_request` unchanged |
| Claude Code 2.1.345, `claude mcp add` line from Preferences (project scope), then one `claude -p` | exit 0, 18 s, 6 turns; chose z-image-turbo-q8-0, 256x256 in 7.7 s, PNG in `./out` |
| Switch off in Preferences during a 1024x1024 Flux.3 klein run | listener closed at once; run finished 45 s later, isError false, image saved |

Default port 47860 failed twice with "Port 47860 is in use": it is inside
Linux's 32768-60999 range for outgoing ports, and the app's own dev-server
connections took it. The default is now 27860.

### Desktop, RTX 3060 (2026-12-11, engine master-1204-682da3a): 1.8.0 AppImage

`muchai_1.8.0_amd64.AppImage` from `scripts/build-appimage.sh`, extracted
(`--appimage-extract`) and run on Xvfb with its own config and gallery
folders. Status bar showed `v1.8.0`; Preferences → Engine showed
`master-1204-682da3a` (built-in); device GPU 1, RTX 3060.

| Run | Wall | Result |
| --- | --- | --- |
| Qwen-Image 2.1 Turbo Q4_K_M, two-picture edit, 1024x732, 8 steps, CFG 1, Euler, seed random | ~65 s (5 s polling) | right: pear from Picture 2 added to Picture 1; sidecar seed 2117538701, 2 reference images |
| Agent endpoint switched on in Preferences | | `Listening on 127.0.0.1:27860` |

### Laptop, AMD 8060S (2026-12-14, engine master-1204-682da3a): 1.8.1, reported by the user

First run of this engine on the laptop. Reported by the user, not logged by a
Claude session: no command line, timings or log lines.

| Run | Result |
| --- | --- |
| 1.8.1, Z-Image Turbo, text-to-image | works ("works well") |
| Generate while a model downloads | Generate was covered by the download toast; fixed on branch `download-status-bar` (status-bar task line) |

## Checklist for a new machine or release

Use models that suit the machine; the release-specific items come from
"Current release" above.

- [ ] `./scripts/build-engine.sh` succeeds (glibc floor check passes)
- [ ] Smoke test at 256x256 / 4 steps
- [ ] Same at 512x512 / 8 steps
- [ ] A model larger than the machine's VRAM (or memory budget): record the
      `auto-fit` placement lines and the time
- [ ] Each model family the release adds or changes, at the sizes above; for an
      edit-capable model, once without a reference image and once with one
- [ ] A non-edit model: the gallery entry shows no "Editing ..." row
- [ ] AppImage starts, loads the bundled engine, and generates
