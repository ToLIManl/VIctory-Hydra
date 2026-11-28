# One-click setup & dependency verifier for VIctory-Hydra on Windows x64.
# Downloads every official redistributable / runtime SDK the user needs,
# builds the release runtime (unless -SkipBuild), stages Agility SDK 1.620.2
# next to the built binary, and runs `victory.exe probe` to verify live GPU / D3D12 support.
param(
    [switch]$InstallBuildTools,
    [switch]$SkipBuild,
    [switch]$SkipNvidia,
    [switch]$SkipAmd,
    [switch]$Diag
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

Write-Host "============================================================================"
Write-Host "  VIctory-Hydra — Windows x64 Setup & Dependency Verifier (Stage 14)"
Write-Host "============================================================================"
Write-Host "Repo root: $root"
Write-Host ""

# 1. Check host prerequisites (VCRedist, Git, Rustup/Cargo, MSVC + Windows SDK)
$missingTools = @()
$hasVcRedist = Test-Path "$env:SystemRoot\System32\vcruntime140.dll"
if ($hasVcRedist) {
    Write-Host "[OK]   VC++ 2015-2022 Redistributable (vcruntime140.dll)"
} else {
    Write-Host "[MISS] VC++ 2015-2022 Redistributable (vcruntime140.dll)" -ForegroundColor Yellow
    $missingTools += 'Microsoft.VCRedist.2015+.x64'
}

$hasGit = $null -ne (Get-Command git -ErrorAction SilentlyContinue)
if ($hasGit) {
    Write-Host "[OK]   Git ($((git --version) -join ' '))"
} else {
    Write-Host "[MISS] Git" -ForegroundColor Yellow
    $missingTools += 'Git.Git'
}

$hasCargo = $null -ne (Get-Command cargo -ErrorAction SilentlyContinue)
if ($hasCargo) {
    Write-Host "[OK]   Rust / Cargo ($((cargo --version) -join ' '))"
} else {
    Write-Host "[MISS] Rust / Cargo (rustup.rs)" -ForegroundColor Yellow
    $missingTools += 'Rustlang.Rustup'
}

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$hasMsvc = $false
if (Test-Path $vswhere) {
    $vsPaths = @(& $vswhere -all -products * -property installationPath 2>$null)
    foreach ($vp in $vsPaths) {
        if ($vp -and (Get-ChildItem (Join-Path $vp 'VC\Tools\MSVC\*\bin\Hostx64\x64\link.exe') -ErrorAction SilentlyContinue | Select-Object -First 1)) {
            $hasMsvc = $true
            break
        }
    }
}
if (-not $hasMsvc) {
    $fallbackLink = Get-ChildItem "${env:ProgramFiles}\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\link.exe", "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\link.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($fallbackLink -or (Get-Command link.exe -ErrorAction SilentlyContinue)) { $hasMsvc = $true }
}
if ($hasMsvc) {
    Write-Host "[OK]   Visual Studio C++ Build Tools (MSVC x64)"
} else {
    Write-Host "[MISS] Visual Studio 2022 Build Tools (Desktop development with C++ + Windows SDK)" -ForegroundColor Yellow
    $missingTools += 'Microsoft.VisualStudio.2022.BuildTools'
}

$dxilFound = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\dxil.dll" -ErrorAction SilentlyContinue | Select-Object -Last 1
if ($dxilFound) {
    Write-Host "[OK]   Windows SDK dxil.dll ($($dxilFound.FullName)) [optional, for shader tests]"
} else {
    Write-Host "[INFO] Windows SDK dxil.dll not found (optional: only needed for cargo test / DXIL validation)"
}

if ($missingTools.Count -gt 0) {
    if ($InstallBuildTools) {
        if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
            throw "winget not found; install missing prerequisites manually: $($missingTools -join ', ')"
        }
        Write-Host ""
        Write-Host "Installing missing prerequisites via winget ..."
        foreach ($pkg in $missingTools) {
            if ($pkg -eq 'Microsoft.VisualStudio.2022.BuildTools') {
                & winget install --id $pkg --accept-source-agreements --accept-package-agreements --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
            } else {
                & winget install --id $pkg --accept-source-agreements --accept-package-agreements
            }
        }
        # Refresh PATH for current session
        $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
        $hasCargo = $null -ne (Get-Command cargo -ErrorAction SilentlyContinue)
    } else {
        Write-Host ""
        Write-Host "TIP: Run '.\Setup-VIctory.cmd -InstallBuildTools' (or install via winget in README.md) to install missing build tools." -ForegroundColor Cyan
    }
}

Write-Host ""
# 2. Required runtime dependency: DirectX 12 Agility SDK 1.620.2 (x64)
& (Join-Path $PSScriptRoot 'get-agility-sdk.ps1')
Write-Host ""

# 3. NVIDIA Streamline / DLSS SDK (RTX 20/30/40/50 Super Resolution + Reflex)
if (-not $SkipNvidia) {
    try {
        & (Join-Path $PSScriptRoot 'get-nvidia-sdks.ps1')
    } catch {
        Write-Host "[WARN] NVIDIA Streamline SDK download failed: $($_.Exception.Message)" -ForegroundColor Yellow
        Write-Host "       The runtime still works with built-in upscaling; retry later with .\Get-NVIDIA-DLSS.cmd" -ForegroundColor Yellow
    }
    Write-Host ""
}

# 4. AMD FidelityFX SDK (FSR 3 Frame Generation 2x — works on RTX 20/30/40/50, AMD & Intel)
if (-not $SkipAmd) {
    try {
        & (Join-Path $PSScriptRoot 'get-amd-fidelityfx.ps1')
    } catch {
        Write-Host "[WARN] AMD FidelityFX SDK download failed: $($_.Exception.Message)" -ForegroundColor Yellow
        Write-Host "       Retry later with .\Get-AMD-FidelityFX.cmd" -ForegroundColor Yellow
    }
    Write-Host ""
}

# 5. Build runtime from source (if Cargo + MSVC are present and not skipped)
$builtExe = $null
if (-not $SkipBuild) {
    if ($hasCargo -and $hasMsvc) {
        Push-Location $root
        try {
            Write-Host "Building release runtime: cargo build --release --locked -p victory ..."
            & cargo build --release --locked -p victory
            if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit $LASTEXITCODE)" }
            $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
            $builtExe = Join-Path $targetDir 'release\victory.exe'
            if ($Diag) {
                Write-Host "Building diagnostics runtime: cargo build --locked --profile diag -p victory --features diagnostics ..."
                & cargo build --locked --profile diag -p victory --features diagnostics
                if ($LASTEXITCODE -ne 0) { throw "cargo build --profile diag failed (exit $LASTEXITCODE)" }
            }
        } finally {
            Pop-Location
        }
        # Mirror D3D12Core.dll beside built binary
        if ($builtExe -and (Test-Path $builtExe)) {
            $exeDir = Split-Path $builtExe -Parent
            $exeD3d12 = Join-Path $exeDir 'D3D12'
            New-Item -ItemType Directory -Force $exeD3d12 | Out-Null
            Copy-Item (Join-Path $root 'D3D12\D3D12Core.dll') (Join-Path $exeD3d12 'D3D12Core.dll') -Force
            if (Test-Path (Join-Path $root 'D3D12\D3D12SDKLayers.dll')) {
                Copy-Item (Join-Path $root 'D3D12\D3D12SDKLayers.dll') (Join-Path $exeD3d12 'D3D12SDKLayers.dll') -Force
            }
        }
    } else {
        Write-Host "[SKIP] Build skipped (install Rust + VS 2022 C++ Build Tools first, or re-run with -InstallBuildTools)." -ForegroundColor Yellow
    }
}

# 6. Locate any built runtime binary and run `victory.exe probe`
$probeExe = $builtExe
foreach ($cand in @(
    (Join-Path $root 'target\release\victory.exe'),
    (Join-Path $root 'victory.exe'),
    (Join-Path $root 'victory-rtx-unified.exe'),
    (Join-Path (Split-Path $root -Parent) 'victory-rtx-unified.exe')
)) {
    if (-not $probeExe -and (Test-Path $cand)) { $probeExe = $cand }
}

Write-Host ""
Write-Host "============================================================================"
Write-Host "  Verification Summary"
Write-Host "============================================================================"
$agilityOk = Test-Path (Join-Path $root 'D3D12\D3D12Core.dll')
$nvOk = Test-Path (Join-Path $root 'nvidia-sdk\Streamline\bin\x64\sl.interposer.dll')
$amdOk = Test-Path (Join-Path $root 'amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll')
Write-Host ("  D3D12 Agility SDK 1.620.2 : " + $(if ($agilityOk) { 'READY' } else { 'MISSING' }))
Write-Host ("  NVIDIA Streamline / DLSS  : " + $(if ($nvOk) { 'READY' } else { 'NOT INSTALLED (optional)' }))
Write-Host ("  AMD FidelityFX FSR 3 FG   : " + $(if ($amdOk) { 'READY' } else { 'NOT INSTALLED (optional)' }))
Write-Host ("  Runtime binary            : " + $(if ($probeExe) { $probeExe } else { 'NOT BUILT YET' }))

if ($probeExe -and (Test-Path $probeExe)) {
    Write-Host ""
    Write-Host "Running live D3D12 hardware probe ($probeExe probe):"
    & $probeExe probe
    if ($LASTEXITCODE -ne 0) {
        Write-Host "[WARN] victory.exe probe exited with code $LASTEXITCODE" -ForegroundColor Yellow
    }
}

Write-Host ""
Write-Host "Next steps:"
Write-Host '  1. Point VICTORY_GAME_DIR to your own dump folder containing game_scarlett_master.exe'
Write-Host '     (or place it in ..\Game\ next to this repository).'
Write-Host '  2. Run .\Play-VIctory.cmd  (or .\Play-VIctory-4GB.cmd on 4 GB GPUs).'
Write-Host '  3. After your first run or GPU driver update, run .\Warm-Shaders.cmd to pre-compile pipelines.'
