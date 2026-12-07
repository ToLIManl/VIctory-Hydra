@echo off
setlocal EnableExtensions DisableDelayedExpansion

:: ============================================================================
:: Victory Hydra 3.0 (Stage 21 — MASSIVE UPDATE)
:: Full larp v1.2.x S0-S16 Core + Wave 5 + PR #2586 + Experimental DXR 1.1 RT
:: Creator Verified Reference: RTX 3060 12GB + R5 5600X + 32GB RAM + HDD
::   -> Stable 25+ FPS Native (NO Frame Gen), ~50+ FPS FG 2x, ~10s Warm Boot
:: ============================================================================

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
if not defined VICTORY_BUILD_TAG set "VICTORY_BUILD_TAG=stage21"

:: Locate game_scarlett_master.exe (supports extracting directly into the game folder)
if not defined VICTORY_GAME_DIR (
    if exist "%ROOT%\game_scarlett_master.exe" (
        set "VICTORY_GAME_DIR=%ROOT%"
    ) else if exist "%ROOT%\..\Game\game_scarlett_master.exe" (
        for %%I in ("%ROOT%\..\Game") do set "VICTORY_GAME_DIR=%%~fI"
    ) else if exist "%ROOT%\..\..\Game\game_scarlett_master.exe" (
        for %%I in ("%ROOT%\..\..\Game") do set "VICTORY_GAME_DIR=%%~fI"
    ) else if exist "D:\down\GTA.6.Recomp-InsaneRamZes\Game\game_scarlett_master.exe" (
        set "VICTORY_GAME_DIR=D:\down\GTA.6.Recomp-InsaneRamZes\Game"
    )
)
if not exist "%VICTORY_GAME_DIR%\game_scarlett_master.exe" (
    echo [ERROR] game_scarlett_master.exe not found! 1>&2
    echo. 1>&2
    echo Checked locations: 1>&2
    echo   1. "%ROOT%\game_scarlett_master.exe" 1>&2
    echo   2. "%ROOT%\..\Game\game_scarlett_master.exe" 1>&2
    echo   3. "%ROOT%\..\..\Game\game_scarlett_master.exe" 1>&2
    echo. 1>&2
    echo How to fix: 1>&2
    echo   - Option A: Extract all VIctory-Hydra files directly into the folder 1>&2
    echo               containing game_scarlett_master.exe. 1>&2
    echo   - Option B: Set VICTORY_GAME_DIR before launching, e.g.: 1>&2
    echo               set "VICTORY_GAME_DIR=D:\Games\GTA6" 1>&2
    echo               Play-VIctory.cmd 1>&2
    echo. 1>&2
    pause
    exit /b 2
)

set "RUNNER=%VICTORY_RUNNER%"
if not defined RUNNER set "RUNNER=%ROOT%\victory.exe"
if not exist "%RUNNER%" set "RUNNER=%ROOT%\target\release\victory.exe"
if not exist "%RUNNER%" (
    echo [ERROR] victory.exe not found in "%ROOT%" 1>&2
    echo         Download Victory-Hydra-3.0-Stage21.zip or run: cargo build --release --bin victory 1>&2
    pause
    exit /b 2
)

:: ---- 0a. Optional user-overrides.txt (always wins over Auto-Tune & defaults) ----
if exist "%ROOT%\user-overrides.txt" (
    for /f "usebackq eol=# tokens=1,* delims==" %%A in ("%ROOT%\user-overrides.txt") do (
        if not "%%~A"=="" if not defined %%~A set "%%~A=%%~B"
    )
)

:: ---- 1. Upstream larp v1.2.x Subsystems S0-S16 (Core v3.0 Engine — BEFORE Auto-Tune) ----
if not defined VICTORY_LS_SLOTFREE set "VICTORY_LS_SLOTFREE=1"
if not defined VICTORY_LS_MADE set "VICTORY_LS_MADE=1"
if not defined VICTORY_LS_MEM_BASE set "VICTORY_LS_MEM_BASE=1"
if not defined VICTORY_LS_QUEUES set "VICTORY_LS_QUEUES=1"
if not defined VICTORY_LS_FINALS set "VICTORY_LS_FINALS=1"
if not defined VICTORY_LS_BUFOBJ set "VICTORY_LS_BUFOBJ=1"
if not defined VICTORY_LS_WCDEMAND set "VICTORY_LS_WCDEMAND=1"
if not defined VICTORY_LS_HEAPFEED set "VICTORY_LS_HEAPFEED=1"
if not defined VICTORY_LS_STREAMING set "VICTORY_LS_STREAMING=1"
if not defined VICTORY_LS_TEXEVENTS set "VICTORY_LS_TEXEVENTS=1"
if not defined VICTORY_LS_TEXHEAP set "VICTORY_LS_TEXHEAP=1"
if not defined VICTORY_LS_ENHANCED_BARRIERS set "VICTORY_LS_ENHANCED_BARRIERS=1"
if not defined VICTORY_LS_POOLHEAP set "VICTORY_LS_POOLHEAP=1"
if not defined VICTORY_LS_COPYBACK set "VICTORY_LS_COPYBACK=1"
if not defined VICTORY_LS_STAGE set "VICTORY_LS_STAGE=1"
if not defined VICTORY_LS_BYTEVIEWS set "VICTORY_LS_BYTEVIEWS=1"
if not defined VICTORY_LS_PERF_FLAGS set "VICTORY_LS_PERF_FLAGS=1"
if not defined VICTORY_LS_SHADERS set "VICTORY_LS_SHADERS=1"
if not defined VICTORY_LS_SHADER_REPLACE set "VICTORY_LS_SHADER_REPLACE=1"
if not defined VICTORY_LS_PIPELINES set "VICTORY_LS_PIPELINES=1"
if not defined VICTORY_LS_KEEP_DRAWN_PIPELINES set "VICTORY_LS_KEEP_DRAWN_PIPELINES=1"
if not defined VICTORY_LS_FIXES set "VICTORY_LS_FIXES=1"
if not defined VICTORY_LS_SHADERS_V120 set "VICTORY_LS_SHADERS_V120=1"
if not defined VICTORY_LS_SHADOW_PAIRS set "VICTORY_LS_SHADOW_PAIRS=1"
if not defined VICTORY_LS_TILED_SHADOW_PAIRS set "VICTORY_LS_TILED_SHADOW_PAIRS=1"
if not defined VICTORY_LS_UINT_BUFFER set "VICTORY_LS_UINT_BUFFER=1"
if not defined VICTORY_LS_COPY_MEMO set "VICTORY_LS_COPY_MEMO=1"
if not defined VICTORY_LS_GUARD_HOT set "VICTORY_LS_GUARD_HOT=1"
if not defined VICTORY_LS_TEXTURE_AT_CACHE set "VICTORY_LS_TEXTURE_AT_CACHE=1"

:: ---- 2. Replaced Legacy v2.x Switches (Explicitly OFF before Auto-Tune) ----
if not defined VICTORY_W0_PACK set "VICTORY_W0_PACK=0"
if not defined VICTORY_FED_HEAP set "VICTORY_FED_HEAP=0"
if not defined VICTORY_LARP_HEAP_EVENTS set "VICTORY_LARP_HEAP_EVENTS=0"
if not defined VICTORY_HEAP_TWIN set "VICTORY_HEAP_TWIN=0"
if not defined VICTORY_HEAP_TWIN_NVAPI set "VICTORY_HEAP_TWIN_NVAPI=0"
if not defined VICTORY_HEAP_TWIN_L0 set "VICTORY_HEAP_TWIN_L0=0"
if not defined VICTORY_CBV_ALIGN set "VICTORY_CBV_ALIGN=0"
if not defined VICTORY_W6_ENGINE_DIRTY set "VICTORY_W6_ENGINE_DIRTY=0"
if not defined VICTORY_TEXEVENTS set "VICTORY_TEXEVENTS=0"
if not defined VICTORY_LARP_TABLE_FILL set "VICTORY_LARP_TABLE_FILL=0"
if not defined VICTORY_REC_THREADS set "VICTORY_REC_THREADS=0"
if not defined VICTORY_REMAP_VIEWS set "VICTORY_REMAP_VIEWS=0"
if not defined VICTORY_B5_RING_REMAP set "VICTORY_B5_RING_REMAP=0"
if not defined VICTORY_TAIL_REMAP set "VICTORY_TAIL_REMAP=0"
if not defined VICTORY_TAIL_RING set "VICTORY_TAIL_RING=0"
if not defined VICTORY_ALIAS_TARGETS set "VICTORY_ALIAS_TARGETS=0"
if not defined VICTORY_ASYNC_QUEUE set "VICTORY_ASYNC_QUEUE=0"
if not defined VICTORY_UPLOAD_QUEUE set "VICTORY_UPLOAD_QUEUE=0"
if not defined VICTORY_NARROW_BARRIERS set "VICTORY_NARROW_BARRIERS=0"
if not defined VICTORY_W6_POSTFX_FAST set "VICTORY_W6_POSTFX_FAST=0"
if not defined VICTORY_LARP_BUFOBJ set "VICTORY_LARP_BUFOBJ=0"
if not defined VICTORY_FED_GBUF_VEH set "VICTORY_FED_GBUF_VEH=0"
if not defined VICTORY_FED_WC_NO_BACK set "VICTORY_FED_WC_NO_BACK=0"
if not defined VICTORY_WATER_COPYBACK set "VICTORY_WATER_COPYBACK=0"
if not defined VICTORY_W6_WATER_READBACK set "VICTORY_W6_WATER_READBACK=0"
if not defined VICTORY_LARP_SHADERS set "VICTORY_LARP_SHADERS=0"
if not defined VICTORY_OCC_PROBE set "VICTORY_OCC_PROBE=0"

:: ---- 0b. Optional Hardware Auto-Tune (skipped when user-overrides.txt sets VICTORY_AUTO_TUNE=0) ----
if not defined VICTORY_AUTO_TUNE set "VICTORY_AUTO_TUNE=1"
set "_USER_STREAM_POOL="
if defined VICTORY_STREAM_POOL_MB set "_USER_STREAM_POOL=1"
if "%VICTORY_AUTO_TUNE%"=="1" if exist "%ROOT%\Auto-Tune.ps1" (
    for /f "usebackq tokens=1,* delims==" %%A in (`powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\Auto-Tune.ps1" "%VICTORY_GAME_DIR%"`) do (
        if not "%%~A"=="" if not defined %%~A set "%%~A=%%~B"
    )
)

:: ---- 0c. Paths, Cache, Settings & Streaming Pool ----
if not defined VICTORY_CONSOLE set "VICTORY_CONSOLE=series-x"
if not defined VICTORY_NATIVE_1440P set "VICTORY_NATIVE_1440P=0"
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-hydra-v3"
if not defined VICTORY_MENU_FILE set "VICTORY_MENU_FILE=%ROOT%\victory-settings.txt"
if not defined VICTORY_DIAG_LOG_PATH set "VICTORY_DIAG_LOG_PATH=%ROOT%\victory-diag.log"
if not defined VICTORY_LOG_FILE set "VICTORY_LOG_FILE=%ROOT%\victory-console.log"
if not defined VICTORY_LOG set "VICTORY_LOG=info"
if not defined VICTORY_MENU_PLAY set "VICTORY_MENU_PLAY=%~f0"

:: Streaming pool = 6224 MiB on 32 GB+ PCs (avoids silent 3977 MiB Series S fallback on 1080p);
:: preserves explicit caller/user-overrides.txt values and Auto-Tune 16/24 GB RAM trims.
if not defined _USER_STREAM_POOL if not defined VICTORY_STREAM_POOL_MB set "VICTORY_STREAM_POOL_MB=6224"
if not defined _USER_STREAM_POOL if "%VICTORY_STREAM_POOL_MB%"=="0" set "VICTORY_STREAM_POOL_MB=6224"
set "_USER_STREAM_POOL="

:: NVIDIA Streamline DLSS & AMD FidelityFX SDKs (checks local folder AND Setup-VIctory.cmd %LOCALAPPDATA%\victory)
if not defined VICTORY_STREAMLINE_DIR (
    if exist "%ROOT%\nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" (
        set "VICTORY_STREAMLINE_DIR=%ROOT%\nvidia-sdk\Streamline\bin\x64"
    ) else if exist "%LOCALAPPDATA%\victory\nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" (
        set "VICTORY_STREAMLINE_DIR=%LOCALAPPDATA%\victory\nvidia-sdk\Streamline\bin\x64"
    ) else if exist "%ROOT%\sl.interposer.dll" (
        set "VICTORY_STREAMLINE_DIR=%ROOT%"
    )
)
if not defined VICTORY_FIDELITYFX_DIR (
    if exist "%ROOT%\amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll" (
        set "VICTORY_FIDELITYFX_DIR=%ROOT%\amd-sdk\FidelityFX\bin"
    ) else if exist "%LOCALAPPDATA%\victory\amd-fidelityfx\amd_fidelityfx_framegeneration_dx12.dll" (
        set "VICTORY_FIDELITYFX_DIR=%LOCALAPPDATA%\victory\amd-fidelityfx"
    ) else if exist "%ROOT%\fidelityfx\amd_fidelityfx_framegeneration_dx12.dll" (
        set "VICTORY_FIDELITYFX_DIR=%ROOT%\fidelityfx"
    ) else if exist "%ROOT%\amd_fidelityfx_framegeneration_dx12.dll" (
        set "VICTORY_FIDELITYFX_DIR=%ROOT%"
    )
)

:: ---- 3. Core Runtime, 8-Thread Subrender, Streaming SSD Cache & Visuals ----
if not defined VICTORY_LS_SUBRENDER set "VICTORY_LS_SUBRENDER=8"
if not defined VICTORY_LS_HOST_RAM_FLOOR_MB set "VICTORY_LS_HOST_RAM_FLOOR_MB=768"
if not defined VICTORY_THIN set "VICTORY_THIN=0"
if not defined VICTORY_THIN_THREADS set "VICTORY_THIN_THREADS=5"
if not defined VICTORY_THIN_COALESCE set "VICTORY_THIN_COALESCE=1"
if not defined VICTORY_THIN_UPLOAD_ORDER_V2 set "VICTORY_THIN_UPLOAD_ORDER_V2=1"

:: DirectStorage SSD BCPack cache (20 GB) + camera-velocity prefetch + HDD priority arbiter
if not defined VICTORY_STREAM_PREFETCH set "VICTORY_STREAM_PREFETCH=1"
if not defined VICTORY_DSTORAGE_WORKERS set "VICTORY_DSTORAGE_WORKERS=4"
if not defined VICTORY_DSTORAGE_PRIO_HDD set "VICTORY_DSTORAGE_PRIO_HDD=soft"
if not defined VICTORY_BCPACK_CACHE set "VICTORY_BCPACK_CACHE=1"
if not defined VICTORY_BCPACK_CACHE_MB set "VICTORY_BCPACK_CACHE_MB=20480"
if not defined VICTORY_BCPACK_CACHE_DIR (
    if exist "%LOCALAPPDATA%\VIctory\cache-pareto\bcpack-cache" (
        set "VICTORY_BCPACK_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto\bcpack-cache"
    ) else (
        set "VICTORY_BCPACK_CACHE_DIR=%VICTORY_CACHE_DIR%\bcpack-cache"
    )
)
if not defined VICTORY_SKIP_BINK set "VICTORY_SKIP_BINK=1"

:: Verified v3.0 runtime & shader flags (matched 1:1 by Warm-Shaders.cmd)
if not defined VICTORY_HEAP_HOOKS set "VICTORY_HEAP_HOOKS=1"
if not defined VICTORY_GUARD_BATCH set "VICTORY_GUARD_BATCH=1"
if not defined VICTORY_FAULT_UNLOCKED set "VICTORY_FAULT_UNLOCKED=1"
if not defined VICTORY_FAULT_ASK set "VICTORY_FAULT_ASK=0"
if not defined VICTORY_MEMORY_OWNED set "VICTORY_MEMORY_OWNED=1"
if not defined VICTORY_RANGE_LOCK set "VICTORY_RANGE_LOCK=1"
if not defined VICTORY_ASK_ONCE set "VICTORY_ASK_ONCE=1"
if not defined VICTORY_FRONT_SIFT set "VICTORY_FRONT_SIFT=1"
if not defined VICTORY_FLUSH_SIFT set "VICTORY_FLUSH_SIFT=1"
if not defined VICTORY_UNDER_THREADS set "VICTORY_UNDER_THREADS=1"
if not defined VICTORY_STORE_BESIDE set "VICTORY_STORE_BESIDE=1"
if not defined VICTORY_MAP_RUNS set "VICTORY_MAP_RUNS=1"
if not defined VICTORY_BAKE_SOURCES set "VICTORY_BAKE_SOURCES=1"
if not defined VICTORY_SOFT_VIEWS set "VICTORY_SOFT_VIEWS=copies"
if not defined VICTORY_SUBMIT_SPLIT set "VICTORY_SUBMIT_SPLIT=1"
if not defined VICTORY_OFF_LINE set "VICTORY_OFF_LINE=1"
if not defined VICTORY_RELAY set "VICTORY_RELAY=2"
if not defined VICTORY_RELAY_COPY set "VICTORY_RELAY_COPY=1"
if not defined VICTORY_LATE_WAIT_LISTS set "VICTORY_LATE_WAIT_LISTS=512"
if not defined VICTORY_WAIT_RESIDENT set "VICTORY_WAIT_RESIDENT=textures"
if not defined VICTORY_SEND_OWN set "VICTORY_SEND_OWN=1"
if not defined VICTORY_SEND_PASS_ASIDE set "VICTORY_SEND_PASS_ASIDE=1"
if not defined VICTORY_COMING_AT_SUBMIT set "VICTORY_COMING_AT_SUBMIT=1"
if not defined VICTORY_BUFFER_POOL set "VICTORY_BUFFER_POOL=1"
if not defined VICTORY_UAV_POOL set "VICTORY_UAV_POOL=1"
if not defined VICTORY_READ_BACK_POOL set "VICTORY_READ_BACK_POOL=1"
if not defined VICTORY_BUDGET_PACK set "VICTORY_BUDGET_PACK=1"
if not defined VICTORY_ALLOCATOR_TRIM set "VICTORY_ALLOCATOR_TRIM=1"
if not defined VICTORY_SLOT_EVICT set "VICTORY_SLOT_EVICT=1"
if not defined VICTORY_WC_NO_BACK set "VICTORY_WC_NO_BACK=1"
if not defined VICTORY_WC_NO_BACK_MIN_KB set "VICTORY_WC_NO_BACK_MIN_KB=1024"
if not defined VICTORY_NONCOHERENT_NO_BACK set "VICTORY_NONCOHERENT_NO_BACK=1"
if not defined VICTORY_GPU_RO_SKIP set "VICTORY_GPU_RO_SKIP=1"
if not defined VICTORY_INPLACE set "VICTORY_INPLACE=1"
if not defined VICTORY_RESIDENCY_HIGH set "VICTORY_RESIDENCY_HIGH=1"
if not defined VICTORY_PASSES_HOT set "VICTORY_PASSES_HOT=1"
if not defined VICTORY_HELPER_PRIORITY set "VICTORY_HELPER_PRIORITY=1"
if not defined VICTORY_LAND_THREADS set "VICTORY_LAND_THREADS=4"
if not defined VICTORY_LAND_BATCH set "VICTORY_LAND_BATCH=1"
if not defined VICTORY_RAGE_HOOK set "VICTORY_RAGE_HOOK=1"
if not defined VICTORY_RAGE_BVH_SKIP set "VICTORY_RAGE_BVH_SKIP=1"
if not defined VICTORY_RAGE_BVH_JOB_SKIP set "VICTORY_RAGE_BVH_JOB_SKIP=1"
if not defined VICTORY_BVH_MISS set "VICTORY_BVH_MISS=1"
if not defined VICTORY_SKIP_BVH set "VICTORY_SKIP_BVH=3"
if not defined VICTORY_RAGE_SR_FALLBACK set "VICTORY_RAGE_SR_FALLBACK=1"
if not defined VICTORY_RAYMISS_KEEP set "VICTORY_RAYMISS_KEEP=0"
if not defined VICTORY_KEEP_ALPHA_RAYMISS set "VICTORY_KEEP_ALPHA_RAYMISS=1"
if not defined VICTORY_LS_PIPELINE_WAIT_MS set "VICTORY_LS_PIPELINE_WAIT_MS=35"
if not defined VICTORY_INDIRECT_WINDOW set "VICTORY_INDIRECT_WINDOW=1"
if not defined VICTORY_INDIRECT_BATCH set "VICTORY_INDIRECT_BATCH=3"
if not defined VICTORY_INDIRECT_MERGE set "VICTORY_INDIRECT_MERGE=1"
if not defined VICTORY_QUIET_WAITS set "VICTORY_QUIET_WAITS=1"
if not defined VICTORY_CLAMP_EARLY set "VICTORY_CLAMP_EARLY=1"
if not defined VICTORY_UNIFORM_LOADS set "VICTORY_UNIFORM_LOADS=1"
if not defined VICTORY_LEAVE_OUT set "VICTORY_LEAVE_OUT=02384a60fda6f2d0"
if not defined VICTORY_EARLY_DEPTH set "VICTORY_EARLY_DEPTH=1"
if not defined VICTORY_NAN_SCRUB set "VICTORY_NAN_SCRUB=1"
if not defined VICTORY_COMPOSE_NAN set "VICTORY_COMPOSE_NAN=1"
if not defined VICTORY_EXACT64 set "VICTORY_EXACT64=71883e40620a567a+7168dd781ca7efb9"
if not defined VICTORY_PAIR_FIRST set "VICTORY_PAIR_FIRST=1"
if not defined VICTORY_SHADER_OPT set "VICTORY_SHADER_OPT=511"
if not defined VICTORY_FAST_FLOAT set "VICTORY_FAST_FLOAT=0"
if not defined VICTORY_W3_FINITE_MAX_MIN set "VICTORY_W3_FINITE_MAX_MIN=1"
if not defined VICTORY_W3_MED3_FRACT set "VICTORY_W3_MED3_FRACT=1"
if not defined VICTORY_W3_WIDE_LOADS set "VICTORY_W3_WIDE_LOADS=1"
if not defined VICTORY_LDS_BATCH set "VICTORY_LDS_BATCH=1"
if not defined VICTORY_DROP_STALE_LIBRARY set "VICTORY_DROP_STALE_LIBRARY=1"
if not defined VICTORY_SSE4A_PREPATCH set "VICTORY_SSE4A_PREPATCH=1"
if not defined VICTORY_SEND_MOST_MB set "VICTORY_SEND_MOST_MB=256"
if not defined VICTORY_FRAMEGEN_LIVE_ROOM set "VICTORY_FRAMEGEN_LIVE_ROOM=1"
if not defined VICTORY_STALL_REPORT set "VICTORY_STALL_REPORT=1"
if not defined VICTORY_SWEEP_OFF_THREAD set "VICTORY_SWEEP_OFF_THREAD=1"
if not defined VICTORY_PACK_SMALL set "VICTORY_PACK_SMALL=1"
if not defined VICTORY_W4_PREP_COHERENCY set "VICTORY_W4_PREP_COHERENCY=1"
if not defined VICTORY_FULLSCREEN set "VICTORY_FULLSCREEN=1"
if not defined VICTORY_FIX_PED_BLOTCH set "VICTORY_FIX_PED_BLOTCH=1"
if not defined VICTORY_RAM_DIET set "VICTORY_RAM_DIET=1"
if not defined VICTORY_RESIDENCY_32GB_FIX set "VICTORY_RESIDENCY_32GB_FIX=1"
if not defined VICTORY_RING_INIT_GUARD set "VICTORY_RING_INIT_GUARD=1"
if not defined VICTORY_TITLE_MEMORY_REAL set "VICTORY_TITLE_MEMORY_REAL=1"
if not defined VICTORY_B2_STALL_FIX set "VICTORY_B2_STALL_FIX=1"
if not defined VICTORY_B4_SHADOW_FIX set "VICTORY_B4_SHADOW_FIX=1"
if not defined VICTORY_FIX_TEX_FLICKER_V2 set "VICTORY_FIX_TEX_FLICKER_V2=1"
if not defined VICTORY_FIX_SHADOW_MOSAIC set "VICTORY_FIX_SHADOW_MOSAIC=cheap"
if not defined VICTORY_LARP_REFLEX_TOKEN set "VICTORY_LARP_REFLEX_TOKEN=1"
if not defined VICTORY_REFLEX set "VICTORY_REFLEX=on"
if not defined VICTORY_LARP_CBV_ALIGN set "VICTORY_LARP_CBV_ALIGN=1"

:: ---- 4. Experimental Hardware RT (OFF by default; F1 victory-settings.txt wins) ----
set "_F1_HWRT="
if not defined VICTORY_BENCH_WORLD_S if exist "%VICTORY_MENU_FILE%" (
    for /f "usebackq eol=# tokens=1,* delims==" %%A in ("%VICTORY_MENU_FILE%") do (
        if /i "%%~A"=="VICTORY_HW_RT" set "_F1_HWRT=%%~B"
    )
)
if defined _F1_HWRT (
    if "%_F1_HWRT%"=="1" (
        set "VICTORY_HW_RT=1"
    ) else (
        set "VICTORY_HW_RT=0"
    )
    set "_F1_HWRT="
)
if not defined VICTORY_HW_RT set "VICTORY_HW_RT=0"
if "%VICTORY_HW_RT%"=="1" (
    set "VICTORY_RAGE_BVH_SKIP=0"
    set "VICTORY_RAGE_BVH_JOB_SKIP=0"
    set "VICTORY_RAGE_SR_FALLBACK=0"
    set "VICTORY_SKIP_BVH=0"
    set "VICTORY_BVH_MISS=0"
    set "VICTORY_RAYMISS_KEEP=1"
    if not defined VICTORY_EXACT64 set "VICTORY_EXACT64=71883e40620a567a+7168dd781ca7efb9+34992f2b65a789a5"
)

:: ---- 5. Visuals, DLSS, Input & S16 F3 Performance Panel ----
if not defined VICTORY_AMBIENT set "VICTORY_AMBIENT=0.8"
if not defined VICTORY_AMBIENT_ONCE set "VICTORY_AMBIENT_ONCE=1"
if not defined VICTORY_AMBIENT_AIR set "VICTORY_AMBIENT_AIR=1.2"
if not defined VICTORY_AMBIENT_SPECULAR set "VICTORY_AMBIENT_SPECULAR=1"
if not defined VICTORY_AMBIENT_SPECULAR_BOUND set "VICTORY_AMBIENT_SPECULAR_BOUND=1"
if not defined VICTORY_DLSS set "VICTORY_DLSS=1"
if not defined VICTORY_DLSS_MODE set "VICTORY_DLSS_MODE=performance"
if not defined VICTORY_DLSS_PRESET set "VICTORY_DLSS_PRESET=k"
if not defined VICTORY_WATER_LIGHT set "VICTORY_WATER_LIGHT=0"
if not defined VICTORY_VRS set "VICTORY_VRS=off"
if not defined VICTORY_FRAMEGEN set "VICTORY_FRAMEGEN=0"
if not defined VICTORY_FSR_FRAMEGEN set "VICTORY_FSR_FRAMEGEN=0"
if not defined VICTORY_FRAMEGEN_X set "VICTORY_FRAMEGEN_X=0"
if not defined VICTORY_FRAME_INTERVAL_MS set "VICTORY_FRAME_INTERVAL_MS=0"
if not defined VICTORY_TITLE_FPS set "VICTORY_TITLE_FPS=59"
if not defined VICTORY_MNK set "VICTORY_MNK=1"
if not defined VICTORY_NATIVE_MOUSE set "VICTORY_NATIVE_MOUSE=1"
if not defined VICTORY_MOUSE_CAPTURE set "VICTORY_MOUSE_CAPTURE=1"
if not defined VICTORY_KBM_GTA set "VICTORY_KBM_GTA=1"
if not defined VICTORY_PANEL set "VICTORY_PANEL=1"
if not defined VICTORY_CARD_METER set "VICTORY_CARD_METER=1"
if not defined VICTORY_PASS_METER set "VICTORY_PASS_METER=0"
if not defined VICTORY_CARD_METER_PIPELINES set "VICTORY_CARD_METER_PIPELINES=0"
if not defined VICTORY_TRACE set "VICTORY_TRACE=0"

echo ============================================================================
echo  Victory Hydra 3.0 (Stage 21 — MASSIVE UPDATE, larp v1.2 S0-S16 Core)
echo  Runner  : %RUNNER%
echo  Game    : %VICTORY_GAME_DIR%
echo  Cache   : %VICTORY_CACHE_DIR%
if defined VICTORY_AUTOTUNE_SUMMARY echo  AutoTune: %VICTORY_AUTOTUNE_SUMMARY%
echo  Subrend : %VICTORY_LS_SUBRENDER% threads   THIN: %VICTORY_THIN%   Pool: %VICTORY_STREAM_POOL_MB% MiB   RT: %VICTORY_HW_RT%
echo  DLSS SDK: %VICTORY_STREAMLINE_DIR%
echo  FSR3 SDK: %VICTORY_FIDELITYFX_DIR%
echo  Tip     : F1 = Menu (DLSS/FG/Exp. RT) ^| F3 = Panel ^| Setup-VIctory.cmd --tune-only
echo ============================================================================
cd /d "%ROOT%"
"%RUNNER%" run "%VICTORY_GAME_DIR%\game_scarlett_master.exe" --console %VICTORY_CONSOLE% --execute %*
exit /b %errorlevel%
