# One-click updater for VIctory-Hydra on Windows x64.
# Preserves personal settings (victory.toml, victory-settings.txt, victory.user.cmd),
# pulls the latest commits safely without losing local changes, rebuilds the runtime
# when Cargo + MSVC are installed, and keeps D3D12Core.dll staged next to the binary.
param(
    [string]$Remote = 'origin',
    [string]$Branch = '',
    [switch]$SkipPull,
    [switch]$SkipBuild,
    [switch]$Diag
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

Write-Host "============================================================================"
Write-Host "  VIctory-Hydra — Safe Updater (Preserves Personal Settings)"
Write-Host "============================================================================"
Write-Host "Repo root: $root"
Write-Host ""

$userFiles = @(
    'victory.toml',
    'victory-settings.txt',
    'victory.user.cmd'
)
$backupRoot = Join-Path $root '.victory-backup\latest'
New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null

# 1. Auto-migrate modified victory.example.toml -> victory.toml so git pull never fails or overwrites it
$hasGit = ($null -ne (Get-Command git -ErrorAction SilentlyContinue)) -and (Test-Path (Join-Path $root '.git'))
Push-Location $root
try {
    $exampleToml = Join-Path $root 'victory.example.toml'
    $personalToml = Join-Path $root 'victory.toml'
    if ($hasGit -and (Test-Path $exampleToml) -and (-not (Test-Path $personalToml))) {
        $exDiff = & git diff --name-only -- victory.example.toml 2>$null
        if ($exDiff) {
            Copy-Item $exampleToml $personalToml -Force
            Write-Host "[MIGRATE] Copied your edited victory.example.toml -> victory.toml (git-ignored)." -ForegroundColor Cyan
        }
    }

    # Snapshot personal settings before touching git
    $backedUp = @()
    foreach ($rel in $userFiles) {
        $src = Join-Path $root $rel
        if (Test-Path $src) {
            Copy-Item $src (Join-Path $backupRoot $rel) -Force
            $backedUp += $rel
        }
    }
    if ($backedUp.Count -gt 0) {
        Write-Host "[SAFE] Preserved personal files in .victory-backup\latest\: $($backedUp -join ', ')" -ForegroundColor Green
    } else {
        Write-Host "[INFO] No personal override files present yet (victory.toml / victory-settings.txt / victory.user.cmd)."
    }

    # 2. Pull latest repository changes safely
    $beforeHead = $null
    $afterHead = $null
    $stashed = $false

    if (-not $SkipPull) {
        if (-not $hasGit) {
            Write-Host "[WARN] Git repository not found (.git missing). If using a portable ZIP, download the latest Release ZIP" -ForegroundColor Yellow
            Write-Host "       and extract over this folder (your victory-settings.txt / victory.toml / cache stay intact)." -ForegroundColor Yellow
        } else {
            $beforeHead = (& git rev-parse --short HEAD 2>$null).Trim()
            if ([string]::IsNullOrWhiteSpace($Branch)) {
                $curr = (& git branch --show-current 2>$null).Trim()
                $Branch = if ([string]::IsNullOrWhiteSpace($curr)) { 'main' } else { $curr }
            }

            $dirtyTracked = & git status --porcelain --untracked-files=no 2>$null
            if ($dirtyTracked) {
                $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
                Write-Host "[SAVE] Stashing local tracked edits before pull..." -ForegroundColor Cyan
                & git stash push -m "victory-user-backup-$stamp"
                if ($LASTEXITCODE -eq 0) {
                    $stashed = $true
                } else {
                    throw "Could not stash local edits before updating (exit $LASTEXITCODE)."
                }
            }

            Write-Host "[PULL] Updating $Remote/$Branch ..."
            & git pull --ff-only $Remote $Branch
            if ($LASTEXITCODE -ne 0) {
                Write-Host "[INFO] Fast-forward skipped (local history diverged); trying git pull --rebase ..." -ForegroundColor Yellow
                & git pull --rebase $Remote $Branch
                if ($LASTEXITCODE -ne 0) {
                    if ($stashed) {
                        Write-Host "[WARN] Local edits remain safely in git stash (`git stash list`)." -ForegroundColor Yellow
                    }
                    throw "git pull failed (exit $LASTEXITCODE). Check your network or branch state."
                }
            }

            if ($stashed) {
                Write-Host "[RESTORE] Re-applying your local tracked edits..."
                & git stash pop
                if ($LASTEXITCODE -ne 0) {
                    Write-Host "[WARN] Could not auto-merge your tracked file edits with the new update." -ForegroundColor Yellow
                    Write-Host "       Restoring clean updated files while keeping your old edits in git stash (`git stash list`)." -ForegroundColor Yellow
                    Write-Host "       Tip: put custom env settings in victory.user.cmd or victory.toml so they never conflict." -ForegroundColor Yellow
                    & git reset --merge
                }
            }

            $afterHead = (& git rev-parse --short HEAD 2>$null).Trim()
            if ($beforeHead -eq $afterHead) {
                Write-Host "[OK]   Already up to date ($afterHead)." -ForegroundColor Green
            } else {
                Write-Host "[OK]   Updated commits: $beforeHead -> $afterHead" -ForegroundColor Green
            }
        }
    }

    # Verify personal files still exist untouched after git operations
    foreach ($rel in $backedUp) {
        $dst = Join-Path $root $rel
        $bak = Join-Path $backupRoot $rel
        if ((-not (Test-Path $dst)) -and (Test-Path $bak)) {
            Copy-Item $bak $dst -Force
            Write-Host "[RESTORE] Restored $rel from backup." -ForegroundColor Cyan
        }
    }

    # 3. Ensure Agility SDK 1.620.2 exists
    if (-not (Test-Path (Join-Path $root 'D3D12\D3D12Core.dll'))) {
        & (Join-Path $PSScriptRoot 'get-agility-sdk.ps1')
    }

    # 4. Rebuild runtime binary if Cargo + MSVC are available
    $builtExe = $null
    if (-not $SkipBuild) {
        $hasCargo = $null -ne (Get-Command cargo -ErrorAction SilentlyContinue)
        if ($hasCargo) {
            Write-Host ""
            Write-Host "[BUILD] Compiling updated release runtime (cargo build --release --locked -p victory)..."
            & cargo build --release --locked -p victory
            if ($LASTEXITCODE -ne 0) {
                Write-Host "[INFO] --locked build returned $LASTEXITCODE, retrying without --locked..." -ForegroundColor Yellow
                & cargo build --release -p victory
                if ($LASTEXITCODE -ne 0) {
                    throw "cargo build --release -p victory failed (exit $LASTEXITCODE)."
                }
            }

            if ($Diag) {
                Write-Host "[BUILD] Compiling diagnostics runtime (cargo build --profile diag -p victory --features diagnostics)..."
                & cargo build --profile diag -p victory --features diagnostics
                if ($LASTEXITCODE -ne 0) {
                    throw "cargo build --profile diag failed (exit $LASTEXITCODE)."
                }
            }

            $targetDir = $env:CARGO_TARGET_DIR
            if ([string]::IsNullOrWhiteSpace($targetDir)) {
                try {
                    $meta = (& cargo metadata --format-version 1 --no-deps 2>$null) | ConvertFrom-Json
                    if ($meta -and $meta.target_directory) {
                        $targetDir = $meta.target_directory
                    }
                } catch {}
            }
            if ([string]::IsNullOrWhiteSpace($targetDir)) {
                $targetDir = Join-Path $root 'target'
            }

            $builtExe = Join-Path $targetDir 'release\victory.exe'
            $repoTarget = Join-Path $root 'target'
            $normBuilt = [System.IO.Path]::GetFullPath($targetDir).TrimEnd('\')
            $normRepoTarget = [System.IO.Path]::GetFullPath($repoTarget).TrimEnd('\')

            if (Test-Path $builtExe) {
                $srcCore = Join-Path $root 'D3D12\D3D12Core.dll'
                $exeD3d12 = Join-Path (Split-Path $builtExe -Parent) 'D3D12'
                if (Test-Path $srcCore) {
                    New-Item -ItemType Directory -Force $exeD3d12 | Out-Null
                    Copy-Item $srcCore (Join-Path $exeD3d12 'D3D12Core.dll') -Force
                }
                # If Cargo built into an external target dir, or root victory.exe already exists, keep root\victory.exe synced for Play-VIctory.cmd
                $rootExe = Join-Path $root 'victory.exe'
                if (($normBuilt -ne $normRepoTarget) -or (Test-Path $rootExe)) {
                    Copy-Item $builtExe $rootExe -Force
                    $rootD3d12 = Join-Path $root 'D3D12'
                    if (Test-Path $srcCore) {
                        New-Item -ItemType Directory -Force $rootD3d12 | Out-Null
                    }
                }
                Write-Host "[OK]   Built runtime: $builtExe" -ForegroundColor Green
            }
        } else {
            Write-Host "[SKIP] Cargo not found — skipped build. Download latest Release binary if updating a portable build." -ForegroundColor Yellow
        }
    }

    Write-Host ""
    Write-Host "============================================================================"
    Write-Host "  Update Complete"
    Write-Host "============================================================================"
    if ($afterHead) {
        Write-Host "  Commit          : $afterHead"
    }
    Write-Host "  Personal config : preserved (victory.toml / victory-settings.txt / victory.user.cmd)"
    Write-Host "  Next            : Run .\Play-VIctory.cmd (and .\Warm-Shaders.cmd after a world run)"
} finally {
    Pop-Location
}
