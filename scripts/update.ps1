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

    # Helper: run git without PowerShell 5.1 turning stderr lines into terminating errors under $ErrorActionPreference='Stop'
    function Invoke-GitCapture {
        param([string[]]$GitArgs)
        $prev = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            $out = & git @GitArgs 2>&1
            $rc = $LASTEXITCODE
            return [pscustomobject]@{
                ExitCode = $rc
                Text     = (($out | ForEach-Object { "$_" }) -join "`n").Trim()
                Lines    = @($out | ForEach-Object { "$_" })
            }
        } finally {
            $ErrorActionPreference = $prev
        }
    }

    function Abort-StaleRebase {
        if ((Test-Path (Join-Path $root '.git\rebase-merge')) -or (Test-Path (Join-Path $root '.git\rebase-apply'))) {
            Write-Host "[RECOVER] Aborting interrupted git rebase..." -ForegroundColor Yellow
            $null = Invoke-GitCapture @('rebase', '--abort')
        }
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
            $wt = Invoke-GitCapture @('rev-parse', '--is-inside-work-tree')
            if ($wt.ExitCode -ne 0 -or $wt.Text -ne 'true') {
                if ($wt.Text -match 'dubious ownership') {
                    Write-Host "[ERROR] Git refused this folder due to Windows drive ownership (dubious ownership)." -ForegroundColor Red
                    Write-Host "        Run once and re-run Update-VIctory.cmd:" -ForegroundColor Yellow
                    Write-Host "          git config --global --add safe.directory `"$root`"" -ForegroundColor Cyan
                } else {
                    Write-Host "[ERROR] Git check failed: $($wt.Text)" -ForegroundColor Red
                }
                throw "Git repository check failed (exit $($wt.ExitCode))."
            }

            Abort-StaleRebase

            $bh = Invoke-GitCapture @('rev-parse', '--short', 'HEAD')
            $beforeHead = if ($bh.ExitCode -eq 0) { $bh.Text } else { $null }
            if ([string]::IsNullOrWhiteSpace($Branch)) {
                $br = Invoke-GitCapture @('rev-parse', '--abbrev-ref', 'HEAD')
                $curr = if ($br.ExitCode -eq 0 -and $br.Text -ne 'HEAD') { $br.Text } else { '' }
                $Branch = if ([string]::IsNullOrWhiteSpace($curr)) { 'main' } else { $curr }
            }

            $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
            $dirty = Invoke-GitCapture @('status', '--porcelain', '--untracked-files=no')
            if ($dirty.ExitCode -eq 0 -and -not [string]::IsNullOrWhiteSpace($dirty.Text)) {
                Write-Host "[SAVE] Stashing local tracked edits before pull..." -ForegroundColor Cyan
                $st = Invoke-GitCapture @('stash', 'push', '-m', "victory-user-backup-$stamp")
                if ($st.ExitCode -eq 0) {
                    $stashed = $true
                } else {
                    throw "Could not stash local edits before updating (exit $($st.ExitCode)): $($st.Text)"
                }
            }

            $upstream = "$Remote/$Branch"
            Write-Host "[PULL] Fetching $upstream ..."
            $fe = Invoke-GitCapture @('fetch', $Remote, $Branch)
            if ($fe.ExitCode -ne 0) {
                if ($stashed) {
                    Write-Host "[WARN] Local edits remain safely in git stash (see: git stash list)." -ForegroundColor Yellow
                }
                throw "git fetch $Remote $Branch failed (exit $($fe.ExitCode)): $($fe.Text)"
            }

            $anc = Invoke-GitCapture @('merge-base', '--is-ancestor', 'HEAD', $upstream)
            if ($anc.ExitCode -eq 0) {
                $mg = Invoke-GitCapture @('merge', '--ff-only', $upstream)
                if ($mg.ExitCode -ne 0) {
                    throw "git merge --ff-only $upstream failed (exit $($mg.ExitCode)): $($mg.Text)"
                }
            } else {
                # Upstream history was rewritten (e.g. force-push) or local commits diverged.
                # Never leave the repo stuck in rebase conflicts; preserve previous HEAD in a backup branch.
                $bkBranch = "victory-backup-$stamp"
                $null = Invoke-GitCapture @('branch', $bkBranch, 'HEAD')
                Write-Host "[INFO] Upstream history diverged or was rewritten; previous HEAD saved in branch '$bkBranch'." -ForegroundColor Yellow
                Write-Host "[PULL] Resetting working branch cleanly to $upstream ..." -ForegroundColor Cyan
                $rs = Invoke-GitCapture @('reset', '--hard', $upstream)
                if ($rs.ExitCode -ne 0) {
                    throw "git reset --hard $upstream failed (exit $($rs.ExitCode)): $($rs.Text)"
                }
            }

            if ($stashed) {
                Write-Host "[RESTORE] Re-applying your local tracked edits..."
                $pop = Invoke-GitCapture @('stash', 'pop')
                if ($pop.ExitCode -ne 0) {
                    $sl = Invoke-GitCapture @('stash', 'list', '-n', '1')
                    Write-Host "[WARN] Could not auto-merge your tracked file edits with the new update." -ForegroundColor Yellow
                    Write-Host "       Restoring clean updated files while keeping your old edits in git stash:" -ForegroundColor Yellow
                    if ($sl.Text) { Write-Host "       $($sl.Text)" -ForegroundColor Cyan }
                    Write-Host "       Tip: put custom env settings in victory.user.cmd or victory.toml so they never conflict." -ForegroundColor Yellow
                    $null = Invoke-GitCapture @('reset', '--merge')
                }
            }

            $ah = Invoke-GitCapture @('rev-parse', '--short', 'HEAD')
            $afterHead = if ($ah.ExitCode -eq 0) { $ah.Text } else { $null }
            if ($beforeHead -and $beforeHead -eq $afterHead) {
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
    if ($hasGit -and ((Test-Path (Join-Path $root '.git\rebase-merge')) -or (Test-Path (Join-Path $root '.git\rebase-apply')))) {
        $prev = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        & git rebase --abort 2>$null | Out-Null
        $ErrorActionPreference = $prev
    }
    Pop-Location
}
