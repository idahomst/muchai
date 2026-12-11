# MuchAI

**Make and edit images, right on your own machine.**

MuchAI is a local, offline desktop app for generating images from text and
editing the ones you already have. It wraps
[stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp) in a
simple GUI: pick a model, type a prompt, press Generate. Nothing leaves your
computer.

The name MuchAI is a combination of the surname Mucha and AI. [Alfons
(Alphonse) Mucha](https://en.wikipedia.org/wiki/Alphonse_Mucha) was a Czech
painter, illustrator, and graphic artist. Living in Paris during the Art
Nouveau period.

![MuchAI main window](docs/screenshots/main-dark.png)

## Motivation
My goal was to bring an application to Linux that was just as “simple” as 
[DrawThings](https://drawthings.ai) for macOS and Windows.

During development, it became clear that relying solely on models from 
HuggingFace or Civitai wouldn’t be so easy, and that it places greater 
demands on users in terms of their knowledge of the models. However, a model 
catalog could be helpful to get started.

Support for LoRA, instruction-based editing and coding agents has since
landed, along with a layout of its own: the picture fills the window, the
prompt gets the full width under it, and every setting stays in view.


## Features

- **Text-to-image generation**, fully local and offline.
- **Model library with curated downloads** — hardware-aware starter models rated
  for your VRAM, plus paste-a-URL for your own.
- **Instruction editing** — drop in a photo, say what to change ("make the sky
  stormy"), and get that change rather than a fresh picture. The output size is
  matched to your image, and you can edit the result again to keep refining.
- **Several pictures in one edit** — attach up to 3 and refer to them by number
  ("add the car from Picture 2 to Picture 1"). Picture 1 is the one being
  edited.
- **Coding agents can use it** — switch on the local endpoint in Preferences
  and Claude Code or Opencode can make images for the project they are
  building, with any of your models and LoRAs. It listens on this computer
  only and needs a token.
- **LoRA** — stack fine-tunes on a base model and dial each one's strength. Paste
  a Civitai link and the name, base model and trigger words come with it.
- **Live preview** — watch a rough draft form as it generates, so you can cancel
  early when the composition is wrong.
- **In-app engine updates** — MuchAI checks for new stable-diffusion.cpp builds,
  shows you what changed, and installs one on request where your system can run
  it (upstream's builds need glibc 2.43). The pinned build it ships with always
  stays available to fall back to.
- **Runs on GPU or CPU** — Vulkan backend across NVIDIA / AMD / Intel, with a CPU
  fallback.
- **Live resource monitor** — GPU / VRAM / CPU / RAM usage while you work.
- **Dark and light themes.**

## Screenshots

| | |
|---|---|
| ![Main window, light theme](docs/screenshots/main-light.png)<br>Main window (light theme) | ![Add a model](docs/screenshots/add-model.png)<br>Add a model from the curated catalog or a URL |
| ![Edit a model](docs/screenshots/edit-model.png)<br>Edit a model's components and defaults | ![Preferences](docs/screenshots/preferences.png)<br>Preferences |
| ![Editing with two pictures](docs/screenshots/multi-edit.png)<br>Editing with two pictures | ![Agents in Preferences](docs/screenshots/agents.png)<br>Letting coding agents use MuchAI |

## Guides

- **[Making your first picture](docs/guide-basics.md)** — a walkthrough for
  someone who has never used an image generator. Start here.
- **[Getting more out of MuchAI](docs/guide-advanced.md)** — model families,
  quantization, fitting a model in memory, LoRAs, editing, devices, and
  using MuchAI from a coding agent.

Both ship inside the app as well: press <kbd>F1</kbd> and pick one.

## Requirements

- Linux x86_64.
- A Vulkan-capable GPU (NVIDIA / AMD / Intel) — or run on CPU (slower).
- glibc 2.39 or newer (Debian 13, Ubuntu 24.04, Linux Mint 22 or later).

## Install

### Download (recommended)

Grab the latest `muchai_*_amd64.AppImage` from the
[Releases](https://github.com/idahomst/muchai/releases) page, make it
executable, and run it:

```bash
chmod +x muchai_*_amd64.AppImage
./muchai_*_amd64.AppImage
```

### Build from source

Prerequisites: a [Rust toolchain](https://www.rust-lang.org/tools/install),
[Node.js](https://nodejs.org) (18+), and the system libraries Tauri needs
(WebKitGTK etc. — see the [Tauri Linux setup guide](https://tauri.app/start/prerequisites/)).

```bash
npm install
bash scripts/build-engine.sh   # builds the pinned stable-diffusion.cpp engine (needs Docker)
npm run tauri dev              # run in development
# or build a release AppImage:
bash scripts/build-appimage.sh
```

## A note on models

MuchAI runs open model weights that each carry **their own license** — some are
restricted to non-commercial use. MuchAI does not grant you any rights to the
models; respecting each model's license is your responsibility.

## Acknowledgements

- **Image engine:** [stable-diffusion.cpp](https://github.com/leejet/stable-diffusion.cpp)
  by leejet & contributors — the Vulkan/ggml engine that renders every image.
- **Built with:** [Tauri](https://tauri.app), [Svelte](https://svelte.dev),
  [Vite](https://vite.dev), and [Rust](https://www.rust-lang.org).
- **Models:** thanks to [Hugging Face](https://huggingface.co) and its community
  for the open models MuchAI can download and run.
- **Inspired by:** [Draw Things](https://drawthings.ai) and
  [Neural-Pixel](https://github.com/Luiz-Alcantara/Neural-Pixel).
- **Developed by:** Claude Opus (Anthropic) — designed & built with Claude, for
  Martin Stepanek.

## License

[MIT](LICENSE) © 2026 Martin Stepanek.
