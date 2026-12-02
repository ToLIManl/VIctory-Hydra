# The victory-gpu unit tests on Windows 10, those that make a Direct3D 12 device included: the test
# executable is linked exporting the Agility SDK's two names (src/lib.rs, agility_in_tests) and gets
# Microsoft's D3D12Core.dll 1.614 in a D3D12 folder beside it, as victory.exe does. Windows' own
# Direct3D 12 is not changed: the newer runtime is the test executable's alone.
#   .\scripts\test-gpu-agility.ps1                          every test
#   .\scripts\test-gpu-agility.ps1 -TestArgs 'watch::','--test-threads=1'
#   .\scripts\test-gpu-agility.ps1 -D3D12Dir 'D:\somewhere\D3D12'
# D3D12Core.dll: Get-D3D12.cmd puts it in target\release\D3D12 (Microsoft's, from nuget.org).
param([string]$D3D12Dir = "", [string[]]$TestArgs = @())
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
if (-not $D3D12Dir) { $D3D12Dir = Join-Path $repo 'target\release\D3D12' }
$core = Join-Path $D3D12Dir 'D3D12Core.dll'
if (-not (Test-Path $core)) { throw "No D3D12Core.dll in $D3D12Dir (run Get-D3D12.cmd, or give -D3D12Dir)" }
$v = (Get-Item $core).VersionInfo
if ($v.FileMinorPart -ne 614) { throw "D3D12Core.dll is $($v.FileVersion); the tests export 614" }
Push-Location $repo
try {
    $exe = $null
    $json = cargo rustc --locked -p victory-gpu --lib --profile test --message-format=json-render-diagnostics -- `
        -C link-arg=/EXPORT:D3D12SDKVersion,DATA -C link-arg=/EXPORT:D3D12SDKPath,DATA
    if ($LASTEXITCODE -ne 0) { throw "the test build failed" }
    foreach ($line in $json) {
        if ($line -notmatch '"reason":"compiler-artifact"' -or $line -notmatch '"executable":"') { continue }
        $m = $line | ConvertFrom-Json
        if ($m.target.name -eq 'victory_gpu' -or $m.target.name -eq 'victory-gpu') { $exe = $m.executable }
    }
    if (-not $exe) { throw "the test executable was not reported" }
    $beside = Join-Path (Split-Path $exe -Parent) 'D3D12'
    New-Item -ItemType Directory -Force $beside | Out-Null
    Copy-Item $core (Join-Path $beside 'D3D12Core.dll') -Force
    Write-Host "running $exe"
    & $exe @TestArgs
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
