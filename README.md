<p align="center">
  <img src="docs/banner.jpg" alt="VIctory-Hydra — Unified D3D12 Runtime, Shader Recompiler &amp; Engine Toolkit" width="100%">
</p>

<p align="center">
  <a href="https://portwatch-vi.xyz/lab/#report/victory-hydra" target="_blank">
    <img src="docs/portwatch-report-en.svg" alt="PortWatch VI Lab — Report a Test for Victory Hydra 3.0" width="100%">
  </a>
</p>

<h1 align="center">🔥 Victory Hydra 3.0 (Stage 21) — MASSIVE ENGINE OVERHAUL 🔥</h1>

<p align="center">
  <img src="https://img.shields.io/badge/MASSIVE_UPDATE-3.0_(Stage_21)-d90429?style=for-the-badge" alt="MASSIVE UPDATE 3.0">
  <img src="https://img.shields.io/badge/%2B150%2C000_LINES_OF_CODE_ADDED!-2ea043?style=for-the-badge" alt="+150,000 Lines of Code Added">
  <img src="https://img.shields.io/badge/Native_FPS-25%2B_FPS_(NO_Frame_Gen!)-ff7b00?style=for-the-badge" alt="25+ FPS Native">
  <img src="https://img.shields.io/badge/Warm_Boot-~10_Seconds-ffd000?style=for-the-badge" alt="10s Warm Boot">
  <img src="https://img.shields.io/badge/Hardware_RT-DXR_1.1_(Experimental)-ff2442?style=for-the-badge" alt="Experimental DXR 1.1 RT">
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square" alt="Platform">
  <img src="https://img.shields.io/badge/Graphics-Direct3D%2012%20(Enhanced%20Barriers%20%2B%20SM%206.6)-76B900?style=flat-square" alt="D3D12">
  <img src="https://img.shields.io/badge/Shader_Compile-48%25_Faster_(1.92x)-00c853?style=flat-square" alt="48% Faster Shaders">
  <img src="https://img.shields.io/badge/Language-Rust%20(Thin--LTO%20%2B%20rust--lld)-orange?style=flat-square" alt="Rust">
  <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue?style=flat-square" alt="License">
</p>

<p align="center">
  <b>Language:</b> <b>English</b> · <a href="README.ru.md">Русский (README.ru.md)</a> · <a href="CHANGELOG.md">📜 Full Changelog</a>
</p>

<p align="center">
  <img src="docs/progress-en.svg" alt="Victory Hydra 3.0 Stage 21 MASSIVE UPDATE Progress Tracker — 90.0%, 25+ FPS Native" width="100%">
</p>

<p align="center">
  <a href="#prerequisites"><img src="https://img.shields.io/badge/%E2%9A%A0%EF%B8%8F_Requirements-Check_First-d90429?style=for-the-badge" alt="Requirements"></a>
  &nbsp;
  <a href="#quick-start"><img src="https://img.shields.io/badge/%E2%9A%A1_Quick_Start-Install_v3.0-ff7b00?style=for-the-badge" alt="Quick Start"></a>
  &nbsp;
  <a href="https://github.com/ToLIManl/VIctory-Hydra/releases/latest"><img src="https://img.shields.io/badge/%E2%AC%87%EF%B8%8F_Download-v3.0_Stage_21_ZIP-ffd000?style=for-the-badge" alt="Download v3.0 ZIP"></a>
  &nbsp;
  <a href="#build-from-source"><img src="https://img.shields.io/badge/%F0%9F%9B%A0_Compile-Build_From_Source-00d2ff?style=for-the-badge" alt="Build From Source"></a>
  &nbsp;
  <a href="CHANGELOG.md"><img src="https://img.shields.io/badge/%F0%9F%93%9C_Changelog-Full_History-00b894?style=for-the-badge" alt="Full Changelog"></a>
</p>

---

> [!TIP]
> ```diff
> + +150,000 lines of code added in Victory Hydra 3.0!
> ```

> [!CAUTION]
> ### 🚨 MASSIVE UPDATE — Victory Hydra 3.0 (Stage 21) REPLACES ALL PREVIOUS v2.x BUILDS!
> **Every previous release (`v2.1 Stage 18` and earlier) is now OUTDATED and NOT RECOMMENDED.**
>
> `v3.0` is a ground-up runtime & renderer generational leap:
> - **Stable `25+ FPS` NATIVE (WITHOUT Frame Generation!)** on an **RTX 3060 12 GB + Ryzen 5 5600X + HDD** (up to **28–35 FPS** on highways/bridges, and **~50+ FPS** with FSR 3 / DLSS Frame Generation `2×`!).
> - **~10-second warm boot** straight into the live 3D world (down from ~30s in v2.1 and 2–4+ min in v2.0).
> - **`−48%` (`1.92×` faster) shader translation & prewarming** (`#1769` + `#687`).
> - **Experimental Hardware Ray Tracing (`DXR 1.1` `RayQuery`)** toggleable directly inside the `F1` menu (OFF by default).
> - **New Interactive Setup Wizard (`Setup-VIctory.cmd`)** — choose between the **Creator's Verified Config** or **Experimental Auto-Tune for Your PC** (tunes both `F1` settings and `.cmd` engine flags, reversible anytime!).

> [!WARNING]
> ### ⚡ TWO ESSENTIAL TIPS BEFORE PLAYING v3.0
> 1. **ALWAYS run `Warm-Shaders.cmd` once before launching!** Our new v3.0 translator is **nearly 2× faster (`−48%`)**, so precompiling shaders finishes much quicker than in v2.x — **if you skip it, the game WILL lag and stutter heavily** while shaders compile mid-gameplay! Once warmed, every future launch takes **~10 seconds**.
> 2. **Use a Post-Prologue Save (Recommended):** Starting from a save already past the prologue gives the cleanest, smoothest open-world experience right away (importable via `F1 → IMPORT SAVE` or `%LOCALAPPDATA%\VIctory\data\7952987A\saves`).

---

## 🔥 What Changed in v3.0 (Short Summary)

*For the full engineering breakdown, see **[CHANGELOG.md](CHANGELOG.md)** and the **[v3.0 GitHub Release Notes](https://github.com/ToLIManl/VIctory-Hydra/releases/latest)**.*

- **🚀 Complete `larp v1.2` S0–S16 Engine Core:** replaced legacy workarounds with deferred view-slot freeing, 128 MiB placed heaps, 2nd DIRECT+COPY queues, **D3D12 Enhanced Barriers (`ID3D12Device10`)**, C++17 AMD **D3D12 Memory Allocator (`texheap`)**, `bufobj`/`wcdemand`, `heapfeed` (fixing boat freezes), **8 parallel subrender recording threads** (`THIN=0`, ~1.1 ms latency), 21 non-RT HLSL replacements, and the **S12 per-PSO binary blob cache** (~10s warm boot).
- **⚡ Nearly 2× Faster Shaders (`−48%`):** ported `#1769` fast bit-exact DXIL lowering + `#687` single-flight cache deduplication (`180.2s → 93.9s` on 1,000 real shaders) with 100% cache compatibility.
- **🌟 Experimental Hardware Ray Tracing (`DXR 1.1`):** toggleable right inside `F1` → *Experimental* (OFF by default). Uses lazy RT PSO compilation (`62,349 → 5,251` startup PSOs), a `2.0 ms/frame` CPU BVH build budget, and a 16 MiB BLAS slab pool when ON; cleanly disables BVH + opaque ray-miss when OFF so there are **no purple reflection sparkles** while keeping **clean ocean & canal water**.
- **🎨 Major Visual & Shadow Fixes:** integrated Wave32 `#1691` shadow/reflection fixes + upstream **PR `#2586`** (10 remaining `CS_ShadowRenderTiled*` shaders in `LanePairs`, toggleable via `VICTORY_LS_TILED_SHADOW_PAIRS`), `TV_GenerateTiles` clean water, and `VICTORY_QUAD_BASE_FALLBACK=0` default (eliminating night shadow trails).
- **🧊 Streaming, Stutter & Collision Fixes:** fixed the `Auto-Tune.ps1` bug that silently dropped the RAGE 9 streaming pool to `3977 MiB` on 1080p — full **`6224 MiB` Series X streaming pool** is now truly active (fixing blurry roads and bridge-seam LOD pop-in); DirectStorage `Signal`/`Event`/`Status` marks are now **100% non-blocking** on full queues (`#1549` HOL bypass + narrowed `COLL_PRIO` so urgent `class=2` is tight instead of 91% flooded); `FRAMEGEN` now **auto-enables `ASYNC_SUBMIT=1`** cleanly on startup.
- **📊 Live `F3` S16 Performance Panel & Live Input Prompts:** cycle `F3` between **Compact / Full / Off** with real-time `FPS`, frametime, VRAM/STRM/FREEH, and `LIMIT: GPU / CPU / SHADERS` bottleneck indicator; live **Gamepad ↔ Keyboard/Mouse** icon auto-switching (`GTA 5` KBM layout + custom rebinds).
- **🧭 New v3.0 Interactive Setup Wizard (EN / RU):** auto-detects your Windows language (with live EN/RU switch), probes your GPU/VRAM/ReBAR/CPU/RAM/Pagefile/SSD-HDD, and lets you choose between **Creator's Verified Config** or **Experimental Auto-Tune for Your PC** (tuning both `F1` and `.cmd` settings) — with 1-click reset back to Creator's Config anytime!

---

## 📊 Performance & Stability Leap (Before vs. After)

*Measured on the creator's reference PC: **RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + 2 TB Mechanical HDD** (1080p, DLSS Performance, **RT OFF**).*

| Metric | Old v2.0 (Stage 17) | Old v2.1 (Stage 18 — Deprecated) | **NEW v3.0 (Stage 21)** | Gain |
| :--- | :---: | :---: | :---: | :---: |
| **Native Gameplay FPS (NO Frame Gen!)** | `13.6 FPS` med | `15.8–22.2 FPS` | **Stable `25+ FPS`** *(28–35 highway)* | **~+60–85% over v2.0** |
| **FPS with Frame Generation (`2×`)** | `~27–32 FPS` | `~32–44 FPS` | **`~50+ FPS`** *(auto `ASYNC_SUBMIT`)* | **Smooth 50+ FPS** |
| **Warm Boot to Live 3D World** | `~2–4+ min` | `~30 s` | **`~10 s`** *(S12 binary PSO blobs)* | **3× faster than v2.1** |
| **Shader Translation Speed (1,000 shaders)** | `~180 s` | `~180 s` | **`93.9 s`** *(`#1769` + `#687`)* | **−48% (`1.92×` faster)** |
| **Recording Latency (`THIN=0`, 8 subrender)** | `~15–38 ms` prep | `~10–25 ms` prep | **`~1.1–3.0 ms` prep** | **Huge CPU & input drop** |
| **RAGE 9 Physical Streaming Pool (1080p)** | `3977 MiB` *(bug)* | `3977 MiB` *(bug)* | **`6224 MiB` verified active** | **Crisper roads & LODs** |
| **Hardware Ray Tracing (`DXR 1.1`)** | Not available | Broken / unbudgeted | **Experimental in `F1`** *(2 ms BVH)* | **Clean ON/OFF switch** |
| **D3D12 Architecture** | Legacy barriers | Legacy barriers | **Enhanced Barriers + D3D12MA** | **Next-gen stability** |

---

<a id="prerequisites"></a>
## ⚠️ Mandatory Requirements & Prerequisites (Read Before Installing!)

**The game will NOT launch without every mandatory item below:**

| Requirement | Minimum / Mandatory | Recommended (Creator Reference) | Official Download / Notes |
| :--- | :--- | :--- | :--- |
| **Game Dump** | **Your own legal Xbox Series X\|S dump of GTA 6 (`v1.0.2.1`)** containing `game_scarlett_master.exe` | Same (`v1.0.2.1`) | ⚠️ **This repo & releases contain ZERO game files.** |
| **OS** | **Windows 10 x64** *(1909+, needs D3D12 Agility via Setup)* or **Windows 11 x64** | **Windows 11 24H2 x64** *(enables `GPU_UPLOAD`)* | Keep Windows Update current. |
| **GPU** | **D3D12 Shader Model 6.6 + Mesh Shaders Tier 1 (`D3D12_OPTIONS7`)**: NVIDIA **RTX 2060+** or AMD **RX 6600+** *(AMD = Experimental)* | **NVIDIA GeForce RTX 3060 12 GB+** *(RTX 40/50 for native DLSS FG; RTX 30/40/50 12 GB+ for Exp. RT)* | ❌ **GTX 10xx / RX 5000 / Vega lack Mesh Shaders — will NOT run!** |
| **GPU Drivers** | Latest WHQL Game Ready / Adrenalin drivers | Latest | [NVIDIA Drivers](https://www.nvidia.com/drivers) · [AMD Drivers](https://www.amd.com/en/support) |
| **C++ Runtime** | **Microsoft Visual C++ 2015–2022 Redistributable (x64)** | Installed | [Download `vc_redist.x64.exe`](https://aka.ms/vs/17/release/vc_redist.x64.exe) |
| **CPU** | 64-bit x86-64 with **AVX2** (4C/8T min) | **6C/12T+** (e.g., Ryzen 5 5600X) | Faster CPU = faster one-time shader warm & smoother streaming. |
| **RAM + Pagefile** | **16 GB RAM** + **mandatory `16–24 GB` SSD Windows Pagefile** *(game needs ~25 GB commit)* | **32 GB+ RAM** + system-managed SSD Pagefile | [Pagefile Guide (`docs/windows-memory.md`)](docs/windows-memory.md) — press `Win+R` → `sysdm.cpl` → *Advanced* → *Virtual Memory*. |
| **Disk Space** | **~25 GB free on your SSD (`C:` / cache drive)** for shader & 20 GB BCPack stream cache | NVMe/SSD for both game & cache *(game on HDD is fully supported via 20 GB SSD cache!)* | `Setup-VIctory.cmd` downloads ~122 MB of official runtime DLLs. |
| **Runtime DLLs** | **D3D12 Agility SDK + NVIDIA DLSS + AMD FSR 3** | Installed automatically in 1 click by **`Setup-VIctory.cmd`** | Downloaded directly from Microsoft/NVIDIA/AMD with SHA-256 verification. |

---

<a id="quick-start"></a>
## ⚡ Quick Start: New v3.0 Installation Guide (No Compiling Needed!)

> [!TIP]
> **5 simple steps from ZIP to stable 25+ FPS native gameplay (~10s boot after shader warm)!**

### 📦 Step 1 — Download & Extract `Victory-Hydra-3.0-Stage21.zip`
1. Download **`Victory-Hydra-3.0-Stage21.zip`** from the **[Latest GitHub Release](https://github.com/ToLIManl/VIctory-Hydra/releases/latest)**.
2. Extract **ALL files and folders** directly into your GTA 6 (`v1.0.2.1`) folder right next to **`game_scarlett_master.exe`** (overwrite old v2.x files if upgrading).

<details>
<summary><b>📁 What is inside the v3.0 Release ZIP?</b></summary>

| File / Folder | Purpose |
| :--- | :--- |
| **`victory.exe`** | Victory Hydra 3.0 (Stage 21) Thin-LTO + `rust-lld` engine (`larp v1.2` S0–S16 + Wave 5) |
| **`Setup-VIctory.cmd`** | **1-Click Installer + v3.0 Hardware Wizard** (fetches D3D12/DLSS/FSR 3 + configures Creator vs. Custom-PC profile) |
| **`Warm-Shaders.cmd`** | **ESSENTIAL** — accelerated (`−48%`) offline multi-thread shader & pipeline precompiler matching `Play-VIctory.cmd` 1:1 |
| **`Play-VIctory.cmd`** | Main v3.0 launcher (Creator's Verified baseline + `user-overrides.txt` + `Auto-Tune.ps1`) |
| **`Update-VIctory.cmd`** | **1-Click Auto-Updater** — downloads future releases from GitHub while preserving your personal settings |
| **`Collect-Diagnostics.cmd`** | **1-Click Support Bundle** — packs sanitized hardware specs + logs into a `.zip` for GitHub Issues |
| **`Auto-Tune.ps1`** & **`scripts\`** | v3.0 hardware probe, bilingual EN/RU Setup Wizard (`Setup-HardwareWizard.ps1`), and log collector |
| **`Get-*.cmd`** | Individual standalone DLL fetchers (`Get-D3D12.cmd`, `Get-NVIDIA-DLSS.cmd`, `Get-AMD-FSR.cmd`) |
| **`user-overrides.txt`** | Clean key=value file for manual `.cmd` engine overrides (preserved across updates) |
| **`README-INSTALL.txt`** | Offline EN/RU quickstart cheat-sheet |

</details>

### 🛠 Step 2 — Run `Setup-VIctory.cmd` (First-Time Setup & Profile Wizard)
Double-click **`Setup-VIctory.cmd`** *(if Windows SmartScreen appears, click **"More info" → "Run anyway"**)*:
1. It automatically downloads official runtime DLLs straight from Microsoft, NVIDIA, and AMD (SHA-256 verified):
   - **Microsoft D3D12 Agility SDK** (~22 MB — Shader Model 6.6 on Win10)
   - **NVIDIA Streamline / DLSS** (~70 MB — DLSS Super Resolution + RTX 40/50 FG)
   - **AMD FidelityFX FSR 3** (~30 MB — `2×` Frame Generation on RTX 20/30/40/50)
2. Next, the **v3.0 Hardware & Profile Setup Wizard** opens automatically (detects English/Russian automatically with an in-window **EN / RU** toggle) and lets you choose between two clear modes:
   - **✅ Option 1 — Creator's Verified Config *(Recommended / Original Author Baseline)*:** applies the exact settings verified by the repository author (RTX 3060 12 GB + R5 5600X + 32 GB RAM) for both `F1` (`victory-settings.txt`) and `.cmd` engine flags (`user-overrides.txt`).
   - **🧪 Option 2 — Recommended Auto-Tune for YOUR PC *(Experimental)*:** inspects your GPU, VRAM, ReBAR, CPU threads, RAM/Pagefile, Monitor, and SSD/HDD to tailor **both** in-game `F1` settings (resolution, DLSS mode, optional FG) **and** `.cmd` engine flags (`VICTORY_LS_SUBRENDER`, `VICTORY_STREAM_POOL_MB`, `VICTORY_DSTORAGE_WORKERS`, AMD guardrails, etc.). Because untested PC combos can behave differently, this mode is clearly marked **Experimental**.
   - **🔄 Reversible Anytime:** *(You can ALWAYS restore the Creator's Verified Config at any moment — just re-open `Setup-VIctory.cmd` or run `Setup-VIctory.cmd --tune-only` and click **"Restore Creator's Config"**! Previous configs are automatically backed up to `.bak`.)*

### 🔥 Step 3 — Run `Warm-Shaders.cmd` (ESSENTIAL — Do Once!)
> [!WARNING]
> **Do NOT skip `Warm-Shaders.cmd`!**
> - Thanks to v3.0's **`−48%` (`1.92×` faster) shader translator**, warming completes dramatically faster than in v2.x.
> - **If you launch the game without warming shaders first, gameplay WILL lag and stutter severely** as thousands of shaders compile live.
> - Safe to pause anytime (`Ctrl+C`) and resume later — already-compiled shaders are automatically skipped!

Double-click **`Warm-Shaders.cmd`** and let it finish once. From then on, `Play-VIctory.cmd` boots into the 3D world in **~10 seconds**.

### 💾 Step 4 — Use a Post-Prologue Save *(Strongly Recommended)*
> [!TIP]
> **Recommended:** Load or import a **post-prologue open-world save** rather than playing through the opening prologue transitions first — open-world driving, interiors, and city exploration run noticeably cleaner and smoother.
> - Save path: `%LOCALAPPDATA%\VIctory\data\7952987A\saves` (or press **`F1` → `IMPORT SAVE`** in-game).

### ▶ Step 5 — Launch `Play-VIctory.cmd` & Controls
Double-click **`Play-VIctory.cmd`**!
- **`F1`** — **Hydra Live Menu:** toggle **DLSS** (Performance/Balanced/Quality/DLAA, Preset K), **Frame Generation** (FSR 3 / DLSS `2×`–`6×`, auto-enables `ASYNC_SUBMIT=1` on restart), **Experimental Hardware Ray Tracing (`DXR 1.1`)**, **Reflex**, **Graphics Presets + `[ UNDO PRESET ]`**, **Mouse Sensitivity**, and **Controls/Rebinds**.
- **`F3`** — **S16 Live Performance Panel:** cycles **Compact → Full → Off** (shows live FPS, frametime, `LIMIT: GPU / CPU / SHADERS`, VRAM, `STRM`, and `FREEH`).
- **`Alt + Enter`** — Toggle borderless fullscreen.
- **Gamepad & KBM:** button prompts automatically switch live between Xbox icons and GTA 5 PC keyboard/mouse icons!

---

## 🌟 Experimental Hardware Ray Tracing (`DXR 1.1`)

Hardware Ray Tracing (`VICTORY_HW_RT`) is **OFF by default** so everyone gets crisp stand-in reflections, clean water, and stable 25+ FPS out of the box.
- **How to try it:** Open **`F1` → `EXPERIMENTAL` → `HARDWARE RAY TRACING` → `ON`**, then click **`SAVE AND RESTART NOW`**.
- **Requirements:** NVIDIA RTX 3060 12 GB / RTX 40xx / RTX 50xx (DXR Tier 1.1; heavy GPU cost — recommended with DLSS Performance + Frame Generation).
- **Separate Lazy Cache:** First boot with `RT=ON` lazily builds only the active RT PSOs (~1–2 min once) and keeps your `RT=OFF` cache completely intact — turning `RT=OFF` again is instant (~10s boot) with zero purple reflection artifacts.

---

<a id="frame-generation"></a>
## 🎞 Frame Generation Support

| Your GPU | Frame Generation Backend | Notes |
| :--- | :---: | :--- |
| **GeForce RTX 40 / RTX 50** | **DLSS Frame Generation** | `2×` on RTX 40; up to `6×` on RTX 50 (`F1 → FRAME GEN TYPE → DLSS`) |
| **GeForce RTX 20 / RTX 30** | **AMD FSR 3 Frame Generation** *(or third-party [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker))* | Up to `2×` (`F1 → FRAME GEN TYPE → FSR 3`), requires DLSS ON |
| **AMD Radeon RX 6000 / 7000 / 9000** | **Off (Experimental GPU path)** | Auto-configured by Setup Wizard (`VICTORY_AMD_SAFE=1`) |

- **New in v3.0:** Turning Frame Generation ON in `F1` automatically enables `VICTORY_ASYNC_SUBMIT=1` on startup (no manual `.cmd` editing required!).

---

<a id="build-from-source"></a>
## 🛠 Building From Source (Optional / Developers)

You do **not** need to compile anything if you download the release ZIP above — but if you want to build `victory.exe` yourself from source:

### Prerequisites for Compiling
1. **[Git for Windows](https://git-scm.com/download/win)**
2. **[Rust (`rustup.rs`)](https://rustup.rs/)** — toolchain is pinned automatically by `rust-toolchain.toml` (includes `rust-lld.exe`, enabled in `.cargo/config.toml` for faster linking).
3. **[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)** — select the **"Desktop development with C++"** workload **and** a **Windows 10/11 SDK** (needed for `dxc.exe` to compile the 21 offline HLSL replacement shaders and C++17 D3D12MA).

### Build Commands (PowerShell)
```powershell
git clone https://github.com/ToLIManl/VIctory-Hydra.git
cd VIctory-Hydra
cargo build --release --bin victory
Copy-Item target\release\victory.exe .\victory.exe
```
Then run:
```powershell
.\Setup-VIctory.cmd       # downloads D3D12 Agility + DLSS + FSR 3 & opens Hardware Wizard
.\Warm-Shaders.cmd        # once: precompile shaders (~2x faster in v3.0)
.\Play-VIctory.cmd        # launch!
```
*(To point the launcher at a game dump outside the repo folder, set `$env:VICTORY_GAME_DIR = 'D:\Games\GTA6'` or copy `victory.exe`, `Play-VIctory.cmd`, `Setup-VIctory.cmd`, `Warm-Shaders.cmd`, `Auto-Tune.ps1`, and `scripts\` into your game folder.)*

---

## 🐞 Troubleshooting & Reporting Issues

> [!NOTE]
> **Something not working?** Check [docs/troubleshooting.md](docs/troubleshooting.md) & [docs/windows-memory.md](docs/windows-memory.md) first, or double-click **`Collect-Diagnostics.cmd`** (`Setup-VIctory.cmd --diag`) to automatically create a sanitized `support-bundle-*.zip` (usernames scrubbed to `<USER>`) and attach it to your GitHub Issue!
> - **Stuttering heavily?** Make sure you ran **`Warm-Shaders.cmd`** at least once.
> - **Experimental Auto-Tune acting weird?** Re-run **`Setup-VIctory.cmd --tune-only`** and click **"Restore Creator's Config"**!
> - **Out-of-memory crash on 16 GB RAM?** Enable a **16–24 GB SSD Pagefile** in `sysdm.cpl → Advanced → Virtual Memory` and select `16 GB` in the Setup Wizard (`VICTORY_STREAM_POOL_MB=4608`).

---

## 📚 Documentation & Deep Dives

- **[CHANGELOG.md](CHANGELOG.md)** — Full stage-by-stage history (Stage 1 → v3.0 Stage 21).
- **[docs/troubleshooting.md](docs/troubleshooting.md)** — Common errors, black screens, and fixes.
- **[docs/windows-memory.md](docs/windows-memory.md)** — Pagefile, 16 GB RAM, and 8 GB VRAM memory guide.
- **[docs/dlss.md](docs/dlss.md)** — DLSS Super Resolution, FSR 3, and Frame Generation details.
- **[docs/fork-ray-tracing.md](docs/fork-ray-tracing.md)** — Ray tracing architecture & stand-in reflections.
- **[docs/architecture.md](docs/architecture.md)** — Runtime architecture & D3D12 layer internals.
- **[docs/crash-addresses.md](docs/crash-addresses.md)** — Known RAGE 9 crash addresses.
- **[docs/asset-policy.md](docs/asset-policy.md)** — Strict zero-game-assets repository policy.

---

<a id="credits"></a>
## 🙏 Credits & License

Built upon the extraordinary work of the open-source Xbox-to-PC / VIctory community — full attributions live in **[CREDITS.md](CREDITS.md)**:
- **[gamingwithhomie/larp](https://github.com/gamingwithhomie/larp)** (v1.2.0–v1.2.3 & PR `#2586`), **[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)**, **[Marvisak/VIctory](https://github.com/Marvisak/VIctory)**, **[tyr0nsur/Darner](https://github.com/tyr0nsur/Darner)**, **Portheon Leonida Edition**, **cool_fox**, **VIctory-NVIDIA / HWRT**, **AMD D3D12MemoryAllocator**, and all community contributors.

Licensed under **GPL-3.0-or-later** — see [LICENSE](LICENSE).
