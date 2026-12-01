@echo off
setlocal EnableExtensions DisableDelayedExpansion

:: VIctory-Hydra portable launcher (verified RTX / D3D12 performance + visual baseline).
:: Put persistent personal overrides in victory.user.cmd (git-ignored, kept on updates),
:: or define VICTORY_* in your shell before running this script.

if exist "%~dp0victory.user.cmd" call "%~dp0victory.user.cmd"
set "VICTORY_ROOT=%~dp0"

if defined VICTORY_CONFIG set "VICTORY_CONFIG=%VICTORY_CONFIG:"=%"
if not defined VICTORY_CONFIG if exist "%~dp0victory.toml" set "VICTORY_CONFIG=%~dp0victory.toml"
if defined VICTORY_CONFIG if not exist "%VICTORY_CONFIG%" (
  echo. 1>&2
  echo ERROR: VICTORY_CONFIG points at "%VICTORY_CONFIG%", which does not exist. 1>&2
  echo %cmdcmdline% | findstr /i /c:"/c \"\"" >nul && pause
  exit /b 2
)

if not defined VICTORY_GAME_DIR (
  for /f "usebackq delims=" %%G in (`powershell -NoProfile -Command "$p=$null; $q=[char]34; $sq=[char]39; $cands=if($env:VICTORY_CONFIG){ @($env:VICTORY_CONFIG) } else { @((Join-Path $env:VICTORY_ROOT 'victory.toml'),(Join-Path $env:VICTORY_ROOT 'victory.example.toml')) }; foreach($f in $cands){ if(Test-Path -LiteralPath $f){ foreach($l in Get-Content -LiteralPath $f -Encoding UTF8){ if($l -match '^\s*game_dir\s*=\s*(.+)$'){ $raw=$Matches[1].Trim(); if($raw.StartsWith($q)){ $v=''; for($i=1;$i -lt $raw.Length;$i++){ if($raw[$i] -eq '\' -and $i+1 -lt $raw.Length){ $v+=$raw[$i+1]; $i++; continue }; if($raw[$i] -eq $q){ break }; $v+=$raw[$i] } } elseif($raw.StartsWith($sq)){ $e=$raw.IndexOf($sq,1); if($e -ge 1){ $v=$raw.Substring(1,$e-1) } else { $v='' } } else { $v=($raw -replace '\s*#.*$','').Trim() }; if($v -match '(?i)[\\/]game_scarlett_master\.exe$'){ $v=Split-Path $v -Parent }; if(Test-Path -LiteralPath (Join-Path $v 'game_scarlett_master.exe')){ $p=$v; break } } } }; if($p){ break } }; if($p){ $p }"`) do set "VICTORY_GAME_DIR=%%G"
)
if not defined VICTORY_GAME_DIR (
  if exist "%~dp0..\Game\game_scarlett_master.exe" (
    set "VICTORY_GAME_DIR=%~dp0..\Game"
  ) else (
    set "VICTORY_GAME_DIR=%~dp0..\GTA6.Xbox.v1.0.2.1"
  )
)
if /i "%VICTORY_GAME_DIR:~-24%"=="\game_scarlett_master.exe" set "VICTORY_GAME_DIR=%VICTORY_GAME_DIR:~0,-24%"
if not exist "%VICTORY_GAME_DIR%\game_scarlett_master.exe" (
  echo. 1>&2
  echo ERROR: Could not find game_scarlett_master.exe in: 1>&2
  echo   "%VICTORY_GAME_DIR%" 1>&2
  echo. 1>&2
  echo Fix ^(pick one^): 1>&2
  echo   1^) Copy victory.example.toml to victory.toml and set: 1>&2
  echo        game_dir = 'D:\path\to\folder\with\game_scarlett_master.exe' 1>&2
  echo   2^) Or set it in your terminal before launching: 1>&2
  echo        set VICTORY_GAME_DIR=D:\path\to\folder\with\game_scarlett_master.exe 1>&2
  echo. 1>&2
  echo %cmdcmdline% | findstr /i /c:"/c \"\"" >nul && pause
  exit /b 2
)

set "runner=%VICTORY_RUNNER%"
if not defined runner (
  for /f "usebackq delims=" %%R in (`powershell -NoProfile -Command "$dst = Join-Path $env:VICTORY_ROOT 'victory.exe'; $c=@(); if($env:CARGO_TARGET_DIR){ $c += (Join-Path $env:CARGO_TARGET_DIR 'release\victory.exe') }; $c += 'C:\cargo-target\victory\release\victory.exe'; $c += (Join-Path $env:VICTORY_ROOT 'target\release\victory.exe'); $c += $dst; $best = $c | Where-Object { Test-Path -LiteralPath $_ } | Sort-Object { (Get-Item -LiteralPath $_).LastWriteTimeUtc } -Descending | Select-Object -First 1; if($best -and ($best -ne $dst) -and (Test-Path -LiteralPath (Join-Path $env:VICTORY_ROOT 'nvidia-sdk'))){ try { Copy-Item -LiteralPath $best -Destination $dst -Force; $best = $dst } catch {} }; if($best){ $best }"`) do set "runner=%%R"
)
if not defined runner (
  echo ERROR: Runtime not found. Run .\Setup-VIctory.cmd or: cargo build --release --locked -p victory 1>&2
  echo %cmdcmdline% | findstr /i /c:"/c \"\"" >nul && pause
  exit /b 2
)

for %%I in ("%runner%") do set "runner_dir=%%~dpI"
if not exist "%runner_dir%D3D12\D3D12Core.dll" (
  if exist "%~dp0D3D12\D3D12Core.dll" (
    if not exist "%runner_dir%D3D12" mkdir "%runner_dir%D3D12" >nul 2>&1
    copy /Y "%~dp0D3D12\D3D12Core.dll" "%runner_dir%D3D12\D3D12Core.dll" >nul
  )
)
if not exist "%runner_dir%D3D12\D3D12Core.dll" (
  echo ERROR: Missing DirectX 12 Agility SDK 1.620.2 ^(x64^): "%runner_dir%D3D12\D3D12Core.dll" 1>&2
  echo Run .\Setup-VIctory.cmd or .\Get-Agility-SDK.cmd to download it automatically. 1>&2
  echo %cmdcmdline% | findstr /i /c:"/c \"\"" >nul && pause
  exit /b 2
)

:: Hardware auto-tune (CPU threads, HDD/SSD streaming, VRAM share). Only fills variables you have not set; skip with VICTORY_AUTOTUNE=0.
if not "%VICTORY_AUTOTUNE%"=="0" if exist "%~dp0scripts\autotune.ps1" (
  for /f "usebackq tokens=1,* delims==" %%A in (`powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\autotune.ps1" "%VICTORY_GAME_DIR%"`) do if not defined %%A set "%%A=%%B"
)

if not defined VICTORY_CACHE_DIR (
  for /f "usebackq delims=" %%C in (`powershell -NoProfile -Command "$q=[char]34; $sq=[char]39; $f=if($env:VICTORY_CONFIG){ $env:VICTORY_CONFIG } else { Join-Path $env:VICTORY_ROOT 'victory.toml' }; if(Test-Path -LiteralPath $f){ foreach($l in Get-Content -LiteralPath $f -Encoding UTF8){ if($l -match '^\s*cache_dir\s*=\s*(.+)$'){ $raw=$Matches[1].Trim(); if($raw.StartsWith($q)){ $v=''; for($i=1;$i -lt $raw.Length;$i++){ if($raw[$i] -eq '\' -and $i+1 -lt $raw.Length){ $v+=$raw[$i+1]; $i++; continue }; if($raw[$i] -eq $q){ break }; $v+=$raw[$i] } } elseif($raw.StartsWith($sq)){ $e=$raw.IndexOf($sq,1); if($e -ge 1){ $v=$raw.Substring(1,$e-1) } else { $v='' } } else { $v=($raw -replace '\s*#.*$','').Trim() }; if($v){ $v; break } } } }"`) do set "VICTORY_CACHE_DIR=%%C"
)
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto"
if not defined VICTORY_CONSOLE set "VICTORY_CONSOLE=series-s"

:: Renderer Ports & Async Pipeline (PORT_CONSTANTS=0 keeps constants in GPU VRAM, avoiding PCIe/order stalls on RTX)
if not defined VICTORY_PORT_CONSTANTS set "VICTORY_PORT_CONSTANTS=0"
if not defined VICTORY_PORT_DESCRIPTORS set "VICTORY_PORT_DESCRIPTORS=1"
if not defined VICTORY_PORT_CBV set "VICTORY_PORT_CBV=0"
if not defined VICTORY_PORT_GUARD set "VICTORY_PORT_GUARD=1"
if not defined VICTORY_PORT_JOURNAL set "VICTORY_PORT_JOURNAL=1"
if not defined VICTORY_AUTO_A set "VICTORY_AUTO_A=300"
if not defined VICTORY_UP_QUEUE set "VICTORY_UP_QUEUE=1"
if not defined VICTORY_JOIN_BARRIERS set "VICTORY_JOIN_BARRIERS=1"
if not defined VICTORY_READBACK_POOL set "VICTORY_READBACK_POOL=1"
if not defined VICTORY_TEXBACK_ASYNC set "VICTORY_TEXBACK_ASYNC=1"
if not defined VICTORY_LIBRARY_STORE_LATER set "VICTORY_LIBRARY_STORE_LATER=1"
if not defined VICTORY_LIBRARY_SAVE_S set "VICTORY_LIBRARY_SAVE_S=120"

:: Lighting, Reflection, Texture Stability & Stage 11-14 Optimizations
if not defined VICTORY_AMBIENT set "VICTORY_AMBIENT=0.9"
if not defined VICTORY_AMBIENT_SPECULAR set "VICTORY_AMBIENT_SPECULAR=0"
if not defined VICTORY_AMBIENT_SPECULAR_ALPHA set "VICTORY_AMBIENT_SPECULAR_ALPHA=0"
if not defined VICTORY_AMBIENT_ONCE set "VICTORY_AMBIENT_ONCE=0"
if not defined VICTORY_AMBIENT_SHADE set "VICTORY_AMBIENT_SHADE=0.85,0.6"
if not defined VICTORY_AMBIENT_AIR set "VICTORY_AMBIENT_AIR=1.5"
if not defined VICTORY_AMBIENT_REFLECT set "VICTORY_AMBIENT_REFLECT=1.5"
if not defined VICTORY_KEEP_SHOWN set "VICTORY_KEEP_SHOWN=1"
if not defined VICTORY_STALE_KEEP_MS set "VICTORY_STALE_KEEP_MS=10000"
if not defined VICTORY_STALE_KEEP_MAX_MS set "VICTORY_STALE_KEEP_MAX_MS=120000"
if not defined VICTORY_TEXTURE_BACK_MODES set "VICTORY_TEXTURE_BACK_MODES=0"
if not defined VICTORY_TEXTURE_NO_WAIT set "VICTORY_TEXTURE_NO_WAIT=1"
if not defined VICTORY_GPU_DETILE set "VICTORY_GPU_DETILE=1"
if not defined VICTORY_CARD_TOUCHED set "VICTORY_CARD_TOUCHED=1"
if not defined VICTORY_ENHANCED_BARRIERS set "VICTORY_ENHANCED_BARRIERS=1"
if not defined VICTORY_ENHANCED_GLOBAL set "VICTORY_ENHANCED_GLOBAL=0"
if not defined VICTORY_BORDERLESS set "VICTORY_BORDERLESS=1"
if not defined VICTORY_KBM_GTA set "VICTORY_KBM_GTA=1"
if not defined VICTORY_MOUSE_AUTOLOCK set "VICTORY_MOUSE_AUTOLOCK=1"
if not defined VICTORY_RASTER_WAIT_MS set "VICTORY_RASTER_WAIT_MS=4"
if not defined VICTORY_COMPUTE_LIVE_WAIT_MS set "VICTORY_COMPUTE_LIVE_WAIT_MS=0"
if not defined VICTORY_SCREEN_LIVE_WAIT_MS set "VICTORY_SCREEN_LIVE_WAIT_MS=0"
if not defined VICTORY_PIPELINE_BOOT_FRAMES set "VICTORY_PIPELINE_BOOT_FRAMES=300"
if not defined VICTORY_THIN_GATE set "VICTORY_THIN_GATE=0"
if not defined VICTORY_PIPELINE_PIECES set "VICTORY_PIPELINE_PIECES=0"
:: Tier 2 foveated VRS, only on opaque 3D depth-writing passes (never post-DLSS / UI): no 2x2 mosaic, no blur.
if not defined VICTORY_VRS set "VICTORY_VRS=soft"
if not defined VICTORY_CARD_COMPARE_EVERY set "VICTORY_CARD_COMPARE_EVERY=60"
if not defined VICTORY_CARD_COMPARE_EVERY_AHEAD set "VICTORY_CARD_COMPARE_EVERY_AHEAD=0"
:: Shared shader-translation & pipeline-library defaults (kept in lockstep with Warm-Shaders.cmd)
if exist "%~dp0scripts\shader-env.cmd" call "%~dp0scripts\shader-env.cmd"
:: Stage 12-15 visually-verified Max-FPS RAGE 9 GPU tuning (also live/restart-toggleable in F1 menu)
if not defined VICTORY_LOW_SHADOWS set "VICTORY_LOW_SHADOWS=1024"
if not defined VICTORY_LOW_VOLUMETRIC set "VICTORY_LOW_VOLUMETRIC=1"
if not defined VICTORY_LOD_SCALE set "VICTORY_LOD_SCALE=0.25"
if not defined VICTORY_SMALL_CULL set "VICTORY_SMALL_CULL=4.5"
if not defined VICTORY_VEHICLE_LOD_BIAS set "VICTORY_VEHICLE_LOD_BIAS=1.5"
:: Stage 15 RAGE 9 settings patches (game_scarlett_master.exe 1.0.2.1; byte-verified, skipped with "Differs" on another build).
:: Quality tiers: 0/low, 1/med, 2/high, 3/ultra. Set a variable to "stock" (or 0 for the switches) to keep the game's own value.
if not defined VICTORY_VOLUMETRIC_QUALITY set "VICTORY_VOLUMETRIC_QUALITY=0"
if not defined VICTORY_TREE_TESS set "VICTORY_TREE_TESS=0"
if not defined VICTORY_TREE_QUALITY set "VICTORY_TREE_QUALITY=med"
if not defined VICTORY_GRASS_SHADOWS set "VICTORY_GRASS_SHADOWS=0"
if not defined VICTORY_SHADOW_EXTRAS set "VICTORY_SHADOW_EXTRAS=0"
if not defined VICTORY_TESS_LOW set "VICTORY_TESS_LOW=1"
if exist "%~dp0mods" if not defined VICTORY_MODS_DIR set "VICTORY_MODS_DIR=%~dp0mods"

:: Multithreaded Submission & Memory Residency
if not defined VICTORY_RELAY set "VICTORY_RELAY=2"
if not defined VICTORY_WIDE_BACK set "VICTORY_WIDE_BACK=1"
if not defined VICTORY_CARD_REHASH_RUNS set "VICTORY_CARD_REHASH_RUNS=1"
if not defined VICTORY_JOIN_COPIES set "VICTORY_JOIN_COPIES=1"
if not defined VICTORY_INDIRECT_WINDOW set "VICTORY_INDIRECT_WINDOW=1"
if not defined VICTORY_RELAY_COPY set "VICTORY_RELAY_COPY=1"
if not defined VICTORY_RELAY_COPY_RUNS set "VICTORY_RELAY_COPY_RUNS=1"
if not defined VICTORY_CARD_STEPS set "VICTORY_CARD_STEPS=2"
if not defined VICTORY_PLACED_ORDER set "VICTORY_PLACED_ORDER=1"
if not defined VICTORY_FILL_TITLE set "VICTORY_FILL_TITLE=2"
if not defined VICTORY_INDIRECT_BATCH set "VICTORY_INDIRECT_BATCH=2"
if not defined VICTORY_CARD_AWAKE set "VICTORY_CARD_AWAKE=0"
if not defined VICTORY_TEXTURE_STAGE_MS set "VICTORY_TEXTURE_STAGE_MS=12"
if not defined VICTORY_TEXSPK_PASS_MS set "VICTORY_TEXSPK_PASS_MS=5"
if not defined VICTORY_TEXTURE_CATCHUP_FRAMES set "VICTORY_TEXTURE_CATCHUP_FRAMES=120"
if not defined VICTORY_PASSES_HOT set "VICTORY_PASSES_HOT=1"
if not defined VICTORY_UAV_POOL set "VICTORY_UAV_POOL=1"
if not defined VICTORY_ALLOCATOR_TRIM set "VICTORY_ALLOCATOR_TRIM=0"
if not defined VICTORY_CARD_PRESSURE set "VICTORY_CARD_PRESSURE=1"
if not defined VICTORY_ROOM_REAL set "VICTORY_ROOM_REAL=1"
if not defined VICTORY_TEXTURE_FIRST_UPLOAD_MB set "VICTORY_TEXTURE_FIRST_UPLOAD_MB=128"
if not defined VICTORY_SHARED_PRESSURE set "VICTORY_SHARED_PRESSURE=1"
if not defined VICTORY_COMPILE_MEMORY set "VICTORY_COMPILE_MEMORY=1"
if not defined VICTORY_FETCH_STEPDOWN set "VICTORY_FETCH_STEPDOWN=1"
if not defined VICTORY_TEARING set "VICTORY_TEARING=1"
if not defined VICTORY_SHOW_AFTER set "VICTORY_SHOW_AFTER=1"
if not defined VICTORY_THIN set "VICTORY_THIN=1"
if not defined VICTORY_THIN_THREADS set "VICTORY_THIN_THREADS=4"
if not defined VICTORY_LAND_THREADS set "VICTORY_LAND_THREADS=3"
if not defined VICTORY_MAP_THREADS set "VICTORY_MAP_THREADS=1"
if not defined VICTORY_WIDE_MERGE set "VICTORY_WIDE_MERGE=1"
if not defined VICTORY_UPLOAD_AHEAD set "VICTORY_UPLOAD_AHEAD=1"
if not defined VICTORY_LEVELS_ON_DEMAND set "VICTORY_LEVELS_ON_DEMAND=0"
if not defined VICTORY_ASYNC_SUBMIT set "VICTORY_ASYNC_SUBMIT=1"
if not defined VICTORY_SUBMIT_FRAMES set "VICTORY_SUBMIT_FRAMES=2"
if not defined VICTORY_JOIN_PARTS set "VICTORY_JOIN_PARTS=48"
if not defined VICTORY_JOIN_LISTS set "VICTORY_JOIN_LISTS=128"
if not defined VICTORY_CARD_BUFFERS_MIN_KB set "VICTORY_CARD_BUFFERS_MIN_KB=128"
if not defined VICTORY_CARD_BUFFERS_MB set "VICTORY_CARD_BUFFERS_MB=1536"
if not defined VICTORY_CARD_WINDOWS_MB set "VICTORY_CARD_WINDOWS_MB=1024"
if not defined VICTORY_CARD_RESERVE_BUDGETS set "VICTORY_CARD_RESERVE_BUDGETS=1"
if not defined VICTORY_SETTLE_ROOM set "VICTORY_SETTLE_ROOM=1"
if not defined VICTORY_WAIT_RESIDENT set "VICTORY_WAIT_RESIDENT=0"

:: Unified Multi-Fork Optimizations
if not defined VICTORY_MASKED_PATCH set "VICTORY_MASKED_PATCH=1"
if not defined VICTORY_PATCH_LEAN set "VICTORY_PATCH_LEAN=1"
if not defined VICTORY_PATCH_PAGE_RUNS set "VICTORY_PATCH_PAGE_RUNS=8"
if not defined VICTORY_HEAP_SYNC_EARLY set "VICTORY_HEAP_SYNC_EARLY=1"
if not defined VICTORY_VIEW_THREADS set "VICTORY_VIEW_THREADS=4"
if not defined VICTORY_UNDER_THREADS set "VICTORY_UNDER_THREADS=2"
if not defined VICTORY_MESH_LAUNCH set "VICTORY_MESH_LAUNCH=1"
if not defined VICTORY_PORT_CONSTANTS_ORDER set "VICTORY_PORT_CONSTANTS_ORDER=0"
if not defined VICTORY_PORT_CONSTANTS_ORDER_ALONE set "VICTORY_PORT_CONSTANTS_ORDER_ALONE=0"
if not defined VICTORY_SCRATCH_ANY_SIZE set "VICTORY_SCRATCH_ANY_SIZE=1"
if not defined VICTORY_SCRATCH_SPARE_MB set "VICTORY_SCRATCH_SPARE_MB=256"
if not defined VICTORY_SHADER_FAST_BITS set "VICTORY_SHADER_FAST_BITS=24"
if not defined VICTORY_SCOPED_CARD_BARRIERS set "VICTORY_SCOPED_CARD_BARRIERS=1"
if not defined VICTORY_NAN_SCRUB set "VICTORY_NAN_SCRUB=1"
if not defined VICTORY_CARD_BIG_ROOM set "VICTORY_CARD_BIG_ROOM=256"
if not defined VICTORY_UM_TEXLOOK set "VICTORY_UM_TEXLOOK=1"
if not defined VICTORY_UM_COALESCE_KB set "VICTORY_UM_COALESCE_KB=0"
if not defined VICTORY_UM_WATCH set "VICTORY_UM_WATCH=0"
if not defined VICTORY_TABLES_BY_CONTENT set "VICTORY_TABLES_BY_CONTENT=0"
if not defined VICTORY_REMAP_SAME set "VICTORY_REMAP_SAME=1"
if not defined VICTORY_ALIAS_RUNS set "VICTORY_ALIAS_RUNS=1"
if not defined VICTORY_ASK_EARLY set "VICTORY_ASK_EARLY=2"
if not defined VICTORY_LAND_SKIP set "VICTORY_LAND_SKIP=1"
if not defined VICTORY_PLACED_FORWARD set "VICTORY_PLACED_FORWARD=1"
if not defined VICTORY_DYNAMIC_SLAB set "VICTORY_DYNAMIC_SLAB=1"
if not defined VICTORY_ASYNC_RECYCLE set "VICTORY_ASYNC_RECYCLE=1"
if not defined VICTORY_HEAP_ROUND set "VICTORY_HEAP_ROUND=32"
if not defined VICTORY_WINDOWS_BAR_MB set "VICTORY_WINDOWS_BAR_MB=0"
if not defined VICTORY_EARLY_DEPTH set "VICTORY_EARLY_DEPTH=1"
if not defined VICTORY_WC_NO_BACK set "VICTORY_WC_NO_BACK=1"
if not defined VICTORY_WC_NO_BACK_MIN_KB set "VICTORY_WC_NO_BACK_MIN_KB=1024"
if not defined VICTORY_SPANS_QUICK set "VICTORY_SPANS_QUICK=1"
if not defined VICTORY_ROOT_BIND_CACHE set "VICTORY_ROOT_BIND_CACHE=1"
if not defined VICTORY_WAVE_ZERO_MASK set "VICTORY_WAVE_ZERO_MASK=1"
if not defined VICTORY_RESINFO_MIP_BOUNDS set "VICTORY_RESINFO_MIP_BOUNDS=1"
if not defined VICTORY_RESINFO_SHAPE set "VICTORY_RESINFO_SHAPE=1"
if not defined VICTORY_RESINFO_MSAA set "VICTORY_RESINFO_MSAA=1"
if not defined VICTORY_RESINFO_D16 set "VICTORY_RESINFO_D16=1"
if not defined VICTORY_COMPUTE_WINDOW_COHERENCE set "VICTORY_COMPUTE_WINDOW_COHERENCE=1"
:: Lit reflective water (about 0.3 ms measured on RTX 3060; the Wave64 pairing fix removed the dark blocks).
if not defined VICTORY_WATER_LIGHT set "VICTORY_WATER_LIGHT=1"
if not defined VICTORY_HAIR set "VICTORY_HAIR=1"
if not defined VICTORY_LEAVE_OUT set "VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298,49f7165e4cfef27a,5d113aa6830760b6"
if not defined VICTORY_SKIP_RT_TRACE set "VICTORY_SKIP_RT_TRACE=1"
if not defined VICTORY_SKIP_RT_SKIN set "VICTORY_SKIP_RT_SKIN=1"
if not defined VICTORY_POOL_GATE set "VICTORY_POOL_GATE=1"
if not defined VICTORY_PRELUDE_POOL set "VICTORY_PRELUDE_POOL=1"
if not defined VICTORY_DYNAMIC_WAIT set "VICTORY_DYNAMIC_WAIT=1"
if not defined VICTORY_THIN_BAKE set "VICTORY_THIN_BAKE=2"
if not defined VICTORY_DRIVER_WATCH set "VICTORY_DRIVER_WATCH=1"

:: DirectStorage & Pipeline Compilation
if not defined VICTORY_DSTORAGE_IO set "VICTORY_DSTORAGE_IO=handles"
if not defined VICTORY_DSTORAGE_SORT set "VICTORY_DSTORAGE_SORT=1"
if not defined VICTORY_DSTORAGE_WORKERS set "VICTORY_DSTORAGE_WORKERS=3"
if not defined VICTORY_DSTORAGE_DECODE_WORKERS set "VICTORY_DSTORAGE_DECODE_WORKERS=4"
if not defined VICTORY_DSTORAGE_CANCEL set "VICTORY_DSTORAGE_CANCEL=1"
if not defined VICTORY_DSTORAGE_ERROR_RECORD set "VICTORY_DSTORAGE_ERROR_RECORD=1"
if not defined VICTORY_DSTORAGE_PAGE_LIST set "VICTORY_DSTORAGE_PAGE_LIST=1"
if not defined VICTORY_DSTORAGE_FILE_SOURCE set "VICTORY_DSTORAGE_FILE_SOURCE=1"
:: Bounded on-disk SSD cache for decoded BCPack textures (<VICTORY_CACHE_DIR>\bcpack-cache; auto-leaves >= 2 GB free)
if not defined VICTORY_BCPACK_CACHE set "VICTORY_BCPACK_CACHE=1"
if not defined VICTORY_BCPACK_CACHE_MB set "VICTORY_BCPACK_CACHE_MB=8192"
if not defined VICTORY_PIPELINE_LOWEST set "VICTORY_PIPELINE_LOWEST=0"
if not defined VICTORY_PIPELINE_WORKERS set "VICTORY_PIPELINE_WORKERS=4"
if not defined VICTORY_PIPELINE_BOOK set "VICTORY_PIPELINE_BOOK=1"
if not defined VICTORY_LIBRARY_STATIC_SAMPLERS set "VICTORY_LIBRARY_STATIC_SAMPLERS=1"

:: NVIDIA DLSS Super Resolution & AMD FSR 3 Frame Generation (auto-enabled when SDK DLLs are fetched; skip Streamline on AMD/Intel).
:: Note: avoid wrapping set+use in (...) under DisableDelayedExpansion so %VICTORY_STREAMLINE_DIR% expands properly.
if /i "%VICTORY_GPU_VENDOR%"=="AMD" goto :skip_streamline
if /i "%VICTORY_GPU_VENDOR%"=="INTEL" goto :skip_streamline
if not defined VICTORY_STREAMLINE_DIR if exist "%~dp0nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" set "VICTORY_STREAMLINE_DIR=%~dp0nvidia-sdk\Streamline\bin\x64"
if defined VICTORY_STREAMLINE_DIR if exist "%VICTORY_STREAMLINE_DIR%\sl.interposer.dll" (
  if not defined VICTORY_DLSS set "VICTORY_DLSS=1"
  if not defined VICTORY_DLSS_MODE set "VICTORY_DLSS_MODE=performance"
  if not defined VICTORY_DLSS_PRESET set "VICTORY_DLSS_PRESET=e"
  if not defined VICTORY_REFLEX set "VICTORY_REFLEX=boost"
)
:skip_streamline

if not defined VICTORY_FIDELITYFX_DIR if exist "%~dp0amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll" set "VICTORY_FIDELITYFX_DIR=%~dp0amd-sdk\FidelityFX\bin"
:: Mount FSR 3 FG swap chain when FidelityFX DLLs are present so Frame Generation
:: can be toggled OFF (1X) <-> 2X LIVE from the F1 menu without restarting, while
:: still starting OFF (VICTORY_FRAMEGEN_X=0) by default for lowest latency & 0 artifacts.
if /i "%VICTORY_DLSS%"=="1" (
  if defined VICTORY_FIDELITYFX_DIR (
    if not defined VICTORY_FSR_FRAMEGEN set "VICTORY_FSR_FRAMEGEN=1"
  ) else (
    if not defined VICTORY_FSR_FRAMEGEN set "VICTORY_FSR_FRAMEGEN=0"
  )
  if not defined VICTORY_FRAMEGEN_X set "VICTORY_FRAMEGEN_X=0"
  if not defined VICTORY_TEXTURE_ROOM_PERCENT set "VICTORY_TEXTURE_ROOM_PERCENT=88"
)

:: F1 Settings Menu & Top-Left FPS/FG Counter
if not defined VICTORY_FPS_LINE set "VICTORY_FPS_LINE=1"
if not defined VICTORY_MENU_PLAY set "VICTORY_MENU_PLAY=%~f0"
if not defined VICTORY_MENU_FILE set "VICTORY_MENU_FILE=%~dp0victory-settings.txt"

:: Output & Pacing (1080p + DLSS Performance + FSR 3 FG 2x default on NVIDIA; TAAU 0.667 on AMD/Intel/no-DLSS)
if not defined VICTORY_OUTPUT set "VICTORY_OUTPUT=1920x1080"
if /i not "%VICTORY_DLSS%"=="1" (
  if not defined VICTORY_RENDER_SCALE set "VICTORY_RENDER_SCALE=0.667"
  if not defined VICTORY_UPSCALER set "VICTORY_UPSCALER=6"
)
:: 16.667 ms (60 Hz) caps loading screens so they do not spin CPU at 450 FPS against DStorage; gameplay under 60 FPS never waits.
if not defined VICTORY_FRAME_INTERVAL_MS set "VICTORY_FRAME_INTERVAL_MS=16.667"
if not defined VICTORY_LOG if not defined RUST_LOG set "VICTORY_LOG=warn"

"%runner%" run "%VICTORY_GAME_DIR%\game_scarlett_master.exe" --console %VICTORY_CONSOLE% --execute %*
exit /b %errorlevel%
