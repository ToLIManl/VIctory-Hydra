@echo off
rem One-click updater for VIctory-Hydra:
rem   - Preserves your personal settings (victory.toml, victory-settings.txt, victory.user.cmd)
rem   - Pulls latest commits safely (migrating edited victory.example.toml -> victory.toml and stashing local edits if needed)
rem   - Rebuilds the release runtime and stages D3D12Core.dll
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\update.ps1" %*
set "rc=%errorlevel%"
if "%~1"=="" (
  echo.
  pause
)
exit /b %rc%
