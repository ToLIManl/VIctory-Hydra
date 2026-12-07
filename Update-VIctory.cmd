@echo off
setlocal EnableExtensions DisableDelayedExpansion
title VIctory-Hydra — Auto Updater

set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"

echo ============================================================================
echo  VIctory-Hydra — One-Click Auto Updater (GitHub Releases)
echo  Folder: %ROOT%
echo ============================================================================
echo.
echo Checking latest release on GitHub (ToLIManl/VIctory-Hydra)...

powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$ErrorActionPreference = 'Stop';" ^
  "$root = $env:ROOT;" ^
  "$headers = @{ 'User-Agent' = 'VIctory-Hydra-Updater' };" ^
  "$rel = Invoke-RestMethod -Uri 'https://api.github.com/repos/ToLIManl/VIctory-Hydra/releases/latest' -Headers $headers;" ^
  "$tag = $rel.tag_name; $name = $rel.name;" ^
  "$asset = $rel.assets | Where-Object { $_.name -like 'VIctory-Hydra-*.zip' } | Select-Object -First 1;" ^
  "if (-not $asset) { throw 'No VIctory-Hydra-*.zip asset found in latest release.' };" ^
  "Write-Host ('Latest release: ' + $name + ' [' + $tag + ']') -ForegroundColor Cyan;" ^
  "$zipPath = Join-Path $env:TEMP $asset.name;" ^
  "$stageDir = Join-Path $env:TEMP ('victory_hydra_update_' + $tag);" ^
  "Write-Host ('Downloading ' + $asset.name + ' (' + [math]::Round($asset.size / 1MB, 1) + ' MB)...');" ^
  "Invoke-WebRequest -Uri $asset.browser_download_url -Headers $headers -OutFile $zipPath;" ^
  "if (Test-Path $stageDir) { Remove-Item $stageDir -Recurse -Force };" ^
  "Expand-Archive -Path $zipPath -DestinationPath $stageDir -Force;" ^
  "$preserve = @('victory-settings.txt', 'victory-controls.txt', 'user-overrides.txt');" ^
  "Get-ChildItem -Path $stageDir -Force | ForEach-Object {" ^
  "  $dst = Join-Path $root $_.Name;" ^
  "  if (($preserve -contains $_.Name) -and (Test-Path $dst)) {" ^
  "    Write-Host ('  [KEEP] ' + $_.Name + ' (your personal config preserved)') -ForegroundColor Yellow;" ^
  "  } else {" ^
  "    Copy-Item -Path $_.FullName -Destination $dst -Recurse -Force;" ^
  "    Write-Host ('  [OK]   ' + $_.Name) -ForegroundColor Green;" ^
  "  }" ^
  "};" ^
  "Remove-Item $stageDir -Recurse -Force -ErrorAction SilentlyContinue;" ^
  "Remove-Item $zipPath -Force -ErrorAction SilentlyContinue;" ^
  "Write-Host ''; Write-Host ('SUCCESS! Updated to ' + $name + '. Next: run Setup-VIctory.cmd (optional), Warm-Shaders.cmd (recommended), then Play-VIctory.cmd!') -ForegroundColor Green;"

if errorlevel 1 (
    echo.
    echo [ERROR] Update failed. You can also download manually from:
    echo   https://github.com/ToLIManl/VIctory-Hydra/releases/latest
    pause
    exit /b 1
)
echo.
pause
exit /b 0
