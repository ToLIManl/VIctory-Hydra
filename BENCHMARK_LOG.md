# Portheon-Hydra Benchmark & Telemetry Log

Hardware: **NVIDIA GeForce RTX 3060 12 GB (Ampere)** + **AMD Ryzen 5 5600X (6C/12T, Zen 3)** + **32 GB RAM** + **D: HDD (8 GB C: SSD BCPack cache)**.
Target: `game_scarlett_master.exe` (Xbox Series X `1.0.2.1`), `2560x1440`, DLSS Performance (Preset `E`), `VRS=0`, FG OFF (for apples-to-apples real FPS comparison).

| Wave | Date | Samples | FPS Med | FPS p10 | FPS Min | ms Med | ms Max | Stutters ≥100ms | Stutters ≥200ms | GPU `cardmeter` | CPU `prep` | `refreshes` | `watch_ask` | `guard` | `copy_back` | `THIN` (all threads) | `draws` Med | Key Changes |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| **Wave 3** | 2026-12-02 | 98 | 13.6 | 9.9 | 0.9 | 73.3 | 1135.1 | 10 | 1 | 46.7–53.3 ms | 48.5 ms | 28.0 ms | 9.5 ms | 6.2 ms | 17.3 ms | 265 ms (4T) | 8,300 | Reverted `PORT_CONSTANTS=0`, `THIN_THREADS=6`, `kept_raw` lock-free, `KEPT_TOUCHES`/`KEPT_LISTS` TLS |
| **Wave 4** | 2026-12-02 | 109 | 13.2 | 8.6 | 1.8 | 75.7 | 542.2 | 13 | 3 | 41.8–45.6 ms | 45.1 ms (33.7 end) | 23.7 ms (17.6 end) | 8.1 ms (4.7 end) | **2.5 ms** | 16.5 ms | **164–184 ms** (6T) | 8,542 | `VICTORY_BVH_MISS=1`, `STORE_BESIDE=1`, `MAP_RUNS=1`, Raw Keyboard Input (`2263ef8`), `wholly_unmapped` fix, `lto="thin"` |
| **Wave 5** | 2026-12-02 | 323 | **15.7** | **11.7** | **2.5** | **63.5** | **395.1** | **11 (3.4%)** | 3 | 43.5–55.0 ms | **39.7 ms** | **21.5 ms** | **7.1 ms** | **1.5 ms** | **15.1 ms** | 215–291 ms (6T) | 6,307 | `[EXP]` `SECTION_MB=16`, `TITLE_SUBMIT_MERGE=1`, `AMBIENT_CLEAN=1` (8,192+ secondary VPs skipped; **0** frames ≥1000ms; p90 = **19.6 FPS**) |
| **Wave 6** | 2026-12-02 | 346 | **15.9** | **13.5** | **2.5** | **62.7** | **392.8** | **9 (2.6%)** | **1** | 36.8–51.4 ms | **38.4 ms** | **18.9 ms** | **7.1 ms** | **1.4 ms** | 17.1 ms | 184–285 ms (6T) | 6,701 | `[EXP]` `DIGEST_AES=1` (AES-NI), `DSTORAGE_WORKERS=1`/`DECODE=4`, 2× tex budgets (`due_max` `5205→3130`), full car LODs (`LOD_SCALE=0.75`, `VEH_LOD=1.0`, `SMALL_CULL=1.0`), FSR3 FG ON |

### Notes & Analysis
- **Wave 3 → Wave 4:** Every internal metric improved (`guard` −60%, `THIN` −35%, `prep` −3.4 to −14.8 ms, `cardmeter` −8 ms, worst stutter cut in half `1135 → 542 ms`), but driving through new city blocks triggered **18 `PIPELINE_COMPILE` frames** (vs 13 in Wave 3) and **7 `CPU_COPY_BACK` spikes**, keeping median FPS flat at ~13.2–13.6 FPS despite higher `draws` (`8,542` vs `8,300`).
- **Wave 5 Goal:** Attack driving stutters & submission overhead with opt-in `[EXP]` flags + `[EXP]` per-feature logging (`VICTORY_EXP_SECTION_MB=16`, `VICTORY_EXP_TITLE_SUBMIT_MERGE=1`, `VICTORY_EXP_PENDING_FLAG=1`, `VICTORY_EXP_AMBIENT_CLEAN=1`).
