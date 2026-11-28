# Downloads the exact DirectX 12 Agility SDK 1.620.2 (x64) package required by
# victory.exe (D3D12SDKVersion = 620, D3D12SDKPath = ".\D3D12\") directly from
# NuGet (Microsoft.Direct3D.D3D12 1.620.2, stable — NOT 1.7xx-preview) into
# D3D12\ in the repo root (git-ignored) and mirrors it next to target\release\
# and target\diag\ if present.
param(
    [string]$Version = '1.620.2',
    [string]$To = ''
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$destDir = if ($To) { $To } else { Join-Path $root 'D3D12' }
$coreDll = Join-Path $destDir 'D3D12Core.dll'
$layersDll = Join-Path $destDir 'D3D12SDKLayers.dll'

function Test-AgilityVersion([string]$DllPath, [string]$ExpectedPrefix) {
    if (-not (Test-Path $DllPath)) { return $false }
    try {
        $vi = (Get-Item $DllPath).VersionInfo
        $ver = "$($vi.FileMajorPart).$($vi.FileMinorPart).$($vi.FileBuildPart)"
        return ($ver -like "$ExpectedPrefix*") -or ($vi.ProductVersion -like "*$ExpectedPrefix*")
    } catch {
        return $false
    }
}

$expectedMajorMinor = ($Version.Split('.')[0..1] -join '.')
Write-Host "DirectX 12 Agility SDK $Version (x64) from api.nuget.org:"

if ((Test-AgilityVersion $coreDll $expectedMajorMinor) -and (Test-Path $layersDll)) {
    Write-Host "  already present & verified: $coreDll"
} else {
    $url = "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/$Version/microsoft.direct3d.d3d12.$Version.nupkg"
    $tmpRoot = Join-Path $env:TEMP ("victory-agility-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
    $zipPath = Join-Path $tmpRoot "Microsoft.Direct3D.D3D12.$Version.zip"
    $unpackDir = Join-Path $tmpRoot 'unpacked'
    New-Item -ItemType Directory -Force $tmpRoot | Out-Null
    try {
        Write-Host "  downloading $url ..."
        if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
            & curl.exe --location --fail --silent --show-error --progress-bar --output $zipPath $url
            if ($LASTEXITCODE -ne 0) { throw "curl.exe failed to download $url (exit $LASTEXITCODE)" }
        } else {
            Invoke-WebRequest -Uri $url -OutFile $zipPath -UseBasicParsing -ErrorAction Stop
        }
        Expand-Archive -Path $zipPath -DestinationPath $unpackDir -Force
        $srcBin = Join-Path $unpackDir 'build\native\bin\x64'
        $srcCore = Join-Path $srcBin 'D3D12Core.dll'
        if (-not (Test-Path $srcCore)) {
            throw "Package missing build\native\bin\x64\D3D12Core.dll"
        }
        New-Item -ItemType Directory -Force $destDir | Out-Null
        Copy-Item $srcCore $coreDll -Force
        $srcLayers = Join-Path $srcBin 'D3D12SDKLayers.dll'
        if (Test-Path $srcLayers) {
            Copy-Item $srcLayers $layersDll -Force
        }
        $license = Join-Path $unpackDir 'LICENSE.txt'
        if (Test-Path $license) {
            Copy-Item $license (Join-Path $destDir 'LICENSE.txt') -Force
        }
        if (-not (Test-AgilityVersion $coreDll $expectedMajorMinor)) {
            $got = (Get-Item $coreDll).VersionInfo.ProductVersion
            throw "Unexpected D3D12Core.dll version '$got' (expected $Version)"
        }
        Write-Host "  installed: $coreDll ($([math]::Round((Get-Item $coreDll).Length / 1MB, 2)) MB)"
    } finally {
        Remove-Item $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# Mirror next to built executables if target\release or target\diag exists
if (-not $To) {
    foreach ($sub in @('target\release', 'target\diag')) {
        $exeDir = Join-Path $root $sub
        if (Test-Path $exeDir) {
            $mirror = Join-Path $exeDir 'D3D12'
            New-Item -ItemType Directory -Force $mirror | Out-Null
            Copy-Item $coreDll (Join-Path $mirror 'D3D12Core.dll') -Force
            if (Test-Path $layersDll) {
                Copy-Item $layersDll (Join-Path $mirror 'D3D12SDKLayers.dll') -Force
            }
            Write-Host "  mirrored : $mirror\D3D12Core.dll"
        }
    }
}

Write-Host "Done: $destDir"
