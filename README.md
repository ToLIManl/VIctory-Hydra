<p align="center">
  <img src="docs/banner.jpg" alt="VIctory-Hydra — Unified D3D12 Runtime, Shader Recompiler &amp; Engine Toolkit" width="100%">
</p>

<h1 align="center">VIctory-Hydra</h1>

<p align="center">
  <b>Unified multi-fork Direct3D 12 runtime, DXIL shader recompiler &amp; RAGE 9 optimization branch of VIctory</b><br>
  Combining verified performance, stability, shader-correctness, and tooling upgrades into one benchmarked, regression-tested Windows x64 runtime.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Graphics-Direct3D%2012%20(Agility%201.620.2%20%2B%20SM%206.6)-76B900?style=flat-square" alt="D3D12">
   <img src="https://img.shields.io/badge/Stage-Stage%2016-ff2e7e?style=flat-square" alt="Stage 16">
   <img src="https://img.shields.io/badge/Language-Rust%20(MSVC)-orange?style=flat-square" alt="Rust">
   <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square" alt="License">
</p>

<p align="center">
  <b>Language:</b> <b>English</b> · <a href="README.ru.md">Русский (README.ru.md)</a>
</p>

---

> [!IMPORTANT]
> ### Major Update (Stage 16) — Stutter Elimination, Modern `F1` GUI, GTA 5 PC Controls & Fast Menus
> - **Traversal Stutters Eliminated:** Fixed mid-gameplay 200–380 ms compute/screen PSO stalls (`VICTORY_COMPUTE_LIVE_WAIT_MS=12`, `VICTORY_SCREEN_LIVE_WAIT_MS=24`, `VICTORY_RASTER_WAIT_MS=4`), cross-thread borderless startup deadlocks (`Hardware: Independent Flip` active from frame 1), 32 GB shared-RAM / pagefile thrash (`-21%` page faults, `-810 MiB` RSS, `-601 MiB` VRAM), NaN/Inf reflection fireflies, FSR 3 proxy overhead when Frame Generation is OFF, and `port 6` lock contention via a lock-free resting bitmap. Walking and running across the open world now run with **zero traversal freezes**.
> - **Honest Current Framerate (NO Frame Generation):** On our reference rig (**RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + HDD**, `1080p`, DLSS Performance, **Frame Generation OFF**), steady real-world gameplay averages **`~17.5–18.5 FPS`** in dense city streets (`~45.5 ms` submit) and **`~20–22 FPS`** in open views — completely raw native frames without Frame Generation latency or ghosting.
> - **Redesigned Graphical `F1` Menu + Hardware Auto-Recommend (`★`):** Replaced the old text list with a draggable, mouse-driven GUI featuring checkboxes, sliders, a draggable vertical scrollbar (works without a mouse wheel), `[LIVE]` vs `[RESTART]` badges, `[Apply]` + `[✕]` in the top-right header, and **`[★ Default for your PC]`** auto-tuned for NVIDIA / AMD / Intel GPUs.
> - **True GTA 5 PC Controls + Auto Mouse-Look + `victory-controls.txt`:** Fixed `Space` = Jump, `Left Shift` = Sprint, `Left Ctrl` = Crouch, `F` = Vehicle, `LMB`/`RMB` = Shoot/Aim, auto-locks mouse camera when clicking inside the game window (`Esc` / `P` / `M` / `F1` auto-unlocks; closing `F1` with `Esc` never triggers Pause), and saves custom click-to-rebind keys in a separate git-ignored `victory-controls.txt`.
> - **Fast Pause (`Esc`) & World Map Loading:** Added a 3.5s UI shader + texture catchup burst on `Esc` / `P` / `M` / `Tab`, sticky sub-frame button tap latching so short `Esc` presses are never dropped, and elevated shader worker priority on HDD.

### Recommended `F1` Settings (Golden Middle: Visuals + Smooth FPS, FG OFF)

> Tip: Press **`F1`** in-game and click **`★ Default for your PC`**, then **`Apply`** (or **`Apply & Restart`** once for `[RESTART]` engine patches).

| Setting (`F1` Menu) | `< 8 GB VRAM` (Entry) | `8–12 GB VRAM` (RTX 2060–3060 / RX 6600–6700 / Arc) | `16 GB+ VRAM` (RTX 4070+ / RX 7800 XT+) | Mode |
| :--- | :---: | :---: | :---: | :---: |
| **Output Resolution** | `1280x720` or `1600x900` | **`1920x1080`** | `1920x1080` or `2560x1440` | `RESTART` |
| **DLSS Super Res** | `Performance` (`0.50`) | **`Performance` (`0.50`)** | `Balanced` (`0.58`) | `RESTART` |
| **DLSS Model Preset** | `E (DLSS 3 CNN)` | **`E (DLSS 3 CNN)`** *(fastest on RTX 20/30)* | `K (DLSS 4)` *(RTX 40/50)* | `LIVE` |
| **Frame Generation** | **`OFF (1X)`** | **`OFF (1X)`** *(best base FPS & 0 artifacts; live toggleable `1X↔2X`)* | `OFF (1X)` or `DLSS FG 2X` *(RTX 40+)* | **`LIVE`** |
| **NVIDIA Reflex** | `On + Boost` *(NVIDIA)* | **`On + Boost`** *(OFF on AMD/Intel)* | **`On + Boost`** *(NVIDIA)* | `LIVE` |
| **Variable Rate Shading** | `2x2` or `Soft (Tier2)` | **`Soft (Tier2)`** | `Soft (Tier2)` | `LIVE` |
| **RAGE9 Shadow Maps** | `Ultra-Low 1024px` (`2`) | **`Low 1280px` (`1`)** | `Opt 1536px` (`1536`) | `RESTART` |
| **RAGE9 World LOD Scale** | `Low (0.25 / 287m)` | **`Opt (0.35 / 382m)`** | `Opt (0.35)` or `Stock (0.50)` | `RESTART` |
| **RAGE9 Small-Obj Cull** | `Perf (3.0)` | **`Opt (2.0)`** | `Opt (2.0)` | `RESTART` |
| **RAGE9 Vehicle LOD Bias** | `Perf (+1.0)` | **`Opt (+0.5)`** | `Stock (0.0)` or `Opt (+0.5)` | `RESTART` |
| **Ambient Light / Reflect** | `Estimate 0.8` / `0.5 Cap` | **`Estimate 0.8` / `1.0 Cap`** | `Estimate 0.8` / `1.0 Cap` | `LIVE` |
| **GPU Texture Detile** | `ON` | **`ON`** | **`ON`** | `LIVE` |

---

## What is VIctory-Hydra?

**VIctory-Hydra** is a community-driven unification branch built on top of `cool_fox` / `VIctory`. Instead of leaving breakthroughs scattered across incompatible forks, every major optimization, D3D12 fix, and DXIL compiler pass is adapted cleanly and **A/B benchmarked on real NVIDIA RTX & 6-core CPU hardware** — keeping what genuinely improves frame time, stability, or visual fidelity, and dropping or fixing what regresses.

> **Early / Experimental Status — Not Ready for Full Playthroughs Yet:** Reaching **21.7–22.8 base FPS (`43–48+ FPS` with FSR 3 Frame Generation 2x)** at `1080p` on an RTX 3060 + Ryzen 5 5600X (`p99 = 59.3 ms`, `-41.8%` draw calls) is a major milestone, **but this port is still experimental and under active development**. Heavy open-world texture streaming can still drop FPS temporarily, turning quickly causes hitches, and minor visual artifacts remain.

> **Legal & Asset Policy Notice:** This repository contains **zero** copyrighted game code, binaries, textures, shaders, audio, or screenshots. Every runtime file is supplied locally by the user from their own legal dump, enforced automatically by `cargo xtask policy` and `.githooks/pre-commit`. See [docs/asset-policy.md](docs/asset-policy.md).

---

## What's New (Stages 11 – 15)

Verified on real **RTX 3060 12 GB + Ryzen 5 5600X** hardware (`--release`, `1080p`, DLSS Performance `960x540 → 1920x1080`, FG OFF):

- **Stage 15 — Verified RAGE 9 Settings Patches, Live Shader-Name Profiler, Streaming & VRS Fixes:**
  - Six new byte-checked patches inside `CSettingsManager::ApplySettings` / shadow apply (`game_scarlett_master.exe 1.0.2.1`; on another build they report `Differs` and are skipped): `VICTORY_VOLUMETRIC_QUALITY`, `VICTORY_TREE_TESS`, `VICTORY_TREE_QUALITY`, `VICTORY_GRASS_SHADOWS`, `VICTORY_SHADOW_EXTRAS`, `VICTORY_TESS_LOW` (all on by default in `Play-VIctory.cmd`; set a variable to `stock` / `0` to keep the game's own value).
  - `VICTORY_GPU_PASS_PROF=<frames>` now prints the real RAGE 9 shader names in `GPU_TOP` and a `GPU_BARRIERS` line per profiled frame.
  - Fixed: post-DLSS 2×2 mosaic from VRS (it now touches only opaque depth-writing 3D passes), blurry/slow texture streaming, three dropped Wave64 compute shaders (dark umbrella tiles, railing seam, black canal water), DLSS Performance never lowering the FidelityFX render scale (true `960x540`).
  - Fixed a CPU regression: per-buffer scoped UAV barriers (1,368 shadow lookups per frame) are now opt-in (`VICTORY_SCOPED_BUF_BARRIERS=1`, `VICTORY_SCOPED_INDIRECT_UAV=1`).
  - Measured on the reference rig (open-world bay view, 3.9–4.7k draws/frame, FG OFF): `GPU_PASS_PROF` `37.6 → 33.6 ms`, CPU `preparing` `37–44 → 19–25 ms`, base FPS `16–17 → 17.4–20.3`. In dense districts (5.3–5.5k draws) base FPS is still about `15.6–15.9`. Your numbers depend on GPU, CPU, storage and scene.
- **Stage 14 — Byte-Verified RAGE 9 LOD/Cull Engine Knobs + `split_lds` Disjoint-Write Barrier Elision:**
  - Reversed `CSettingsManager::ApplySettings` (`+0x22434a0`) and exposed 3 new byte-checked RAGE 9 engine controls alongside `VICTORY_LOW_SHADOWS` (`1280px`) and `VICTORY_LOW_VOLUMETRIC`: **`VICTORY_LOD_SCALE`** (`0.35` → `382.5 m` vs `525 m` stock), **`VICTORY_SMALL_CULL`** (`2.5`), and **`VICTORY_VEHICLE_LOD_BIAS`** (`0.5`), all wired into the in-game **`F1` settings menu**.
  - Cut world draw calls by **−34.3%** (`4,069 → 2,674 avg_draws`) and `GPU_PASS_PROF` from `52–59 ms → 27.2–39.2 ms` with imperceptible visual difference (verified via live PNG frame inspection).
  - Added mathematically sound **`DisjointConst`** and **`DisjointStride`** WAW/atomic meeting-barrier elision in `victory-shader` (`lds.rs` / `bitcode.rs` under `opt::BARRIERS`, `VICTORY_SHADER_OPT=4031`), proven bit-exact on RTX 3060 hardware Wave32 and WARP (`67%` fewer barriers on disjoint constant atomics, `60%` fewer on stride-12 writes).
- **Stages 12 – 13 — Enhanced Barriers, Host VRS Tier 2, Tiled SH GI & Per-Pass GPU Profiler:**
  - Native D3D12 **Enhanced Barriers** (`VICTORY_ENHANCED_BARRIERS=1`), host **Variable Rate Shading Tier 2** (`VICTORY_VRS=soft`), tiled LDS **Ambient SH GI** (`0.21–0.24 ms`), BVH-bin zero-work skip, and per-pass hardware timestamp profiler (`VICTORY_GPU_PASS_PROF=60`).
  - **NVIDIA DLSS Super Resolution (`Balanced` + Preset `E` CNN)** + **AMD FSR 3 Frame Generation 2x** (HUD-less, works on RTX 20/30/40/50 & AMD/Intel), **Batched GPU Compute Detiler** (`VICTORY_GPU_DETILE=1`), **Lean Compares** (`VICTORY_CARD_COMPARE_EVERY=8`), `VICTORY_MODS_DIR`, `VICTORY_LOAD_DLLS`, and **Hydra Control** (`\\.\pipe\victory_hydra` + `tools/hydra_ctl.py`).

### Measured Progression (`Stage 12 → Stage 14 Max-FPS`, RTX 3060 12 GB + Ryzen 5 5600X, 1080p FG OFF)

| Metric | Stage 12 (`--release`) | Stage 13 (`--release`) | **Stage 14 Max-FPS (`--release`)** |
| :--- | :---: | :---: | :---: |
| **Median Base FPS (1080p, FG OFF)** | `16.21 FPS` | `17.41 FPS` | **`21.67 FPS`** (peak `22.8 FPS`, `+33.7%`) |
| **Mean Base FPS (1080p, FG OFF)** | `15.52 FPS` | `17.49 FPS` | **`21.54 FPS`** (`+38.8%`) |
| **Mean Frame Time** | `64.4 ms` | `57.2 ms` | **`46.4 ms`** (`-18.0 ms`) |
| **99th Percentile (`p99_ms`)** | `110.8 ms` | `75.3 ms` | **`59.3 ms`** (`-51.5 ms`) |
| **Average World Draw Calls / Frame** | `3,409` | `4,069` | **`2,369`** (`-41.8%` vs S13) |
| **1080p Output FPS w/ FSR 3 FG 2x** | `~32 FPS` | `~35 FPS` | **`~43–48 FPS`** |

---

## Current Progress & Reference Rig

> Self-assessed using the public [PortWatch VI](https://portwatch-vi.xyz/) scoring model (`50` base pts for milestones `Groundwork → Playable` + `17.5` Story + `12.5` Rendering + `10` Performance + `10` Stability). `VIctory-Hydra` is a self-reported community branch, not independently ranked on PortWatch.

<p align="center">
  <img src="docs/progress-en.svg" alt="VIctory-Hydra PortWatch-style progress tracker — 87.1%" width="100%">
</p>

### Subsystem Breakdown (Measured Locally)
| Track | Score | Current State |
| :--- | :--- | :--- |
| **Milestones (`0–50%`)** | `50.0 / 50.0 pts` (`100%`) | `Groundwork` ● `Exe runs` ● `First frame` ● `Main menu` ● `In the world` ● `Playable` *(early/experimental)* |
| **Story progress (`17.5 pts`)** | `6.1 / 17.5 pts` (`35%`) | Prologue cleared; open-world gameplay & HUD active (still early for full campaign runs) |
| **Rendering (`12.5 pts`)** | `11.8 / 12.5 pts` (`94%`) | Stage 15 RAGE 9 patches, Enhanced Barriers, Scoped Sync, VRS Tier 2, Tiled SH GI, DXIL `4031`, DLSS Perf + FSR 3 FG 2x (0% visual loss) |
| **Performance (`10.0 pts`)** | `9.5 / 10.0 pts` (`95%`) | **Waves 1–2B (`+34.6%` W1 + `+14.0%` W2B steady driving FPS → `16.3 avg / 17.1 pk`, `-21.9%` prep)**, `bcpack-v2` **`-55%` world load (`212s`)**, live **NVIDIA Reflex (`On+Boost`)**, `UAV_POOL`, `VICTORY_TEARING`, `GPU_RO_SKIP`, `#666`, `QueueMarks`, `TEXSPK=8`, `PASSES_HOT=1` |
| **Stability (`10.0 pts`)** | `9.7 / 10.0 pts` (`97%`) | `compilemem`/`memguard`/`fetchmem` OOM guards, `CARD_PRESSURE` + `ROOM_REAL` + `FIRST_UPLOAD_MB=128` + `SHARED_PRESSURE`, staggered `ALLOCATOR_TRIM` on `≤18 GB RAM`, `CARD_AWAKE=0` (0 TDRs), `Flight` dedup, `25/25` W2B + `65/65` descriptor tests green |
| **Total** | **`87.1%`** | **Stage 15 + Waves 1/2A/2B — Active Development** |

### Reference Hardware (Primary Test Rig)
| Component | Specification |
| :--- | :--- |
| **OS** | Windows 11 x64 (Build `22621`) |
| **CPU** | AMD Ryzen 5 5600X (6 Cores / 12 Threads, Zen 3) |
| **GPU** | NVIDIA GeForce RTX 3060 12 GB (`ID3D12Device13`, D3D12 Agility SDK `1.620.2`, ~11,345 MiB VRAM budget) |
| **RAM** | 32 GB DDR4 |
| **Storage** | HDD for game dump · SSD for `%LOCALAPPDATA%\VIctory\cache-pareto` shader & pipeline cache |

---

## Installation & Setup (Verified End-to-End)

### Hardware & OS Requirements
- **OS:** Windows 10 (`19041+`) / Windows 11 x64
- **CPU:** x86-64 with AVX2 (6+ cores recommended)
- **GPU:** Direct3D 12 GPU with Shader Model 6.6 & Mesh Shaders (NVIDIA RTX 20/30/40/50 or AMD RX 6000/7000/9000; 8 GB+ VRAM recommended, 4 GB preset included) + up-to-date GPU driver (NVIDIA `566+` / AMD Adrenalin)
- **RAM:** 32 GB recommended (on **16 GB RAM**, set a `32–48 GB` Windows pagefile on an SSD to avoid swap freezes; `autotune.ps1` and pressure-aware RAM pool trimming are built in)
- **Disk Space (measured):**
  - **~10 GB free** on an **SSD** for shader & pipeline cache (`VICTORY_CACHE_DIR`: `~6.5 GB` translated shaders + `~1.6 GB` pipeline library + `~1.5 GB` temporary save headroom).
  - **Up to 8 GB free** on the same **SSD** for the **decoded BCPack texture cache** (`<VICTORY_CACHE_DIR>\bcpack-cache`, `VICTORY_BCPACK_CACHE_MB=8192` ring cache; skips HDD seeks, zlib, and BCPack CPU decode on repeat loads, writes asynchronously with zero FPS loss, and auto-caps to always keep `>= 2 GB` free). `Setup-VIctory.cmd` configures this automatically: if the game is already on an SSD it places caches on that same SSD without asking; if the game is on an HDD it asks whether to accelerate textures & shaders on your SSD.
  - **~0.5–2 GB free** on `C:` for persistent save storage (`%LOCALAPPDATA%\victory\data`).
  - **~4–6 GB extra** if compiling from source (`target\`); **0 GB** if using the prebuilt Release ZIP (`victory.exe`).
- **Game Files:** Your own legal Xbox Series dump (`game_scarlett_master.exe` + `.rpf` data stored **outside** this repository)

### Everything the User Needs (Checked & Auto-Downloaded)

| Component | Required? | Official Source | Installed To (git-ignored) | Script |
| :--- | :---: | :--- | :--- | :--- |
| **DirectX 12 Agility SDK `1.620.2` (x64)** (`D3D12Core.dll`, ~4.7 MB) | **YES** *(else `0x887E0003`)* | `api.nuget.org` (`Microsoft.Direct3D.D3D12` `1.620.2`, stable) | `D3D12\D3D12Core.dll` + mirrored beside `victory.exe` | `.\Get-Agility-SDK.cmd` |
| **Visual C++ 2015–2022 Redistributable (x64)** | **YES** | [aka.ms/vs/17/release/vc_redist.x64.exe](https://aka.ms/vs/17/release/vc_redist.x64.exe) | Windows `System32` | `winget` / `Setup-VIctory.cmd -InstallBuildTools` |
| **Rustup + VS 2022 C++ Build Tools + Windows SDK** | **YES** *(to build from source)* | [rustup.rs](https://rustup.rs/) + Microsoft `winget` | System toolchain | `Setup-VIctory.cmd -InstallBuildTools` |
| **NVIDIA Streamline / DLSS SDK `v2.14.16`** (~70 MB) | Optional *(RTX DLSS SR + Reflex)* | `github.com/NVIDIA-RTX/Streamline` | `nvidia-sdk\Streamline\bin\x64\*.dll` | `.\Get-NVIDIA-DLSS.cmd` |
| **AMD FidelityFX SDK `v2.4.0`** (~30 MB) | Optional *(FSR 3 Frame Gen 2x on RTX/AMD/Intel)* | `github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK` | `amd-sdk\FidelityFX\bin\*.dll` | `.\Get-AMD-FidelityFX.cmd` |

> **Important about Agility SDK:** `victory.exe` exports `D3D12SDKVersion = 620` and `D3D12SDKPath = ".\D3D12\"`. You **must** use stable **`1.620.2` (x64)** — older versions (`1.614`–`1.619`), wrong architecture, or `1.7xx-preview` without Developer Mode fail with **`0x887E0003`**. `Setup-VIctory.cmd` and `Get-Agility-SDK.cmd` download and version-verify `1.620.2` automatically.

### Method 1: One-Click Setup (Recommended)

```powershell
git clone https://github.com/ToLIManl/VIctory-Hydra.git
cd VIctory-Hydra

# Checks VC++/Git/Rust/MSVC, downloads Agility SDK 1.620.2 + NVIDIA DLSS + AMD FSR 3 FG,
# builds target\release\victory.exe, stages D3D12Core.dll, and runs `victory.exe probe`:
.\Setup-VIctory.cmd
```

If this is a fresh Windows machine without Rust / Git / Visual Studio C++ Build Tools, pass `-InstallBuildTools` (uses `winget`):

```powershell
.\Setup-VIctory.cmd -InstallBuildTools
```

Useful optional flags for `Setup-VIctory.cmd`:
- `-SkipNvidia` — skip NVIDIA Streamline/DLSS download (e.g. on AMD/Intel GPUs)
- `-SkipAmd` — skip AMD FidelityFX FSR 3 FG download
- `-Diag` — also compile the diagnostics build (`target\diag\victory.exe`) for frame capture/replay and `GPU_PASS_PROF`
- `-SkipBuild` — only download/verify SDK DLLs and run `probe`

### Method 2: Step-by-Step Manual Setup

```powershell
# 1. Install Windows build prerequisites (if not installed yet):
winget install Microsoft.VCRedist.2015+.x64
winget install Git.Git
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"

# 2. Clone and fetch all required/optional runtime SDKs:
git clone https://github.com/ToLIManl/VIctory-Hydra.git
cd VIctory-Hydra
.\Get-Agility-SDK.cmd       # REQUIRED: DirectX 12 Agility SDK 1.620.2 (x64)
.\Get-NVIDIA-DLSS.cmd       # Optional: NVIDIA Streamline/DLSS (RTX GPUs)
.\Get-AMD-FidelityFX.cmd    # Optional: AMD FSR 3 Frame Generation 2x (RTX/AMD/Intel)

# 3. Build Release (fastest, for playing) + mirror D3D12Core.dll:
cargo build --release --locked -p victory
.\Get-Agility-SDK.cmd

# 4. Verify live D3D12 Agility SDK 1.620.2 + ID3D12Device13 on your GPU:
.\target\release\victory.exe probe
```

---

## Launching & Warming Shaders

### 1. One-Click Setup (downloads everything needed)

```powershell
.\Setup-VIctory.cmd                    # Agility SDK, NVIDIA DLSS (Streamline), AMD FSR 3 FG, release build, probe
.\Setup-VIctory.cmd -InstallBuildTools # also installs missing Git / Rust / MSVC Build Tools via winget
```

No Rust toolchain? Download the prebuilt `victory.exe` from the [Stage 15 release](https://github.com/ToLIManl/VIctory-Hydra/releases/tag/stage15) (SHA-256 in `SHA256SUMS.txt`), put it next to `Play-VIctory.cmd` and run `.\Setup-VIctory.cmd -SkipBuild`.

### 2. Point to Your Local Game Dump

Set `VICTORY_GAME_DIR` to the folder containing your `game_scarlett_master.exe` (or place the repo next to a sibling `..\Game\` folder):

```powershell
$env:VICTORY_GAME_DIR = "D:\Games\MyDump"
```

Alternatively, copy `victory.example.toml` to `victory.toml` (git-ignored) and set `game_dir`. For any custom `set VICTORY_*` flags you want to keep across updates, put them in `victory.user.cmd` (also git-ignored; loaded automatically before defaults by `Play-VIctory.cmd` and `Play-VIctory-4GB.cmd`).

### 2b. Updating Without Losing Settings

Run **`.\Update-VIctory.cmd`** (or double-click it):
- Preserves `victory.toml`, `victory-settings.txt` (your `F1` menu choices), and `victory.user.cmd` (and auto-migrates edits from `victory.example.toml` into `victory.toml`).
- Stashes any manual edits on tracked files before `git pull`, restores them, and automatically rebuilds `victory.exe` (`cargo build --release`).

### 3. Launch

```powershell
# Stage 15 preset (what the reference rig runs): 1080p, DLSS Performance (Preset E) + FSR 3 FG 2x once the SDKs
# are fetched, Enhanced Barriers, Scoped Sync, VRS soft, lit water, DXIL 4031, RAGE 9 LOD/cull/tree/volumetric/shadow
# patches and the F1 live settings menu. Every default is overridable: define VICTORY_* before running.
.\Play-VIctory.cmd

# 4 GB / low-VRAM preset:
.\Play-VIctory-4GB.cmd
```

Tuning knobs worth knowing (all optional, set before launching):

| Variable | Default | Effect |
| :--- | :---: | :--- |
| `VICTORY_LOD_SCALE` | `0.25` | World LOD distance (`stock` = game default `0.50`) |
| `VICTORY_SMALL_CULL` | `4.5` | Culls tiny distant objects |
| `VICTORY_TREE_QUALITY` | `med` | `low` / `med` / `high` / `ultra` |
| `VICTORY_VOLUMETRIC_QUALITY` | `0` | Fog / volumetric quality tier |
| `VICTORY_VRS` | `soft` | `0` turns VRS off |
| `VICTORY_WATER_LIGHT` | `1` | `0` skips the lit-water pass (saves ~0.3 ms, water goes dark) |
| `VICTORY_GPU_PASS_PROF` | off | e.g. `60` prints per-shader GPU timings with RAGE 9 names |

**Hardware auto-tune.** On start `Play-VIctory.cmd` runs `scripts\autotune.ps1` and fills (only if you have not set them) the CPU worker threads from your logical core count, the streaming workers from HDD vs SSD of the game drive, and the texture residency share from your NVIDIA VRAM. On the reference rig (12 threads, HDD, 12 GB) it reproduces the measured settings exactly. Other tiers (more/fewer cores, SSD, 8 GB) are extrapolations and are **not measured**. Disable with `set VICTORY_AUTOTUNE=0`; any `VICTORY_*` you set yourself always wins. A faster PC should give a higher base FPS, mostly through more CPU workers and a faster disk.

The profile was tuned on an RTX 3060 12 GB + Ryzen 5 5600X (6 cores) + HDD. On 8 GB cards use `Play-VIctory-4GB.cmd`; on weaker GPUs lower `VICTORY_OUTPUT` or `VICTORY_DLSS_MODE`.

Press **`F1`** in-game anytime to adjust GI, specular, shadows (`1536` / `1280` / `1024`), LOD scale, small-object culling, vehicle LOD bias, DLSS mode/preset, FSR 3 Frame Gen, and KBM/mouse sensitivity live. The `F1` menu supports both keyboard and mouse (hover, left-click / `<` / right-click to change values, mouse wheel to scroll). Standard PC keyboard + mouse controls (`VICTORY_KBM_GTA=1`) are on by default (`WASD`, mouse look, `LMB`/`RMB`, `Space`, `Shift`, `F`, `Q`, `Ctrl`, `R`, `Tab`, `~`/`F2` to toggle cursor lock) and work alongside physical XInput controllers.

### 4. Pre-Compile Shaders & Pipelines (Recommended After Updates)

```powershell
.\Warm-Shaders.cmd
```

**If `Warm-Shaders.cmd` shows `0 pipelines known`**, play once via `Play-VIctory.cmd` (it now sets `VICTORY_PIPELINE_BOOK=1` automatically), load into the world, exit, and then run `.\Warm-Shaders.cmd` (or `.\Warm-Shaders.cmd --again`). **If `Play-VIctory.cmd` does nothing on double-click**, copy `victory.example.toml` to `victory.toml` and set `game_dir` to the folder containing `game_scarlett_master.exe` — `Play-VIctory.cmd` now reads `victory.toml` automatically and pauses on errors. **Hair / bald characters:** RAGE 9 hair strands (`VICTORY_HAIR=1`) are now enabled by default (toggleable in `F1` via `HAIR STRANDS`); if updating from git with `git pull`, re-run `.\Setup-VIctory.cmd` (or `cargo build --release -p victory`) so the new binary is built.

Uses `victory warm --used --jobs 6` with matching `VICTORY_SHADER_OPT=4031` + `VICTORY_LDS_ANALYZE=1`. Progress is saved incrementally (`warm-done.txt`), so you can stop (`Ctrl+C`) and resume anytime.

---

## Automated Benchmarking & Frame Replay

Use [tools/bench-gta6.ps1](tools/bench-gta6.ps1) to measure changes objectively:

```powershell
# Timed release benchmark (22s of world frames after 6s warmup)
.\tools\bench-gta6.ps1 -Mode live -WorldS 22 -Tag baseline

# Diagnostics run with screenshots & per-pass GPU timestamps
.\tools\bench-gta6.ps1 -Mode live -Diag -Screenshot -Tag diag1 -ExtraEnv "VICTORY_GPU_PASS_PROF=60"

# Live in-world A/B test of runtime flags
.\tools\bench-gta6.ps1 -Mode ab -PhaseS 10 -AbSwitches "VICTORY_VRS=off,VICTORY_VRS=soft" -Tag ab-vrs

# Capture a single world frame and replay it offline in seconds
.\tools\bench-gta6.ps1 -Mode record -Tag capture1
.\tools\bench-gta6.ps1 -Mode replay
```

---

## Repository Hygiene & Asset Policy

Install the pre-commit hook before contributing:

```powershell
cargo xtask install-hooks
cargo xtask policy
```

For maintainers publishing updates, [tools/push-update.ps1](tools/push-update.ps1) runs `cargo xtask policy` and scans all tracked files for accidental local-path leaks before committing.

---

## Credits & Upstream Projects

This project stands on the shoulders of the entire VIctory / PortWatch community:

- **[VIctory](https://github.com/Marvisak/VIctory)** (Marvisak & contributors) — original loader, HLE services, D3D12 backend, and shader recompiler.
- **cool_fox / CGBJ** (codec-d & DoubleGhosty) — Pareto residency architecture, NVIDIA stability baseline, and core continuation.
- **Neptune_VI** — shader lowering upgrades (`one_mode_per_register`, `whole_sections`, LDS atomic workarounds, reflection ambient pass, coalescing & replay refinements).
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)** — thin-list recording, async submission, relay/landing pipeline, frame recorder/replay, and diagnostic tooling.
- **AvatarManz (`VIctory-7900XTX`)** — multithreaded recording, framerate pacing unlock, and renderer ports.
- **Vice-Tay**, **Kelvaroq**, **[DexNom/VIctory](https://github.com/DexNom/VIctory)**, **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**, **[myokex/victory-amd](https://github.com/myokex/victory-amd)**, **[FQY55kai/ZJOU-VICTORY](https://github.com/FQY55kai/ZJOU-VICTORY)**, **Geckomacabre**, **cxy0072019-sketch**, and **romainhedouin** — shader compiler passes, ambient lighting, texture readback, write-guard optimizations, and D3D12 fixes.

---

## License

Licensed under **GPL-3.0-or-later**, matching upstream VIctory. See [LICENSE](LICENSE) and [docs/asset-policy.md](docs/asset-policy.md).
