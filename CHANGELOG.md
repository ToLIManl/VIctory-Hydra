# 📜 VIctory-Hydra — Full Development History & Changelog

> **Complete stage-by-stage engineering chronicle** of VIctory-Hydra from Stage 1 to the latest release. Every new milestone (Levels, Waves, RAGE 9 engine patches, and runtime breakthroughs) is logged here with real hardware measurements.

---

## 🔥 Victory Hydra 3.0 — Stage 21: MASSIVE ENGINE OVERHAUL (25+ FPS Native, ~10s Boot, larp v1.2 Core & Experimental RT) *(Current — 2026-12-07)*

> **All previous v2.x releases (`stage18` and earlier) are now OUTDATED and NOT RECOMMENDED.**

### ⚡ Headline Breakthroughs (RTX 3060 12 GB + Ryzen 5 5600X + 32 GB RAM + HDD)
- **Stable 25+ FPS Native WITHOUT Frame Generation** (28–35 FPS on highways/bridges, ~50+ FPS with FSR 3 / DLSS Frame Generation 2×) — up from 15.8–22.2 FPS in v2.1 and 13.6 FPS in v2.0.
- **~10-Second Warm Boot into Live 3D World** (down from ~30 s in v2.1 and 2–4+ min in v2.0) via S12 per-PSO binary blob caching (`blobs.rs` single-pass directory index, zero per-file `stat` storms) and `KEEP_DRAWN_PIPELINES`.
- **−48% (`1.92×` Faster) Shader Compilation & Prewarming:** ported upstream `#1769` (intrusive BDD tables, CUDD memoization, flat bitset post-dominators, zero-alloc DXIL lowering — verified 250/250 bit-exact DXIL) + `#687` single-flight cache deduplication (`with_flight()`), cutting 1,000-shader translation from `180.23 s → 93.88 s`.

### 🧱 Complete `larp v1.2.0–v1.2.3` S0–S16 Runtime Integration
- **S0–S2 Memory & Buffers:** deferred view-slot freeing, 128 MiB placed heaps, 2nd DIRECT+COPY queues, staging arenas with 5s trim, `finals`/`wcheap`/`bufobj`/`wcdemand` (zero live-buffer `PAGE_NOACCESS`).
- **S3–S5 Streaming & Textures:** full `heapfeed` (including `0x0003_1890` boat-freeze fix), `pager`/`streamed`/`pieces`/`sparse`/`titleviews`, full `texevents`/`mips`/`formatviews`, and C++17 AMD **D3D12 Memory Allocator (`texheap`)** preserving our 20 GB SSD BCPack cache and camera-velocity prefetch.
- **S6–S10 GPU Pipeline & 8-Thread Recording:** **D3D12 Enhanced Barriers (`ID3D12Device10` / `CommandList7`)**, RT/DSV alias `poolheap`, persistent linear `copyback`, staged descriptor ABI (`tablefill`/`stage`/`byteviews`), and **8 parallel `subrender` recording threads** (`THIN=0` default, ~1.1 ms latency).
- **S11–S16 Shaders, Stability & Live Panel:** `counted` (1024-sample loops), 21 non-RT HLSL replacements, S12 per-PSO binary blob cache, S13 stability fixes (range allocator, audio mix unlock, rain height, XMA `#1970`, DRED, Series S UI pool), and the live **S16 `F3` Performance Panel** (Compact / Full / Off with `LIMIT: GPU/CPU/SHADERS` bottleneck indicator).

### ✨ Visual Fixes, Experimental Hardware Ray Tracing & Anti-Stutter Overhaul
- **Experimental Hardware Ray Tracing (`DXR 1.1` `RayQuery`) in `F1` Menu:** OFF by default; enabling it in `F1` automatically activates lazy RT PSO queuing (`62,349 → 5,251` startup PSOs), CPU-budgeted BVH builds (`2.0 ms/frame`), 16 MiB BLAS slab pool, and lock-free `TrackedVaFilter`. Disabling it cleanly restores non-RT stand-in reflections with zero purple sparkles (`VICTORY_SKIP_BVH=3`, `VICTORY_RAGE_SR_FALLBACK=1`, `VICTORY_RAYMISS_KEEP=0`, `VICTORY_KEEP_ALPHA_RAYMISS=1`), and launcher overrides always take precedence over stale saved settings.
- **Diagnostics, HDD Preemption & BVH/Vehicle Telemetry (`CLAUDE 20:50` + `CLAUDE 21:35`):**
  - **HDD `≤ 512 KiB` Chunk Preemption & `256 KiB` Soft Read-Ahead (`dstorage.rs`):** every HDD read splits into `≤ 512 KiB` chunks releasing `HDD_ARBITER` between chunks; `audio.rpf` & background media stay strictly `class 0` (capped to 1 concurrent stream with an isolated 50 ms budget so large `audio.rpf` reads never starve gameplay `ttdb`, `levels.rpf`, `anim.rpf`, `packs.rpf`, `collision`); `Soft` mode now enables a 16-slot × `256 KiB` RAM read-ahead cache for small `.ttpf` and `levels.rpf` reads (`try_read_cached` hits memory before touching `HDD_ARBITER`).
  - **`SKIP_BVH=3` Hardening (`bvh_skip.rs`, `rage_hook.rs`, `host.rs`):** dedicated `MODE3_ENGINE_RT_OFF_MASK` (`0xccc0`: bits 6, 7, 10, 11, 14, 15) mutes distant RT shadow traces and guards `CS_RaytraceVBuffer_*` while protecting GI probes, irradiance, checkerboard shadows, and collision fallback; periodic 60-frame drift guard re-enforces `0x876e10c..0x876e1c0 = 0` and `0x6b4df58 = 1` if RAGE mutates them; fixed 5× divisor bug in 5-second `[NIGHT:W4_SKIP]` telemetry.
  - **`[SPIKE] top_io` & Near-Camera `VEHICLE_NEAR` Logger (`larp_bus.rs`, `draw.rs`, `camera.rs`, `rage_hook.rs`):** `[SPIKE]` reports the top-3 slowest per-frame DirectStorage & sync `ReadFile` reads (`path(bytesB,ms)`). 1-Hz RAGE 9 `CVehicle` pool logger fixed for demand-committed `MEM_RESERVE` storage and extended with lock-free camera-pose + ECS transform (`sub_144D9FA60`/`sub_145404590`) `VEHICLE_NEAR` logging whenever a vehicle within `80 m` of the camera is deleted or demoted `Real -> SuperDummy`.
- **Wave32 Shadow & Water Fixes:** integrated `#1691` (`9` `WHOLE` + `4` `IDLE_LDS_READS` + `10` `ORDERED_VIEWS`), `TV_GenerateTiles` clean ocean/canal water, `VICTORY_QUAD_BASE_FALLBACK=0` default (cleaner night shadows without dither-mask trails), and **upstream PR `#2586`** moving the remaining 10 `CS_ShadowRenderTiled*` shaders to `Rule::LanePairs` behind per-shader `VICTORY_LS_TILED_SHADOW_PAIRS=1`.
- **Streaming Pool 6224 MiB Fix:** resolved `Auto-Tune.ps1` emitting `VICTORY_STREAM_POOL_MB=0` (which silently left 1080p runs on Series S `3977 MiB` stock pool, causing blurry roads and bridge-seam LOD drops); full `6224 MiB` physical streaming pool now patches reliably on 32 GB+ PCs with explicit startup logging.
- **DirectStorage Non-Blocking Sync & Collision Priority:** `#1549` head-of-line stall fix, non-blocking `seq`-ordered overflow tail for `Signal`/`Event`/`Status` marks (never blocks on full read queues), `dsq_wait`/`dsq_lock` telemetry + multi-thread submission stack sampler in `[SPIKE]`, and narrowed `COLL_PRIO` (`c2` reduced from 91% down to 8.9% core/collision archives, vehicles/peds in `class=1`).
- **Frame Gen Auto-`ASYNC_SUBMIT=1` & Live Prompts:** enabling FSR 3 or DLSS Frame Gen in `F1` now automatically activates `VICTORY_ASYNC_SUBMIT=1` at launch; fixed FSR 3 enhanced FG input staging; live **Gamepad ↔ Keyboard/Mouse** prompt auto-switching in `prompts.rs` with custom rebinds; 1-Hz RAGE 9 `VEHICLE` pool diagnostics (`rage_hook.rs`) and 5s DLSS/FSR jitter telemetry (`streamline.rs`).
- **Setup Wizard v3.0:** redesigned bilingual (EN/RU) Hardware Setup Wizard letting users pick **Creator's Verified Config (Recommended)** or **Experimental Auto-Tune for Your PC** (tuning both `F1` settings and `.cmd` engine flags) with 1-click reset back to Creator's Config anytime.

---

## 🔬 Stage 20 Wave W0 — Tree Triage, Rage Instrument Bugfixes (`R-b1…R-b9`) & Verified Baseline *(2026-12-04)*

### 🛠 Rage Instrument Hardening (`crates/victory-loader/src/rage_hook.rs`, `engine.rs`, `diag_log.rs`)
- **Fixed `R-b1…R-b9`:**
  - `R-b1 / R-b2`: Restricted live memory writes strictly to `.data`/`.bss` PE sections (refusing `.text`/`.rdata`), queued hot-config mutations onto a frame-boundary queue drained at `Present` (`use_present_hook`), and switched `WORLD_LOD` to atomic `u32` bit stores.
  - `R-b3 / R-b5 / R-b6`: Read-only `peek`/`hexdump`/`follow_ptr` lines no longer latch `hot_overridden`; config `mtime` is recorded after full file read; multiple indexed `peek`/`poke`/`hexdump`/`follow_ptr` entries execute in deterministic file order (`Vec`).
  - `R-b4 / R-b7 / R-b8 / R-b9`: `reset_stats` now zeroes `BVH_*_SKIPPED`; shadow cascade (`1..=4`) and Series S stream-pool ranges unified across `rage_hook.rs` and `engine.rs`; `install` validates expected PE prologue bytes before setting `RAGE_ACTIVE`; PE prologue test gated behind `VICTORY_TEST_TITLE_EXE`.
- **Diagnostics Label Fix (`crates/victory-gpu/src/host/diag_log.rs:436`):** Fixed inverted `vram=` formatting so `victory-diag.log` prints `used/budget MB` (`{vu}/{vb}MB`) instead of `budget/used MB`.
- **Non-Blocking Periodic SwapChain Screenshots (`crates/victory-gpu/src/screenshot.rs`):** Added opt-in `VICTORY_SHOTS_DIR` / `VICTORY_SHOTS_EVERY_MS` (off by default; refuses paths inside `.victory-root`) using deferred `READBACK` queue draining without stalling `Present`.

### 📊 Step 0 Switch-by-Switch A/B Triage (`2560x1440`, Series X, DLSS Balanced, FG=0)
- **Upstream Attribution:** `heap_twin.rs` (`VICTORY_HEAP_TWIN`), `cbv_align.rs` (`VICTORY_CBV_ALIGN`), and `root_args.rs` (`VICTORY_ROOT_ARG_SKIP`) come from the contributor `scarlett` performance branch (2026-12-02) via `tyr0nsur/Darner` (GPL-3.0; see `CREDITS.md`).
- **All uncommitted switches gated OFF by default in Rust (`== "1"`) and `Play-VIctory.cmd` (`VICTORY_W0_PACK=0`).** Audited 20 individual variants (`draws/frame > 3000` after 60 s warmup, 60 s S1 + 64 s S3) plus deterministic `S0` (`victory replay`) and 250 ms SwapChain flicker bursts:
  - **Accepted (`Play-VIctory.cmd`):** `VICTORY_HEAP_TWIN=1`, `VICTORY_HEAP_TWIN_L0=1`, `VICTORY_CBV_ALIGN=1`, `VICTORY_LAND_BATCH=1`, `VICTORY_RAGE_HOOK=1`, `VICTORY_RAGE_BVH_SKIP=1`, `VICTORY_RAGE_BVH_JOB_SKIP=1`.
  - **Measured Combined Result (`w0_combined_accepted` vs `w0_base_night` at ~11k draws):** `FPS med 13.62 → 14.35` (`Δ = +0.72 FPS`, base noise `0.05 FPS`), `p10 11.91 → 13.03 FPS`, `p1 10.54 → 10.54 FPS`, `stut>=100ms 93.0 → 58.5/run` (`−37%`), `preparing 43.2 → 29.3 ms` (`−13.9 ms`), `copy_back 20.3 → 15.6 ms` (`−4.7 ms`), `GPU idle 6.4 → 2.5 ms` (`96%` busy); `S0` `victory replay` `MAE = 0.0000/255` (`area(>8/255) = 0.0000%`, identical `blake3 3566e22f389b721f`, GPU `63.49 → 59.61 ms`); live S3 `MAE = 35.84/255` (base-vs-base noise `37.69/255`), 250 ms burst temporal oscillation median `0.000`.
  - **Disabled after measurement (`docs/findings.md`):** `VICTORY_ASK_FAST` (black-screen softlock on `r2`), `VICTORY_HEAP_HOOKS_SKIP_TWIN` (`−0.20 FPS` + black arm rectangle), `VICTORY_THIN_UPLOAD_ORDER` (dynamic descriptor exhaustion WARN), `VICTORY_ASK_BY_RES`, `VICTORY_SCOPED_WRITES`, `VICTORY_REFRESH_ADD_SIFT`, `VICTORY_DLSS_PLANES_ORDER`, `VICTORY_FAST_TABLE_MIRROR`, `VICTORY_ROOT_ARG_SKIP`, `VICTORY_BVH_STUB`, and `VICTORY_VRAM_DISCARD_TEXTURES`.

---

## 🚀 v2.1 — Stage 18: 30s Fast Boot, Levels 1–3 RAM/VRAM Split & Texture Streaming Overhaul *(Outdated — Superseded by Victory Hydra 3.0)*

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
