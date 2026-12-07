@echo off
setlocal EnableExtensions DisableDelayedExpansion
title Victory Hydra 3.0 (Stage 21) - First-Time Setup ^& Hardware Profile Wizard

:: ============================================================================
:: One-click setup for Victory Hydra 3.0 (Stage 21 — MASSIVE UPDATE)
:: Downloads official runtime DLLs directly from Microsoft, NVIDIA, and AMD,
:: then opens the interactive bilingual (EN/RU) Hardware & Profile Setup Wizard:
::   1. D3D12 Agility SDK (D3D12Core.dll, ~22 MB, required for Windows 10 SM 6.6)
::   2. NVIDIA Streamline / DLSS (~70 MB, Super Resolution + RTX 40/50 FG)
::   3. AMD FidelityFX FSR 3 (~30 MB, 2x Frame Generation for RTX 20/30/40/50)
::   4. v3.0 Setup Wizard: Creator's Verified Config (Recommended) OR
::      Experimental Auto-Tune for YOUR PC (F1 + .cmd flags, reversible anytime!)
::
:: Shortcut modes:
::   Setup-VIctory.cmd --tune-only [wizard args...]  -> Open Setup Wizard only
::   Setup-VIctory.cmd --restore                     -> Restore Creator's Verified Config
::   Setup-VIctory.cmd --diag      [bundle args...]  -> Collect GitHub Support .zip
:: All DLLs are verified against official signatures & SHA-256 checksums.
:: ============================================================================

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

if /i "%~1"=="--tune-only" (
    shift
    goto :run_tune_only
)
if /i "%~1"=="--restore" (
    shift
    goto :run_restore_only
)
if /i "%~1"=="--diag" (
    shift
    goto :run_diag_only
)

set "RUNNER=%ROOT%\victory.exe"
if not exist "%RUNNER%" set "RUNNER=%ROOT%\target\release\victory.exe"
if not exist "%RUNNER%" (
    echo [ERROR] victory.exe not found in "%ROOT%".
    echo         Put Setup-VIctory.cmd in the same folder as victory.exe,
    echo         or run "Setup-VIctory.cmd --tune-only" / "Setup-VIctory.cmd --diag".
    pause
    exit /b 1
)

echo ============================================================================
echo  Victory Hydra 3.0 (Stage 21) - First-Time Setup ^& Hardware Profile Wizard
echo ============================================================================
echo  This downloads official third-party runtime DLLs needed by VIctory:
echo    [1/4] Microsoft D3D12 Agility SDK (~22 MB - Shader Model 6.6 on Win10)
echo    [2/4] NVIDIA DLSS / Streamline    (~70 MB - DLSS Super Resolution ^& FG)
echo    [3/4] AMD FidelityFX FSR 3        (~30 MB - 2x Frame Gen for RTX 20/30+)
echo    [4/4] v3.0 Profile Wizard         (Creator's Verified Config vs Your PC)
echo ============================================================================
echo.

cd /d "%ROOT%"

echo [1/4] Fetching Microsoft D3D12 Agility SDK...
"%RUNNER%" get-d3d12
echo.

echo [2/4] Fetching NVIDIA DLSS / Streamline...
"%RUNNER%" get-dlss
echo.

echo [3/4] Fetching AMD FidelityFX FSR 3 Frame Generation...
"%RUNNER%" get-fsr
echo.

echo [4/4] Opening v3.0 Hardware ^& Profile Setup Wizard...
if exist "%ROOT%\scripts\Setup-HardwareWizard.ps1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\Setup-HardwareWizard.ps1" -RootDir "%ROOT%"
) else (
    echo [WARN] scripts\Setup-HardwareWizard.ps1 not found, skipping hardware wizard.
)
echo.

echo ============================================================================
echo  [DONE] Victory Hydra 3.0 Setup Complete!
echo  Next steps:
echo    1. [ESSENTIAL] Run Warm-Shaders.cmd once (~2x faster now; prevents lag!)
echo    2. [RECOMMENDED] Use a post-prologue save (F1 -^> IMPORT SAVE)
echo    3. Run Play-VIctory.cmd (F1 = Menu / Exp. RT, F3 = Stats Panel)
echo    4. Need to switch back to Creator's Config anytime? Re-run Setup-VIctory.cmd --tune-only
echo ============================================================================
pause
exit /b 0

:run_tune_only
set "TUNE_ARGS="
set "HAS_ROOTDIR=0"
:collect_tune_args
if "%~1"=="" goto :exec_tune_only
if /i "%~1"=="-RootDir" set "HAS_ROOTDIR=1"
set "TUNE_ARGS=%TUNE_ARGS% %1"
shift
goto :collect_tune_args
:exec_tune_only
if not exist "%ROOT%\scripts\Setup-HardwareWizard.ps1" (
    echo [ERROR] "%ROOT%\scripts\Setup-HardwareWizard.ps1" not found! 1>&2
    exit /b 1
)
if "%HAS_ROOTDIR%"=="1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\Setup-HardwareWizard.ps1" %TUNE_ARGS%
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\Setup-HardwareWizard.ps1" -RootDir "%ROOT%" %TUNE_ARGS%
)
exit /b %errorlevel%

:run_restore_only
if not exist "%ROOT%\scripts\Setup-HardwareWizard.ps1" (
    echo [ERROR] "%ROOT%\scripts\Setup-HardwareWizard.ps1" not found! 1>&2
    exit /b 1
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\Setup-HardwareWizard.ps1" -RootDir "%ROOT%" -RestoreCreator
pause
exit /b %errorlevel%

:run_diag_only
set "DIAG_ARGS="
set "HAS_ROOTDIR=0"
:collect_diag_args
if "%~1"=="" goto :exec_diag_only
if /i "%~1"=="-RootDir" set "HAS_ROOTDIR=1"
set "DIAG_ARGS=%DIAG_ARGS% %1"
shift
goto :collect_diag_args
:exec_diag_only
if not exist "%ROOT%\scripts\Collect-SupportBundle.ps1" (
    echo [ERROR] "%ROOT%\scripts\Collect-SupportBundle.ps1" not found! 1>&2
    exit /b 1
)
if "%HAS_ROOTDIR%"=="1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\Collect-SupportBundle.ps1" %DIAG_ARGS%
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%ROOT%\scripts\Collect-SupportBundle.ps1" -RootDir "%ROOT%" %DIAG_ARGS%
)
exit /b %errorlevel%
