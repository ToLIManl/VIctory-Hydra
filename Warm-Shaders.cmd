@echo off
setlocal EnableExtensions DisableDelayedExpansion
title Victory Hydra 3.0 - Accelerated Offline Shader ^& Pipeline Precompiler

:: ============================================================================
:: Accelerated Offline Precompiler for Victory Hydra 3.0 (Stage 21)
:: - ~2x faster (-48%) shader translator (#1769 + #687 single-flight dedup)
:: - Automatically SKIPS anything already cached (safe to Ctrl+C & resume!)
:: - Matches Play-VIctory.cmd v3.0 shader flags 1:1 so every shader hits cache!
:: ============================================================================

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

set "RUNNER=%VICTORY_RUNNER%"
if not defined RUNNER set "RUNNER=%ROOT%\victory.exe"
if not exist "%RUNNER%" set "RUNNER=%ROOT%\target\release\victory.exe"
if not exist "%RUNNER%" (
    echo [ERROR] victory.exe not found in "%ROOT%".
    pause
    exit /b 1
)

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
    echo [ERROR] game_scarlett_master.exe not found!
    echo.
    echo How to fix:
    echo   - Put Warm-Shaders.cmd and victory.exe directly inside your GTA 6 folder
    echo     next to game_scarlett_master.exe, OR set VICTORY_GAME_DIR first.
    echo.
    pause
    exit /b 2
)

:: Load optional user-overrides.txt so AMD / custom shader overrides match Play-VIctory.cmd
if exist "%ROOT%\user-overrides.txt" (
    for /f "usebackq eol=# tokens=1,* delims==" %%A in ("%ROOT%\user-overrides.txt") do (
        if not "%%~A"=="" if not defined %%~A set "%%~A=%%~B"
    )
)

:: Exact same v3.0 cache & shader-compiler flags as Play-VIctory.cmd (1:1 key match!)
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-hydra-v3"
if not defined VICTORY_STREAMLINE_DIR (
    if exist "%ROOT%\nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" (
        set "VICTORY_STREAMLINE_DIR=%ROOT%\nvidia-sdk\Streamline\bin\x64"
    ) else if exist "%LOCALAPPDATA%\victory\nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" (
        set "VICTORY_STREAMLINE_DIR=%LOCALAPPDATA%\victory\nvidia-sdk\Streamline\bin\x64"
    )
)
if not defined VICTORY_FIDELITYFX_DIR (
    if exist "%ROOT%\amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll" (
        set "VICTORY_FIDELITYFX_DIR=%ROOT%\amd-sdk\FidelityFX\bin"
    ) else if exist "%LOCALAPPDATA%\victory\amd-fidelityfx\amd_fidelityfx_framegeneration_dx12.dll" (
        set "VICTORY_FIDELITYFX_DIR=%LOCALAPPDATA%\victory\amd-fidelityfx"
    )
)

if not defined VICTORY_LS_STAGE set "VICTORY_LS_STAGE=1"
if not defined VICTORY_LS_SHADERS set "VICTORY_LS_SHADERS=1"
if not defined VICTORY_LS_SHADER_REPLACE set "VICTORY_LS_SHADER_REPLACE=1"
if not defined VICTORY_LS_PIPELINES set "VICTORY_LS_PIPELINES=1"
if not defined VICTORY_LS_SHADERS_V120 set "VICTORY_LS_SHADERS_V120=1"
if not defined VICTORY_LS_SHADOW_PAIRS set "VICTORY_LS_SHADOW_PAIRS=1"
if not defined VICTORY_LS_TILED_SHADOW_PAIRS set "VICTORY_LS_TILED_SHADOW_PAIRS=1"
if not defined VICTORY_LS_UINT_BUFFER set "VICTORY_LS_UINT_BUFFER=1"
if not defined VICTORY_BVH_MISS set "VICTORY_BVH_MISS=1"
if not defined VICTORY_UNIFORM_LOADS set "VICTORY_UNIFORM_LOADS=1"
if not defined VICTORY_CLAMP_EARLY set "VICTORY_CLAMP_EARLY=1"
if not defined VICTORY_LEAVE_OUT set "VICTORY_LEAVE_OUT=02384a60fda6f2d0"
if not defined VICTORY_EARLY_DEPTH set "VICTORY_EARLY_DEPTH=1"
if not defined VICTORY_NAN_SCRUB set "VICTORY_NAN_SCRUB=1"
if not defined VICTORY_COMPOSE_NAN set "VICTORY_COMPOSE_NAN=1"
if not defined VICTORY_EXACT64 set "VICTORY_EXACT64=71883e40620a567a+7168dd781ca7efb9"
if not defined VICTORY_WATER_LIGHT set "VICTORY_WATER_LIGHT=0"
if not defined VICTORY_SHADER_OPT set "VICTORY_SHADER_OPT=511"
if not defined VICTORY_FAST_FLOAT set "VICTORY_FAST_FLOAT=0"
if not defined VICTORY_W3_FINITE_MAX_MIN set "VICTORY_W3_FINITE_MAX_MIN=1"
if not defined VICTORY_W3_MED3_FRACT set "VICTORY_W3_MED3_FRACT=1"
if not defined VICTORY_W3_WIDE_LOADS set "VICTORY_W3_WIDE_LOADS=1"
if not defined VICTORY_LDS_BATCH set "VICTORY_LDS_BATCH=1"
if not defined VICTORY_PAIR_FIRST set "VICTORY_PAIR_FIRST=1"
if not defined VICTORY_BCPACK_CACHE set "VICTORY_BCPACK_CACHE=1"
if not defined VICTORY_BCPACK_CACHE_DIR (
    if exist "%LOCALAPPDATA%\VIctory\cache-pareto\bcpack-cache" (
        set "VICTORY_BCPACK_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto\bcpack-cache"
    ) else (
        set "VICTORY_BCPACK_CACHE_DIR=%VICTORY_CACHE_DIR%\bcpack-cache"
    )
)

if not defined VICTORY_PRELOAD_JOBS (
    if defined NUMBER_OF_PROCESSORS (
        set "VICTORY_PRELOAD_JOBS=%NUMBER_OF_PROCESSORS%"
    ) else (
        set "VICTORY_PRELOAD_JOBS=8"
    )
)
set "MODE_FLAG=--used"
set "MODE_LABEL=FAST (--used: all shaders + used pipelines; pass --all for every pipeline)"
for %%A in (%*) do (
    if /i "%%~A"=="--all" (
        set "MODE_FLAG="
        set "MODE_LABEL=FULL (--all: all shaders + every known pipeline)"
    )
    if /i "%%~A"=="--help" set "MODE_FLAG="
    if /i "%%~A"=="-h" set "MODE_FLAG="
)

echo ============================================================================
echo  Victory Hydra 3.0 (Stage 21) - Accelerated Shader ^& Pipeline Precompiler
echo  Translator : ~2x faster (-48%, #1769 + #687) — essential for lag-free play!
echo ============================================================================
echo  Game Dir   : %VICTORY_GAME_DIR%
echo  ShaderCache: %VICTORY_CACHE_DIR%
echo  Workers    : %VICTORY_PRELOAD_JOBS% threads
echo  Mode       : %MODE_LABEL%
echo  Resume     : Already compiled shaders/pipelines are SKIPPED automatically.
echo               Press Ctrl+C anytime to pause and run again later to resume!
echo ============================================================================
powershell -NoProfile -Command ^
  "$c = Get-PSDrive C; $free = [math]::Round($c.Free/1GB, 2);" ^
  "$sh = 0; if (Test-Path '%VICTORY_CACHE_DIR%\shaders') { $sh = (Get-ChildItem '%VICTORY_CACHE_DIR%\shaders' -Recurse -File -ErrorAction SilentlyContinue).Count };" ^
  "Write-Host ('  Disk C: free = ' + $free + ' GB | Cached shaders = ' + $sh);" ^
  "if ($free -lt 5) { Write-Host '  [WARN] Less than 5 GB free on C:! Full shader cache needs ~4-5 GB.' -ForegroundColor Yellow }"
echo ============================================================================
echo.

cd /d "%ROOT%"
"%RUNNER%" preload "%VICTORY_GAME_DIR%" --jobs %VICTORY_PRELOAD_JOBS% %MODE_FLAG% %*
set "RC=%errorlevel%"

echo.
echo ============================================================================
if "%RC%"=="0" (
    echo  [DONE] Shader precompilation finished! Now launch Play-VIctory.cmd (~10s boot)
) else (
    echo  [STOPPED] Exit code %RC% ^(all progress saved to cache - run again to resume^)
)
echo ============================================================================
pause
exit /b %RC%
