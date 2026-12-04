@echo off
setlocal EnableExtensions DisableDelayedExpansion

:: ============================================================================
:: VIctory-Hydra v2.0 (Stage 17)
:: Hydra Live F1 UI + RAGE 9 Patches + Waves 1-7 Anti-Stutter Engine
:: ============================================================================

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

:: Locate game_scarlett_master.exe (supports dropping files straight into the game folder)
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
    echo   4. "D:\down\GTA.6.Recomp-InsaneRamZes\Game\game_scarlett_master.exe" 1>&2
    echo. 1>&2
    echo How to fix: 1>&2
    echo   - Option A: Extract/copy victory.exe and Play-VIctory.cmd directly into 1>&2
    echo               the folder containing game_scarlett_master.exe. 1>&2
    echo   - Option B: Set VICTORY_GAME_DIR before running, e.g.: 1>&2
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
    exit /b 2
)

:: ---- 0a. Load optional user-overrides.txt (always wins over Auto-Tune & defaults) ----
if exist "%ROOT%\user-overrides.txt" (
    for /f "usebackq eol=# tokens=1,* delims==" %%A in ("%ROOT%\user-overrides.txt") do (
        if not "%%~A"=="" if not defined %%~A set "%%~A=%%~B"
    )
)

:: ---- 0b. Smart Hardware Auto-Tune (GPU/VRAM/CPU/RAM/HDD-SSD -> golden middle) ----
if not defined VICTORY_AUTO_TUNE set "VICTORY_AUTO_TUNE=1"
if "%VICTORY_AUTO_TUNE%"=="1" if exist "%ROOT%\Auto-Tune.ps1" (
    for /f "usebackq tokens=1,* delims==" %%A in (`powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\Auto-Tune.ps1" "%VICTORY_GAME_DIR%"`) do (
        if not "%%~A"=="" if not defined %%~A set "%%~A=%%~B"
    )
)

:: Isolated paths (never clobbers cool_fox-main settings, logs, or shader cache)
if not defined VICTORY_CONSOLE set "VICTORY_CONSOLE=series-x"
if not defined VICTORY_NATIVE_1440P set "VICTORY_NATIVE_1440P=0"
if not defined VICTORY_CACHE_DIR (
    if exist "%LOCALAPPDATA%\VIctory\cache-portheon-hydra" (
        set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-portheon-hydra"
    ) else (
        set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-hydra-v2"
    )
)
if not defined VICTORY_MENU_FILE set "VICTORY_MENU_FILE=%ROOT%\victory-settings.txt"
if not defined VICTORY_DIAG_LOG_PATH set "VICTORY_DIAG_LOG_PATH=%ROOT%\victory-diag.log"
if not defined VICTORY_LOG_FILE set "VICTORY_LOG_FILE=%ROOT%\victory-console.log"
if not defined VICTORY_LOG set "VICTORY_LOG=info"
if not defined VICTORY_MENU_PLAY set "VICTORY_MENU_PLAY=%~f0"

:: NVIDIA Streamline DLSS & AMD FidelityFX SDKs (checks local folder AND Setup-VIctory.cmd %LOCALAPPDATA%\victory paths)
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

:: ---- 1. Surgical Binary Hooks (Emulator Bypass) & Descriptor Sync ----
if not defined VICTORY_HEAP_HOOKS set "VICTORY_HEAP_HOOKS=1"
if not defined VICTORY_SYNC_IN_PLACE set "VICTORY_SYNC_IN_PLACE=1"
if not defined VICTORY_SPANS_QUICK set "VICTORY_SPANS_QUICK=1"
if not defined VICTORY_SYNC_FINE set "VICTORY_SYNC_FINE=1"
if not defined VICTORY_HEAP_SYNC_FIRST set "VICTORY_HEAP_SYNC_FIRST=1"
if not defined VICTORY_HEAP_SYNC_AT_SUBMIT set "VICTORY_HEAP_SYNC_AT_SUBMIT=1"

:: ---- 2. Write-Watch, Guard Batching & Streaming Stutter Killers ----
if not defined VICTORY_GUARD_BATCH set "VICTORY_GUARD_BATCH=1"
if not defined VICTORY_FAULT_UNLOCKED set "VICTORY_FAULT_UNLOCKED=1"
if not defined VICTORY_FAULT_ASK set "VICTORY_FAULT_ASK=0"
if not defined VICTORY_MEMORY_OWNED set "VICTORY_MEMORY_OWNED=1"
if not defined VICTORY_RANGE_LOCK set "VICTORY_RANGE_LOCK=1"
if not defined VICTORY_ASK_ONCE set "VICTORY_ASK_ONCE=1"
if not defined VICTORY_ASK_FIRST set "VICTORY_ASK_FIRST=0"
if not defined VICTORY_ASK_EARLY set "VICTORY_ASK_EARLY=0"
if not defined VICTORY_FRONT_SIFT set "VICTORY_FRONT_SIFT=1"
if not defined VICTORY_FLUSH_SIFT set "VICTORY_FLUSH_SIFT=1"
if not defined VICTORY_UNDER_THREADS set "VICTORY_UNDER_THREADS=1"
if not defined VICTORY_SWEEP_EVERY_MS set "VICTORY_SWEEP_EVERY_MS=15000"
if not defined VICTORY_COMMIT_GROWTH set "VICTORY_COMMIT_GROWTH=1"
if not defined VICTORY_COMMIT_FLOOR_MB set "VICTORY_COMMIT_FLOOR_MB=1536"
if not defined VICTORY_STORE_BESIDE set "VICTORY_STORE_BESIDE=1"
if not defined VICTORY_MAP_RUNS set "VICTORY_MAP_RUNS=1"
if not defined VICTORY_BAKE_SOURCES set "VICTORY_BAKE_SOURCES=1"
if not defined VICTORY_SOFT_VIEWS set "VICTORY_SOFT_VIEWS=copies"

:: ---- 3. RTX 3060 12 GB + Ryzen 5 5600X Submit Pipeline & Buffer Pools ----
if not defined VICTORY_PLACED_FILLS set "VICTORY_PLACED_FILLS=1"
if not defined VICTORY_DUE_INDEX set "VICTORY_DUE_INDEX=1"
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
if not defined VICTORY_WC_NO_BACK_MIN_KB set "VICTORY_WC_NO_BACK_MIN_KB=256"
if not defined VICTORY_GPU_RO_SKIP set "VICTORY_GPU_RO_SKIP=1"
if not defined VICTORY_CARD_STEPS set "VICTORY_CARD_STEPS=2"
if not defined VICTORY_CARD_REHASH_RUNS set "VICTORY_CARD_REHASH_RUNS=1"
if not defined VICTORY_JOIN_COPIES set "VICTORY_JOIN_COPIES=1"
if not defined VICTORY_WIDE_BACK set "VICTORY_WIDE_BACK=1"
if not defined VICTORY_CARD_BUFFERS_MIN_KB set "VICTORY_CARD_BUFFERS_MIN_KB=64"
if not defined VICTORY_CARD_CPU_HEAP set "VICTORY_CARD_CPU_HEAP=1"
if not defined VICTORY_VRAM_ONLY_MIRRORS set "VICTORY_VRAM_ONLY_MIRRORS=1"
if not defined VICTORY_VRAM_DISCARD_TEXTURES set "VICTORY_VRAM_DISCARD_TEXTURES=1"
if not defined VICTORY_INPLACE set "VICTORY_INPLACE=1"
if not defined VICTORY_RESIDENCY_HIGH set "VICTORY_RESIDENCY_HIGH=1"
if not defined VICTORY_WAIT_SPIN set "VICTORY_WAIT_SPIN=0"
if not defined VICTORY_PASSES_HOT set "VICTORY_PASSES_HOT=1"
if not defined VICTORY_HELPER_PRIORITY set "VICTORY_HELPER_PRIORITY=1"
if not defined VICTORY_THIN set "VICTORY_THIN=1"
if not defined VICTORY_THIN_THREADS set "VICTORY_THIN_THREADS=6"
if not defined VICTORY_THIN_COALESCE set "VICTORY_THIN_COALESCE=1"
if not defined VICTORY_JOIN_PARTS set "VICTORY_JOIN_PARTS=8"
if not defined VICTORY_LAND_THREADS set "VICTORY_LAND_THREADS=2"
if not defined VICTORY_VIEW_THREADS set "VICTORY_VIEW_THREADS=1"
if not defined VICTORY_MAP_THREADS set "VICTORY_MAP_THREADS=1"

:: ---- 4. RTX 3060 (Wave32) GPU, Shaders & Indirects ----
if not defined VICTORY_INDIRECT_WINDOW set "VICTORY_INDIRECT_WINDOW=1"
if not defined VICTORY_INDIRECT_BATCH set "VICTORY_INDIRECT_BATCH=3"
if not defined VICTORY_INDIRECT_MERGE set "VICTORY_INDIRECT_MERGE=1"
if not defined VICTORY_QUIET_WAITS set "VICTORY_QUIET_WAITS=1"
if not defined VICTORY_CLAMP_EARLY set "VICTORY_CLAMP_EARLY=1"
if not defined VICTORY_ALIAS_DIRECT set "VICTORY_ALIAS_DIRECT=1"
if not defined VICTORY_RT_SKIP_DEAD set "VICTORY_RT_SKIP_DEAD=1"
if not defined VICTORY_RT_SKIP_GATHER_COPY set "VICTORY_RT_SKIP_GATHER_COPY=1"
if not defined VICTORY_RT_RESOLVE set "VICTORY_RT_RESOLVE=0"
if not defined VICTORY_UNIFORM_LOADS set "VICTORY_UNIFORM_LOADS=1"
if not defined VICTORY_BVH_STUB set "VICTORY_BVH_STUB=0"
if not defined VICTORY_BVH_MISS set "VICTORY_BVH_MISS=1"
if not defined VICTORY_LEAVE_OUT set "VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298"
if not defined VICTORY_EARLY_DEPTH set "VICTORY_EARLY_DEPTH=1"
if not defined VICTORY_NAN_SCRUB set "VICTORY_NAN_SCRUB=1"
if not defined VICTORY_SHADER_OPT set "VICTORY_SHADER_OPT=511"
if not defined VICTORY_FAST_FLOAT set "VICTORY_FAST_FLOAT=1"
if not defined VICTORY_PIPELINE_BOOK set "VICTORY_PIPELINE_BOOK=1"
if not defined VICTORY_PIPELINE_PREFETCH set "VICTORY_PIPELINE_PREFETCH=1"
if not defined VICTORY_PIPELINE_WAIT_SHARED set "VICTORY_PIPELINE_WAIT_SHARED=1"
if not defined VICTORY_PIPELINE_WAIT_MS set "VICTORY_PIPELINE_WAIT_MS=30"
if not defined VICTORY_PIPELINE_WAIT_FREE set "VICTORY_PIPELINE_WAIT_FREE=1"
if not defined VICTORY_PIPELINE_BOOST set "VICTORY_PIPELINE_BOOST=1"
if not defined VICTORY_PIPELINE_LOWEST set "VICTORY_PIPELINE_LOWEST=0"
if not defined VICTORY_PIPELINE_WORKERS set "VICTORY_PIPELINE_WORKERS=4"

:: ---- 5. Textures, Streaming & DirectStorage (HDD-friendly) ----
if not defined VICTORY_TEXTURE_POOL set "VICTORY_TEXTURE_POOL=1"
if not defined VICTORY_RIPE_BLOCKS set "VICTORY_RIPE_BLOCKS=0"
if not defined VICTORY_TEXTURE_NO_WAIT set "VICTORY_TEXTURE_NO_WAIT=1"
if not defined VICTORY_TEXTURE_CATCHUP set "VICTORY_TEXTURE_CATCHUP=1"
if not defined VICTORY_TEXTURE_STAGE_MS set "VICTORY_TEXTURE_STAGE_MS=14"
if not defined VICTORY_TEXSPK_PASS_MS set "VICTORY_TEXSPK_PASS_MS=8"
if not defined VICTORY_TEX_REF_BUDGET_MS set "VICTORY_TEX_REF_BUDGET_MS=8"
if not defined VICTORY_PRELUDE_UPLOADS set "VICTORY_PRELUDE_UPLOADS=1"
if not defined VICTORY_SHOW_NEW_LATER set "VICTORY_SHOW_NEW_LATER=0"
if not defined VICTORY_POOL_SMALL set "VICTORY_POOL_SMALL=1"
if not defined VICTORY_TABLED_REREAD set "VICTORY_TABLED_REREAD=1"
if not defined VICTORY_QUEUE_HOST_TEXTURES set "VICTORY_QUEUE_HOST_TEXTURES=0"
if not defined VICTORY_LEVELS_ON_DEMAND set "VICTORY_LEVELS_ON_DEMAND=auto"
if not defined VICTORY_GPU_DETILE set "VICTORY_GPU_DETILE=1"
if not defined VICTORY_UPLOAD_AHEAD set "VICTORY_UPLOAD_AHEAD=1"
if not defined VICTORY_SHOW_AFTER set "VICTORY_SHOW_AFTER=1"
:: HDD-optimal: 4 workers decode ZLIB/BCPack & read SSD cache in parallel; raw HDD disk reads auto-serialize per drive
if not defined VICTORY_DSTORAGE_WORKERS set "VICTORY_DSTORAGE_WORKERS=4"
:: Reuse existing BCPack/ZLIB SSD cache if present, otherwise store under VICTORY_CACHE_DIR\bcpack-cache
if not defined VICTORY_BCPACK_CACHE set "VICTORY_BCPACK_CACHE=1"
if not defined VICTORY_BCPACK_CACHE_MB set "VICTORY_BCPACK_CACHE_MB=20480"
if not defined VICTORY_BCPACK_CACHE_DIR (
    if exist "%LOCALAPPDATA%\VIctory\cache-pareto\bcpack-cache" (
        set "VICTORY_BCPACK_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto\bcpack-cache"
    ) else (
        set "VICTORY_BCPACK_CACHE_DIR=%VICTORY_CACHE_DIR%\bcpack-cache"
    )
)
:: Auto-skip startup logos & non-looping intro Bink movies
if not defined VICTORY_SKIP_BINK set "VICTORY_SKIP_BINK=1"

:: ---- 5b. Stage 15 RAGE 9 Binary Patches (high fidelity: keep road deepsurface/tessellation & crisp trees) ----
if not defined VICTORY_VOLUMETRIC_QUALITY set "VICTORY_VOLUMETRIC_QUALITY=1"
if not defined VICTORY_TREE_TESS set "VICTORY_TREE_TESS=0"
if not defined VICTORY_TREE_QUALITY set "VICTORY_TREE_QUALITY=high"
if not defined VICTORY_GRASS_SHADOWS set "VICTORY_GRASS_SHADOWS=0"
if not defined VICTORY_SHADOW_EXTRAS set "VICTORY_SHADOW_EXTRAS=0"
if not defined VICTORY_TESS_LOW set "VICTORY_TESS_LOW=0"
if not defined VICTORY_RING_INIT_GUARD set "VICTORY_RING_INIT_GUARD=1"
:: Level 3 RAM/VRAM Split: real title-only XMem accounting (`VICTORY_TITLE_MEMORY_REAL=1`).
:: Stock Series X physical streaming pool (6236 MiB) stays intact on 32 GB RAM PCs so RAGE 9
:: never evicts streamed road mip0 / vehicle LOD0 back to HDD; set VICTORY_STREAM_POOL_MB=4608 on 16 GB PCs.
if not defined VICTORY_TITLE_MEMORY_REAL set "VICTORY_TITLE_MEMORY_REAL=1"
if not defined VICTORY_STREAM_POOL_MB set "VICTORY_STREAM_POOL_MB=0"

:: ---- 6. Crisp Visuals, Input & Pacing (F1 victory-settings.txt overrides these) ----
if not defined VICTORY_AMBIENT set "VICTORY_AMBIENT=0.9"
if not defined VICTORY_AMBIENT_ONCE set "VICTORY_AMBIENT_ONCE=1"
if not defined VICTORY_AMBIENT_RT set "VICTORY_AMBIENT_RT=0.85,1.6"
if not defined VICTORY_AMBIENT_AIR set "VICTORY_AMBIENT_AIR=1.2"
if not defined VICTORY_AMBIENT_SPECULAR set "VICTORY_AMBIENT_SPECULAR=0.45,0.15"
if not defined VICTORY_DLSS set "VICTORY_DLSS=1"
if not defined VICTORY_DLSS_MODE set "VICTORY_DLSS_MODE=performance"
if not defined VICTORY_WATER_LIGHT set "VICTORY_WATER_LIGHT=0"
if not defined VICTORY_VRS set "VICTORY_VRS=0"
if not defined VICTORY_FRAMEGEN set "VICTORY_FRAMEGEN=0"
if not defined VICTORY_FSR_FRAMEGEN set "VICTORY_FSR_FRAMEGEN=1"
if not defined VICTORY_FRAMEGEN_X set "VICTORY_FRAMEGEN_X=0"
if not defined VICTORY_FRAME_INTERVAL_MS set "VICTORY_FRAME_INTERVAL_MS=0"
if not defined VICTORY_TITLE_FPS set "VICTORY_TITLE_FPS=59"
if not defined VICTORY_MNK set "VICTORY_MNK=1"
if not defined VICTORY_NATIVE_MOUSE set "VICTORY_NATIVE_MOUSE=1"
if not defined VICTORY_MOUSE_CAPTURE set "VICTORY_MOUSE_CAPTURE=1"
if not defined VICTORY_KBM_GTA set "VICTORY_KBM_GTA=1"
if not defined VICTORY_PORT_CONSTANTS set "VICTORY_PORT_CONSTANTS=0"
if not defined VICTORY_PORT_CBV set "VICTORY_PORT_CBV=0"

:: ---- 7. [EXPERIMENTAL] Wave 5-8 Features (each logs [EXP] & can be toggled 0/1 independently) ----
if not defined VICTORY_EXP_SECTION_MB set "VICTORY_EXP_SECTION_MB=16"
if not defined VICTORY_EXP_TITLE_SUBMIT_MERGE set "VICTORY_EXP_TITLE_SUBMIT_MERGE=1"
if not defined VICTORY_EXP_AMBIENT_CLEAN set "VICTORY_EXP_AMBIENT_CLEAN=1"
if not defined VICTORY_EXP_DIGEST_AES set "VICTORY_EXP_DIGEST_AES=1"
if not defined VICTORY_EXP_GPU_ONLY set "VICTORY_EXP_GPU_ONLY=1"
if not defined VICTORY_EXP_TAKE_BLOCKS set "VICTORY_EXP_TAKE_BLOCKS=1"
if not defined VICTORY_PAIRED_LANES set "VICTORY_PAIRED_LANES=1"

echo ============================================================================
echo  VIctory-Hydra v2.1 (Stage 18 — 30s Fast Boot ^& RAM/VRAM Split)
echo  Game    : %VICTORY_GAME_DIR%
setlocal EnableDelayedExpansion
if defined VICTORY_AUTOTUNE_SUMMARY echo  AutoTune: !VICTORY_AUTOTUNE_SUMMARY!
endlocal
echo  DLSS SDK: %VICTORY_STREAMLINE_DIR%
echo  FSR3 SDK: %VICTORY_FIDELITYFX_DIR%
echo  Console : %VICTORY_CONSOLE%   Diag Log: %VICTORY_DIAG_LOG_PATH%
echo  Tip     : Press F1 in-game for Menu ^| Edit user-overrides.txt to customize
echo ============================================================================
cd /d "%ROOT%"
"%RUNNER%" run "%VICTORY_GAME_DIR%\game_scarlett_master.exe" --console %VICTORY_CONSOLE% --execute %*
exit /b %errorlevel%
