# 📜 VIctory-Hydra — Full Development History & Changelog

> **Complete stage-by-stage engineering chronicle** of VIctory-Hydra from Stage 1 to the latest release. Every new milestone (Levels, Waves, RAGE 9 engine patches, and runtime breakthroughs) is logged here with real hardware measurements.

---

## 🚀 v2.1 — Stage 18: 30s Fast Boot, Levels 1–3 RAM/VRAM Split & Texture Streaming Overhaul *(Current)*

### ⚡ Ultra-Fast Boot & Zero Driving Freezes
- **~30 seconds warm / ≤ 1 minute cold** straight into the playable 3D world with full character control (tested on RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + 2 TB HDD).
- Upgraded SSD stream cache (`bcpack_cache.rs`) to **20 GB (`VICTORY_BCPACK_CACHE_MB=20480`)** with zero evictions during extended drives.
- Auto-detected HDD raw-read serialization (`VICTORY_DSTORAGE_HDD_SERIALIZE`) paired with **4 parallel ZLIB/BCPack decode & SSD-cache workers (`VICTORY_DSTORAGE_WORKERS=4`)** — eliminates multi-second world-load driving freezes even when the 209 GB game sits on a mechanical HDD.
- Fast startup shader cache & pipeline loading (`shader_cache.rs`, `Warm-Shaders.cmd`).

### 🧠 Levels 1 + 2A + 2B + 3 — Unified-to-Discrete RAM/VRAM Split Architecture
- **Level 1 — VRAM-First Placement & Sparse CPU Mirrors (`shadow.rs`, `host.rs`, `host/send.rs`, `procmem.rs`):**
  - Loose shader windows place into local GDDR6 VRAM first (`3,200 MiB` / `84%` sweet spot for 12 GB GPUs) with automatic **20-second idle VRAM window recycling (`card_windows_idle_ms`)** so streamed textures never hit `no room, new textures wait` under FSR Frame Gen (`80%` VRAM line).
  - Read-only CPU mirrors (`VICTORY_CARD_CPU_HEAP=1`, `VICTORY_VRAM_ONLY_MIRRORS=1`) use sparse `MEM_RESERVE`/`MEM_COMMIT`/`MEM_DECOMMIT` virtual memory: decommit to `0 MB` RAM right after upload, auto-pin on `hot_streak >= 4` distinct frames (zero per-frame TLB shootdowns), and **reclaim back to `0 MB` RAM after 10s of quiet (`reclaim_idle_mirrors`)** while keeping shader-writable/readback buffers `permanently_pinned`.
  - **Result:** `WDDM Shared` slashed from **`7,484 MB` → `~2,264–2,763 MB` (−4.7 to −5.2 GB!)** and `~1.3–1.6 GB` of mirror RAM continuously reclaimed.
- **Level 2A — Settled VRAM-Resident Texture RAM Reclamation (`draw.rs`, `lib.rs`, `resource.rs`, `xmem.rs`):**
  - Uses `kernel32!DiscardVirtualMemory` (`VICTORY_VRAM_DISCARD_TEXTURES=1`) on strictly interior 64 KiB XMem pages of settled full-res (`first_mip == 0`) BC1–BC7 textures (handles 1–4 aliases cleanly, skips `MEM_RESERVE` pool views and any `Shadow`-overlapped range).
  - Strictly waits for the final `RECHECK_FRAMES` pass (`looks >= 4`, 576 frames / ~28s unchanged) and guards VRAM headroom (`used <= room_line * 88%`) so late HDD mip0 uploads are never missed and `slot_evict` retains headroom.
- **Level 2B — Zero-Copy Mapped-View Overflow (`inplace.rs`, `port.rs`):**
  - `OpenExistingHeapFromAddress1` mapped-view overflow fallback (`VICTORY_INPLACE_VIEWS=1`) strictly after local VRAM is full, with RAII `MappedView` drop ordering after D3D12 resource/heap teardown.
- **Level 3A — Real Title-Only Memory Accounting (`xmem.rs`, `procmem.rs`):**
  - Tracks exact `TITLE_PHYSICAL_COMMITTED + TITLE_VIRTUAL_COMMITTED + XMemAlloc heap` (`VICTORY_TITLE_MEMORY_REAL=1`) in `XMemGetWorkingSetStatistics` and `GlobalMemoryStatusEx` (within 0.08% of `VirtualQuery` census), eliminating host/WDDM/driver commit inflation (`26.3 GB` vs `13.8 GB` limit) that caused underflow at RAGE 9 `+0x2474557` and `0 MB` free in `GlobalMemoryStatusEx`. Populates `gpu_optimal_used`.
- **Level 3B — Verified Series X Physical Streaming Pool Patch (`engine.rs`):**
  - Extended `VICTORY_STREAM_POOL_MB` (`1536..=6224 MiB`) to Xbox Series X via verified `STREAM_POOL_BUDGET_SX` (`+0x24796bc`, `mov r11, 0x185C00000` = `6,236 MiB`). Defaults to `0` (full `6,236 MiB` Series X pool) on 32 GB RAM PCs; set `VICTORY_STREAM_POOL_MB=4608` on 16 GB RAM PCs to cut `−1,628 MB` directly inside RAGE 9 while keeping 100% Series X graphics.
  - Also A/B-tested RAGE 9's built-in `+disableSharedPools` flag on RTX 3060 — rejected due to measured regression (`−25%` FPS, `+1 GB` RAM).

### 🎛 Smart Hardware Auto-Tune & Loading-Screen Update Notifier
- **Hardware Auto-Tuner (`Auto-Tune.ps1` + `user-overrides.txt`):** automatically probes exact 64-bit GPU VRAM (`qwMemorySize`), GPU generation (RTX 40/50 DLSS FG vs RTX 20/30 FSR 3 FG), CPU logical threads, total RAM (`16 / 24 / 32+ GB`), and game drive media type (`HDD` vs `SSD/NVMe`) to pick the optimal golden-middle settings for every user's PC; any setting can be overridden cleanly in `user-overrides.txt`.
- **Loading-Screen-Only Update Notice (`host/panel.rs`, `host.rs`) + 1-Click `Update-VIctory.cmd`:** async background check against GitHub `/releases/latest` (`0 ms` boot impact) shows an outdated-version notice **strictly on the loading/menu screen** and permanently hides once 3D world rendering begins (`>= 300` draws/frame). Double-click `Update-VIctory.cmd` to download & apply the latest release while preserving personal configs.

### 🎨 Texture Queue & Wave A Improvements
- **`REMAP_LIMIT` 8× Boost (`descriptor/host.rs`):** raised from `32,768` → `262,144`, cutting texture-memory history evictions by **7.6×** (`541K → 71K`) and reducing pending texture queue backlog to **`0 due (oldest 0 frames ago)`**.
- **Wave A Runtime & Shader Pass (`emit/bitcode.rs`, `emit/lower.rs`, `emit/mod.rs`, `fence.rs`, `watch.rs`, `uav_pool.rs`):** Wave32 paired-lanes DXIL lowering, fence/watch/UAV-pool optimizations, and full Series X visual fidelity preserved.
- **Measured on RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM (native without FG):** `15.8–22.2 FPS` native (`32–44 FPS` with FSR 3 FG 2×), `VRAM 8,220 MB`, `WDDM Shared 2,763 MB`, `no_room = 0`, `host_memory_pressure = 0`, `0` world-load freezes.

---

## 🛠 v2.0.2 — Stage 17.2: Black Screen & Fresh-Install Launch Hotfix *(2026-12-02)*
- Fixed permanent black-screen PSO compile deadlock on 32 GB RAM PCs (`#31`) by including system-managed pagefile growth (`residency::available_commit`) in `memguard::figures_now()` and setting `VICTORY_COMMIT_FLOOR_MB=1536`.
- Fixed fresh-install missing DLSS / FSR 3 SDK detection (`#30`) in `Play-VIctory.cmd` by auto-probing `%LOCALAPPDATA%\victory\...`.

## ⚡ v2.0.1 — Stage 17.1: Wave 8 & Community PRs #25–#28 *(2026-12-02)*
- **Wave 8:** `A1` (`LATE_WAIT_LISTS=512`), `A2a` zero-lock `VICTORY_EXP_TAKE_BLOCKS=1` (`−18.9 MB/frame`), `A2b` `SLOT_CODE_TABLE=249`, `A3` `VICTORY_PAIRED_LANES=1`.
- Integrated PRs `#25–#28`, unstarved pipeline workers (`VICTORY_PIPELINE_LOWEST=0`, `WORKERS=4`, `WAIT_MS=30`), enabled `VICTORY_NAN_SCRUB=1` (fixed black skin speckles), tuned night GI lighting, and set `VICTORY_NATIVE_1440P=0` default for 8 GB VRAM GPUs.

## 🔥 v2.0 — Stage 17: Portheon-Hydra Major Unified Overhaul *(2026-12-02)*
- Unified core runtime with **Hydra Live F1 UI**, **Graphics Presets + `[ UNDO PRESET ]`**, live **FSR 3 Frame Generation (`1× ↔ 2×`)** swap-chain mounting, and **Waves 1–7** (`VICTORY_EXP_SECTION_MB=16`, `VICTORY_EXP_TITLE_SUBMIT_MERGE=1` at `+0x248211b`, `VICTORY_EXP_GPU_ONLY=1`, `VICTORY_EXP_DIGEST_AES=1` hardware AES-NI hashing, `VICTORY_EXP_AMBIENT_CLEAN=1`).
- Measured gains: p10 lows `9.9 → 13.5 FPS (+36%)`, stutters ≥ 100 ms cut `3.5×` (`11.9% → 2.6%`), zero 1-second freezes (`1,135 ms → 0`), CPU `prep`/`refreshes`/`guard` cut `−21% / −33% / −77%`.

## 🎛 Stage 16 / 16.1 — Modern F1 GUI, GTA 5 KBM & Anti-Stutter Waves 1–3A *(2026-12-01)*
- Mouse-driven F1 settings menu, native cursor release/capture (`VICTORY_NATIVE_MOUSE=1`), fixed 33× sensitivity scaling bug, Raw Keyboard Input (−0.4 CPU core), fast Pause/Map, and bounded 8 GB SSD BCPack/ZLIB v2 cache.
- Waves 1–3A: `GPU_RO_SKIP`, `VIEW_SHAPES/FxHasher`, `QueueMarks`, `UAV_POOL`, OOM/VRAM/Shared guards, staggered `ALLOCATOR_TRIM`, `TEARING`, Intel `zero_through_fault` fix, 5-byte `PATCH_SSE4A`, `Slots::partition`, decoupled NVIDIA Reflex (`On`/`Boost`).

## 🔧 Stage 15 — RAGE 9 Binary Patches & Live GPU Profiler *(2026-11-29)*
- Verified RAGE 9 `1.0.2.1` engine-level patches (`VICTORY_LOW_SHADOWS`, `VICTORY_LOW_VOLUMETRIC`, `VICTORY_TREE_TESS`, `VICTORY_TREE_QUALITY`, `VICTORY_GRASS_SHADOWS`, `VICTORY_SHADOW_EXTRAS`, `VICTORY_TESS_LOW`, `VICTORY_LOD_SCALE`, `VICTORY_VEHICLE_LOD_BIAS`, `VICTORY_RING_INIT_GUARD`).
- Live GPU shader-name + barrier profiler, VRS depth-write fixes, and Wave64 shader fallbacks.

## 📐 Stages 12–14 — Engine LOD Knobs, Enhanced Barriers & Max-FPS Presets
- RAGE 9 LOD/cull engine controls, `split_lds` disjoint-write barrier elision, GPU pass profiler, host command-list reuse, Enhanced Barriers, tiled ambient GI, host VRS Tier 2, BVH-bin skip (`VICTORY_BVH_MISS=1`), one-click `Setup-VIctory.cmd` installer.

## 🧱 Stages 8–10 — DLSS SR, AMD FSR 3 FG, WavePairs & Runtime Foundations
- Integrated NVIDIA Streamline DLSS Super Resolution, AMD FidelityFX FSR 3 Frame Generation, initial F1 menu, `WC_NO_BACK`, batched GPU detile, DXIL opt passes, Wave32 LDS lowering, `ahead` compare batching, visual & clippy fixes.

## 🌱 Stages 1–7B — Initial VIctory-Hydra Unified Fork
- Unified `cool_fox`, `foxhound`, `VIctory-NVIDIA`, `Neptune`, and multi-fork improvements into one clean Rust/D3D12 runtime targeting GTA 6 (`game_scarlett_master.exe` `1.0.2.1`) on Windows x64.
