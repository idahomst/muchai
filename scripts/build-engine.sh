#!/usr/bin/env bash
# Build the pinned stable-diffusion.cpp Vulkan engine from source, inside an
# ubuntu:24.04 container, into src-tauri/binaries/engine/.
#
# WHY WE BUILD IT OURSELVES: from ~2026-11-03 (after master-1043-3be2378)
# upstream's Linux release is built on Ubuntu 26.04 and needs glibc 2.43. It
# does not start on Debian 13 (2.41) or Ubuntu 24.04 (2.39):
#   "version `GLIBC_2.43' not found (required by libstable-diffusion.so)".
# A Linux binary runs on the glibc it was built against and every newer one,
# so building on ubuntu:24.04 (glibc 2.39) gives an engine that runs on
# Debian 13, Ubuntu 24.04..26.10+ and current Fedora/Arch. The build fails if
# any produced file needs more than GLIBC_FLOOR.
#
# Bump ENGINE_REV + ENGINE_TAG together when intentionally upgrading (also bump
# BUILTIN_ENGINE_TAG in src-tauri/src/engine_release.rs; a test enforces it),
# refresh src-tauri/fixtures/sd-help.txt, and re-verify a real generation.
# ENGINE_TAG is upstream's release tag for the same commit, so the in-app
# updater's tag comparison keeps working.
#
# Requires: docker. First run takes a while (image + full build); the source
# checkout and build tree are cached under $CACHE. JOBS=<n> limits compile
# parallelism (default: all cores; each job can take ~1-2 GB of RAM).
#
# ---- History (from the former scripts/fetch-engine.sh) ------------------------
# Why it is pinned: the engine (sd-cli + its .so siblings) is git-ignored and
# provisioned out-of-band, so nothing in the repo used to record *which* build
# was in place. An older build (commit 7b5f34d) had broken FLUX support: it
# produced a constant, input-independent image (a flat "yellow square") on both
# Vulkan and CPU regardless of prompt/steps/CFG. Commit b290693 fixes it. Pin
# the known-good revision here so a fresh checkout / CI / release build can never
# silently regress to a broken engine again.
#
# 2026-08-10: bumped b290693 -> bfbef5b. b290693 has a use-after-scope bug in
# prepare_image_generation_embeds (`empty_ref_images` declared inside the
# `if (use_ref_latent_img_cfg)` block, pointer read after it), taken by every
# run with CFG > 1 AND at least one reference image — i.e. every instruction
# edit. Fixed by leejet/stable-diffusion.cpp#1813 (b8bf676). bfbef5b is the
# build verified by hand through the in-app engine updater.
#
# 2026-10-23: bumped bfbef5b -> fd21ecf, for Qwen-Image-2.1 support. MuchAI now
# targets this engine only: weight placement is left to its default
# `--auto-fit on`, and the flags it removed or deprecated (`--stream-layers`,
# `--diffusion-fa`) are no longer emitted. Older engines are not supported.
#
# 2026-10-26: bumped fd21ecf -> e41fbcf. Same flag surface as fd21ecf (every
# flag MuchAI emits present, none removed); `--prediction` only gained values.
#
# 2026-10-27: bumped e41fbcf -> be48649 for the FLUX.3 fix (segmented
# execution, #2224) and a GGUF metadata-loading fix (#2223).
#
# 2026-12-08: master-1017-be48649 -> master-1204-682da3a, now built from source
# (see above). Adds --sigmas presets (Qwen-Image 2.1 Turbo), interleaved vision
# image prompts (#2341) and the Qwen edit reference resize fix (#2433).
set -euo pipefail

# --- Pinned engine revision (leejet/stable-diffusion.cpp) ----------------------
ENGINE_REV="682da3a5331d58b9b2a42e5374cfef77227441b7"
ENGINE_TAG="master-1204-682da3a"
ENGINE_REPO="https://github.com/leejet/stable-diffusion.cpp"
GLIBC_FLOOR="2.39"
IMAGE="muchai-engine-builder:ubuntu24.04"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="$ROOT/src-tauri/binaries/engine"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/muchai-engine-build"
JOBS="${JOBS:-$(nproc)}"
mkdir -p "$CACHE"

echo ">> building engine ${ENGINE_TAG} (${ENGINE_REV})"

echo ">> preparing builder image ${IMAGE}"
docker build -q -t "$IMAGE" - <<'DOCKERFILE' >/dev/null
FROM ubuntu:24.04
RUN apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      build-essential cmake git ca-certificates libvulkan-dev glslc spirv-headers libssl-dev \
 && rm -rf /var/lib/apt/lists/*
DOCKERFILE

echo ">> compiling (cache: $CACHE)"
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/work -e REV="$ENGINE_REV" -e REPO="$ENGINE_REPO" -e JOBS="$JOBS" \
  -v "$CACHE:/work" -w /work "$IMAGE" bash -euo pipefail -c '
    if [ ! -d src/.git ]; then git clone -q "$REPO" src; fi
    cd src
    git fetch -q origin
    git checkout -q --force "$REV"
    git submodule update -q --init --recursive
    rm -rf ../build && mkdir ../build && cd ../build
    cmake ../src -DCMAKE_BUILD_TYPE=Release \
      -DSD_BUILD_SHARED_LIBS=ON -DSD_VULKAN=ON -DGGML_NATIVE=OFF -DSD_BUILD_SHARED_GGML_LIB=ON \
      -DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON \
      -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON -DCMAKE_INSTALL_RPATH="\$ORIGIN" \
      -DSD_OPENSSL=ON -DOPENSSL_USE_STATIC_LIBS=TRUE -DCMAKE_REQUIRE_FIND_PACKAGE_OpenSSL=TRUE \
      -DSD_SERVER_BUILD_FRONTEND=OFF > ../cmake.log
    cmake --build . --config Release -j"$JOBS" > ../build.log 2>&1 || { tail -40 ../build.log; exit 1; }
    rm -rf ../out && mkdir ../out
    cp -a bin/. ../out/
    cp ../src/ggml/LICENSE ../out/ggml.txt
    cp ../src/LICENSE ../out/stable-diffusion.cpp.txt
    cp ../src/thirdparty/libwebm/LICENSE.TXT ../out/libwebm.txt
    cp ../src/thirdparty/libwebp/COPYING ../out/libwebp.txt
    cp /usr/share/doc/libssl-dev/copyright ../out/openssl.txt
  '

# Stage next to DEST and swap only after every check passes: a build that
# fails a check must not replace the engine that is there now.
STAGE="$(mktemp -d "$ROOT/src-tauri/binaries/.engine-stage.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT
cp -a "$CACHE/out/." "$STAGE/"
# Drop the standalone server we don't ship (the app only spawns sd-cli); keep the
# license/version .txt files for provenance and MIT compliance.
rm -f "$STAGE/sd-server"
chmod +x "$STAGE/sd-cli"

echo ">> checking the glibc floor (<= ${GLIBC_FLOOR})"
"$ROOT/scripts/check-glibc-floor.sh" "$STAGE" "$GLIBC_FLOOR"

echo ">> verifying the built engine reports the pinned revision"
# --version may exit non-zero on some builds, so ignore its status and assert
# on the text. Captured in full first: piping sd-cli straight into head could
# SIGPIPE it, which pipefail + set -e would turn into a spurious abort.
version_out="$("$STAGE/sd-cli" --version 2>&1 || true)"
got="$(printf '%s\n' "$version_out" | head -1)"
if ! printf '%s\n' "$got" | grep -q "commit ${ENGINE_REV:0:7}"; then
  echo "ERROR: built engine does not report commit ${ENGINE_REV:0:7}" >&2
  echo "       got: $got" >&2
  exit 1
fi

echo ">> installing into $DEST"
rm -rf "$DEST"
mv "$STAGE" "$DEST"
trap - EXIT

echo ">> done: $got"
echo "   engine installed at $DEST"
