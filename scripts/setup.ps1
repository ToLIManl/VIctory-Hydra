# One-click setup & dependency verifier for VIctory-Hydra on Windows x64.
# Downloads every official redistributable / runtime SDK the user needs,
# checks disk space & configures SSD cache automatically (or prompts on HDD),
# builds the release runtime (unless -SkipBuild), stages Agility SDK 1.620.2
# next to the built binary, and runs `victory.exe probe` to verify live GPU / D3D12 support.
param(
    [switch]$InstallBuildTools,
    [switch]$SkipBuild,
    [switch]$SkipNvidia,
    [switch]$SkipAmd,
    [switch]$Diag,
    [switch]$NonInteractive
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

Write-Host "============================================================================"
Write-Host "  VIctory-Hydra — Windows x64 Setup & Dependency Verifier (Stage 15)"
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
        $hasWinget = $null -ne (Get-Command winget -ErrorAction SilentlyContinue)
        Write-Host ""
        Write-Host "Installing missing prerequisites ..."
        foreach ($pkg in $missingTools) {
            $installed = $false
            if ($hasWinget) {
                if ($pkg -eq 'Microsoft.VisualStudio.2022.BuildTools') {
                    & winget install --id $pkg --accept-source-agreements --accept-package-agreements --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
                } else {
                    & winget install --id $pkg --accept-source-agreements --accept-package-agreements
                }
                if ($LASTEXITCODE -eq 0) { $installed = $true }
            }
            if (-not $installed -and $pkg -eq 'Microsoft.VisualStudio.2022.BuildTools') {
                # Fallback if winget is missing or returns source integrity errors (e.g. 0x8a15003f):
                # download Microsoft's official VS 2022 Build Tools bootstrapper directly.
                Write-Host "[INFO] winget failed or unavailable; downloading official Microsoft VS 2022 Build Tools installer directly ..." -ForegroundColor Cyan
                $btExe = Join-Path $env:TEMP 'vs_BuildTools.exe'
                Invoke-WebRequest -Uri 'https://aka.ms/vs/17/release/vs_BuildTools.exe' -OutFile $btExe -UseBasicParsing
                $proc = Start-Process -FilePath $btExe -ArgumentList '--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended' -Wait -PassThru
                if ($proc.ExitCode -eq 0 -or $proc.ExitCode -eq 3010) {
                    $installed = $true
                } else {
                    Write-Host "[WARN] VS Build Tools installer exited with code $($proc.ExitCode)." -ForegroundColor Yellow
                }
            } elseif (-not $installed) {
                Write-Host "[WARN] Could not install $pkg automatically; install it manually and re-run Setup-VIctory.cmd." -ForegroundColor Yellow
            }
        }
        # Refresh PATH and re-check MSVC/Cargo for current session
        $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
        $hasCargo = $null -ne (Get-Command cargo -ErrorAction SilentlyContinue)
        if (-not $hasMsvc) {
            $fallbackLink = Get-ChildItem "${env:ProgramFiles}\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\link.exe", "${env:ProgramFiles(x86)}\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\link.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($fallbackLink -or (Get-Command link.exe -ErrorAction SilentlyContinue)) { $hasMsvc = $true }
        }
    } else {
        Write-Host ""
        Write-Host "TIP: Run '.\Setup-VIctory.cmd -InstallBuildTools' (or install via winget in README.md) to install missing build tools." -ForegroundColor Cyan
    }
}

# --- Storage & SSD Cache Configuration (measured: ~10 GB free for shader/pipeline cache) ---------------------
function Get-DriveMediaType {
    param([char]$DriveLetter)
    if (-not ('SetupSeekPenalty' -as [type])) {
        Add-Type -ErrorAction SilentlyContinue -TypeDefinition @'
using System; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class SetupSeekPenalty {
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
  static extern SafeFileHandle CreateFile(string n, uint a, uint s, IntPtr sa, uint d, uint f, IntPtr t);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool DeviceIoControl(SafeFileHandle h, uint c, byte[] i, uint il, byte[] o, uint ol, out uint r, IntPtr ov);
  // 1 = incurs seek penalty (HDD), 0 = none (SSD), -1 = unknown
  public static int Query(char letter) {
    using (var h = CreateFile("\\\\.\\" + letter + ":", 0, 7, IntPtr.Zero, 3, 0, IntPtr.Zero)) {
      if (h.IsInvalid) return -1;
      byte[] q = new byte[12]; BitConverter.GetBytes(7).CopyTo(q, 0);
      byte[] o = new byte[12]; uint r;
      if (!DeviceIoControl(h, 0x2D1400, q, 12, o, 12, out r, IntPtr.Zero) || r < 12) return -1;
      return BitConverter.ToUInt32(o, 8) != 0 ? 1 : 0;
    }
  }
}
'@
    }
    try {
        $sp = [SetupSeekPenalty]::Query($DriveLetter)
        if ($sp -eq 0) { return 'SSD' }
        if ($sp -eq 1) { return 'HDD' }
    } catch {}
    return 'Unknown'
}

function Set-UserCmdVar {
    param([string]$UserCmdPath, [string]$Name, [string]$Value)
    $line = 'set "' + $Name + '=' + $Value + '"'
    $pattern = '^\s*set\s+"?' + [regex]::Escape($Name) + '='
    if (Test-Path $UserCmdPath) {
        $existing = @(Get-Content $UserCmdPath -ErrorAction SilentlyContinue)
        $replaced = $false
        $updated = foreach ($l in $existing) {
            if ($l -match $pattern) {
                $replaced = $true
                $line
            } else {
                $l
            }
        }
        if (-not $replaced) { $updated = @($updated) + $line }
        Set-Content -Path $UserCmdPath -Value $updated -Encoding ASCII
    } else {
        $header = @(
            ':: Personal VIctory-Hydra overrides (git-ignored, preserved across Update-VIctory.cmd).',
            $line
        )
        Set-Content -Path $UserCmdPath -Value $header -Encoding ASCII
    }
}

Write-Host ""
Write-Host "============================================================================"
Write-Host "  Storage & SSD Cache Setup (Shaders / Pipelines / BCPack Texture Cache)"
Write-Host "============================================================================"

$sysDrive = if ($env:SystemDrive) { $env:SystemDrive.Substring(0, 1).ToUpper() } else { 'C' }
$fixedDrives = @()
foreach ($di in [System.IO.DriveInfo]::GetDrives()) {
    if ($di.DriveType -eq [System.IO.DriveType]::Fixed -and $di.IsReady) {
        $ltr = $di.Name.Substring(0, 1).ToUpper()
        $fixedDrives += [PSCustomObject]@{
            Letter = $ltr
            Media  = Get-DriveMediaType -DriveLetter ([char]$ltr)
            FreeGB = [math]::Round($di.AvailableFreeSpace / 1GB, 1)
        }
    }
}

$cDriveInfo = $fixedDrives | Where-Object { $_.Letter -eq $sysDrive } | Select-Object -First 1
$cFreeStr = if ($cDriveInfo) { "$($cDriveInfo.FreeGB) GB free [$($cDriveInfo.Media)]" } else { 'unknown' }
Write-Host "Disk space requirements (measured on live VIctory cache):"
Write-Host "  - Shader & pipeline cache (VICTORY_CACHE_DIR) : ~10 GB free (~6.5 GB shaders + ~1.6 GB pipelines + ~1.5 GB save headroom)"
Write-Host "  - SSD BCPack texture cache (bcpack-cache)     : up to 8 GB (VICTORY_BCPACK_CACHE_MB=8192; auto-leaves >= 2 GB free)"
Write-Host "  - Title save data (%LOCALAPPDATA%\victory\data): ~0.5 - 2.0 GB free on ${sysDrive}:"
if (-not $SkipBuild) {
    Write-Host "  - Building from source (target\)              : ~4 - 6 GB extra (0 GB if using Release ZIP)"
}
Write-Host "  - Total recommended on cache SSD              : ~18 - 20 GB free (10 GB shaders + 8 GB texture cache)"
Write-Host "  - System drive ${sysDrive}: currently has           : $cFreeStr"
if ($cDriveInfo -and $cDriveInfo.FreeGB -lt 20) {
    Write-Host "[WARN] ${sysDrive}: has under 20 GB free (need ~18-20 GB for shaders + 8 GB texture cache; cache auto-caps to keep >= 2 GB free)." -ForegroundColor Yellow
}

$ramGb = 0
$cs = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue
if ($cs -and $cs.TotalPhysicalMemory) {
    $ramGb = [int][math]::Round([double]$cs.TotalPhysicalMemory / 1GB)
}
if ($ramGb -gt 0 -and $ramGb -le 18) {
    Write-Host "[INFO] ${ramGb} GB RAM detected: a 32 - 48 GB Windows pagefile on an SSD is strongly recommended to avoid swap freezes." -ForegroundColor Cyan
}

# Detect game_dir using the same precedence as Play-VIctory.cmd
$detectedGameDir = $env:VICTORY_GAME_DIR
if (-not $detectedGameDir) {
    foreach ($cfg in @((Join-Path $root 'victory.toml'), (Join-Path $root 'victory.example.toml'))) {
        if (Test-Path $cfg) {
            foreach ($l in Get-Content $cfg -ErrorAction SilentlyContinue) {
                if ($l -match "^\s*game_dir\s*=\s*['""]?([^'""#\r\n]+)['""]?") {
                    $v = $Matches[1].Trim()
                    if ($v -match '(?i)[\\/]game_scarlett_master\.exe$') { $v = Split-Path $v -Parent }
                    if (Test-Path (Join-Path $v 'game_scarlett_master.exe')) { $detectedGameDir = $v; break }
                }
            }
        }
        if ($detectedGameDir) { break }
    }
}
if (-not $detectedGameDir) {
    foreach ($cand in @((Join-Path $root '..\Game'), (Join-Path $root '..\GTA6.Xbox.v1.0.2.1'))) {
        if (Test-Path (Join-Path $cand 'game_scarlett_master.exe')) {
            $detectedGameDir = (Resolve-Path $cand).Path
            break
        }
    }
}
if ($detectedGameDir -and ($detectedGameDir -match '(?i)[\\/]game_scarlett_master\.exe$')) {
    $detectedGameDir = Split-Path $detectedGameDir -Parent
}

# Check if user already explicitly configured cache_dir in env, victory.user.cmd, or victory.toml
$userCmdPath = Join-Path $root 'victory.user.cmd'
$configuredCacheDir = $env:VICTORY_CACHE_DIR
if (-not $configuredCacheDir -and (Test-Path $userCmdPath)) {
    foreach ($l in Get-Content $userCmdPath -ErrorAction SilentlyContinue) {
        if ($l -match '^\s*set\s+"?VICTORY_CACHE_DIR=([^"\r\n]+)"?') {
            $configuredCacheDir = $Matches[1].Trim()
            break
        }
    }
}
if (-not $configuredCacheDir -and (Test-Path (Join-Path $root 'victory.toml'))) {
    foreach ($l in Get-Content (Join-Path $root 'victory.toml') -ErrorAction SilentlyContinue) {
        if ($l -match "^\s*cache_dir\s*=\s*['""]?([^'""#\r\n]+)['""]?") {
            $configuredCacheDir = $Matches[1].Trim()
            break
        }
    }
}

$gameDrive = $null
$gameMedia = 'Unknown'
if ($detectedGameDir -and $detectedGameDir.Length -ge 2 -and $detectedGameDir[1] -eq ':') {
    $gameDrive = $detectedGameDir.Substring(0, 1).ToUpper()
    $gInfo = $fixedDrives | Where-Object { $_.Letter -eq $gameDrive } | Select-Object -First 1
    if ($gInfo) { $gameMedia = $gInfo.Media } else { $gameMedia = Get-DriveMediaType -DriveLetter ([char]$gameDrive) }
    Write-Host "Game folder detected : $detectedGameDir (drive ${gameDrive}: [$gameMedia])"
} else {
    Write-Host "Game folder detected : not configured yet (set game_dir in victory.toml or VICTORY_GAME_DIR)"
}

if ($configuredCacheDir) {
    $cdLetter = if ($configuredCacheDir.Length -ge 2 -and $configuredCacheDir[1] -eq ':') { $configuredCacheDir.Substring(0, 1).ToUpper() } else { $sysDrive }
    $cdInfo = $fixedDrives | Where-Object { $_.Letter -eq $cdLetter } | Select-Object -First 1
    $cdMeta = if ($cdInfo) { "$($cdInfo.Media), $($cdInfo.FreeGB) GB free" } else { 'unknown drive' }
    Write-Host "[OK]   Existing cache_dir kept: $configuredCacheDir ($cdMeta)"
    if ($cdInfo -and $cdInfo.Media -eq 'HDD') {
        Write-Host "[WARN] Existing cache_dir is on an HDD (${cdLetter}:). Move VICTORY_CACHE_DIR to an SSD for faster loading (BCPack/ZLIB SSD cache auto-skips HDD targets)." -ForegroundColor Yellow
    } elseif ($cdInfo -and $cdInfo.FreeGB -lt 18) {
        Write-Host "[WARN] ${cdLetter}: has $($cdInfo.FreeGB) GB free (recommend ~18-20 GB for shaders + 8 GB SSD cache; cache auto-caps to keep >= 2 GB free)." -ForegroundColor Yellow
    }
} elseif ($gameMedia -eq 'SSD' -and $gameDrive) {
    # Game is ALREADY on an SSD -> auto-place shader + BCPack texture cache on that same SSD without prompting!
    $autoCache = if ($gameDrive -eq $sysDrive) {
        Join-Path $env:LOCALAPPDATA 'VIctory\cache-pareto'
    } else {
        "${gameDrive}:\VIctory-Cache"
    }
    Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_CACHE_DIR' -Value $autoCache
    Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_BCPACK_CACHE' -Value '1'
    Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_BCPACK_CACHE_MB' -Value '8192'
    $configuredCacheDir = $autoCache
    $gInfo = $fixedDrives | Where-Object { $_.Letter -eq $gameDrive } | Select-Object -First 1
    $freeNote = if ($gInfo) { "$($gInfo.FreeGB) GB free" } else { 'free space unknown' }
    Write-Host "[AUTO] Game is already on SSD (${gameDrive}:, $freeNote) -> shader + 8 GB BCPack texture cache set on the same SSD:" -ForegroundColor Green
    Write-Host "       VICTORY_CACHE_DIR=$autoCache  (saved to victory.user.cmd; ~18-20 GB recommended)" -ForegroundColor Green
    if ($gInfo -and $gInfo.FreeGB -lt 18) {
        Write-Host "[WARN] ${gameDrive}: currently has $($gInfo.FreeGB) GB free (recommend ~18-20 GB for shaders + 8 GB texture cache)." -ForegroundColor Yellow
    }
} else {
    # Game is on HDD or not yet located -> check available SSDs and ask user whether to accelerate textures & shaders on SSD
    $ssdDrives = @($fixedDrives | Where-Object { $_.Media -eq 'SSD' } | Sort-Object @{ Expression = { $_.FreeGB -ge 18 }; Descending = $true }, FreeGB -Descending)
    if ($ssdDrives.Count -gt 0) {
        $bestSsd = $ssdDrives[0]
        $ssdCachePath = if ($bestSsd.Letter -eq $sysDrive) {
            Join-Path $env:LOCALAPPDATA 'VIctory\cache-pareto'
        } else {
            "$($bestSsd.Letter):\VIctory-Cache"
        }
        $canPrompt = (-not $NonInteractive) -and [Environment]::UserInteractive -and (-not [Console]::IsInputRedirected)
        Write-Host ""
        if ($gameMedia -eq 'HDD') {
            Write-Host "Your game dump is on an HDD (${gameDrive}:). Using an SSD for VIctory's shader + 8 GB BCPack texture cache" -ForegroundColor Cyan
            Write-Host "skips HDD seeks and BCPack CPU decode on repeated loads (~18-20 GB free recommended on SSD)." -ForegroundColor Cyan
        } else {
            Write-Host "Using an SSD for VIctory's shader + 8 GB BCPack texture cache speeds up texture & shader loading (~18-20 GB free recommended)." -ForegroundColor Cyan
        }
        foreach ($sd in $ssdDrives) {
            $tag = if ($sd.FreeGB -ge 18) { 'OK' } elseif ($sd.FreeGB -ge 10) { 'SHADERS OK, TEXTURE CACHE WILL AUTO-CAP' } else { 'LOW SPACE <10 GB' }
            Write-Host ("  Detected SSD {0}:  {1,6:N1} GB free  [{2}]" -f $sd.Letter, $sd.FreeGB, $tag)
        }
        if ($canPrompt) {
            $ans = Read-Host "Use SSD $($bestSsd.Letter): ($($bestSsd.FreeGB) GB free -> $ssdCachePath) to speed up textures & shaders? [Y/n]"
            if ([string]::IsNullOrWhiteSpace($ans) -or $ans -match '^(y|yes|д|да)$') {
                Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_CACHE_DIR' -Value $ssdCachePath
                Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_BCPACK_CACHE' -Value '1'
                Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_BCPACK_CACHE_MB' -Value '8192'
                $configuredCacheDir = $ssdCachePath
                Write-Host "[OK]   SSD shader + 8 GB BCPack texture cache enabled: $ssdCachePath (saved to victory.user.cmd)" -ForegroundColor Green
                if ($bestSsd.FreeGB -lt 18) {
                    Write-Host "[WARN] $($bestSsd.Letter): has $($bestSsd.FreeGB) GB free — texture cache will auto-cap to keep >= 2 GB free." -ForegroundColor Yellow
                }
            } else {
                if ($gameDrive) {
                    $hddCache = "${gameDrive}:\VIctory-Cache"
                    Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_CACHE_DIR' -Value $hddCache
                    Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_BCPACK_CACHE' -Value '0'
                    $configuredCacheDir = $hddCache
                    Write-Host "[INFO] SSD cache declined; shader cache placed on ${gameDrive}: and BCPack disk cache disabled on HDD (saved to victory.user.cmd)."
                } else {
                    Set-UserCmdVar -UserCmdPath $userCmdPath -Name 'VICTORY_BCPACK_CACHE' -Value '0'
                    Write-Host "[INFO] SSD texture cache declined; keeping default shader cache and disabling BCPack disk cache."
                }
            }
        } else {
            Write-Host "[INFO] Non-interactive run: recommended SSD cache is $ssdCachePath (run Setup-VIctory.cmd interactively or set VICTORY_CACHE_DIR in victory.user.cmd)."
        }
    } else {
        Write-Host "[INFO] No SSD detected; using default cache path (%LOCALAPPDATA%\VIctory\cache-pareto)."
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

# 6. Locate the newest built runtime binary and run `victory.exe probe`
$probeExe = $builtExe
if (-not $probeExe) {
    $probeExe = @(
        (Join-Path $root 'target\release\victory.exe'),
        (Join-Path $root 'victory.exe'),
        (Join-Path $root 'victory-rtx-unified.exe'),
        (Join-Path (Split-Path $root -Parent) 'victory-rtx-unified.exe')
    ) | Where-Object { Test-Path $_ } | Sort-Object { (Get-Item $_).LastWriteTimeUtc } -Descending | Select-Object -First 1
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
Write-Host ("  Shader / pipeline cache   : " + $(if ($configuredCacheDir) { $configuredCacheDir } else { "$env:LOCALAPPDATA\VIctory\cache-pareto (default)" }))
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
