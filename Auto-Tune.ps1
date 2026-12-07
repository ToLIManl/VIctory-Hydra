param(
    [Parameter(Position = 0)]
    [string]$GameDir = "",
    [string]$Vendor = "",
    [string]$Series = "",
    [string]$Model = "",
    [int]$VramGb = 0,
    [int]$RamGb = 0,
    [int]$Threads = 0,
    [int]$Cores = 0,
    [int]$WinBuild = 0,
    [string]$ReBar = "",
    [string]$Storage = "",
    [int]$MonitorWidth = 0,
    [int]$MonitorHeight = 0,
    [switch]$ApplyProfile,
    [string]$OutOverrides = "",
    [switch]$JsonPreview,
    [switch]$CollectDiagReport,
    [string]$DiagReportPath = "",
    [switch]$DryRun
)

$ErrorActionPreference = 'SilentlyContinue'

function Remove-BatchUnsafeChars {
    param([string]$Text)
    if ([string]::IsNullOrEmpty($Text)) { return "" }
    return (($Text -replace '[|&<>^%"]', ' ') -replace '\s+', ' ').Trim()
}

function Expand-UnicodeText {
    param([string]$Escaped)
    return [regex]::Unescape($Escaped)
}

function Get-ModelCanonicalVramGb {
    param([string]$GpuModel)
    if ([string]::IsNullOrWhiteSpace($GpuModel)) { return 0 }
    $m = $GpuModel.Trim()

    # Explicit GB tag in model string (e.g. "RTX 4060 Ti 16GB", "RTX 3060 8GB", "RTX 5060 Ti 16G")
    if ($m -match '\b(4|6|8|10|11|12|16|20|24|32)\s*G(?:i?B)?\b') {
        return [int]$Matches[1]
    }

    $isLaptop = ($m -match 'Laptop|Mobile|Max-Q')

    # NVIDIA Blackwell (RTX 50xx)
    if ($m -match 'RTX\s*5090') { return $(if ($isLaptop) { 24 } else { 32 }) }
    if ($m -match 'RTX\s*5080') { return 16 }
    if ($m -match 'RTX\s*5070\s*Ti') { return $(if ($isLaptop) { 12 } else { 16 }) }
    if ($m -match 'RTX\s*5070') { return $(if ($isLaptop) { 8 } else { 12 }) }
    if ($m -match 'RTX\s*5060\s*Ti') { return 16 }
    if ($m -match 'RTX\s*5060') { return 8 }
    if ($m -match 'RTX\s*5050') { return 8 }

    # NVIDIA Ada Lovelace (RTX 40xx)
    if ($m -match 'RTX\s*4090') { return $(if ($isLaptop) { 16 } else { 24 }) }
    if ($m -match 'RTX\s*4080') { return $(if ($isLaptop) { 12 } else { 16 }) }
    if ($m -match 'RTX\s*4070\s*Ti\s*Super') { return 16 }
    if ($m -match 'RTX\s*4070') { return $(if ($isLaptop) { 8 } else { 12 }) }
    if ($m -match 'RTX\s*4060') { return 8 }
    if ($m -match 'RTX\s*4050') { return 6 }

    # NVIDIA Ampere (RTX 30xx)
    if ($m -match 'RTX\s*3090') { return 24 }
    if ($m -match 'RTX\s*3080\s*Ti') { return $(if ($isLaptop) { 16 } else { 12 }) }
    if ($m -match 'RTX\s*3080') { return 10 }
    if ($m -match 'RTX\s*3070') { return 8 }
    if ($m -match 'RTX\s*3060\s*Ti') { return 8 }
    if ($m -match 'RTX\s*3060') { return $(if ($isLaptop) { 6 } else { 12 }) }
    if ($m -match 'RTX\s*3050') { return $(if ($isLaptop) { 4 } else { 8 }) }

    # NVIDIA Turing (RTX 20xx / GTX 16xx)
    if ($m -match 'RTX\s*2080\s*Ti') { return 11 }
    if ($m -match 'RTX\s*2080|RTX\s*2070|RTX\s*2060\s*Super') { return 8 }
    if ($m -match 'RTX\s*2060') { return 6 }
    if ($m -match 'GTX\s*1660|GTX\s*1650') { return 6 }

    # AMD RDNA 4 (RX 9000)
    if ($m -match 'RX\s*9070') { return 16 }
    if ($m -match 'RX\s*9060\s*XT') { return 16 }
    if ($m -match 'RX\s*9060') { return 8 }

    # AMD RDNA 3 (RX 7000)
    if ($m -match 'RX\s*7900\s*XTX') { return 24 }
    if ($m -match 'RX\s*7900\s*XT') { return 20 }
    if ($m -match 'RX\s*7900\s*GRE|RX\s*7800\s*XT|RX\s*7600\s*XT') { return 16 }
    if ($m -match 'RX\s*7700\s*XT') { return 12 }
    if ($m -match 'RX\s*7600') { return 8 }

    # AMD RDNA 2 (RX 6000)
    if ($m -match 'RX\s*6950|RX\s*6900|RX\s*6800') { return 16 }
    if ($m -match 'RX\s*6750|RX\s*6700\s*XT') { return 12 }
    if ($m -match 'RX\s*6700') { return 10 }
    if ($m -match 'RX\s*6650|RX\s*6600') { return 8 }
    if ($m -match 'RX\s*6500|RX\s*6400') { return 4 }

    # Intel Arc
    if ($m -match 'Arc\s*A770') { return 16 }
    if ($m -match 'Arc\s*B580') { return 12 }
    if ($m -match 'Arc\s*B570') { return 10 }
    if ($m -match 'Arc\s*A750|Arc\s*A580') { return 8 }

    return 0
}

function Get-GpuSkuKey {
    param([string]$Name)
    if ([string]::IsNullOrWhiteSpace($Name)) { return "" }
    if ($Name -match '(RTX\s*\d{4}(?:\s*Ti)?(?:\s*Super)?|GTX\s*\d{4}(?:\s*Ti)?|RX\s*\d{4}(?:\s*XTX|\s*XT|\s*GRE)?|Arc\s*[AB]\d{3})') {
        return ($Matches[1].ToUpperInvariant() -replace '\s+', ' ')
    }
    return ($Name.Trim().ToUpperInvariant() -replace '\s+', ' ')
}

function Initialize-HwProbe {
    if ('VictoryAutoTune.HwProbe' -as [type]) { return $true }
    try {
        Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
namespace VictoryAutoTune {
    public static class HwProbe {
        [DllImport("cfgmgr32.dll", CharSet = CharSet.Unicode)]
        static extern uint CM_Locate_DevNodeW(out uint pdnDevInst, string pDeviceID, uint ulFlags);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Get_First_Log_Conf(out IntPtr plcLogConf, uint dnDevInst, uint ulFlags);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Free_Log_Conf_Handle(IntPtr lcLogConf);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Get_Next_Res_Des(out IntPtr prdResDes, IntPtr rdResDes, uint ForResource, out uint pResourceID, uint ulFlags);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Free_Res_Des_Handle(IntPtr rdResDes);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Get_Res_Des_Data_Size(out uint pulSize, IntPtr rdResDes, uint ulFlags);
        [DllImport("cfgmgr32.dll")]
        static extern uint CM_Get_Res_Des_Data(IntPtr rdResDes, byte[] Buffer, uint BufferLen, uint ulFlags);

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern IntPtr CreateFileW(
            string lpFileName, uint dwDesiredAccess, uint dwShareMode,
            IntPtr lpSecurityAttributes, uint dwCreationDisposition,
            uint dwFlagsAndAttributes, IntPtr hTemplateFile);
        [DllImport("kernel32.dll", SetLastError = true)]
        static extern bool DeviceIoControl(
            IntPtr hDevice, uint dwIoControlCode,
            byte[] lpInBuffer, uint nInBufferSize,
            byte[] lpOutBuffer, uint nOutBufferSize,
            out uint lpBytesReturned, IntPtr lpOverlapped);
        [DllImport("kernel32.dll")]
        static extern bool CloseHandle(IntPtr hObject);

        public static ulong GetMaxBarBytes(string pnpId) {
            uint devInst;
            if (CM_Locate_DevNodeW(out devInst, pnpId, 0) != 0) return 0;
            IntPtr logConf;
            if (CM_Get_First_Log_Conf(out logConf, devInst, 2) != 0) return 0; // ALLOC_LOG_CONF = 2
            ulong maxBytes = 0;
            try {
                uint[] types = new uint[] { 1u, 7u }; // ResType_Mem = 1, ResType_MemLarge = 7
                for (int t = 0; t < types.Length; t++) {
                    IntPtr cur = logConf;
                    bool first = true;
                    while (true) {
                        IntPtr next;
                        uint outType;
                        uint rc = CM_Get_Next_Res_Des(out next, cur, types[t], out outType, 0);
                        if (!first) CM_Free_Res_Des_Handle(cur);
                        first = false;
                        if (rc != 0) break;
                        cur = next;
                        uint sz;
                        if (CM_Get_Res_Des_Data_Size(out sz, cur, 0) == 0 && sz >= 24) {
                            byte[] buf = new byte[sz];
                            if (CM_Get_Res_Des_Data(cur, buf, sz, 0) == 0) {
                                ulong start = BitConverter.ToUInt64(buf, 8);
                                ulong end = BitConverter.ToUInt64(buf, 16);
                                if (end >= start) {
                                    ulong len = end - start + 1;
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

        // Non-admin StorageDeviceSeekPenaltyProperty check matching crates/victory-hle/src/modules/bcpack_cache.rs:770
        // Returns 1 = HDD, 0 = SSD, -1 = Unknown
        public static int VolumeSeekPenalty(char driveLetter) {
            string vol = "\\\\.\\" + char.ToUpperInvariant(driveLetter) + ":";
            IntPtr h = CreateFileW(vol, 0u, 7u, IntPtr.Zero, 3u, 0u, IntPtr.Zero);
            if (h == IntPtr.Zero || h == new IntPtr(-1)) return -1;
            try {
                byte[] q = new byte[12];
                BitConverter.GetBytes(7u).CopyTo(q, 0); // StorageDeviceSeekPenaltyProperty = 7
                byte[] o = new byte[12];
                uint ret;
                if (!DeviceIoControl(h, 0x002D1400u, q, 12u, o, 12u, out ret, IntPtr.Zero) || ret < 12u) {
                    return -1;
                }
                return BitConverter.ToUInt32(o, 8) != 0u ? 1 : 0;
            } finally {
                CloseHandle(h);
            }
        }
    }
}
"@ -ErrorAction SilentlyContinue
    } catch {}
    return [bool]('VictoryAutoTune.HwProbe' -as [type])
}

$hasHwProbe = Initialize-HwProbe

# 1. OS Build, Physical RAM, Windows Commit Limit & Pagefile Status
$osInfo = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
$csInfo = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue

$ramBytes = if ($csInfo -and $csInfo.TotalPhysicalMemory) {
    [uint64]$csInfo.TotalPhysicalMemory
} elseif ($osInfo -and $osInfo.TotalVisibleMemorySize) {
    [uint64]$osInfo.TotalVisibleMemorySize * 1024
} else {
    [uint64]0
}
$detectedRamGb = if ($ramBytes -gt 0) { [int][math]::Round($ramBytes / 1GB) } else { 32 }

$detectedWinBuild = if ($osInfo -and $osInfo.BuildNumber) {
    [int]$osInfo.BuildNumber
} else {
    [int][Environment]::OSVersion.Version.Build
}

$commitLimitMb = if ($osInfo -and $osInfo.TotalVirtualMemorySize) {
    [int][math]::Round($osInfo.TotalVirtualMemorySize / 1024)
} else {
    $detectedRamGb * 1024
}
$commitLimitGb = [math]::Round($commitLimitMb / 1024.0, 1)
$pagefileAllocMb = if ($osInfo -and $osInfo.SizeStoredInPagingFiles) {
    [int][math]::Round($osInfo.SizeStoredInPagingFiles / 1024)
} else {
    [math]::Max(0, $commitLimitMb - ($detectedRamGb * 1024))
}

$pagingFilesReg = @()
try {
    $pfRaw = (Get-ItemProperty -Path 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management' -ErrorAction SilentlyContinue).PagingFiles
    if ($pfRaw) { $pagingFilesReg = @($pfRaw | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }) }
} catch {}
$pagefileDisabled = ($pagingFilesReg.Count -eq 0 -and $pagefileAllocMb -lt 512)

# 2. CPU Logical Threads, Physical Cores & Name
$detectedThreads = [Environment]::ProcessorCount
$procs = @(Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue)
$cpuName = if ($procs.Count -gt 0 -and $procs[0].Name) { $procs[0].Name.Trim() } else { "$detectedThreads-thread CPU" }
$detectedCores = 0
if ($procs.Count -gt 0) {
    foreach ($p in $procs) {
        if ($p.NumberOfCores) { $detectedCores += [int]$p.NumberOfCores }
    }
}
if ($detectedCores -le 0) { $detectedCores = [math]::Max(1, [int][math]::Floor($detectedThreads / 2)) }

# 3. Discrete GPU Name, Vendor, Exact 64-bit VRAM (GiB) & PCIe ReBAR Window
$detectedGpuName = "Unknown GPU"
$detectedVramGb = 12
$detectedVendor = "NVIDIA"
$detectedMatchId = ""
$regPath = 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*'
$gpus = Get-ItemProperty -Path $regPath -ErrorAction SilentlyContinue |
    Where-Object { $_.DriverDesc -and $_.'HardwareInformation.qwMemorySize' } |
    ForEach-Object {
        $raw = $_.'HardwareInformation.qwMemorySize'
        $bytes = if ($raw -is [byte[]]) { [BitConverter]::ToUInt64($raw, 0) } else { [uint64]$raw }
        $gb = [int][math]::Round($bytes / 1GB)
        $desc = [string]$_.DriverDesc
        $matchId = [string]$_.MatchingDeviceId
        $isDiscrete = ($desc -match 'NVIDIA|GeForce|Radeon\s*RX|RTX|GTX|Arc\s*[AB]\d' -and $desc -notmatch 'Virtual|MuMu|Parsec|Basic')
        [PSCustomObject]@{
            Name = $desc
            VramGb = $gb
            Discrete = $isDiscrete
            MatchingDeviceId = $matchId
        }
    } |
    Sort-Object @{ Expression = 'Discrete'; Descending = $true }, @{ Expression = 'VramGb'; Descending = $true }

if ($gpus) {
    $best = $gpus | Select-Object -First 1
    $detectedGpuName = $best.Name.Trim()
    if ($best.VramGb -ge 4) { $detectedVramGb = $best.VramGb }
    $detectedMatchId = $best.MatchingDeviceId
}

if ($detectedMatchId -match 'VEN_1002' -or ($detectedGpuName -match 'AMD|Radeon' -and $detectedGpuName -notmatch 'NVIDIA|GeForce')) {
    $detectedVendor = "AMD"
} elseif ($detectedMatchId -match 'VEN_8086' -or $detectedGpuName -match 'Intel|Arc\s*[AB]\d') {
    $detectedVendor = "INTEL"
} else {
    $detectedVendor = "NVIDIA"
}

# 3b. Primary Monitor Resolution & PCIe PNPDeviceID for ReBAR Probe
$detectedMonW = 1920
$detectedMonH = 1080
$gpuPnpId = ""
try {
    $vcs = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue)
    $vcDisp = $vcs |
        Where-Object { $_.CurrentHorizontalResolution -gt 0 -and $_.CurrentVerticalResolution -gt 0 } |
        Sort-Object CurrentHorizontalResolution -Descending | Select-Object -First 1
    if ($vcDisp) {
        $detectedMonW = [int]$vcDisp.CurrentHorizontalResolution
        $detectedMonH = [int]$vcDisp.CurrentVerticalResolution
    }
    $vcGpu = $vcs | Where-Object { $_.PNPDeviceID -like 'PCI\*' -and $_.Name -eq $detectedGpuName } | Select-Object -First 1
    if (-not $vcGpu) {
        $vcGpu = $vcs | Where-Object { $_.PNPDeviceID -like 'PCI\VEN_10DE*' -or $_.PNPDeviceID -like 'PCI\VEN_1002*' } | Select-Object -First 1
    }
    if ($vcGpu) { $gpuPnpId = [string]$vcGpu.PNPDeviceID }
} catch {}

$pciBarBytes = if ($hasHwProbe -and $gpuPnpId) { [uint64][VictoryAutoTune.HwProbe]::GetMaxBarBytes($gpuPnpId) } else { [uint64]0 }
$pciBarMb = if ($pciBarBytes -gt 0) { [int][math]::Round($pciBarBytes / 1MB) } else { 0 }

# 4. Game Drive Media Type (SSD / HDD - non-admin IOCTL_STORAGE_QUERY_PROPERTY SeekPenalty + CIM fallback)
$driveLetter = if ($GameDir -and $GameDir.Length -ge 1 -and $GameDir[0] -match '[A-Za-z]') {
    $GameDir.Substring(0, 1).ToUpperInvariant()
} else {
    "C"
}
$detectedMediaType = "Unknown"
if ($hasHwProbe) {
    $seek = [VictoryAutoTune.HwProbe]::VolumeSeekPenalty([char]$driveLetter[0])
    if ($seek -eq 1) { $detectedMediaType = "HDD" }
    elseif ($seek -eq 0) { $detectedMediaType = "SSD" }
}
if ($detectedMediaType -eq "Unknown") {
    try {
        $devId = "${driveLetter}:"
        $assoc = Get-CimInstance -ClassName Win32_LogicalDiskToPartition -ErrorAction SilentlyContinue |
            Where-Object { $_.Dependent.DeviceID -eq $devId } | Select-Object -First 1
        if ($assoc -and $assoc.Antecedent.DeviceID -match 'Disk #(\d+)') {
            $diskIdx = [int]$Matches[1]
            $dd = Get-CimInstance -ClassName Win32_DiskDrive -ErrorAction SilentlyContinue |
                Where-Object { [int]$_.Index -eq $diskIdx } | Select-Object -First 1
            if ($dd) {
                if ($dd.PNPDeviceID -match 'VEN_NVME' -or $dd.Model -match 'NVMe|SSD') {
                    $detectedMediaType = "SSD"
                } elseif ($dd.InterfaceType -eq 'IDE') {
                    $detectedMediaType = "HDD"
                }
            }
        }
    } catch {}
}

function Get-NormalizedSeries {
    param([string]$RawSeries, [string]$GpuName)
    if (-not [string]::IsNullOrWhiteSpace($RawSeries)) {
        $s = ($RawSeries.Trim().ToUpperInvariant() -replace '\s+', ' ')
        if ($s -match '^(?:RTX\s*)?(20|30|40|50)(?:XX|00|\s*SERIES)?$') { return "RTX $($Matches[1])" }
        if ($s -match '^(?:GTX\s*)?(10|16)(?:XX|00|\s*SERIES)?$') { return "GTX $($Matches[1])" }
        if ($s -match '^(?:RX\s*)?(6|7|9)(?:000|XXX|\s*SERIES)?$') { return "RX $($Matches[1])000" }
        return $s
    }
    if ($GpuName -match 'RTX\s*(20|30|40|50)\d\d') { return "RTX $($Matches[1])" }
    if ($GpuName -match 'GTX\s*(10|16)\d\d') { return "GTX $($Matches[1])" }
    if ($GpuName -match 'RX\s*(6|7|9)\d\d\d') { return "RX $($Matches[1])000" }
    return "GENERIC"
}

function Get-SeriesDefaultVramGb {
    param([string]$NormalizedSeries)
    switch ($NormalizedSeries) {
        "RTX 20"  { return 8 }
        "RTX 30"  { return 12 }
        "RTX 40"  { return 12 }
        "RTX 50"  { return 16 }
        "GTX 16"  { return 6 }
        "GTX 10"  { return 8 }
        "RX 6000" { return 12 }
        "RX 7000" { return 16 }
        "RX 9000" { return 16 }
        default   { return 0 }
    }
}

# 5. Resolve Effective Hardware Inputs (Merging Optional Setup-1 Wizard / CLI Overrides)
$hasManualGpuOverride = (-not [string]::IsNullOrWhiteSpace($Vendor)) -or (-not [string]::IsNullOrWhiteSpace($Series)) -or (-not [string]::IsNullOrWhiteSpace($Model))
$effModel = if (-not [string]::IsNullOrWhiteSpace($Model)) { $Model.Trim() } else { $detectedGpuName }

$effVendor = if (-not [string]::IsNullOrWhiteSpace($Vendor)) {
    $vUp = $Vendor.Trim().ToUpperInvariant()
    if ($vUp -match 'AMD|RADEON') { "AMD" }
    elseif ($vUp -match 'INTEL|ARC') { "INTEL" }
    else { "NVIDIA" }
} elseif (-not [string]::IsNullOrWhiteSpace($Model)) {
    if ($effModel -match 'AMD|Radeon|RX\s*\d') { "AMD" }
    elseif ($effModel -match 'Intel|Arc\s*[AB]\d') { "INTEL" }
    else { "NVIDIA" }
} elseif (-not [string]::IsNullOrWhiteSpace($Series)) {
    if ($Series -match 'RX|(?:^|\D)(?:6000|7000|9000)(?:\D|$)') { "AMD" }
    elseif ($Series -match 'ARC') { "INTEL" }
    else { "NVIDIA" }
} else {
    $detectedVendor
}

$detectedSeries = Get-NormalizedSeries -RawSeries "" -GpuName $detectedGpuName
$effSeries = Get-NormalizedSeries -RawSeries $Series -GpuName $effModel

$seriesOverriddenWithoutModel = (
    [string]::IsNullOrWhiteSpace($Model) -and
    (-not [string]::IsNullOrWhiteSpace($Series)) -and
    ($effSeries -ne $detectedSeries -or $effVendor -ne $detectedVendor)
)

if ([string]::IsNullOrWhiteSpace($Model) -and $hasManualGpuOverride -and ($effVendor -ne $detectedVendor -or $seriesOverriddenWithoutModel)) {
    if ($effSeries -match '^RTX\s*(20|30|40|50)$') {
        $effModel = "$effVendor RTX $($Matches[1])xx GPU"
    } elseif ($effSeries -match '^GTX\s*(10|16)$') {
        $effModel = "$effVendor GTX $($Matches[1])xx GPU"
    } elseif ($effSeries -match '^RX\s*(6|7|9)000$') {
        $effModel = "$effVendor Radeon RX $($Matches[1])000 GPU"
    } else {
        $effModel = "$effVendor $effSeries GPU"
    }
}

$modelCanonicalVram = Get-ModelCanonicalVramGb -GpuModel $effModel
if ($modelCanonicalVram -le 0 -and $seriesOverriddenWithoutModel) {
    $modelCanonicalVram = Get-SeriesDefaultVramGb -NormalizedSeries $effSeries
}

$explicitModelHasVramTag = (-not [string]::IsNullOrWhiteSpace($Model)) -and ($Model -match '\b(4|6|8|10|11|12|16|20|24|32)\s*G(?:i?B)?\b')
$explicitLaptopMismatch = (-not [string]::IsNullOrWhiteSpace($Model)) -and (($Model -match 'Laptop|Mobile|Max-Q') -ne ($detectedGpuName -match 'Laptop|Mobile|Max-Q'))
$samePhysicalSku = (
    (-not $seriesOverriddenWithoutModel) -and
    (-not $explicitLaptopMismatch) -and
    ((Get-GpuSkuKey $effModel) -eq (Get-GpuSkuKey $detectedGpuName)) -and
    ($effVendor -eq $detectedVendor) -and
    (-not $explicitModelHasVramTag -or $modelCanonicalVram -eq $detectedVramGb)
)

$effVramGb = if ($VramGb -gt 0) {
    $VramGb
} elseif (($explicitModelHasVramTag -or $explicitLaptopMismatch -or (-not $samePhysicalSku)) -and $modelCanonicalVram -gt 0) {
    $modelCanonicalVram
} elseif ($detectedVramGb -ge 4 -and $samePhysicalSku) {
    $detectedVramGb
} elseif ($modelCanonicalVram -gt 0) {
    $modelCanonicalVram
} else {
    $detectedVramGb
}

$effRamGb = if ($RamGb -gt 0) { $RamGb } else { $detectedRamGb }
$effThreads = if ($Threads -gt 0) { $Threads } else { $detectedThreads }
$effCores = if ($Cores -gt 0) { $Cores } elseif ($Threads -gt 0) { [math]::Max(1, [int][math]::Floor($Threads / 2)) } else { $detectedCores }
$effWinBuild = if ($WinBuild -gt 0) { $WinBuild } else { $detectedWinBuild }
$isWin11_24H2 = ($effWinBuild -ge 26100)

$effMonW = if ($MonitorWidth -gt 0) { $MonitorWidth } else { $detectedMonW }
$effMonH = if ($MonitorHeight -gt 0) { $MonitorHeight } else { $detectedMonH }

$effMediaType = if (-not [string]::IsNullOrWhiteSpace($Storage)) {
    if ($Storage.Trim().ToUpperInvariant() -eq 'HDD') { 'HDD' } else { 'SSD' }
} else {
    $detectedMediaType
}
$isHdd = ($effMediaType -eq 'HDD')
$isSsd = ($effMediaType -eq 'SSD')

# ReBAR state: "ON" (expanded BAR1 > 256 MiB or explicit override), "OFF" (<= 256 MiB legacy BAR1), or "Auto"
$reBarState = "Auto"
if (-not [string]::IsNullOrWhiteSpace($ReBar)) {
    $rb = $ReBar.Trim().ToLowerInvariant()
    if ($rb -in @('1', 'true', 'on', 'yes')) { $reBarState = "ON" }
    elseif ($rb -in @('0', 'false', 'off', 'no')) { $reBarState = "OFF" }
} elseif ($samePhysicalSku -and $pciBarMb -gt 0) {
    $reBarState = if ($pciBarMb -gt 256) { "ON" } else { "OFF" }
}
$reBarEnabled = ($reBarState -eq "ON")

# 6. Verification Badge Check (ONLY Desktop RTX 3060 12 GB is hardware-verified!)
$isVerifiedRtx3060_12Gb = (
    $effVendor -eq "NVIDIA" -and
    ($effModel -match 'RTX\s*3060(?!\s*Ti)') -and
    ($effModel -notmatch 'Laptop|Mobile|Max-Q|8\s*G') -and
    ($effVramGb -ge 11 -and $effVramGb -le 13)
)
$statusBadgeRu = if ($isVerifiedRtx3060_12Gb) {
    Expand-UnicodeText '\u041F\u0440\u043E\u0432\u0435\u0440\u0435\u043D\u043E \u043D\u0430 RTX 3060 12 \u0413\u0411'
} else {
    Expand-UnicodeText '\u044D\u043A\u0441\u043F\u0435\u0440\u0438\u043C\u0435\u043D\u0442\u0430\u043B\u044C\u043D\u043E (\u043D\u0435 \u043F\u0440\u043E\u0432\u0435\u0440\u0435\u043D\u043E)'
}
$profileId = if ($isVerifiedRtx3060_12Gb) {
    "rtx3060_12gb_verified"
} else {
    ("{0}_{1}gb_experimental" -f $effVendor.ToLowerInvariant(), $effVramGb)
}

# 7. HARD RULE: Hardware Ray Tracing is ALWAYS OFF by default in EVERY profile!
$hwRt = 0

# 8. RAM Tier & Mandatory Pagefile / Commit Limit Check (v3.0: explicit 6224 MiB on 32GB+ avoids Series S 3977 MiB fallback)
if ($effRamGb -le 18) {
    $ramTier = "16GB"
    $streamPoolMb = 4608
    $hostRamFloorMb = 512
    $commitFloorMb = 1024
    $sweepMs = 10000
} elseif ($effRamGb -le 24) {
    $ramTier = "24GB"
    $streamPoolMb = 4864
    $hostRamFloorMb = 768
    $commitFloorMb = 1536
    $sweepMs = 12000
} elseif ($effRamGb -le 28) {
    $ramTier = "24-28GB"
    $streamPoolMb = 5120
    $hostRamFloorMb = 768
    $commitFloorMb = 1536
    $sweepMs = 12000
} elseif ($effRamGb -le 40) {
    $ramTier = "32GB"
    $streamPoolMb = 6224
    $hostRamFloorMb = 768
    $commitFloorMb = 1536
    $sweepMs = 15000
} else {
    $ramTier = "48GB+"
    $streamPoolMb = 6224
    $hostRamFloorMb = 1024
    $commitFloorMb = 1536
    $sweepMs = 15000
}

$effCommitLimitGb = if ($RamGb -gt 0 -and $RamGb -ne $detectedRamGb) {
    [math]::Round($RamGb + ($pagefileAllocMb / 1024.0), 1)
} else {
    $commitLimitGb
}

$pagefileWarning = ""
if ($effCommitLimitGb -gt 0 -and $effCommitLimitGb -lt 28.0) {
    $pagefileWarning = "CRITICAL: Windows commit limit is ${effCommitLimitGb}GB (game needs ~25-28GB commit). Enable system-managed or 16-24GB SSD pagefile in sysdm.cpl -> Advanced -> Virtual Memory!"
} elseif ($effRamGb -le 16) {
    $pagefileWarning = "16GB RAM: game uses ~25GB commit. Keep system-managed or 16-24GB SSD pagefile active (current commit limit ${effCommitLimitGb}GB); VICTORY_STREAM_POOL_MB=4608 applied."
} elseif ($pagefileDisabled -and $effRamGb -le 32) {
    $pagefileWarning = "Pagefile is disabled on ${effRamGb}GB RAM (commit limit ${effCommitLimitGb}GB). Enable system-managed pagefile in sysdm.cpl to avoid Event 2004 OOM crashes."
}

# 9. GPU VRAM Tier -> Console Profile, VRAM Window Budget, Idle Recycle, Target Reserve & Output Resolution
$seriesX1080 = 0
$nativeSize = ""
$roomTargetsMb = $null
$vramDiscardTex = $null

if ($effVramGb -le 6) {
    $vramTier = "6GB"
    $consoleProfile = "series-s"
    $windowMb = 512
    $windowIdleMs = 10000
    $roomTargetsMb = 1024
    $native1440 = 0
    $vramDiscardTex = 1
} elseif ($effVramGb -le 9) {
    $vramTier = "8GB"
    $consoleProfile = "series-s"
    $windowMb = 1024
    $windowIdleMs = 15000
    $roomTargetsMb = 1536
    $native1440 = 0
    $vramDiscardTex = 1
} elseif ($effVramGb -le 13) {
    $vramTier = "10-12GB"
    $consoleProfile = "series-x"
    if ($effVramGb -le 11) {
        $windowMb = 2560
        $windowIdleMs = 15000
    } else {
        $windowMb = 3200
        $windowIdleMs = 20000
    }
    if ($effMonH -le 1080) {
        if ($effVendor -ne "NVIDIA") {
            $native1440 = 1
            $seriesX1080 = 1
            $nativeSize = "1920x1080"
        } else {
            $native1440 = 0
            $seriesX1080 = 0
        }
    } else {
        $native1440 = 1
    }
    if ($effRamGb -le 24) { $vramDiscardTex = 1 }
} elseif ($effVramGb -le 18) {
    $vramTier = "16GB"
    $consoleProfile = "series-x"
    $windowMb = 3584
    $windowIdleMs = 0
    $native1440 = 1
    if ($effMonH -le 1080) {
        $seriesX1080 = 1
        $nativeSize = "1920x1080"
    }
    if ($effRamGb -le 24) { $vramDiscardTex = 1 }
} else {
    $vramTier = "20-32GB+"
    $consoleProfile = "series-x"
    $windowMb = 5120
    $windowIdleMs = 0
    $native1440 = 1
    if ($effMonH -le 1080) {
        $seriesX1080 = 1
        $nativeSize = "1920x1080"
    }
    if ($effRamGb -le 24) { $vramDiscardTex = 1 }
}

# 10. Upscaler & Frame Generation Selection (NVIDIA RTX 20/30/40/50 vs AMD RX 6000/7000/9000)
$isNvidiaRtx = ($effVendor -eq "NVIDIA" -and ($effModel -match 'RTX' -or $effSeries -match 'RTX\s*(20|30|40|50)|^(20|30|40|50)$'))
$isAdaOrBlackwell = ($isNvidiaRtx -and ($effModel -match 'RTX\s*(40|50)\d\d' -or $effSeries -match '40|50'))

$fgRoomReserve = $null
$amdSafe = $null
$dlssWindowHold = $null
$nanScrub = $null
$leaveOut = ""
$minGpuWarning = ""

if ($isNvidiaRtx) {
    $dlssOn = 1
    $dlssMode = if ($effVramGb -le 13) {
        "performance"
    } elseif ($effMonH -ge 2160) {
        "balanced"
    } else {
        "quality"
    }
    $upscalerLabel = "DLSS $dlssMode"

    # v3.0 default: crisp native 25+ FPS (FG OFF by default; enable in F1 or Setup Wizard -> auto ASYNC_SUBMIT=1)
    $dlssFg = 0
    $fsrFg = 0
    if ($effVramGb -le 6) {
        $fgRoomReserve = 0
        $fgLabel = "Native (6GB VRAM)"
    } elseif ($isAdaOrBlackwell) {
        $fgLabel = "Native (DLSS FG in F1)"
    } else {
        $fgLabel = "Native (FSR 3 FG in F1)"
    }
} elseif ($effVendor -eq "AMD") {
    $amdSafe = 1
    $dlssOn = 0
    $dlssMode = "quality"
    $dlssFg = 0
    $fsrFg = 0
    $fgRoomReserve = 0
    $dlssWindowHold = 0
    $nanScrub = 0
    # Non-empty "none" keeps VICTORY_LEAVE_OUT defined in cmd.exe (so Play-VIctory.cmd:271 does not re-add 02384a60fda6f2d0)
    # while pipeline/make.rs:241 filters for 16-hex-char hashes -> empty skip list on native Wave64 RDNA!
    $leaveOut = "none"
    $upscalerLabel = if ($consoleProfile -eq "series-s") { "Title FSR (Series S)" } else { "Temporal (Series X)" }
    $fgLabel = "FG Off (AMD safe)"
    if ($effModel -match 'RX\s*5\d\d\d|RX\s*[45]\d\d\b|Vega') {
        $minGpuWarning = "UNSUPPORTED AMD ARCHITECTURE: $effModel lacks D3D12 Mesh Shaders Tier 1 (minimum AMD GPU is Radeon RX 6600 / RDNA2+)."
    }
} else {
    $dlssOn = 0
    $dlssMode = "quality"
    $dlssFg = 0
    $fsrFg = 0
    $fgRoomReserve = 0
    $dlssWindowHold = 0
    $upscalerLabel = "Native Temporal/FSR"
    $fgLabel = "FG Off"
    if ($effVendor -eq "NVIDIA" -and $effModel -match 'GTX\s*10\d\d') {
        $minGpuWarning = "UNSUPPORTED GPU ARCHITECTURE: $effModel (Pascal) lacks D3D12 Mesh Shaders Tier 1 (minimum NVIDIA GPU is RTX 2060 / GTX 16xx Turing+)."
    }
}

# 11. Four-Tier Heap-Twin Ladder: GPU_UPLOAD (Win11 24H2+ ReBAR) -> NVAPI (NVIDIA+ReBAR) -> L0 (SysMem WC) -> off
$wantApply = ($ApplyProfile.IsPresent -or ($env:VICTORY_APPLY_PROFILE -eq '1') -or (-not [string]::IsNullOrWhiteSpace($OutOverrides)))
$w0DisabledFromEnv = ((-not $wantApply) -and ($null -ne $env:VICTORY_W0_PACK) -and ($env:VICTORY_W0_PACK.Trim() -eq '0'))

if ($w0DisabledFromEnv) {
    $w0Pack = 0
    $heapTwin = 0
    $heapTwinNvapi = 0
    $heapTwinL0 = 0
    $heapTwinTier = ""
    $cbvAlign = 0
    $landBatch = 0
    $rageHook = 0
    $rageBvhSkip = 0
    $rageBvhJobSkip = 0
    $twinLadderLabel = "Off (W0_PACK=0)"
} else {
    $w0Pack = 1
    $cbvAlign = 1
    $landBatch = 1
    $rageHook = 1
    $rageBvhSkip = 1
    $rageBvhJobSkip = 1
    $heapTwinTier = ""

    if ($effRamGb -lt 12 -or $effVramGb -lt 4) {
        $heapTwin = 0
        $heapTwinNvapi = 0
        $heapTwinL0 = 0
        $cbvAlign = 0
        $heapTwinTier = "off"
        $twinLadderLabel = "Off"
    } elseif ($isVerifiedRtx3060_12Gb) {
        # Exact verified cand_a_nvapi baseline (Auto4Tier picks GPU_UPLOAD on 24H2+ReBAR, NVAPI on 23H2+ReBAR, L0 if ReBAR off)
        $heapTwin = 1
        $heapTwinNvapi = 1
        $heapTwinL0 = 1
        $twinLadderLabel = if ($isWin11_24H2 -and $reBarState -ne "OFF") { "GPU_UPLOAD/NVAPI" } elseif ($reBarState -eq "OFF") { "NVAPI/L0" } else { "NVAPI" }
    } elseif ($effVendor -eq "AMD") {
        # Setup-3 AMD contract: TIER=auto + NVAPI=0 -> probes Tier 1 GPU_UPLOAD (Win11 24H2 + SAM), else Tier 3 L0 WC
        $heapTwin = 1
        $heapTwinTier = "auto"
        $heapTwinNvapi = 0
        $heapTwinL0 = 1
        $twinLadderLabel = if ($isWin11_24H2 -and $reBarState -ne "OFF") { "GPU_UPLOAD (AMD SAM)" } else { "Auto/L0 (AMD)" }
    } elseif ($isWin11_24H2 -and $reBarState -ne "OFF") {
        $heapTwin = 1
        $heapTwinTier = "auto"
        $heapTwinNvapi = 1
        $heapTwinL0 = 1
        $twinLadderLabel = "GPU_UPLOAD"
    } elseif ($effVendor -eq "NVIDIA" -and $reBarState -ne "OFF") {
        $heapTwin = 1
        $heapTwinNvapi = 1
        $heapTwinL0 = 1
        $twinLadderLabel = "NVAPI"
    } else {
        $heapTwin = 1
        $heapTwinTier = "l0"
        $heapTwinNvapi = 0
        $heapTwinL0 = 1
        $twinLadderLabel = "L0"
    }
}

# 12. WD2b Anti-Stutter & Small-Buffer Packing
$sweepOffThread = 1
$packSmall = 1

# 13. CPU Core/Thread Tier -> v3.0 LS_SUBRENDER, THIN=0, LAND_THREADS, PIPELINE_WORKERS, DSTORAGE_WORKERS
if ($effThreads -le 8) {
    $cpuTier = "4C/8T"
    $subrenderThreads = 5
    $thinThreads = 3
    $landThreads = 2
    $pipeWorkers = 2
    $dsWorkers = 2
} elseif ($effThreads -le 14) {
    $cpuTier = "6C/12T"
    $subrenderThreads = 8
    $thinThreads = 5
    $landThreads = 4
    $pipeWorkers = 4
    $dsWorkers = 4
} elseif ($effThreads -le 20) {
    $cpuTier = "8C/16T"
    $subrenderThreads = 8
    $thinThreads = 8
    $landThreads = 4
    $pipeWorkers = 6
    $dsWorkers = 6
} else {
    $cpuTier = "12C/24T+"
    $subrenderThreads = 8
    $thinThreads = 12
    $landThreads = 8
    $pipeWorkers = 8
    $dsWorkers = 6
}

if ($effRamGb -le 16 -and $pipeWorkers -gt 3) {
    $pipeWorkers = 3
} elseif ($effRamGb -le 24 -and $pipeWorkers -gt 6) {
    $pipeWorkers = 6
}

# 14. Storage Tier -> SSD BCPack Cache Size & HDD Priority Mode
if ($isSsd) {
    $cacheMb = 12288
    $hddSerialize = 0
    $dsPrioHdd = "off"
    $driveLabel = "${driveLetter}: SSD"
} elseif ($isHdd) {
    $cacheMb = 20480
    $hddSerialize = 1
    $dsPrioHdd = "soft"
    if ($dsWorkers -gt 4) { $dsWorkers = 4 }
    $driveLabel = "${driveLetter}: HDD (20GB SSD cache)"
} else {
    $cacheMb = 20480
    $hddSerialize = $null
    $dsPrioHdd = "soft"
    $driveLabel = "${driveLetter}: Auto"
}

$poolLabel = if ($streamPoolMb -eq 0) { "Stock 6236MB" } else { "${streamPoolMb}MB" }
$resLabel = if ($nativeSize -ne "") {
    "SeriesX $nativeSize"
} elseif ($native1440 -eq 1) {
    "SeriesX 1440p"
} elseif ($consoleProfile -eq "series-s") {
    "SeriesS 1080p"
} else {
    "SeriesX Balanced"
}

$safeGpu = Remove-BatchUnsafeChars $effModel
$gpuWithVram = if ($safeGpu -match '\b\d+\s*G(?:i?B)?$') { $safeGpu } else { "$safeGpu ${effVramGb}GB" }
$reBarShort = if ($reBarState -eq "ON") {
    if ($pciBarMb -ge 1024 -and $samePhysicalSku) { "ReBAR $([int][math]::Round($pciBarMb / 1024))GB" } else { "ReBAR ON" }
} elseif ($reBarState -eq "OFF") {
    "ReBAR OFF"
} else {
    "ReBAR Auto"
}
$statusShortEn = if ($isVerifiedRtx3060_12Gb) { "[Verified RTX 3060 12GB]" } else { "[Experimental]" }
$pfShortTag = if ($pagefileWarning -ne "") { ", PagefileWarn=Enable 16-24GB SSD PF" } else { "" }
$summary = Remove-BatchUnsafeChars "$statusShortEn $gpuWithVram ($reBarShort, WinBuild $effWinBuild) / ${effThreads}T CPU / ${effRamGb}GB RAM / ${effMonW}x${effMonH} / $driveLabel -- $resLabel, Twin=$twinLadderLabel, VRAMWin=${windowMb}MB, Pool=$poolLabel, Thin=$thinThreads, Workers=$pipeWorkers, Land=$landThreads, $upscalerLabel, $fgLabel, HW_RT=0$pfShortTag"
$safePagefileWarn = Remove-BatchUnsafeChars $pagefileWarning
$safeMinGpuWarn = Remove-BatchUnsafeChars $minGpuWarning
$profileStatusCode = if ($isVerifiedRtx3060_12Gb) { "verified_rtx3060_12gb" } else { "experimental" }

# Build ordered key-value map of real runtime switches (no prose diagnostic keys in env var list!)
$flags = [ordered]@{}
$flags["VICTORY_HW_RT"] = "$hwRt"
if ($null -ne $amdSafe) {
    $flags["VICTORY_AMD_SAFE"] = "$amdSafe"
}
if ($consoleProfile -ne "series-x" -or $hasManualGpuOverride -or $ApplyProfile -or (-not [string]::IsNullOrWhiteSpace($OutOverrides))) {
    $flags["VICTORY_CONSOLE"] = $consoleProfile
} elseif ($effVramGb -le 9) {
    $flags["VICTORY_CONSOLE"] = "series-s"
}
$flags["VICTORY_STREAM_POOL_MB"] = "$streamPoolMb"
$flags["VICTORY_LS_HOST_RAM_FLOOR_MB"] = "$hostRamFloorMb"
$flags["VICTORY_LS_SUBRENDER"] = "$subrenderThreads"
$flags["VICTORY_THIN"] = "0"
$flags["VICTORY_COMMIT_FLOOR_MB"] = "$commitFloorMb"
$flags["VICTORY_SWEEP_EVERY_MS"] = "$sweepMs"
$flags["VICTORY_CARD_WINDOWS_MB"] = "$windowMb"
$flags["VICTORY_CARD_WINDOWS_IDLE_MS"] = "$windowIdleMs"
if ($null -ne $roomTargetsMb) {
    $flags["VICTORY_CARD_ROOM_FOR_TARGETS_MB"] = "$roomTargetsMb"
}
if ($null -ne $vramDiscardTex) {
    $flags["VICTORY_VRAM_DISCARD_TEXTURES"] = "$vramDiscardTex"
}
$flags["VICTORY_NATIVE_1440P"] = "$native1440"
$flags["VICTORY_SERIES_X_1080P"] = "$seriesX1080"
if ($nativeSize -ne "") {
    $flags["VICTORY_NATIVE_SIZE"] = $nativeSize
}
# v3.0 core (larp v1.2 S0-S16) replaces legacy W0_PACK / HEAP_TWIN; keep W0_PACK=0.
# Note: VICTORY_SKIP_BVH / VICTORY_RAGE_SR_FALLBACK / VICTORY_RAYMISS_KEEP are intentionally
# owned by the launcher (.cmd) rather than Auto-Tune stdout so launcher profiles (e.g. SKIP_BVH=3,
# -reflA, -reflB) are never silently clobbered before line 277.
$flags["VICTORY_W0_PACK"] = "0"
$flags["VICTORY_LAND_BATCH"] = "1"
$flags["VICTORY_RAGE_HOOK"] = "1"
$flags["VICTORY_RAGE_BVH_SKIP"] = "1"
$flags["VICTORY_RAGE_BVH_JOB_SKIP"] = "1"
$flags["VICTORY_QUAD_BASE_FALLBACK"] = "0"
$flags["VICTORY_LS_TILED_SHADOW_PAIRS"] = "1"
$flags["VICTORY_SWEEP_OFF_THREAD"] = "$sweepOffThread"
$flags["VICTORY_PACK_SMALL"] = "$packSmall"
$flags["VICTORY_DLSS"] = "$dlssOn"
$flags["VICTORY_DLSS_MODE"] = $dlssMode
$flags["VICTORY_FRAMEGEN"] = "$dlssFg"
$flags["VICTORY_FSR_FRAMEGEN"] = "$fsrFg"
if ($null -ne $fgRoomReserve) {
    $flags["VICTORY_FRAMEGEN_ROOM_RESERVE"] = "$fgRoomReserve"
}
if ($null -ne $dlssWindowHold) {
    $flags["VICTORY_DLSS_WINDOW_HOLD"] = "$dlssWindowHold"
}
if ($null -ne $nanScrub) {
    $flags["VICTORY_NAN_SCRUB"] = "$nanScrub"
}
if ($leaveOut -ne "") {
    $flags["VICTORY_LEAVE_OUT"] = $leaveOut
}
$flags["VICTORY_THIN_THREADS"] = "$thinThreads"
$flags["VICTORY_PIPELINE_WORKERS"] = "$pipeWorkers"
$flags["VICTORY_DSTORAGE_WORKERS"] = "$dsWorkers"
$flags["VICTORY_DSTORAGE_PRIO_HDD"] = "$dsPrioHdd"
$flags["VICTORY_LAND_THREADS"] = "$landThreads"
$flags["VICTORY_BCPACK_CACHE_MB"] = "$cacheMb"
if ($null -ne $hddSerialize) {
    $flags["VICTORY_DSTORAGE_HDD_SERIALIZE"] = "$hddSerialize"
}

# 15. Optional Profile Application to user-overrides.txt (NEVER writes in -DryRun; ONLY writes on explicit -ApplyProfile / VICTORY_APPLY_PROFILE=1 / -OutOverrides)
$targetOverrides = if (-not [string]::IsNullOrWhiteSpace($OutOverrides)) {
    $OutOverrides
} else {
    Join-Path $PSScriptRoot "user-overrides.txt"
}
$appliedOverrides = $false
$backupOverridesPath = ""

if ($wantApply -and -not $DryRun.IsPresent) {
    $stamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $headerBadge = if ($isVerifiedRtx3060_12Gb) {
        Expand-UnicodeText '[\u041F\u0440\u043E\u0432\u0435\u0440\u0435\u043D\u043E] \u041F\u0440\u043E\u0432\u0435\u0440\u0435\u043D\u043E \u043D\u0430 RTX 3060 12 \u0413\u0411 (\u044D\u0442\u0430\u043B\u043E\u043D cand_a_nvapi + SWEEP_OFF_THREAD=1 + PACK_SMALL=1)'
    } else {
        Expand-UnicodeText '[\u042D\u043A\u0441\u043F\u0435\u0440\u0438\u043C\u0435\u043D\u0442\u0430\u043B\u044C\u043D\u043E] \u044D\u043A\u0441\u043F\u0435\u0440\u0438\u043C\u0435\u043D\u0442\u0430\u043B\u044C\u043D\u043E (\u043D\u0435 \u043F\u0440\u043E\u0432\u0435\u0440\u0435\u043D\u043E \u043D\u0430 \u0434\u0430\u043D\u043D\u043E\u043C GPU \u2014 \u0430\u0432\u0442\u043E\u043F\u0440\u043E\u0444\u0438\u043B\u044C \u043F\u043E \u0443\u0440\u043E\u0432\u043D\u044F\u043C VRAM/RAM/CPU)'
    }

    $overrideLines = New-Object System.Collections.Generic.List[string]
    $overrideLines.Add("# ============================================================================")
    $overrideLines.Add("# VIctory-Hydra - Hardware Profile Overrides (user-overrides.txt)")
    $overrideLines.Add("# Generated : $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') by Auto-Tune.ps1")
    $overrideLines.Add("# Status    : $headerBadge")
    $overrideLines.Add("# Hardware  : $gpuWithVram ($reBarShort) | $cpuName (${effCores}C/${effThreads}T)")
    $overrideLines.Add("# Memory/OS : ${effRamGb} GB RAM (Commit limit ${effCommitLimitGb} GB) | Windows Build $effWinBuild | $driveLabel")
    if ($minGpuWarning -ne "") {
        $overrideLines.Add("# ----------------------------------------------------------------------------")
        $overrideLines.Add("# [!] GPU WARNING: $minGpuWarning")
    }
    if ($pagefileWarning -ne "") {
        $overrideLines.Add("# ----------------------------------------------------------------------------")
        $overrideLines.Add((Expand-UnicodeText '# [!] \u0412\u041D\u0418\u041C\u0410\u041D\u0418\u0415 (\u0424\u0410\u0419\u041B \u041F\u041E\u0414\u041A\u0410\u0427\u041A\u0418) / PAGEFILE WARNING:'))
        $overrideLines.Add("#     $pagefileWarning")
        $overrideLines.Add((Expand-UnicodeText '#     \u0418\u0433\u0440\u0435 \u0442\u0440\u0435\u0431\u0443\u0435\u0442\u0441\u044F ~25 \u0413\u0411 Windows Commit! \u0412\u043A\u043B\u044E\u0447\u0438\u0442\u0435 \u0444\u0430\u0439\u043B \u043F\u043E\u0434\u043A\u0430\u0447\u043A\u0438 \u043F\u043E \u0432\u044B\u0431\u043E\u0440\u0443'))
        $overrideLines.Add((Expand-UnicodeText '#     \u0441\u0438\u0441\u0442\u0435\u043C\u044B (\u0438\u043B\u0438 >= 16-24 \u0413\u0411 \u043D\u0430 SSD) \u0432 sysdm.cpl -> \u0414\u043E\u043F\u043E\u043B\u043D\u0438\u0442\u0435\u043B\u044C\u043D\u043E -> \u0412\u0438\u0440\u0442\u0443\u0430\u043B\u044C\u043D\u0430\u044F \u043F\u0430\u043C\u044F\u0442\u044C.'))
    }
    $overrideLines.Add("# ----------------------------------------------------------------------------")
    $overrideLines.Add((Expand-UnicodeText '# \u041B\u044E\u0431\u043E\u0439 \u043F\u0430\u0440\u0430\u043C\u0435\u0442\u0440 \u043C\u043E\u0436\u043D\u043E \u0438\u0437\u043C\u0435\u043D\u0438\u0442\u044C \u0438\u043B\u0438 \u0437\u0430\u043A\u043E\u043C\u043C\u0435\u043D\u0442\u0438\u0440\u043E\u0432\u0430\u0442\u044C \u0441\u0438\u043C\u0432\u043E\u043B\u043E\u043C ''#''.'))
    $overrideLines.Add((Expand-UnicodeText '# \u0427\u0442\u043E\u0431\u044B \u0432\u0435\u0440\u043D\u0443\u0442\u044C\u0441\u044F \u043A \u043F\u043E\u043B\u043D\u043E\u0441\u0442\u044C\u044E \u0430\u0432\u0442\u043E\u043C\u0430\u0442\u0438\u0447\u0435\u0441\u043A\u043E\u043C\u0443 \u0432\u044B\u0431\u043E\u0440\u0443 \u043F\u0440\u0438 \u043A\u0430\u0436\u0434\u043E\u043C \u0441\u0442\u0430\u0440\u0442\u0435,'))
    $overrideLines.Add((Expand-UnicodeText '# \u0437\u0430\u043A\u043E\u043C\u043C\u0435\u043D\u0442\u0438\u0440\u0443\u0439\u0442\u0435 \u0441\u0442\u0440\u043E\u043A\u0438 \u043D\u0438\u0436\u0435 \u0438\u043B\u0438 \u0432\u043E\u0441\u0441\u0442\u0430\u043D\u043E\u0432\u0438\u0442\u0435 \u0440\u0435\u0437\u0435\u0440\u0432\u043D\u0443\u044E \u043A\u043E\u043F\u0438\u044E .bak.'))
    $overrideLines.Add("# ============================================================================")
    $overrideLines.Add("")
    $overrideLines.Add((Expand-UnicodeText '# --- 0. \u0417\u0430\u0444\u0438\u043A\u0441\u0438\u0440\u043E\u0432\u0430\u043D\u043D\u044B\u0439 \u043F\u0440\u043E\u0444\u0438\u043B\u044C (\u043D\u0435 \u043F\u0435\u0440\u0435\u0437\u0430\u043F\u0443\u0441\u043A\u0430\u0442\u044C Auto-Tune \u043F\u043E\u0432\u0435\u0440\u0445 \u044D\u0442\u043E\u0433\u043E \u0444\u0430\u0439\u043B\u0430) ---'))
    $overrideLines.Add("VICTORY_AUTO_TUNE=0")
    $overrideLines.Add("")
    $overrideLines.Add((Expand-UnicodeText '# --- 1. \u0410\u043F\u043F\u0430\u0440\u0430\u0442\u043D\u0430\u044F \u0442\u0440\u0430\u0441\u0441\u0438\u0440\u043E\u0432\u043A\u0430 \u043B\u0443\u0447\u0435\u0439 \u0412\u0421\u0415\u0413\u0414\u0410 \u0412\u042B\u041A\u041B \u043F\u043E \u0443\u043C\u043E\u043B\u0447\u0430\u043D\u0438\u044E (F1 \u043C\u0435\u043D\u044E \u043C\u043E\u0436\u0435\u0442 \u0432\u043A\u043B\u044E\u0447\u0438\u0442\u044C \u043E\u0442\u0434\u0435\u043B\u044C\u043D\u043E) ---'))
    $overrideLines.Add("VICTORY_HW_RT=0")
    $overrideLines.Add("")
    $overrideLines.Add("$(Expand-UnicodeText '# --- 2. \u041F\u0440\u043E\u0444\u0438\u043B\u044C \u043A\u043E\u043D\u0441\u043E\u043B\u0438 \u0438 \u0440\u0430\u0437\u0440\u0435\u0448\u0435\u043D\u0438\u0435 \u0432\u044B\u0432\u043E\u0434\u0430') ($resLabel) ---")
    $overrideLines.Add("VICTORY_CONSOLE=$consoleProfile")
    $overrideLines.Add("VICTORY_NATIVE_1440P=$native1440")
    $overrideLines.Add("VICTORY_SERIES_X_1080P=$seriesX1080")
    if ($nativeSize -ne "") {
        $overrideLines.Add("VICTORY_NATIVE_SIZE=$nativeSize")
    } else {
        $overrideLines.Add("# VICTORY_NATIVE_SIZE=1920x1080")
    }
    $overrideLines.Add("")
    $overrideLines.Add("$(Expand-UnicodeText '# --- 3. \u0411\u044E\u0434\u0436\u0435\u0442 VRAM \u043E\u043A\u043E\u043D \u0438 \u0440\u0435\u0437\u0435\u0440\u0432\u043E\u0432') ($vramTier VRAM) ---")
    $overrideLines.Add("VICTORY_CARD_WINDOWS_MB=$windowMb")
    $overrideLines.Add("VICTORY_CARD_WINDOWS_IDLE_MS=$windowIdleMs")
    if ($null -ne $roomTargetsMb) {
        $overrideLines.Add("VICTORY_CARD_ROOM_FOR_TARGETS_MB=$roomTargetsMb")
    } else {
        $overrideLines.Add("# VICTORY_CARD_ROOM_FOR_TARGETS_MB=1536")
    }
    if ($null -ne $vramDiscardTex) {
        $overrideLines.Add("VICTORY_VRAM_DISCARD_TEXTURES=$vramDiscardTex")
    } else {
        $overrideLines.Add("# VICTORY_VRAM_DISCARD_TEXTURES=0")
    }
    $overrideLines.Add("")
    $overrideLines.Add("$(Expand-UnicodeText '# --- 4. \u041F\u0443\u043B \u0441\u0442\u0440\u0438\u043C\u0438\u043D\u0433\u0430 RAGE 9 \u0438 \u0437\u0430\u0449\u0438\u0442\u0430 \u041E\u0417\u0423/\u043F\u043E\u0434\u043A\u0430\u0447\u043A\u0438') ($ramTier RAM) ---")
    $overrideLines.Add("VICTORY_STREAM_POOL_MB=$streamPoolMb")
    $overrideLines.Add("VICTORY_LS_HOST_RAM_FLOOR_MB=$hostRamFloorMb")
    $overrideLines.Add("VICTORY_COMMIT_FLOOR_MB=$commitFloorMb")
    $overrideLines.Add("VICTORY_SWEEP_EVERY_MS=$sweepMs")
    $overrideLines.Add("")
    $overrideLines.Add("# --- 5. v3.0 Core (larp v1.2 S0-S16) & Non-RT Reflection/Shadow Defaults ---")
    $overrideLines.Add("VICTORY_W0_PACK=0")
    $overrideLines.Add("VICTORY_THIN=0")
    $overrideLines.Add("VICTORY_LS_SUBRENDER=$subrenderThreads")
    $overrideLines.Add("VICTORY_LAND_BATCH=1")
    $overrideLines.Add("VICTORY_RAGE_HOOK=1")
    $overrideLines.Add("VICTORY_RAGE_BVH_SKIP=1")
    $overrideLines.Add("VICTORY_RAGE_BVH_JOB_SKIP=1")
    $overrideLines.Add("VICTORY_SKIP_BVH=3")
    $overrideLines.Add("VICTORY_RAGE_SR_FALLBACK=1")
    $overrideLines.Add("VICTORY_RAYMISS_KEEP=0")
    $overrideLines.Add("VICTORY_KEEP_ALPHA_RAYMISS=1")
    $overrideLines.Add("VICTORY_QUAD_BASE_FALLBACK=0")
    $overrideLines.Add("VICTORY_LS_TILED_SHADOW_PAIRS=1")
    $overrideLines.Add("VICTORY_SWEEP_OFF_THREAD=$sweepOffThread")
    $overrideLines.Add("VICTORY_PACK_SMALL=$packSmall")
    $overrideLines.Add("")
    $overrideLines.Add("$(Expand-UnicodeText '# --- 6. \u0410\u043F\u0441\u043A\u0435\u0439\u043B\u0435\u0440 \u0438 \u0433\u0435\u043D\u0435\u0440\u0430\u0446\u0438\u044F \u043A\u0430\u0434\u0440\u043E\u0432') ($upscalerLabel / $fgLabel) ---")
    $overrideLines.Add("VICTORY_DLSS=$dlssOn")
    $overrideLines.Add("VICTORY_DLSS_MODE=$dlssMode")
    $overrideLines.Add("VICTORY_FRAMEGEN=$dlssFg")
    $overrideLines.Add("VICTORY_FSR_FRAMEGEN=$fsrFg")
    if ($null -ne $fgRoomReserve) {
        $overrideLines.Add("VICTORY_FRAMEGEN_ROOM_RESERVE=$fgRoomReserve")
    } else {
        $overrideLines.Add("# VICTORY_FRAMEGEN_ROOM_RESERVE=1")
    }
    if ($effVendor -eq "AMD") {
        $overrideLines.Add("VICTORY_AMD_SAFE=1")
        $overrideLines.Add("VICTORY_DLSS_WINDOW_HOLD=0")
        $overrideLines.Add("VICTORY_NAN_SCRUB=0")
        $overrideLines.Add("# ""none"" keeps VICTORY_LEAVE_OUT defined in cmd.exe so native Wave64 runs CS_DefragHeap_ComputeRelocations:")
        $overrideLines.Add("VICTORY_LEAVE_OUT=none")
    }
    $overrideLines.Add("")
    $overrideLines.Add("$(Expand-UnicodeText '# --- 7. \u041F\u043E\u0442\u043E\u043A\u0438 \u043F\u0440\u043E\u0446\u0435\u0441\u0441\u043E\u0440\u0430') ($cpuTier) $(Expand-UnicodeText '\u0438 DirectStorage') ($driveLabel) ---")
    $overrideLines.Add("VICTORY_THIN_THREADS=$thinThreads")
    $overrideLines.Add("VICTORY_LAND_THREADS=$landThreads")
    $overrideLines.Add("VICTORY_PIPELINE_WORKERS=$pipeWorkers")
    $overrideLines.Add("VICTORY_DSTORAGE_WORKERS=$dsWorkers")
    $overrideLines.Add("VICTORY_DSTORAGE_PRIO_HDD=$dsPrioHdd")
    $overrideLines.Add("VICTORY_BCPACK_CACHE_MB=$cacheMb")
    if ($null -ne $hddSerialize) {
        $overrideLines.Add("VICTORY_DSTORAGE_HDD_SERIALIZE=$hddSerialize")
    } else {
        $overrideLines.Add("# VICTORY_DSTORAGE_HDD_SERIALIZE=auto")
    }

    try {
        $parentDir = Split-Path -Parent $targetOverrides
        if ($parentDir -and -not (Test-Path -LiteralPath $parentDir)) {
            New-Item -ItemType Directory -Path $parentDir -Force | Out-Null
        }
        if (Test-Path -LiteralPath $targetOverrides) {
            $backupOverridesPath = "${targetOverrides}.bak-${stamp}"
            Copy-Item -LiteralPath $targetOverrides -Destination $backupOverridesPath -Force
        }
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllLines($targetOverrides, $overrideLines.ToArray(), $utf8NoBom)
        $appliedOverrides = $true
    } catch {}
}

# 16. Optional GitHub Issue Hardware & Logs Report Collector (NEVER writes in -DryRun)
$diagReportWritten = ""
if ($CollectDiagReport.IsPresent -and -not $DryRun.IsPresent) {
    $reportStamp = Get-Date -Format "yyyyMMdd-HHmmss"
    $outReport = if (-not [string]::IsNullOrWhiteSpace($DiagReportPath)) {
        $DiagReportPath
    } else {
        Join-Path $PSScriptRoot "victory-issue-report-${reportStamp}.md"
    }
    $rep = New-Object System.Collections.Generic.List[string]
    $rep.Add("# VIctory Hardware & Log Diagnostic Report")
    $rep.Add("")
    $rep.Add("- **Generated:** $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')")
    $rep.Add("- **Profile Status:** $statusBadgeRu (`$profileId`)")
    $rep.Add("- **GPU:** $detectedGpuName (${detectedVramGb} GB VRAM, Vendor=$detectedVendor, PCI BAR=${pciBarMb} MiB, ReBAR=$reBarState)")
    $rep.Add("- **CPU:** $cpuName (${detectedCores}C/${detectedThreads}T)")
    $rep.Add("- **RAM / Commit:** ${detectedRamGb} GB RAM | Commit Limit: ${commitLimitGb} GB | Pagefile: ${pagefileAllocMb} MB")
    $rep.Add("- **OS / Display / Storage:** Windows Build $detectedWinBuild (24H2=$($detectedWinBuild -ge 26100)) | ${detectedMonW}x${detectedMonH} | Drive ${driveLetter}: ($detectedMediaType)")
    if ($minGpuWarning -ne "") {
        $rep.Add("- **GPU Warning:** $minGpuWarning")
    }
    if ($pagefileWarning -ne "") {
        $rep.Add("- **Pagefile Warning:** $pagefileWarning")
    }
    $rep.Add("")
    $rep.Add("## Computed Auto-Tune Profile")
    $rep.Add('```ini')
    foreach ($k in $flags.Keys) {
        $rep.Add("$k=$($flags[$k])")
    }
    $rep.Add("VICTORY_AUTOTUNE_SUMMARY=$summary")
    $rep.Add('```')
    foreach ($cfgName in @("user-overrides.txt", "victory-settings.txt")) {
        $cfgFile = Join-Path $PSScriptRoot $cfgName
        if (Test-Path -LiteralPath $cfgFile) {
            $rep.Add("")
            $rep.Add("## $cfgName")
            $rep.Add('```ini')
            $activeLines = @(Get-Content -LiteralPath $cfgFile -ErrorAction SilentlyContinue | Where-Object { $_ -and $_ -notmatch '^\s*#' } | Select-Object -First 80)
            if ($activeLines.Count -gt 0) {
                foreach ($al in $activeLines) {
                    $cleanCfg = ([string]$al) -replace '(?i)([\\/]+Users[\\/]+)[^\\/"''\s]+', '${1}<user>'
                    $rep.Add($cleanCfg)
                }
            } else {
                $rep.Add("# (all lines commented / default)")
            }
            $rep.Add('```')
        }
    }
    foreach ($logName in @("victory-console.log", "victory-diag.log")) {
        $logFile = Join-Path $PSScriptRoot $logName
        if (Test-Path -LiteralPath $logFile) {
            $rep.Add("")
            $rep.Add("## Tail of $logName (last 60 lines)")
            $rep.Add('```text')
            $tailLines = @(Get-Content -LiteralPath $logFile -Tail 60 -ErrorAction SilentlyContinue)
            foreach ($tl in $tailLines) {
                $cleanLine = ([string]$tl) -replace '(?i)([\\/]+Users[\\/]+)[^\\/"''\s]+', '${1}<user>'
                $rep.Add($cleanLine)
            }
            $rep.Add('```')
        }
    }
    try {
        $repDir = Split-Path -Parent $outReport
        if ($repDir -and -not (Test-Path -LiteralPath $repDir)) {
            New-Item -ItemType Directory -Path $repDir -Force | Out-Null
        }
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllLines($outReport, $rep.ToArray(), $utf8NoBom)
        $diagReportWritten = $outReport
    } catch {}
}

# 17. Output Mode: JSON Preview (for Setup-1 Wizard) vs Standard KEY=VALUE Stdout (100% compatible with Play-VIctory.cmd)
if ($JsonPreview.IsPresent) {
    $previewObj = [ordered]@{
        Detected = [ordered]@{
            CpuName = $cpuName
            Cores = $detectedCores
            Threads = $detectedThreads
            RamGb = $detectedRamGb
            CommitLimitGb = $commitLimitGb
            PagefileMb = $pagefileAllocMb
            PagefileDisabled = $pagefileDisabled
            GpuName = $detectedGpuName
            Vendor = $detectedVendor
            VramGb = $detectedVramGb
            PciBarMb = $pciBarMb
            ReBarState = $reBarState
            ReBarEnabled = $reBarEnabled
            WinBuild = $detectedWinBuild
            IsWin11_24H2 = ($detectedWinBuild -ge 26100)
            MonitorWidth = $detectedMonW
            MonitorHeight = $detectedMonH
            DriveLetter = $driveLetter
            StorageType = $detectedMediaType
        }
        Effective = [ordered]@{
            Vendor = $effVendor
            Series = $effSeries
            Model = $effModel
            VramGb = $effVramGb
            RamGb = $effRamGb
            Cores = $effCores
            Threads = $effThreads
            WinBuild = $effWinBuild
            IsWin11_24H2 = $isWin11_24H2
            ReBarState = $reBarState
            ReBarEnabled = $reBarEnabled
            MonitorWidth = $effMonW
            MonitorHeight = $effMonH
            StorageType = $effMediaType
        }
        Profile = [ordered]@{
            Id = $profileId
            Status = $profileStatusCode
            Verified = $isVerifiedRtx3060_12Gb
            VerificationBadge = $statusBadgeRu
            VramTier = $vramTier
            RamTier = $ramTier
            CpuTier = $cpuTier
            Console = $consoleProfile
            HeapTwinTier = $twinLadderLabel
            Upscaler = $upscalerLabel
            FrameGen = $fgLabel
            HwRt = $hwRt
            PagefileWarning = $pagefileWarning
            GpuWarning = $minGpuWarning
            Summary = $summary
        }
        Overrides = [ordered]@{
            TargetPath = $targetOverrides
            Applied = $appliedOverrides
            BackupPath = $backupOverridesPath
            DryRun = [bool]$DryRun.IsPresent
        }
        DiagReportPath = $diagReportWritten
        Flags = $flags
    }
    Write-Output ($previewObj | ConvertTo-Json -Depth 6)
} else {
    foreach ($key in $flags.Keys) {
        Write-Output "$key=$($flags[$key])"
    }
    Write-Output "VICTORY_AUTOTUNE_SUMMARY=$summary"
    if ($diagReportWritten -ne "") {
        Write-Output "VICTORY_DIAG_REPORT_SAVED=$diagReportWritten"
    }
}
