# SPDX-License-Identifier: GPL-3.0-or-later
# VIctory-Hydra — GitHub Support & Diagnostics Bundle Collector
# Collects sanitized hardware summary, overrides/settings, log tails (last 2,000 lines),
# and a crash/WARN digest into support-bundle-<timestamp>.zip for GitHub Issues.

[CmdletBinding()]
param(
    [string]$RootDir = "",
    [string]$GameDir = "",
    [string]$OutputZip = "",
    [ValidateRange(100, 20000)]
    [int]$TailLines = 2000,
    [switch]$OpenExplorer,
    [switch]$PassThru,
    [switch]$Quiet
)

$ErrorActionPreference = 'Continue'
$inv = [System.Globalization.CultureInfo]::InvariantCulture

if (-not $RootDir) {
    $RootDir = Split-Path -Parent $PSScriptRoot
}
$RootDir = [System.IO.Path]::GetFullPath($RootDir.TrimEnd('\', '/'))

# Locate game directory using the same search order as Play-VIctory.cmd
if (-not $GameDir) {
    if ($env:VICTORY_GAME_DIR -and (Test-Path -LiteralPath (Join-Path $env:VICTORY_GAME_DIR 'game_scarlett_master.exe'))) {
        $GameDir = $env:VICTORY_GAME_DIR
    } else {
        $candidates = @(
            $RootDir,
            (Join-Path $RootDir '..\Game'),
            (Join-Path $RootDir '..\..\Game'),
            'D:\down\GTA.6.Recomp-InsaneRamZes\Game'
        )
        foreach ($c in $candidates) {
            try {
                $full = [System.IO.Path]::GetFullPath($c)
                if (Test-Path -LiteralPath (Join-Path $full 'game_scarlett_master.exe')) {
                    $GameDir = $full
                    break
                }
            } catch {}
        }
    }
}

# Ensure user-mode CfgMgr32 PCIe BAR1 / LargeMemoryRange probe is loaded (works without Admin on NVIDIA/AMD/Intel)
if (-not ('VictoryPnpBarProbe' -as [type])) {
    $pnpCode = @'
using System;
using System.Runtime.InteropServices;

public static class VictoryPnpBarProbe {
    const int CR_SUCCESS = 0;
    const uint ALLOC_LOG_CONF = 0x00000002;
    const uint ResType_Mem = 0x00000001;
    const uint ResType_MemLarge = 0x00000007;

    [DllImport("CfgMgr32.dll", CharSet = CharSet.Unicode)]
    static extern int CM_Locate_DevNodeW(out uint pdnDevInst, string pDeviceID, uint ulFlags);

    [DllImport("CfgMgr32.dll")]
    static extern int CM_Get_First_Log_Conf(out IntPtr plcLogConf, uint dnDevInst, uint ulFlags);

    [DllImport("CfgMgr32.dll")]
    static extern int CM_Free_Log_Conf_Handle(IntPtr lcLogConf);

    [DllImport("CfgMgr32.dll")]
    static extern int CM_Get_Next_Res_Des(out IntPtr prdResDes, IntPtr rdResDes, uint ForResource, out uint pResourceID, uint ulFlags);

    [DllImport("CfgMgr32.dll")]
    static extern int CM_Free_Res_Des_Handle(IntPtr rdResDes);

    [DllImport("CfgMgr32.dll")]
    static extern int CM_Get_Res_Des_Data_Size(out uint pulSize, IntPtr rdResDes, uint ulFlags);

    [DllImport("CfgMgr32.dll")]
    static extern int CM_Get_Res_Des_Data(IntPtr rdResDes, byte[] Buffer, uint BufferLen, uint ulFlags);

    public static ulong GetMaxBarBytes(string pnpDeviceId, out bool hasLargeRange) {
        hasLargeRange = false;
        if (string.IsNullOrWhiteSpace(pnpDeviceId)) return 0;
        uint devInst;
        if (CM_Locate_DevNodeW(out devInst, pnpDeviceId, 0) != CR_SUCCESS) return 0;
        IntPtr logConf;
        if (CM_Get_First_Log_Conf(out logConf, devInst, ALLOC_LOG_CONF) != CR_SUCCESS) return 0;
        ulong maxBytes = 0;
        try {
            foreach (uint resType in new uint[] { ResType_Mem, ResType_MemLarge }) {
                IntPtr prev = logConf;
                bool first = true;
                while (true) {
                    IntPtr next;
                    uint outType;
                    int cr = CM_Get_Next_Res_Des(out next, prev, resType, out outType, 0);
                    if (!first) CM_Free_Res_Des_Handle(prev);
                    first = false;
                    if (cr != CR_SUCCESS) break;
                    prev = next;
                    uint sz;
                    if (CM_Get_Res_Des_Data_Size(out sz, next, 0) == CR_SUCCESS && sz >= 24) {
                        byte[] buf = new byte[sz];
                        if (CM_Get_Res_Des_Data(next, buf, sz, 0) == CR_SUCCESS) {
                            ulong allocBase = BitConverter.ToUInt64(buf, 8);
                            ulong allocEnd = BitConverter.ToUInt64(buf, 16);
                            if (allocEnd > allocBase) {
                                ulong len = allocEnd - allocBase + 1;
                                if (resType == ResType_MemLarge && len > (256UL * 1024UL * 1024UL)) {
                                    hasLargeRange = true;
                                }
                                if (len > maxBytes) maxBytes = len;
                            }
                        }
                    }
                }
            }
        } finally {
            CM_Free_Log_Conf_Handle(logConf);
        }
        return maxBytes;
    }
}
'@
    try { Add-Type -TypeDefinition $pnpCode -ErrorAction SilentlyContinue } catch {}
}

function Protect-SupportText {
    param([AllowEmptyString()][string]$Text)
    if ([string]::IsNullOrEmpty($Text)) { return $Text }
    $out = $Text

    # 1. Replace %USERPROFILE% variations (\, /, \\) preserving drive:\Users\<USER>
    $up = [string]$env:USERPROFILE
    if ($up -and $up.Length -ge 4) {
        $drivePrefix = if ($up -match '^([A-Za-z]:)') { "$($Matches[1])\Users\<USER>" } else { '<USERPROFILE>' }
        $drivePrefixSlash = $drivePrefix -replace '\\', '/'
        $drivePrefixDouble = $drivePrefix -replace '\\', '\\'

        $out = [regex]::Replace($out, [regex]::Escape(($up -replace '\\', '\\')), $drivePrefixDouble, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
        $out = [regex]::Replace($out, [regex]::Escape($up), $drivePrefix, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
        $out = [regex]::Replace($out, [regex]::Escape(($up -replace '\\', '/')), $drivePrefixSlash, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
    }

    # 2. Replace any Windows user folder path X:\Users\<Name> or X:/Users/<Name>
    $out = [regex]::Replace(
        $out,
        '(?i)([A-Za-z]:(?:\\\\|\\|/)Users(?:\\\\|\\|/))(?!(?:Public|Default|All Users|<USER>)(?:\\\\|\\|/|$|\s|"|''))([^\\/"''\r\n\t :<>|]+)',
        '${1}<USER>'
    )

    # 3. Replace standalone %USERNAME% and %COMPUTERNAME% tokens if >= 3 chars
    $un = [string]$env:USERNAME
    if ($un -and $un.Length -ge 3 -and $un -notmatch '^(?i)(user|admin|system|default|victory|test)$') {
        $out = [regex]::Replace($out, "(?i)(?<![A-Za-z0-9_])" + [regex]::Escape($un) + "(?![A-Za-z0-9_])", '<USER>')
    }
    $cn = [string]$env:COMPUTERNAME
    if ($cn -and $cn.Length -ge 3 -and $cn -notmatch '^(?i)(desktop|pc|win10|win11|localhost)$') {
        $out = [regex]::Replace($out, "(?i)(?<![A-Za-z0-9_])" + [regex]::Escape($cn) + "(?![A-Za-z0-9_])", '<PC>')
    }
    return $out
}

function Read-LogLinesFast {
    <#
      Fast lock-safe reader using FileShare.ReadWrite|Delete so even 100+ MB logs
      open in <10 ms while victory.exe is running. Returns [PSCustomObject] with
      HeadLines (first $HeadCount lines if file exceeds $TailCount), TailLines, TotalBytes.
    #>
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [int]$TailCount = 2000,
        [int]$HeadCount = 150
    )
    $result = [PSCustomObject]@{
        Exists     = $false
        TotalBytes = [int64]0
        Truncated  = $false
        HeadLines  = @()
        TailLines  = @()
    }
    if (-not (Test-Path -LiteralPath $Path)) { return $result }

    $fs = $null
    try {
        $share = [System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete
        $fs = [System.IO.FileStream]::new($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, $share)
        $len = $fs.Length
        $result.Exists = $true
        $result.TotalBytes = $len
        if ($len -eq 0) { return $result }

        # If file <= 1.5 MB, read all lines once
        if ($len -le 1572864) {
            $sr = [System.IO.StreamReader]::new($fs, [System.Text.Encoding]::UTF8, $true, 65536, $true)
            $all = [System.Collections.Generic.List[string]]::new()
            while ($null -ne ($line = $sr.ReadLine())) {
                $all.Add($line)
            }
            $sr.Dispose()
            if ($all.Count -le $TailCount) {
                $result.TailLines = $all.ToArray()
            } else {
                $result.Truncated = $true
                if ($HeadCount -gt 0) {
                    $takeHead = [Math]::Min($HeadCount, $all.Count - $TailCount)
                    if ($takeHead -gt 0) {
                        $result.HeadLines = $all.GetRange(0, $takeHead).ToArray()
                    }
                }
                $result.TailLines = $all.GetRange($all.Count - $TailCount, $TailCount).ToArray()
            }
            return $result
        }

        # Large file (> 1.5 MB): read startup head + seek from end for tail
        $result.Truncated = $true
        if ($HeadCount -gt 0) {
            $fs.Seek(0, [System.IO.SeekOrigin]::Begin) | Out-Null
            $srHead = [System.IO.StreamReader]::new($fs, [System.Text.Encoding]::UTF8, $true, 32768, $true)
            $head = [System.Collections.Generic.List[string]]::new($HeadCount)
            for ($i = 0; $i -lt $HeadCount; $i++) {
                $hl = $srHead.ReadLine()
                if ($null -eq $hl) { break }
                $head.Add($hl)
            }
            $srHead.Dispose()
            $result.HeadLines = $head.ToArray()
        }

        # Step backwards from EOF in 256 KB blocks until we have > $TailCount + 2 newlines
        $chunkSize = 262144
        $maxWindow = 16777216 # Cap tail scan at 16 MB even for ultra-long lines
        $windowBytes = [Math]::Min([int64]$chunkSize * 2, $len)
        while ($true) {
            $startPos = [Math]::Max([int64]0, $len - $windowBytes)
            $readLen = [int]($len - $startPos)
            $buf = New-Object byte[] $readLen
            $fs.Seek($startPos, [System.IO.SeekOrigin]::Begin) | Out-Null
            $offset = 0
            while ($offset -lt $readLen) {
                $n = $fs.Read($buf, $offset, $readLen - $offset)
                if ($n -le 0) { break }
                $offset += $n
            }
            $nlCount = 0
            for ($k = 0; $k -lt $offset; $k++) {
                if ($buf[$k] -eq 10) { $nlCount++ }
            }
            if ($nlCount -ge ($TailCount + 2) -or $startPos -eq 0 -or $windowBytes -ge $maxWindow) {
                $text = [System.Text.Encoding]::UTF8.GetString($buf, 0, $offset)
                $lines = $text -split "\r?\n"
                # Drop trailing empty element after final newline
                if ($lines.Count -gt 0 -and $lines[$lines.Count - 1] -eq '') {
                    $lines = $lines[0..($lines.Count - 2)]
                }
                # Drop partial first line if we started mid-file
                if ($startPos -gt 0 -and $lines.Count -gt 1) {
                    $lines = $lines[1..($lines.Count - 1)]
                }
                if ($lines.Count -gt $TailCount) {
                    $lines = $lines[($lines.Count - $TailCount)..($lines.Count - 1)]
                }
                $result.TailLines = $lines
                break
            }
            $windowBytes = [Math]::Min($len, $windowBytes * 2)
        }
    } catch {
        $result.TailLines = @("[Collect-SupportBundle] Failed to read log: $($_.Exception.Message)")
    } finally {
        if ($null -ne $fs) { $fs.Dispose() }
    }
    return $result
}

function Get-SupportHardwareSnapshot {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
    $cs = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue
    $cpus = @(Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue)
    $vcs = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue)
    $pfs = @(Get-CimInstance -ClassName Win32_PageFileUsage -ErrorAction SilentlyContinue)
    $ntVer = Get-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue

    # CPU
    $cpuName = if ($cpus.Count -gt 0 -and $cpus[0].Name) { ($cpus[0].Name -replace '\s+', ' ').Trim() } else { "$([Environment]::ProcessorCount)-thread CPU" }
    $physCores = ($cpus | Measure-Object -Property NumberOfCores -Sum).Sum
    if (-not $physCores) { $physCores = [Math]::Max(1, [int]([Environment]::ProcessorCount / 2)) }
    $logThreads = ($cpus | Measure-Object -Property NumberOfLogicalProcessors -Sum).Sum
    if (-not $logThreads) { $logThreads = [Environment]::ProcessorCount }
    $maxClockMhz = if ($cpus.Count -gt 0) { $cpus[0].MaxClockSpeed } else { 0 }

    # RAM & Pagefile / Commit
    $ramBytes = if ($cs -and $cs.TotalPhysicalMemory) { [uint64]$cs.TotalPhysicalMemory } else { 0UL }
    $ramExactGiB = [Math]::Round($ramBytes / 1GB, 2)
    $ramRoundedGb = if ($ramBytes -gt 0) { [int][Math]::Round($ramBytes / 1GB) } else { 0 }
    $commitLimitGiB = if ($os -and $os.TotalVirtualMemorySize) { [Math]::Round($os.TotalVirtualMemorySize / 1MB, 2) } else { 0.0 }
    $commitFreeGiB = if ($os -and $os.FreeVirtualMemory) { [Math]::Round($os.FreeVirtualMemory / 1MB, 2) } else { 0.0 }
    $commitUsedGiB = [Math]::Round([Math]::Max(0.0, $commitLimitGiB - $commitFreeGiB), 2)
    $autoPage = if ($null -ne $cs) { [bool]$cs.AutomaticManagedPagefile } else { $false }

    # Display Class Registry GPUs (64-bit VRAM)
    $regPaths = @(
        'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*',
        'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*'
    )
    $regAdapters = @()
    foreach ($rp in $regPaths) {
        $items = @(Get-ItemProperty -Path $rp -ErrorAction SilentlyContinue | Where-Object { $_.DriverDesc })
        if ($items.Count -gt 0) {
            $regAdapters = $items | ForEach-Object {
                $qw = $_.'HardwareInformation.qwMemorySize'
                $mem32 = $_.'HardwareInformation.MemorySize'
                $vBytes = [uint64]0
                if ($qw -is [byte[]] -and $qw.Length -ge 8) {
                    $vBytes = [BitConverter]::ToUInt64($qw, 0)
                } elseif ($null -ne $qw) {
                    try { $vBytes = [uint64]$qw } catch {}
                } elseif ($mem32 -is [byte[]] -and $mem32.Length -ge 4) {
                    $vBytes = [uint64][BitConverter]::ToUInt32($mem32, 0)
                } elseif ($null -ne $mem32) {
                    try { $vBytes = [uint64]$mem32 } catch {}
                }
                $desc = [string]$_.DriverDesc
                $isVirtual = ($desc -match '(?i)Virtual|MuMu|Parsec|Basic Display|Indirect|RDP|Hyper-V|Citrix|Luminon')
                $isDiscrete = (-not $isVirtual) -and ($desc -match '(?i)NVIDIA|GeForce|RTX|GTX|Radeon|RX\s*\d|Arc\s*[AB]')
                [PSCustomObject]@{
                    SubKey       = [string]$_.PSChildName
                    Name         = $desc.Trim()
                    DriverVer    = [string]$_.DriverVersion
                    Provider     = [string]$_.ProviderName
                    MatchingId   = [string]$_.MatchingDeviceId
                    VramBytes    = $vBytes
                    VramGiB      = [Math]::Round($vBytes / 1GB, 2)
                    VramGbRound  = [int][Math]::Round($vBytes / 1GB)
                    KmdReBar     = $_.KMD_EnableGDIAcceleration
                    IsDiscrete   = $isDiscrete
                    IsVirtual    = $isVirtual
                }
            }
            break
        }
    }

    $sortedGpus = @($regAdapters | Sort-Object `
        @{ Expression = { -not $_.IsVirtual }; Descending = $true }, `
        @{ Expression = 'IsDiscrete'; Descending = $true }, `
        @{ Expression = 'VramBytes'; Descending = $true })

    $primaryGpu = if ($sortedGpus.Count -gt 0) { $sortedGpus[0] } else { $null }
    $gpuName = if ($primaryGpu) { $primaryGpu.Name } elseif ($vcs.Count -gt 0) { [string]$vcs[0].Name } else { 'Unknown GPU' }
    $vramBytes = if ($primaryGpu) { [uint64]$primaryGpu.VramBytes } else { 0UL }
    $vramGb = if ($primaryGpu -and $primaryGpu.VramGbRound -ge 2) { $primaryGpu.VramGbRound } else { 0 }
    $driverVer = if ($primaryGpu -and $primaryGpu.DriverVer) { $primaryGpu.DriverVer } elseif ($vcs.Count -gt 0) { [string]$vcs[0].DriverVersion } else { 'Unknown' }

    # Match PNPDeviceID from Win32_VideoController
    $matchedVc = $vcs | Where-Object { $_.Name -eq $gpuName -and $_.PNPDeviceID -match '^PCI\\' } | Select-Object -First 1
    if (-not $matchedVc) {
        $matchedVc = $vcs | Where-Object { $_.PNPDeviceID -match '^PCI\\' -and $_.Name -notmatch '(?i)Virtual|Basic' } | Select-Object -First 1
    }
    $pnpId = if ($matchedVc) { [string]$matchedVc.PNPDeviceID } else { '' }

    # ReBAR via CfgMgr32 PnP resource descriptors + nvidia-smi + AMD KMD fallback
    $bar1MiB = 0
    $hasLargeBar = $false
    if ($pnpId -and ('VictoryPnpBarProbe' -as [type])) {
        try {
            $refLarge = $false
            $maxBarBytes = [VictoryPnpBarProbe]::GetMaxBarBytes($pnpId, [ref]$refLarge)
            if ($maxBarBytes -gt 0) {
                $bar1MiB = [int][Math]::Round($maxBarBytes / 1MB)
                $hasLargeBar = $refLarge
            }
        } catch {}
    }

    $nvDriverBranch = ''
    $nvSmiBar1MiB = 0
    $smiCmd = Get-Command nvidia-smi -ErrorAction SilentlyContinue
    if ($smiCmd -and ($gpuName -match '(?i)NVIDIA|GeForce|RTX|GTX')) {
        try {
            $smiCsv = & $smiCmd.Source --query-gpu=name,memory.total,driver_version --format=csv,noheader,nounits 2>$null | Select-Object -First 1
            if ($smiCsv -match '^\s*(.+?),\s*(\d+),\s*([\d.]+)\s*$') {
                $nvDriverBranch = $Matches[3]
                if ($vramGb -eq 0) {
                    $vramGb = [int][Math]::Round([double]::Parse($Matches[2], $inv) / 1024.0)
                }
            }
            $smiMem = & $smiCmd.Source -q -d MEMORY 2>$null
            $inBar1 = $false
            foreach ($ml in $smiMem) {
                if ($ml -match 'BAR1 Memory Usage') { $inBar1 = $true; continue }
                if ($inBar1 -and $ml -match 'Total\s*:\s*(\d+)\s*MiB') {
                    $nvSmiBar1MiB = [int]$Matches[1]
                    break
                }
            }
            if ($bar1MiB -eq 0 -and $nvSmiBar1MiB -gt 0) { $bar1MiB = $nvSmiBar1MiB }
        } catch {}
    }

    $reBarStatus = 'Unknown'
    $reBarDetail = 'Could not read PCIe BAR1 size'
    if ($bar1MiB -gt 256 -or $hasLargeBar) {
        $reBarStatus = 'ON'
        $reBarDetail = "BAR1 = ${bar1MiB} MiB (> 256 MiB)"
    } elseif ($primaryGpu -and $primaryGpu.KmdReBar -eq 1) {
        $reBarStatus = 'ON'
        $reBarDetail = 'AMD KMD_EnableGDIAcceleration=1 (SAM)'
    } elseif ($bar1MiB -gt 0 -and $bar1MiB -le 256) {
        $reBarStatus = 'OFF'
        $reBarDetail = "BAR1 = ${bar1MiB} MiB (standard 256 MiB window; ReBAR disabled in BIOS)"
    }

    # Monitor
    $dispVc = $vcs | Where-Object { $_.CurrentHorizontalResolution -gt 0 -and $_.CurrentVerticalResolution -gt 0 } |
        Sort-Object CurrentHorizontalResolution -Descending | Select-Object -First 1
    $monW = if ($dispVc) { [int]$dispVc.CurrentHorizontalResolution } else { 1920 }
    $monH = if ($dispVc) { [int]$dispVc.CurrentVerticalResolution } else { 1080 }
    $monHz = if ($dispVc -and $dispVc.CurrentRefreshRate) { [int]$dispVc.CurrentRefreshRate } else { 60 }

    # OS & WDDM / HAGS
    $buildNum = if ($os -and $os.BuildNumber) { [int]$os.BuildNumber } else { 0 }
    $ubr = if ($ntVer -and $null -ne $ntVer.UBR) { [int]$ntVer.UBR } else { 0 }
    $dispVer = if ($ntVer -and $ntVer.DisplayVersion) { [string]$ntVer.DisplayVersion } else { '' }
    $is24H2 = ($buildNum -ge 26100)
    $hagsVal = (Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers' -Name HwSchMode -ErrorAction SilentlyContinue).HwSchMode
    $hagsStr = if ($hagsVal -eq 2) { 'ON (HwSchMode=2)' } elseif ($null -ne $hagsVal) { "OFF (HwSchMode=$hagsVal)" } else { 'Unknown' }

    # Power Plan
    $powerPlan = 'Unknown'
    try {
        $pp = (& powercfg /getactivescheme 2>$null) | Out-String
        if ($pp -match '\(([^)]+)\)') { $powerPlan = $Matches[1].Trim() }
    } catch {}

    # Game Drive SSD vs HDD
    $probePath = if ($GameDir) { $GameDir } else { $RootDir }
    $driveLetter = if ($probePath -match '^([A-Za-z]):') { $Matches[1].ToUpperInvariant() } else { 'C' }
    $mediaType = 'Unknown'
    $busType = 'Unknown'
    $diskModel = ''
    $freeDiskGiB = 0.0
    try {
        $ldisk = Get-CimInstance -ClassName Win32_LogicalDisk -Filter "DeviceID='${driveLetter}:'" -ErrorAction SilentlyContinue
        if ($ldisk -and $ldisk.FreeSpace) {
            $freeDiskGiB = [Math]::Round($ldisk.FreeSpace / 1GB, 1)
        }
        $partAssoc = Get-CimInstance -Query "ASSOCIATORS OF {Win32_LogicalDisk.DeviceID='${driveLetter}:'} WHERE AssocClass=Win32_LogicalDiskToPartition" -ErrorAction SilentlyContinue
        if ($partAssoc) {
            $diskIdx = [int]$partAssoc[0].DiskIndex
            $msft = Get-CimInstance -Namespace root\Microsoft\Windows\Storage -ClassName MSFT_PhysicalDisk -ErrorAction SilentlyContinue |
                Where-Object { [int]$_.DeviceId -eq $diskIdx } | Select-Object -First 1
            if ($msft) {
                $diskModel = [string]$msft.FriendlyName
                $busMap = @{ 7 = 'USB'; 8 = 'RAID'; 11 = 'SATA'; 17 = 'NVMe' }
                $busType = if ($busMap.ContainsKey([int]$msft.BusType)) { $busMap[[int]$msft.BusType] } else { "BusType=$($msft.BusType)" }
                if ($msft.MediaType -eq 3 -or ($msft.SpindleSpeed -gt 0 -and $msft.SpindleSpeed -lt 4294967295)) {
                    $mediaType = 'HDD'
                } elseif ($msft.MediaType -eq 4 -or $msft.SpindleSpeed -eq 0 -or [int]$msft.BusType -eq 17) {
                    $mediaType = 'SSD'
                }
            }
            if ($mediaType -eq 'Unknown') {
                $dd = Get-CimInstance -ClassName Win32_DiskDrive -ErrorAction SilentlyContinue |
                    Where-Object { [int]$_.Index -eq $diskIdx } | Select-Object -First 1
                if ($dd) {
                    $diskModel = [string]$dd.Model
                    if ($dd.Model -match '(?i)NVMe|SSD') { $mediaType = 'SSD' }
                }
            }
        }
    } catch {}

    return [PSCustomObject]@{
        OsCaption        = if ($os) { [string]$os.Caption } else { 'Windows' }
        DisplayVersion   = $dispVer
        BuildNumber      = $buildNum
        UBR              = $ubr
        IsWin11_24H2     = $is24H2
        Hags             = $hagsStr
        PowerPlan        = $powerPlan
        CpuName          = $cpuName
        PhysCores        = $physCores
        LogThreads       = $logThreads
        MaxClockMhz      = $maxClockMhz
        GpuName          = $gpuName
        GpuPnpId         = $pnpId
        VramBytes        = $vramBytes
        VramGb           = $vramGb
        DriverVersion    = $driverVer
        NvDriverBranch   = $nvDriverBranch
        AllAdapters      = $sortedGpus
        ReBarStatus      = $reBarStatus
        ReBarDetail      = $reBarDetail
        Bar1MiB          = $bar1MiB
        RamExactGiB      = $ramExactGiB
        RamRoundedGb     = $ramRoundedGb
        CommitLimitGiB   = $commitLimitGiB
        CommitUsedGiB    = $commitUsedGiB
        CommitFreeGiB    = $commitFreeGiB
        AutoPagefile     = $autoPage
        PageFiles        = $pfs
        MonitorW         = $monW
        MonitorH         = $monH
        MonitorHz        = $monHz
        DriveLetter      = $driveLetter
        MediaType        = $mediaType
        BusType          = $busType
        DiskModel        = $diskModel
        FreeDiskGiB      = $freeDiskGiB
    }
}

$timestamp = (Get-Date).ToString('yyyyMMdd-HHmmss', $inv)
if (-not $OutputZip) {
    $OutputZip = Join-Path $RootDir "support-bundle-$timestamp.zip"
} else {
    $OutputZip = [System.IO.Path]::GetFullPath($OutputZip)
}

if (-not $Quiet) {
    Write-Host "[SupportBundle] Collecting hardware summary, config overrides, and log tails..."
}

$stageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("victory-support-$timestamp-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $stageDir | Out-Null

try {
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    $hw = Get-SupportHardwareSnapshot

    # Check runtime binaries & SDK DLLs
    $victoryExe = Join-Path $RootDir 'victory.exe'
    if (-not (Test-Path -LiteralPath $victoryExe)) {
        $altExe = Join-Path $RootDir 'target\release\victory.exe'
        if (Test-Path -LiteralPath $altExe) { $victoryExe = $altExe }
    }
    $exeInfo = if (Test-Path -LiteralPath $victoryExe) {
        $item = Get-Item -LiteralPath $victoryExe
        "Present ($(([Math]::Round($item.Length / 1MB, 2)).ToString($inv)) MiB, modified $($item.LastWriteTimeUtc.ToString('yyyy-MM-dd HH:mm:ss', $inv)) UTC)"
    } else { 'NOT FOUND' }

    $d3d12Dll = Join-Path $RootDir 'D3D12\D3D12Core.dll'
    $d3d12Info = if (Test-Path -LiteralPath $d3d12Dll) {
        "Present (FileVersion $((Get-Item -LiteralPath $d3d12Dll).VersionInfo.FileVersion))"
    } else { 'Missing (run Setup-VIctory.cmd)' }

    $dlssPaths = @(
        (Join-Path $RootDir 'nvidia-sdk\Streamline\bin\x64\sl.interposer.dll'),
        (Join-Path ([string]$env:LOCALAPPDATA) 'victory\nvidia-sdk\Streamline\bin\x64\sl.interposer.dll'),
        (Join-Path $RootDir 'sl.interposer.dll')
    )
    $dlssFound = $dlssPaths | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
    $dlssInfo = if ($dlssFound) { Protect-SupportText "Present ($dlssFound)" } else { 'Missing' }

    $fsrPaths = @(
        (Join-Path $RootDir 'amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll'),
        (Join-Path ([string]$env:LOCALAPPDATA) 'victory\amd-fidelityfx\amd_fidelityfx_framegeneration_dx12.dll'),
        (Join-Path $RootDir 'fidelityfx\amd_fidelityfx_framegeneration_dx12.dll'),
        (Join-Path $RootDir 'amd_fidelityfx_framegeneration_dx12.dll')
    )
    $fsrFound = $fsrPaths | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
    $fsrInfo = if ($fsrFound) { Protect-SupportText "Present ($fsrFound)" } else { 'Missing' }

    # Pagefile verdict
    $pfDetails = if ($hw.PageFiles.Count -gt 0) {
        ($hw.PageFiles | ForEach-Object {
            Protect-SupportText ("{0}: alloc={1} MB, used={2} MB, peak={3} MB" -f $_.Name, $_.AllocatedBaseSize, $_.CurrentUsage, $_.PeakUsage)
        }) -join '; '
    } elseif ($hw.AutoPagefile) {
        'Windows automatic pagefile (Win32_PageFileUsage returned 0 rows)'
    } else {
        'No pagefile reported!'
    }

    $commitVerdict = if ($hw.RamRoundedGb -le 16 -and $hw.CommitLimitGiB -lt 32.0) {
        "WARNING: RAM <= 16 GB and Commit Limit ($($hw.CommitLimitGiB.ToString($inv)) GiB) < 32 GiB! GTA 6 / VIctory needs ~25 GB commit; increase Windows pagefile on SSD to >= 16-20 GB!"
    } elseif ($hw.CommitLimitGiB -lt 28.0) {
        "WARNING: Total Commit Limit ($($hw.CommitLimitGiB.ToString($inv)) GiB) is tight (< 28 GiB). Risk of E_OUTOFMEMORY!"
    } else {
        "OK (Commit Limit $($hw.CommitLimitGiB.ToString($inv)) GiB >= 32 GiB comfort threshold)"
    }

    $gpuUploadVerdict = if ($hw.IsWin11_24H2 -and $hw.ReBarStatus -eq 'ON') {
        'Eligible (Win11 24H2+ Build >= 26100 & ReBAR ON -> Tier 1 GPU_UPLOAD supported)'
    } elseif (-not $hw.IsWin11_24H2) {
        "OS Build $($hw.BuildNumber) < 26100 (Not Win11 24H2 -> uses Tier 2 NVAPI on NVIDIA+ReBAR or Tier 3 L0)"
    } else {
        "ReBAR is $($hw.ReBarStatus) -> uses Tier 3 L0 fallback"
    }

    $drvStr = if ($hw.NvDriverBranch) { "$($hw.DriverVersion) (NVIDIA R$($hw.NvDriverBranch))" } else { $hw.DriverVersion }
    $adapterLines = @($hw.AllAdapters | ForEach-Object {
        $tag = if ($_.IsVirtual) { ' [VIRTUAL]' } elseif ($_.IsDiscrete) { ' [DISCRETE]' } else { '' }
        "  - $($_.Name)$tag | VRAM=$($_.VramGiB.ToString($inv)) GiB ($($_.VramBytes) B) | Driver=$($_.DriverVer) | ID=$($_.MatchingId)"
    })
    if ($adapterLines.Count -eq 0) { $adapterLines = @("  - $($hw.GpuName)") }

    $hwSummaryLines = @(
        "============================================================================",
        " VIctory-Hydra Hardware & Environment Summary (Sanitized for GitHub Issues)",
        "============================================================================",
        "Collected UTC     : $((Get-Date).ToUniversalTime().ToString('yyyy-MM-dd HH:mm:ss', $inv))Z",
        "Launcher Root     : $(Protect-SupportText $RootDir)",
        "Game Directory    : $(if ($GameDir) { Protect-SupportText $GameDir } else { '<not detected>' })",
        "",
        "[GPU & PCIe Bus]",
        "Primary GPU       : $($hw.GpuName)",
        "Exact VRAM        : $($hw.VramGb) GB ($($hw.VramBytes) bytes)",
        "Driver Version    : $drvStr",
        "PnP Device ID     : $($hw.GpuPnpId)",
        "Resizable BAR     : $($hw.ReBarStatus) ($($hw.ReBarDetail))",
        "GPU_UPLOAD Check  : $gpuUploadVerdict",
        "All Display GPUs  :",
        ($adapterLines -join "`r`n"),
        "",
        "[CPU]",
        "Model             : $($hw.CpuName)",
        "Cores / Threads   : $($hw.PhysCores) physical cores / $($hw.LogThreads) logical threads (MaxClock $($hw.MaxClockMhz) MHz)",
        "",
        "[Memory & Pagefile]",
        "Physical RAM      : $($hw.RamExactGiB.ToString($inv)) GiB (~$($hw.RamRoundedGb) GB)",
        "OS Commit Limit   : $($hw.CommitLimitGiB.ToString($inv)) GiB (Used: $($hw.CommitUsedGiB.ToString($inv)) GiB, Free: $($hw.CommitFreeGiB.ToString($inv)) GiB)",
        "Auto Pagefile     : $($hw.AutoPagefile)",
        "Pagefile Details  : $pfDetails",
        "Commit Verdict    : $commitVerdict",
        "",
        "[OS, Display & Storage]",
        "Windows Version   : $($hw.OsCaption) $($hw.DisplayVersion) (Build $($hw.BuildNumber).$($hw.UBR))",
        "Win11 24H2+       : $($hw.IsWin11_24H2)",
        "Hardware GPU Sched: $($hw.Hags)",
        "Active Power Plan : $($hw.PowerPlan)",
        "Primary Monitor   : $($hw.MonitorW)x$($hw.MonitorH) @ $($hw.MonitorHz) Hz",
        "Game Drive        : $($hw.DriveLetter): $($hw.MediaType) ($($hw.BusType), Model: $($hw.DiskModel), Free: $($hw.FreeDiskGiB.ToString($inv)) GiB)",
        "",
        "[VIctory Runtime & SDKs]",
        "victory.exe       : $exeInfo",
        "D3D12 Agility SDK : $d3d12Info",
        "NVIDIA Streamline : $dlssInfo",
        "AMD FidelityFX    : $fsrInfo",
        "============================================================================"
    )
    $hwSummaryText = Protect-SupportText (($hwSummaryLines -join "`r`n") + "`r`n")
    [System.IO.File]::WriteAllText((Join-Path $stageDir 'hardware-summary.txt'), $hwSummaryText, $utf8NoBom)

    # Copy sanitized config files if present
    $configFiles = @('user-overrides.txt', 'victory-settings.txt')
    $presentConfigs = @()
    foreach ($cf in $configFiles) {
        $src = Join-Path $RootDir $cf
        if (Test-Path -LiteralPath $src) {
            $rawCfg = [System.IO.File]::ReadAllText($src, [System.Text.Encoding]::UTF8)
            $sanCfg = Protect-SupportText $rawCfg
            [System.IO.File]::WriteAllText((Join-Path $stageDir $cf), $sanCfg, $utf8NoBom)
            $presentConfigs += $cf
        }
    }

    # Collect log tails (last 2,000 lines, sanitized) + build crash/WARN summary
    $logSpecs = @(
        @{ Source = 'victory-diag.log';      OutName = 'victory-diag.tail.log';      Head = 30 },
        @{ Source = 'victory-diag.prev.log'; OutName = 'victory-diag.prev.tail.log'; Head = 20 },
        @{ Source = 'victory-console.log';   OutName = 'victory-console.tail.log';   Head = 300 }
    )

    $crashHits = [System.Collections.Generic.List[string]]::new()
    $warnCounts = @{}
    $diagHighlights = [System.Collections.Generic.List[string]]::new()
    $startupHighlights = [System.Collections.Generic.List[string]]::new()
    $collectedLogs = @()

    $crashRegex = '(?i)(panic|panicked|DXGI_ERROR_DEVICE_(?:REMOVED|HUNG|RESET)|0x887a000[567]|E_OUTOFMEMORY|0x8007000e|out of memory|EXCEPTION_|access violation|\bERROR\b|fatal|GetDeviceRemovedReason)'
    $warnRegex  = '(?i)(\bWARN\b|\[warn\]|HEAP_OVERFLOW|NOT_DRAWN)'
    $diagRegex  = '(?i)(SUMMARY\s+\||ISSUE_REPEAT\s+\||FPS_DROP\s+\||HEAP_OVERFLOW|NOT_DRAWN)'
    $initRegex  = '(?i)(host device on|host wave lanes|host shader model|host view heaps hold|heap twin|graphics heap|Streamline|FidelityFX|adapter=|GPUUploadHeap|D3D12|nvapi)'

    foreach ($spec in $logSpecs) {
        $srcLog = Join-Path $RootDir $spec.Source
        $read = Read-LogLinesFast -Path $srcLog -TailCount $TailLines -HeadCount $spec.Head
        if (-not $read.Exists) { continue }

        $outBuilder = [System.Text.StringBuilder]::new()
        $sizeMb = [Math]::Round($read.TotalBytes / 1MB, 2).ToString($inv)
        [void]$outBuilder.AppendLine("# Source: $($spec.Source) (total size: $sizeMb MiB, tail limit: $TailLines lines, paths sanitized)")

        if ($read.Truncated -and $read.HeadLines.Count -gt 0) {
            [void]$outBuilder.AppendLine("# --- [STARTUP HEAD: first $($read.HeadLines.Count) lines] ---")
            foreach ($hl in $read.HeadLines) {
                $san = Protect-SupportText $hl
                [void]$outBuilder.AppendLine($san)
                if ($spec.Source -eq 'victory-console.log' -and $san -match $initRegex -and $startupHighlights.Count -lt 25) {
                    $startupHighlights.Add("[$($spec.Source):HEAD] $san")
                }
            }
            [void]$outBuilder.AppendLine("# --- [RECENT TAIL: last $($read.TailLines.Count) lines] ---")
        }

        foreach ($tl in $read.TailLines) {
            $san = Protect-SupportText $tl
            [void]$outBuilder.AppendLine($san)

            if ($san -match $crashRegex -and $crashHits.Count -lt 60) {
                $crashHits.Add("[$($spec.Source)] $san")
            }
            if ($san -match $warnRegex) {
                # Normalize timestamps / thread IDs so identical warnings group cleanly
                $norm = $san -replace '^\d{4}-\d{2}-\d{2}T[\d:.]+Z\s+', '' -replace '^\[\+\d{2}:\d{2}:\d{2}\]\s*', '' -replace '\[tid:\d+\]', '[tid:*]' -replace '\[\d+s:\d+ms:\d+us\]', '[t]'
                if ($norm.Length -gt 180) { $norm = $norm.Substring(0, 180) + '...' }
                $key = "[$($spec.Source)] $norm"
                if ($warnCounts.ContainsKey($key)) {
                    $warnCounts[$key] = [int]$warnCounts[$key] + 1
                } else {
                    $warnCounts[$key] = 1
                }
            }
            if ($spec.Source -like 'victory-diag*' -and $san -match $diagRegex -and $diagHighlights.Count -lt 40) {
                $diagHighlights.Add("[$($spec.Source)] $san")
            }
            if ($spec.Source -eq 'victory-console.log' -and (-not $read.Truncated) -and $san -match $initRegex -and $startupHighlights.Count -lt 25) {
                $startupHighlights.Add("[$($spec.Source)] $san")
            }
        }

        [System.IO.File]::WriteAllText((Join-Path $stageDir $spec.OutName), $outBuilder.ToString(), $utf8NoBom)
        $collectedLogs += "$($spec.Source) -> $($spec.OutName) ($sizeMb MiB)"
    }

    # Write crash-and-warn-summary.txt
    $digest = [System.Text.StringBuilder]::new()
    [void]$digest.AppendLine("============================================================================")
    [void]$digest.AppendLine(" VIctory-Hydra Crash, ERROR & WARN Digest (Sanitized)")
    [void]$digest.AppendLine("============================================================================")
    [void]$digest.AppendLine("Logs inspected    : $(if ($collectedLogs.Count -gt 0) { $collectedLogs -join '; ' } else { 'No victory-*.log files found in root' })")
    [void]$digest.AppendLine("Configs included  : $(if ($presentConfigs.Count -gt 0) { $presentConfigs -join ', ' } else { 'None (using defaults)' })")
    [void]$digest.AppendLine("Crash/ERROR lines : $($crashHits.Count)")
    [void]$digest.AppendLine("Unique WARN types : $($warnCounts.Count)")
    [void]$digest.AppendLine("")

    [void]$digest.AppendLine("--- [1. Crash / Device Removed / OOM / ERROR Hits] ---")
    if ($crashHits.Count -eq 0) {
        [void]$digest.AppendLine("  None detected in log tails.")
    } else {
        foreach ($ch in $crashHits) { [void]$digest.AppendLine("  $ch") }
    }
    [void]$digest.AppendLine("")

    [void]$digest.AppendLine("--- [2. Top Deduplicated WARN / Overflow / Not-Drawn Events] ---")
    if ($warnCounts.Count -eq 0) {
        [void]$digest.AppendLine("  None detected in log tails.")
    } else {
        $topWarns = $warnCounts.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 25
        foreach ($tw in $topWarns) {
            [void]$digest.AppendLine(("  (x{0}) {1}" -f $tw.Value, $tw.Key))
        }
    }
    [void]$digest.AppendLine("")

    [void]$digest.AppendLine("--- [3. Startup Adapter / Heap Twin / Upscaler Init] ---")
    if ($startupHighlights.Count -eq 0) {
        [void]$digest.AppendLine("  No startup lines captured.")
    } else {
        foreach ($sh in $startupHighlights) { [void]$digest.AppendLine("  $sh") }
    }
    [void]$digest.AppendLine("")

    [void]$digest.AppendLine("--- [4. Diagnostic FPS_DROP / SUMMARY Highlights] ---")
    if ($diagHighlights.Count -eq 0) {
        [void]$digest.AppendLine("  No FPS_DROP or SUMMARY entries in victory-diag tails.")
    } else {
        foreach ($dh in ($diagHighlights | Select-Object -Last 25)) { [void]$digest.AppendLine("  $dh") }
    }

    [System.IO.File]::WriteAllText((Join-Path $stageDir 'crash-and-warn-summary.txt'), $digest.ToString(), $utf8NoBom)

    # Also create a concise github-issue-template.md ready for copy-paste into GitHub Issues
    $activeOverrides = @()
    $uoPath = Join-Path $stageDir 'user-overrides.txt'
    if (Test-Path -LiteralPath $uoPath) {
        $activeOverrides = @(Get-Content -LiteralPath $uoPath -Encoding UTF8 | Where-Object { $_ -match '^\s*[A-Za-z0-9_]+\s*=' })
    }
    $issueMd = @(
        "### Конфигурация ПК (VIctory Support Bundle)",
        "- **GPU:** $($hw.GpuName) ($($hw.VramGb) GB VRAM, драйвер: $drvStr)",
        "- **Resizable BAR:** $($hw.ReBarStatus) ($($hw.ReBarDetail))",
        "- **CPU:** $($hw.CpuName) ($($hw.PhysCores)C / $($hw.LogThreads)T)",
        "- **RAM / Commit:** $($hw.RamExactGiB.ToString($inv)) GiB RAM | Commit Limit: $($hw.CommitLimitGiB.ToString($inv)) GiB ($commitVerdict)",
        "- **OS:** $($hw.OsCaption) $($hw.DisplayVersion) (Build $($hw.BuildNumber).$($hw.UBR), 24H2=$($hw.IsWin11_24H2), HAGS=$($hw.Hags))",
        "- **Накопитель и экран:** $($hw.DriveLetter): $($hw.MediaType) ($($hw.BusType)) | $($hw.MonitorW)x$($hw.MonitorH) @ $($hw.MonitorHz) Hz",
        "- **Логи (ошибки / предупреждения):** Crash/ERROR = $($crashHits.Count), уникальных WARN = $($warnCounts.Count)",
        "- **Активные ``user-overrides.txt``:** $(if ($activeOverrides.Count -gt 0) { "$($activeOverrides.Count) параметров (внутри архива)" } else { 'нет (дефолт)' })",
        "",
        "> Прикрепите архив ``$(Split-Path -Leaf $OutputZip)`` к вашему GitHub Issue (все пути ``%USERPROFILE%`` и имя пользователя автоматически обезличены до ``<USER>``)."
    ) -join "`r`n"
    $issueMd = Protect-SupportText ($issueMd + "`r`n")
    [System.IO.File]::WriteAllText((Join-Path $stageDir 'github-issue-template.md'), $issueMd, $utf8NoBom)

    # Pack into .zip using .NET ZipFile
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    if (Test-Path -LiteralPath $OutputZip) {
        Remove-Item -LiteralPath $OutputZip -Force
    }
    $outParent = Split-Path -Parent $OutputZip
    if ($outParent -and -not (Test-Path -LiteralPath $outParent)) {
        New-Item -ItemType Directory -Force -Path $outParent | Out-Null
    }
    [System.IO.Compression.ZipFile]::CreateFromDirectory($stageDir, $OutputZip, [System.IO.Compression.CompressionLevel]::Optimal, $false)

    if (-not $Quiet) {
        Write-Host "[SupportBundle] Created: $OutputZip"
        Write-Host "  - GPU      : $($hw.GpuName) ($($hw.VramGb) GB, ReBAR: $($hw.ReBarStatus))"
        Write-Host "  - CPU/RAM  : $($hw.PhysCores)C/$($hw.LogThreads)T | $($hw.RamRoundedGb) GB RAM (Commit Limit: $($hw.CommitLimitGiB.ToString($inv)) GiB)"
        Write-Host "  - Logs     : $(if ($collectedLogs.Count -gt 0) { $collectedLogs.Count } else { 0 }) log tail(s), $($crashHits.Count) crash/error hit(s), $($warnCounts.Count) unique warning(s)"
        Write-Host "  - Privacy  : %USERPROFILE% and username sanitized to <USER>"
    }

    if ($OpenExplorer -and (Test-Path -LiteralPath $OutputZip)) {
        Start-Process -FilePath 'explorer.exe' -ArgumentList "/select,`"$OutputZip`""
    }

    if ($PassThru) {
        Write-Output $OutputZip
    }
} finally {
    if (Test-Path -LiteralPath $stageDir) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
