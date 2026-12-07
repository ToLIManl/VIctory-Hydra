@echo off
setlocal EnableExtensions DisableDelayedExpansion
title VIctory-Hydra - Collect GitHub Issue Diagnostics Bundle

:: ============================================================================
:: One-click Diagnostics & Support Bundle Collector for GitHub Issues
:: Packs sanitized hardware summary, user-overrides.txt, victory-settings.txt,
:: and the last 2,000 lines of victory-diag.log / victory-console.log into:
::   support-bundle-<timestamp>.zip
:: (%USERPROFILE% and Windows usernames are scrubbed to <USER>)
:: ============================================================================

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

set "SCRIPT=%ROOT%\scripts\Collect-SupportBundle.ps1"
if not exist "%SCRIPT%" (
    echo [ERROR] "%SCRIPT%" not found! 1>&2
    exit /b 1
)

set "NO_PAUSE=0"
set "HAS_ROOTDIR=0"
set "PS_ARGS="
:parse_args
if "%~1"=="" goto :run_collect
if /i "%~1"=="--no-pause" (
    set "NO_PAUSE=1"
    shift
    goto :parse_args
)
if /i "%~1"=="-Quiet" set "NO_PAUSE=1"
if /i "%~1"=="-RootDir" set "HAS_ROOTDIR=1"
set "PS_ARGS=%PS_ARGS% %1"
shift
goto :parse_args

:run_collect
echo ============================================================================
echo  VIctory-Hydra - GitHub Issue Support Bundle Collector
echo ============================================================================
echo.

if "%HAS_ROOTDIR%"=="1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" %PS_ARGS%
) else (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%SCRIPT%" -RootDir "%ROOT%" %PS_ARGS%
)
set "EXIT_CODE=%errorlevel%"

echo.
if not "%EXIT_CODE%"=="0" (
    echo [ERROR] Support bundle collection failed with exit code %EXIT_CODE%. 1>&2
) else (
    echo [DONE] Attach the generated support-bundle-*.zip file to your GitHub Issue.
)

if "%NO_PAUSE%"=="0" pause
exit /b %EXIT_CODE%
