@echo off
rem Downloads the AMD files that FSR 3 frame generation needs (about 30 MB) from AMD's own GitHub
rem (the FidelityFX SDK). Run it once. Works standalone with victory.exe or from a source checkout.
if exist "%~dp0victory.exe" (
    "%~dp0victory.exe" get-fsr %*
) else if exist "%~dp0scripts\get-amd-fsr.ps1" (
    powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-amd-fsr.ps1" %*
) else (
    echo [ERROR] Neither victory.exe nor scripts\get-amd-fsr.ps1 found in "%~dp0".
)
echo.
pause
