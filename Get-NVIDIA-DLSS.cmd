@echo off
rem Downloads the NVIDIA files that DLSS and DLSS frame generation need (about 70 MB) from NVIDIA's own
rem GitHub. Run it once. Works standalone with victory.exe or from a source checkout via scripts\.
if exist "%~dp0victory.exe" (
    "%~dp0victory.exe" get-dlss %*
) else if exist "%~dp0scripts\get-nvidia-sdks.ps1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-nvidia-sdks.ps1" %*
) else (
    echo [ERROR] Neither victory.exe nor scripts\get-nvidia-sdks.ps1 found in "%~dp0".
)
echo.
pause
