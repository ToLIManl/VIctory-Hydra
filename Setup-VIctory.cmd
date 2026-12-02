@echo off
setlocal EnableExtensions DisableDelayedExpansion
title VIctory-Hydra v2.0 - First-Time Dependency Setup (D3D12 + DLSS + FSR 3)

:: ============================================================================
:: One-click setup for VIctory-Hydra v2.0 (Stage 17 - Portheon-Hydra Edition)
:: Downloads official runtime DLLs directly from Microsoft, NVIDIA, and AMD:
::   1. D3D12 Agility SDK (D3D12Core.dll, ~22 MB, required for Windows 10 SM 6.6)
::   2. NVIDIA Streamline / DLSS (~70 MB, Super Resolution + RTX 40/50 FG)
::   3. AMD FidelityFX FSR 3 (~30 MB, live 2x Frame Generation for RTX 20/30/40/50)
:: All files are verified against official signatures & SHA-256 checksums.
:: ============================================================================

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

set "RUNNER=%ROOT%\victory.exe"
if not exist "%RUNNER%" set "RUNNER=%ROOT%\target\release\victory.exe"
if not exist "%RUNNER%" (
    echo [ERROR] victory.exe not found in "%ROOT%".
    echo         Put Setup-VIctory.cmd in the same folder as victory.exe.
    pause
    exit /b 1
)

echo ============================================================================
echo  VIctory-Hydra v2.0 - First-Time Runtime Setup
echo ============================================================================
echo  This downloads the official third-party runtime DLLs needed by VIctory:
echo    [1/3] Microsoft D3D12 Agility SDK (~22 MB - Shader Model 6.6 on Win10)
echo    [2/3] NVIDIA DLSS / Streamline    (~70 MB - DLSS Super Resolution ^& FG)
echo    [3/3] AMD FidelityFX FSR 3        (~30 MB - 2x Frame Gen for RTX 20/30+)
echo ============================================================================
echo.

cd /d "%ROOT%"

echo [1/3] Fetching Microsoft D3D12 Agility SDK...
"%RUNNER%" get-d3d12
echo.

echo [2/3] Fetching NVIDIA DLSS / Streamline...
"%RUNNER%" get-dlss
echo.

echo [3/3] Fetching AMD FidelityFX FSR 3 Frame Generation...
"%RUNNER%" get-fsr
echo.

echo ============================================================================
echo  [DONE] Runtime setup complete!
echo  Next steps:
echo    1. (Recommended once) Run Warm-Shaders.cmd to precompile shaders offline
echo    2. Run Play-VIctory.cmd and press F1 in-game for DLSS / FSR 3 / Presets
echo ============================================================================
pause
exit /b 0
