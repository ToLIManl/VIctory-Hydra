@echo off
rem Downloads the required DirectX 12 Agility SDK 1.620.2 (x64) DLLs (D3D12Core.dll + D3D12SDKLayers.dll)
rem directly from NuGet into D3D12\ in this folder (git-ignored) and mirrors them into target\release\D3D12\.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-agility-sdk.ps1" %*
echo.
pause
