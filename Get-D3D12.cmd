@echo off
rem Downloads Microsoft's newer Direct3D 12 runtime (the D3D12 Agility SDK, D3D12Core.dll, about 22 MB)
rem from nuget.org. Needed on Windows 10 (Shader Model 6.6). Works standalone with victory.exe or from source.
if exist "%~dp0victory.exe" (
    "%~dp0victory.exe" get-d3d12 %*
) else if exist "%~dp0scripts\get-d3d12.ps1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-d3d12.ps1" %*
) else (
    echo [ERROR] Neither victory.exe nor scripts\get-d3d12.ps1 found in "%~dp0".
)
echo.
pause
