@echo off
rem One-click setup for VIctory-Hydra:
rem   1. Verifies VC++ Redist, Git, Rust/Cargo, and MSVC Build Tools (+ direct VS fallback)
rem   2. Checks C:/SSD free space (~10 GB cache) & auto-configures SSD cache (prompts if game is on HDD)
rem   3. Downloads DirectX 12 Agility SDK 1.620.2 (D3D12Core.dll)
rem   4. Downloads NVIDIA Streamline / DLSS SDK (nvidia-sdk\)
rem   5. Downloads AMD FidelityFX SDK for FSR 3 Frame Gen (amd-sdk\)
rem   6. Builds release runtime and runs `victory.exe probe`
rem Pass -InstallBuildTools to also install missing build tools via winget / direct installer.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\setup.ps1" %*
set "rc=%errorlevel%"
echo.
if "%~1"=="" pause
exit /b %rc%
