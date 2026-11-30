# Fetches the official signed AMD FidelityFX SDK 2.x DLLs needed for AMD FSR 3 Frame Generation
# (works on RTX 20/30 cards that lack DLSS Frame Generation, as well as RTX 40/50 and AMD/Intel GPUs)
# directly from github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK into amd-sdk\FidelityFX\bin (git-ignored).
param(
    [string]$Tag = 'v2.4.0',
    [string]$To = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$sdk = if ($To) { $To } else { Join-Path (Resolve-Path (Join-Path $PSScriptRoot '..')).Path 'amd-sdk' }
$bin = Join-Path $sdk 'FidelityFX\bin'
$files = @(
    @{ Remote = "Kits/FidelityFX/signedbin/amd_fidelityfx_loader_dx12.dll"; Local = "amd_fidelityfx_loader_dx12.dll"; Optional = $false },
    @{ Remote = "Kits/FidelityFX/signedbin/amd_fidelityfx_framegeneration_dx12.dll"; Local = "amd_fidelityfx_framegeneration_dx12.dll"; Optional = $false }
)

function Test-ValidPeDll([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $false }
    $info = Get-Item -LiteralPath $Path -ErrorAction SilentlyContinue
    if (-not $info -or $info.Length -lt 100KB) { return $false }
    try {
        $fs = [System.IO.File]::OpenRead($Path)
        try {
            $b0 = $fs.ReadByte()
            $b1 = $fs.ReadByte()
            return ($b0 -eq 0x4D -and $b1 -eq 0x5A) # 'MZ' PE header
        } finally {
            $fs.Dispose()
        }
    } catch {
        return $false
    }
}

function Get-File([string]$Url, [string]$ToPath) {
    New-Item -ItemType Directory -Force (Split-Path $ToPath) | Out-Null
    $part = "$ToPath.part"
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $Url
        if ($LASTEXITCODE -ne 0) { Remove-Item -LiteralPath $part -ErrorAction SilentlyContinue; throw "could not get $Url" }
    } else {
        Invoke-WebRequest -Uri $Url -OutFile $part -UseBasicParsing -ErrorAction Stop
    }
    if (-not (Test-ValidPeDll $part)) {
        Remove-Item -LiteralPath $part -ErrorAction SilentlyContinue
        throw "downloaded file from $Url is not a valid PE DLL (missing MZ header or <100 KB; possible LFS pointer or HTML error)"
    }
    Move-Item -LiteralPath $part -Destination $ToPath -Force
}

Write-Host "AMD FidelityFX SDK $Tag signed DLLs for FSR 3 Frame Generation (about 30 MB):"
foreach ($f in $files) {
    $dest = Join-Path $bin $f.Local
    if (Test-ValidPeDll $dest) {
        Write-Host "  already present: $($f.Local)"
        continue
    }
    if (Test-Path -LiteralPath $dest) {
        Write-Host "  invalid or truncated DLL found; re-downloading $($f.Local) ..." -ForegroundColor Yellow
        Remove-Item -LiteralPath $dest -Force -ErrorAction SilentlyContinue
    }
    $urls = @(
        "https://media.githubusercontent.com/media/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/$Tag/$($f.Remote)",
        "https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/$Tag/$($f.Remote)"
    )
    Write-Host "  downloading $($f.Local) ..."
    $ok = $false
    $lastErr = $null
    foreach ($url in $urls) {
        try {
            Get-File $url $dest
            $ok = $true
            break
        } catch {
            $lastErr = $_
        }
    }
    if (-not $ok -and -not $f.Optional) { throw $lastErr }
}
Write-Host "Done: $bin"
