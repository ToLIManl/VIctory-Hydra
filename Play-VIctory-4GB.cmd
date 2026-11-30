@echo off
setlocal EnableExtensions DisableDelayedExpansion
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
  echo Copy victory.example.toml to victory.toml and set game_dir, or set VICTORY_GAME_DIR. 1>&2
  echo %cmdcmdline% | findstr /i /c:"/c \"\"" >nul && pause
  exit /b 2
)
set "runner=%VICTORY_RUNNER%"
if not defined runner (
  for /f "usebackq delims=" %%R in (`powershell -NoProfile -Command "$c=@((Join-Path $env:VICTORY_ROOT 'target\release\victory.exe'),(Join-Path $env:VICTORY_ROOT 'victory.exe')) | Where-Object { Test-Path -LiteralPath $_ } | Sort-Object { (Get-Item -LiteralPath $_).LastWriteTimeUtc } -Descending | Select-Object -First 1; if($c){ $c }"`) do set "runner=%%R"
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
if not defined VICTORY_PIPELINE_BOOK set "VICTORY_PIPELINE_BOOK=1"
if not defined VICTORY_HAIR set "VICTORY_HAIR=0"
if not defined VICTORY_MENU_FILE set "VICTORY_MENU_FILE=%~dp0victory-settings.txt"
if not defined VICTORY_MENU_PLAY set "VICTORY_MENU_PLAY=%~f0"

if not defined VICTORY_CACHE_DIR (
  for /f "usebackq delims=" %%C in (`powershell -NoProfile -Command "$q=[char]34; $sq=[char]39; $f=if($env:VICTORY_CONFIG){ $env:VICTORY_CONFIG } else { Join-Path $env:VICTORY_ROOT 'victory.toml' }; if(Test-Path -LiteralPath $f){ foreach($l in Get-Content -LiteralPath $f -Encoding UTF8){ if($l -match '^\s*cache_dir\s*=\s*(.+)$'){ $raw=$Matches[1].Trim(); if($raw.StartsWith($q)){ $v=''; for($i=1;$i -lt $raw.Length;$i++){ if($raw[$i] -eq '\' -and $i+1 -lt $raw.Length){ $v+=$raw[$i+1]; $i++; continue }; if($raw[$i] -eq $q){ break }; $v+=$raw[$i] } } elseif($raw.StartsWith($sq)){ $e=$raw.IndexOf($sq,1); if($e -ge 1){ $v=$raw.Substring(1,$e-1) } else { $v='' } } else { $v=($raw -replace '\s*#.*$','').Trim() }; if($v){ $v; break } } } }"`) do set "VICTORY_CACHE_DIR=%%C"
)
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto"
if not defined VICTORY_BCPACK_CACHE set "VICTORY_BCPACK_CACHE=0"
if not defined VICTORY_BCPACK_CACHE_MB set "VICTORY_BCPACK_CACHE_MB=4096"
if not defined VICTORY_AMBIENT_AIR set "VICTORY_AMBIENT_AIR=1.5"
if not defined VICTORY_AMBIENT set "VICTORY_AMBIENT=0.8"
if not defined VICTORY_TEXTURE_NO_WAIT set "VICTORY_TEXTURE_NO_WAIT=1"
if not defined VICTORY_ENHANCED_BARRIERS set "VICTORY_ENHANCED_BARRIERS=1"
if not defined VICTORY_VRS set "VICTORY_VRS=2x2"
if not defined VICTORY_SHADER_OPT set "VICTORY_SHADER_OPT=4031"
if not defined VICTORY_LDS_ANALYZE set "VICTORY_LDS_ANALYZE=1"
if not defined VICTORY_LDS_WRITE_ONLY_OK set "VICTORY_LDS_WRITE_ONLY_OK=1"
if not defined VICTORY_LOW_SHADOWS set "VICTORY_LOW_SHADOWS=1024"
if not defined VICTORY_LOW_VOLUMETRIC set "VICTORY_LOW_VOLUMETRIC=1"
if not defined VICTORY_LOD_SCALE set "VICTORY_LOD_SCALE=0.25"
if not defined VICTORY_SMALL_CULL set "VICTORY_SMALL_CULL=3.5"
if not defined VICTORY_VEHICLE_LOD_BIAS set "VICTORY_VEHICLE_LOD_BIAS=1.5"
if not defined VICTORY_AMBIENT_SPECULAR set "VICTORY_AMBIENT_SPECULAR=0"
if not defined VICTORY_SKIP_RT_SKIN set "VICTORY_SKIP_RT_SKIN=1"
if not defined VICTORY_LEAVE_OUT set "VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298,49f7165e4cfef27a,5d113aa6830760b6"
if not defined VICTORY_RELAY set "VICTORY_RELAY=2"
if not defined VICTORY_WIDE_BACK set "VICTORY_WIDE_BACK=1"
if not defined VICTORY_CARD_REHASH_RUNS set "VICTORY_CARD_REHASH_RUNS=1"
if not defined VICTORY_JOIN_COPIES set "VICTORY_JOIN_COPIES=1"
if not defined VICTORY_INDIRECT_WINDOW set "VICTORY_INDIRECT_WINDOW=1"
if not defined VICTORY_RELAY_COPY set "VICTORY_RELAY_COPY=1"
if not defined VICTORY_CARD_STEPS set "VICTORY_CARD_STEPS=2"
if not defined VICTORY_INDIRECT_BATCH set "VICTORY_INDIRECT_BATCH=2"
if not defined VICTORY_MAP_THREADS set "VICTORY_MAP_THREADS=1"
if not defined VICTORY_CARD_AWAKE set "VICTORY_CARD_AWAKE=0"
if not defined VICTORY_SHOW_AFTER set "VICTORY_SHOW_AFTER=1"
if not defined VICTORY_THIN set "VICTORY_THIN=1"
if not defined VICTORY_JOIN_PARTS set "VICTORY_JOIN_PARTS=8"
if not defined VICTORY_PORT_CONSTANTS set "VICTORY_PORT_CONSTANTS=1"
if not defined VICTORY_PORT_CBV set "VICTORY_PORT_CBV=1"
if not defined VICTORY_UPLOAD_AHEAD set "VICTORY_UPLOAD_AHEAD=1"
if not defined VICTORY_LEVELS_ON_DEMAND set "VICTORY_LEVELS_ON_DEMAND=1"
if not defined VICTORY_RENDER_SCALE set "VICTORY_RENDER_SCALE=0.667"
if not defined VICTORY_UPSCALER set "VICTORY_UPSCALER=6"

:: 4 GB VRAM tuning: reduce card-buffer thrashing and driver background recompile threads
if not defined VICTORY_TEXTURE_ROOM_PERCENT set "VICTORY_TEXTURE_ROOM_PERCENT=70"
if not defined VICTORY_CARD_BUFFERS_MIN_KB set "VICTORY_CARD_BUFFERS_MIN_KB=4096"
if not defined VICTORY_CARD_BUFFERS_MB set "VICTORY_CARD_BUFFERS_MB=256"
if not defined VICTORY_D3D12_BACKGROUND set "VICTORY_D3D12_BACKGROUND=0"
if not defined VICTORY_AUTO_A set "VICTORY_AUTO_A=300"
if not defined VICTORY_LOG set "VICTORY_LOG=warn"

"%runner%" run "%VICTORY_GAME_DIR%\game_scarlett_master.exe" --console series-s --execute %*
exit /b %errorlevel%
