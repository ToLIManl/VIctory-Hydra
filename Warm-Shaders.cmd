@echo off
setlocal EnableExtensions DisableDelayedExpansion

:: Offline shader & D3D12 pipeline pre-compiler (resume-safe via warm-done.txt).
:: Run after updating your GPU driver or rebuilding the runtime to avoid in-game compile hitches.

if exist "%~dp0victory.user.cmd" call "%~dp0victory.user.cmd"
if not defined VICTORY_CACHE_DIR if exist "%~dp0victory.toml" (
  for /f "usebackq delims=" %%C in (`powershell -NoProfile -Command "foreach($l in Get-Content '%~dp0victory.toml'){ if($l -match '^\s*cache_dir\s*=\s*[''""]?([^''""#\r\n]+)[''""]?'){ $Matches[1].Trim(); break } }"`) do set "VICTORY_CACHE_DIR=%%C"
)
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto"
if not defined VICTORY_PIPELINE_WORKERS set "VICTORY_PIPELINE_WORKERS=6"
if not defined VICTORY_SHADER_OPT set "VICTORY_SHADER_OPT=4031"
if not defined VICTORY_LDS_ANALYZE set "VICTORY_LDS_ANALYZE=1"
if not defined VICTORY_LDS_WRITE_ONLY_OK set "VICTORY_LDS_WRITE_ONLY_OK=1"
if not defined VICTORY_LIBRARY_STATIC_SAMPLERS set "VICTORY_LIBRARY_STATIC_SAMPLERS=1"
if not defined VICTORY_LOG set "VICTORY_LOG=warn"

set "runner="
for /f "usebackq delims=" %%R in (`powershell -NoProfile -Command "$c=@('%~dp0target\release\victory.exe','%~dp0victory.exe','%~dp0victory-rtx-unified.exe') | Where-Object { Test-Path $_ } | Sort-Object { (Get-Item $_).LastWriteTimeUtc } -Descending | Select-Object -First 1; if($c){ $c }"`) do set "runner=%%R"
if not defined runner (
  echo Build the runtime first: .\Setup-VIctory.cmd  ^(or: cargo build --release --locked -p victory^) 1>&2
  if "%~1"=="" pause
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
  echo Run .\Get-Agility-SDK.cmd or .\Setup-VIctory.cmd to download it automatically. 1>&2
  if "%~1"=="" pause
  exit /b 2
)

echo ============================================================================
echo VIctory-Hydra Offline Shader ^& Pipeline Pre-Compiler ^(Stage 15^)
echo Cache dir : %VICTORY_CACHE_DIR%
echo Shader opt: %VICTORY_SHADER_OPT% ^(LDS_ANALYZE=%VICTORY_LDS_ANALYZE%^)
echo Jobs      : %VICTORY_PIPELINE_WORKERS% processes ^(resume-safe^)
echo ============================================================================

if not exist "%VICTORY_CACHE_DIR%\pipelines\known-pipelines.bin" if not exist "%VICTORY_CACHE_DIR%\known-pipelines.bin" (
  echo.
  echo No recorded pipeline book found yet in "%VICTORY_CACHE_DIR%".
  echo Play-VIctory.cmd now records pipelines automatically ^(VICTORY_PIPELINE_BOOK=1^).
  echo Launch the game once via Play-VIctory.cmd, load into the world, exit,
  echo and then run Warm-Shaders.cmd again to pre-compile all shaders offline.
  echo.
  if "%~1"=="" pause
  exit /b 0
)

"%runner%" warm --used --jobs %VICTORY_PIPELINE_WORKERS% %*
set "rc=%errorlevel%"
if "%~1"=="" pause
exit /b %rc%
