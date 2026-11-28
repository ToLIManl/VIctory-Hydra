@echo off
rem One-click setup for VIctory-Hydra:
rem   1. Verifies VC++ Redist, Git, Rust/Cargo, and MSVC Build Tools
rem   2. Downloads DirectX 12 Agility SDK 1.620.2 (D3D12Core.dll)
rem   3. Downloads NVIDIA Streamline / DLSS SDK (nvidia-sdk\)
rem   4. Downloads AMD FidelityFX SDK for FSR 3 Frame Gen (amd-sdk\)
rem   5. Builds release runtime and runs `victory.exe probe`
rem Pass -InstallBuildTools to also install missing build tools via winget.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\setup.ps1" %*
echo.
pause
