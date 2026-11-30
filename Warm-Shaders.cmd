@echo off
setlocal EnableExtensions DisableDelayedExpansion

:: Offline shader & D3D12 pipeline pre-compiler (resume-safe via warm-done.txt).
:: Run after updating your GPU driver or rebuilding the runtime to avoid in-game compile hitches.

if exist "%~dp0victory.user.cmd" call "%~dp0victory.user.cmd"
set "VICTORY_ROOT=%~dp0"
if defined VICTORY_CONFIG set "VICTORY_CONFIG=%VICTORY_CONFIG:"=%"
if not defined VICTORY_CONFIG if exist "%~dp0victory.toml" set "VICTORY_CONFIG=%~dp0victory.toml"
if defined VICTORY_CONFIG if not exist "%VICTORY_CONFIG%" (
  echo ERROR: VICTORY_CONFIG points at "%VICTORY_CONFIG%", which does not exist. 1>&2
  if "%~1"=="" pause
  exit /b 2
)
if not defined VICTORY_CACHE_DIR (
  for /f "usebackq delims=" %%C in (`powershell -NoProfile -Command "$q=[char]34; $sq=[char]39; $f=if($env:VICTORY_CONFIG){ $env:VICTORY_CONFIG } else { Join-Path $env:VICTORY_ROOT 'victory.toml' }; if(Test-Path -LiteralPath $f){ foreach($l in Get-Content -LiteralPath $f -Encoding UTF8){ if($l -match '^\s*cache_dir\s*=\s*(.+)$'){ $raw=$Matches[1].Trim(); if($raw.StartsWith($q)){ $v=''; for($i=1;$i -lt $raw.Length;$i++){ if($raw[$i] -eq '\' -and $i+1 -lt $raw.Length){ $v+=$raw[$i+1]; $i++; continue }; if($raw[$i] -eq $q){ break }; $v+=$raw[$i] } } elseif($raw.StartsWith($sq)){ $e=$raw.IndexOf($sq,1); if($e -ge 1){ $v=$raw.Substring(1,$e-1) } else { $v='' } } else { $v=($raw -replace '\s*#.*$','').Trim() }; if($v){ $v; break } } } }"`) do set "VICTORY_CACHE_DIR=%%C"
)
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto"
if not defined VICTORY_PIPELINE_WORKERS (
  for /f "usebackq delims=" %%J in (`powershell -NoProfile -Command "$ram=[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB); $cores=[int]$env:NUMBER_OF_PROCESSORS; if($cores -lt 2){$cores=4}; $j=[math]::Max(2,[math]::Min(6,[math]::Floor($cores*2/3))); if($ram -gt 0 -and $ram -le 18){$j=[math]::Min($j,3)}; $j"`) do set "VICTORY_PIPELINE_WORKERS=%%J"
)
if not defined VICTORY_PIPELINE_WORKERS set "VICTORY_PIPELINE_WORKERS=4"
:: Share the exact shader-translation & pipeline env defaults with Play-VIctory.cmd so cache keys always match.
if exist "%~dp0scripts\shader-env.cmd" call "%~dp0scripts\shader-env.cmd"
if not defined VICTORY_LOG set "VICTORY_LOG=warn"

set "runner=%VICTORY_RUNNER%"
if not defined runner (
  for /f "usebackq delims=" %%R in (`powershell -NoProfile -Command "$c=@((Join-Path $env:VICTORY_ROOT 'target\release\victory.exe'),(Join-Path $env:VICTORY_ROOT 'victory.exe')) | Where-Object { Test-Path -LiteralPath $_ } | Sort-Object { (Get-Item -LiteralPath $_).LastWriteTimeUtc } -Descending | Select-Object -First 1; if($c){ $c }"`) do set "runner=%%R"
)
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
