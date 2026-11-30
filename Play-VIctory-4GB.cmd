@echo off
setlocal EnableExtensions DisableDelayedExpansion
if exist "%~dp0victory.user.cmd" call "%~dp0victory.user.cmd"
if not defined VICTORY_GAME_DIR (
  for /f "usebackq delims=" %%G in (`powershell -NoProfile -Command "$p=$null; foreach($f in @('%~dp0victory.toml','%~dp0victory.example.toml')){ if(Test-Path $f){ foreach($l in Get-Content $f){ if($l -match '^\s*game_dir\s*=\s*[''""]?([^''""#\r\n]+)[''""]?'){ $v=$Matches[1].Trim(); if($v -match '(?i)[\\/]game_scarlett_master\.exe$'){ $v=Split-Path $v -Parent }; if(Test-Path (Join-Path $v 'game_scarlett_master.exe')){ $p=$v; break } } } }; if($p){ break } }; if($p){ $p }"`) do set "VICTORY_GAME_DIR=%%G"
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
set "runner="
for /f "usebackq delims=" %%R in (`powershell -NoProfile -Command "$c=@('%~dp0target\release\victory.exe','%~dp0victory.exe','%~dp0victory-rtx-unified.exe') | Where-Object { Test-Path $_ } | Sort-Object { (Get-Item $_).LastWriteTimeUtc } -Descending | Select-Object -First 1; if($c){ $c }"`) do set "runner=%%R"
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

if not defined VICTORY_CACHE_DIR if exist "%~dp0victory.toml" (
  for /f "usebackq delims=" %%C in (`powershell -NoProfile -Command "foreach($l in Get-Content '%~dp0victory.toml'){ if($l -match '^\s*cache_dir\s*=\s*[''""]?([^''""#\r\n]+)[''""]?'){ $Matches[1].Trim(); break } }"`) do set "VICTORY_CACHE_DIR=%%C"
)
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\VIctory\cache-pareto"
if not defined VICTORY_BCPACK_CACHE set "VICTORY_BCPACK_CACHE=0"
if not defined VICTORY_BCPACK_CACHE_MB set "VICTORY_BCPACK_CACHE_MB=4096"
set "VICTORY_AMBIENT_AIR=1.5"
set "VICTORY_AMBIENT=0.8"
set "VICTORY_TEXTURE_NO_WAIT=1"
set "VICTORY_ENHANCED_BARRIERS=1"
set "VICTORY_VRS=2x2"
set "VICTORY_SHADER_OPT=4031"
set "VICTORY_LDS_ANALYZE=1"
set "VICTORY_LDS_WRITE_ONLY_OK=1"
if not defined VICTORY_LOW_SHADOWS set "VICTORY_LOW_SHADOWS=1024"
if not defined VICTORY_LOW_VOLUMETRIC set "VICTORY_LOW_VOLUMETRIC=1"
if not defined VICTORY_LOD_SCALE set "VICTORY_LOD_SCALE=0.25"
if not defined VICTORY_SMALL_CULL set "VICTORY_SMALL_CULL=3.5"
if not defined VICTORY_VEHICLE_LOD_BIAS set "VICTORY_VEHICLE_LOD_BIAS=1.5"
if not defined VICTORY_AMBIENT_SPECULAR set "VICTORY_AMBIENT_SPECULAR=0"
if not defined VICTORY_SKIP_RT_SKIN set "VICTORY_SKIP_RT_SKIN=1"
if not defined VICTORY_LEAVE_OUT set "VICTORY_LEAVE_OUT=02384a60fda6f2d0,731a39171b568298,49f7165e4cfef27a,5d113aa6830760b6"
set "VICTORY_RELAY=2"
set "VICTORY_WIDE_BACK=1"
set "VICTORY_CARD_REHASH_RUNS=1"
set "VICTORY_JOIN_COPIES=1"
set "VICTORY_INDIRECT_WINDOW=1"
set "VICTORY_RELAY_COPY=1"
set "VICTORY_CARD_STEPS=2"
set "VICTORY_INDIRECT_BATCH=2"
set "VICTORY_MAP_THREADS=1"
set "VICTORY_CARD_AWAKE=0"
set "VICTORY_SHOW_AFTER=1"
set "VICTORY_THIN=1"
set "VICTORY_JOIN_PARTS=8"
if not defined VICTORY_PORT_CONSTANTS set "VICTORY_PORT_CONSTANTS=1"
if not defined VICTORY_PORT_CBV set "VICTORY_PORT_CBV=1"
if not defined VICTORY_UPLOAD_AHEAD set "VICTORY_UPLOAD_AHEAD=1"
set "VICTORY_LEVELS_ON_DEMAND=1"

:: 4 GB VRAM tuning: reduce card-buffer thrashing and driver background recompile threads
set "VICTORY_CARD_BUFFERS_MIN_KB=4096"
set "VICTORY_CARD_BUFFERS_MB=256"
set "VICTORY_D3D12_BACKGROUND=0"
if not defined VICTORY_AUTO_A set "VICTORY_AUTO_A=300"
if not defined VICTORY_LOG set "VICTORY_LOG=warn"

"%runner%" run "%VICTORY_GAME_DIR%\game_scarlett_master.exe" --console series-s --execute %*
exit /b %errorlevel%
