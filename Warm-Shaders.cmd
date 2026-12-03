@echo off
setlocal EnableExtensions DisableDelayedExpansion
title VIctory-Hydra v2.0 - Offline Shader & Pipeline Precompiler

:: ============================================================================
:: Offline Precompiler for VIctory-Hydra v2.0 (Stage 17)
:: - Compiles DXIL shaders + GPU PSO pipelines + D3D12 Pipeline Library
:: - Automatically SKIPS anything already cached (safe to Ctrl+C & resume!)
:: - Matches Play-VIctory.cmd compiler flags 1:1 so every shader hits cache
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
    echo Checked locations:
    echo   1. "%ROOT%\game_scarlett_master.exe"
    echo   2. "%ROOT%\..\Game\game_scarlett_master.exe"
    echo   3. "%ROOT%\..\..\Game\game_scarlett_master.exe"
    echo   4. "D:\down\GTA.6.Recomp-InsaneRamZes\Game\game_scarlett_master.exe"
    echo.
    echo How to fix:
    echo   - Option A: Put Warm-Shaders.cmd and victory.exe next to game_scarlett_master.exe.
    echo   - Option B: Set VICTORY_GAME_DIR before running, e.g.:
    echo               set "VICTORY_GAME_DIR=D:\Games\GTA6"
    echo               Warm-Shaders.cmd
    echo.
    pause
    exit /b 2
)

:: Exact same cache & shader-compiler flags as Play-VIctory.cmd
if not defined VICTORY_CACHE_DIR (
    if exist "%LOCALAPPDATA%\VIctory\cache-portheon-hydra" (
        set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-portheon-hydra"
    ) else (
        set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-hydra-v2"
    )
)
if not defined VICTORY_STREAMLINE_DIR if exist "%ROOT%\nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" (
    set "VICTORY_STREAMLINE_DIR=%ROOT%\nvidia-sdk\Streamline\bin\x64"
)
if not defined VICTORY_FIDELITYFX_DIR if exist "%ROOT%\amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll" (
    set "VICTORY_FIDELITYFX_DIR=%ROOT%\amd-sdk\FidelityFX\bin"
)
set "VICTORY_RT_SKIP_DEAD=1"
set "VICTORY_RT_SKIP_GATHER_COPY=1"
set "VICTORY_RT_RESOLVE=0"
set "VICTORY_UNIFORM_LOADS=1"
set "VICTORY_BVH_MISS=1"
set "VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298"
set "VICTORY_EARLY_DEPTH=1"
set "VICTORY_NAN_SCRUB=1"
set "VICTORY_SHADER_OPT=511"
set "VICTORY_FAST_FLOAT=1"
set "VICTORY_PORT_CONSTANTS=0"
set "VICTORY_PORT_CBV=0"
set "VICTORY_PAIRED_LANES=1"
set "VICTORY_BCPACK_CACHE=1"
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
echo  VIctory-Hydra v2.0 - Offline Shader ^& Pipeline Precompiler
echo ============================================================================
echo  Game Dir   : %VICTORY_GAME_DIR%
echo  ShaderCache: %VICTORY_CACHE_DIR%
echo  Workers    : %VICTORY_PRELOAD_JOBS% threads
echo  Mode       : %MODE_LABEL%
echo  Resume     : Already compiled shaders/pipelines are SKIPPED automatically.
echo               You can press Ctrl+C anytime and continue later!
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
    echo  [DONE] Cache precompilation finished! Now launch Play-VIctory.cmd
) else (
    echo  [STOPPED] Exit code %RC% ^(all progress saved to cache - run again to resume^)
)
echo ============================================================================
pause
exit /b %RC%
