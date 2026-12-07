# SPDX-License-Identifier: GPL-3.0-or-later
# Victory Hydra 3.0 (Stage 21) — Interactive Bilingual (EN / RU) Setup & Hardware Profile Wizard
#
# Lets users choose cleanly between:
#   1) Creator's Verified Config (Recommended / Original Author Baseline — RTX 3060 12GB + R5 5600X + 32GB RAM)
#   2) Recommended Auto-Tune for YOUR PC (Experimental — tailors BOTH .cmd engine flags + in-game F1 settings)
# Users can ALWAYS return to Creator's Verified Config anytime by re-running Setup-VIctory.cmd!
# Never modifies Play-VIctory.cmd; backs up user-overrides.txt & victory-settings.txt to .bak before writing.

[CmdletBinding()]
param(
    [string]$RootDir = "",
    [string]$GameDir = "",
    [ValidateSet("auto", "en", "ru")]
    [string]$Lang = "auto",
    [ValidateSet("Creator", "Experimental")]
    [string]$Mode = "Creator",
    [ValidateSet("", "NVIDIA", "AMD")]
    [string]$Vendor = "",
    [string]$Series = "",
    [string]$Model = "",
    [ValidateRange(0, 512)]
    [int]$RamGb = 0,
    [switch]$WithFrameGen,
    [switch]$SkipF1Settings,
    [switch]$NoGui,
    [switch]$PreviewOnly,
    [switch]$PrintDetectedJson,
    [switch]$ApplyProfile,
    [switch]$RestoreCreator
)

$ErrorActionPreference = 'Continue'
$inv = [System.Globalization.CultureInfo]::InvariantCulture

if (-not $RootDir) {
    $RootDir = Split-Path -Parent $PSScriptRoot
}
$RootDir = [System.IO.Path]::GetFullPath($RootDir.TrimEnd('\', '/'))

if (-not $GameDir) {
    if ($env:VICTORY_GAME_DIR -and (Test-Path -LiteralPath (Join-Path $env:VICTORY_GAME_DIR 'game_scarlett_master.exe'))) {
        $GameDir = $env:VICTORY_GAME_DIR
    } else {
        foreach ($cand in @($RootDir, (Join-Path $RootDir '..\Game'), (Join-Path $RootDir '..\..\Game'))) {
            try {
                $full = [System.IO.Path]::GetFullPath($cand)
                if (Test-Path -LiteralPath (Join-Path $full 'game_scarlett_master.exe')) {
                    $GameDir = $full
                    break
                }
            } catch {}
        }
    }
}

# Auto-detect UI language from Windows culture unless overridden
$Script:CurLang = if ($Lang -eq 'en' -or $Lang -eq 'ru') {
    $Lang
} elseif ([System.Globalization.CultureInfo]::CurrentUICulture.TwoLetterISOLanguageName -eq 'ru') {
    'ru'
} else {
    'en'
}

function T {
    param([string]$En, [string]$Ru)
    if ($Script:CurLang -eq 'ru') { return $Ru }
    return $En
}

# ----------------------------------------------------------------------------
# 1. User-mode Win32 CfgMgr32 PCIe BAR1 Probe + DPI Helper
# ----------------------------------------------------------------------------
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
                                if (resType == ResType_MemLarge && len > (256UL * 1024UL * 1024UL)) hasLargeRange = true;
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

if (-not ('VictoryDpiHelper' -as [type])) {
    $dpiCode = @'
using System.Runtime.InteropServices;
public static class VictoryDpiHelper {
    [DllImport("user32.dll")]
    public static extern bool SetProcessDPIAware();
}
'@
    try { Add-Type -TypeDefinition $dpiCode -ErrorAction SilentlyContinue } catch {}
}

# ----------------------------------------------------------------------------
# 2. GPU Catalog (NVIDIA Priority + AMD Experimental)
# ----------------------------------------------------------------------------
$Script:GpuCatalog = @(
    [PSCustomObject]@{ Id = 'rtx2060_6g';     Vendor = 'NVIDIA'; Series = 'RTX 20xx'; Label = 'RTX 2060 6GB';                     ShortModel = 'RTX 2060 6GB';         VramGb = 6;  Gen = 20; Verified = $false; Pattern = 'RTX\s*2060(?!\s*Super)'; VramHint = 6  },
    [PSCustomObject]@{ Id = 'rtx2060s_8g';    Vendor = 'NVIDIA'; Series = 'RTX 20xx'; Label = 'RTX 2060 Super 8GB';               ShortModel = 'RTX 2060 Super';       VramGb = 8;  Gen = 20; Verified = $false; Pattern = 'RTX\s*2060\s*Super|RTX\s*2060'; VramHint = 8 },
    [PSCustomObject]@{ Id = 'rtx2070_2080';   Vendor = 'NVIDIA'; Series = 'RTX 20xx'; Label = 'RTX 2070 / 2080 8GB';              ShortModel = 'RTX 2070/2080';        VramGb = 8;  Gen = 20; Verified = $false; Pattern = 'RTX\s*(2070|2080)(?!\s*Ti)'; VramHint = 8 },
    [PSCustomObject]@{ Id = 'rtx2080ti_11g';  Vendor = 'NVIDIA'; Series = 'RTX 20xx'; Label = 'RTX 2080 Ti 11GB';                 ShortModel = 'RTX 2080 Ti';          VramGb = 11; Gen = 20; Verified = $false; Pattern = 'RTX\s*2080\s*Ti'; VramHint = 11 },

    [PSCustomObject]@{ Id = 'rtx3050_6g';     Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3050 6GB';                     ShortModel = 'RTX 3050 6GB';         VramGb = 6;  Gen = 30; Verified = $false; Pattern = 'RTX\s*3050'; VramHint = 6  },
    [PSCustomObject]@{ Id = 'rtx3050_8g';     Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3050 8GB';                     ShortModel = 'RTX 3050 8GB';         VramGb = 8;  Gen = 30; Verified = $false; Pattern = 'RTX\s*3050'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rtx3060_8g';     Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3060 8GB';                     ShortModel = 'RTX 3060 8GB';         VramGb = 8;  Gen = 30; Verified = $false; Pattern = 'RTX\s*3060(?!\s*Ti)'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rtx3060_12g';    Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3060 12GB (Creator Verified)'; ShortModel = 'RTX 3060 12GB';        VramGb = 12; Gen = 30; Verified = $true;  Pattern = 'RTX\s*3060(?!\s*Ti)'; VramHint = 12 },
    [PSCustomObject]@{ Id = 'rtx3070_8g';     Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3060 Ti / 3070 / 3070 Ti 8GB'; ShortModel = 'RTX 3060 Ti / 3070';   VramGb = 8;  Gen = 30; Verified = $false; Pattern = 'RTX\s*(3060\s*Ti|3070)'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rtx3080_10_12g'; Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3080 10GB';                    ShortModel = 'RTX 3080';             VramGb = 10; Gen = 30; Verified = $false; Pattern = 'RTX\s*3080'; VramHint = 10 },
    [PSCustomObject]@{ Id = 'rtx3080ti_12g';  Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3080 12GB / 3080 Ti 12GB';     ShortModel = 'RTX 3080 Ti 12GB';     VramGb = 12; Gen = 30; Verified = $false; Pattern = 'RTX\s*3080(\s*Ti)?'; VramHint = 12 },
    [PSCustomObject]@{ Id = 'rtx3090_24g';    Vendor = 'NVIDIA'; Series = 'RTX 30xx'; Label = 'RTX 3090 / 3090 Ti 24GB';          ShortModel = 'RTX 3090';             VramGb = 24; Gen = 30; Verified = $false; Pattern = 'RTX\s*3090'; VramHint = 24 },

    [PSCustomObject]@{ Id = 'rtx4060_8g';     Vendor = 'NVIDIA'; Series = 'RTX 40xx'; Label = 'RTX 4060 / 4060 Ti 8GB';           ShortModel = 'RTX 4060 / 4060 Ti 8GB'; VramGb = 8;  Gen = 40; Verified = $false; Pattern = 'RTX\s*(4050|4060)'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rtx4060ti_16g';  Vendor = 'NVIDIA'; Series = 'RTX 40xx'; Label = 'RTX 4060 Ti 16GB';                 ShortModel = 'RTX 4060 Ti 16GB';     VramGb = 16; Gen = 40; Verified = $false; Pattern = 'RTX\s*4060\s*Ti'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rtx4070_12g';    Vendor = 'NVIDIA'; Series = 'RTX 40xx'; Label = 'RTX 4070 / Super / Ti 12GB';       ShortModel = 'RTX 4070 12GB';        VramGb = 12; Gen = 40; Verified = $false; Pattern = 'RTX\s*4070(?!\s*Ti\s*Super)'; VramHint = 12 },
    [PSCustomObject]@{ Id = 'rtx4080_16g';    Vendor = 'NVIDIA'; Series = 'RTX 40xx'; Label = 'RTX 4070 Ti Super / 4080 16GB';    ShortModel = 'RTX 4070 TiS / 4080';  VramGb = 16; Gen = 40; Verified = $false; Pattern = 'RTX\s*(4070\s*Ti\s*Super|4080)'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rtx4090_24g';    Vendor = 'NVIDIA'; Series = 'RTX 40xx'; Label = 'RTX 4090 24GB';                    ShortModel = 'RTX 4090';             VramGb = 24; Gen = 40; Verified = $false; Pattern = 'RTX\s*4090'; VramHint = 24 },

    [PSCustomObject]@{ Id = 'rtx5060_8g';     Vendor = 'NVIDIA'; Series = 'RTX 50xx'; Label = 'RTX 5060 8GB';                     ShortModel = 'RTX 5060 8GB';         VramGb = 8;  Gen = 50; Verified = $false; Pattern = 'RTX\s*(5050|5060)'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rtx5060ti_16g';  Vendor = 'NVIDIA'; Series = 'RTX 50xx'; Label = 'RTX 5060 Ti 16GB';                 ShortModel = 'RTX 5060 Ti 16GB';     VramGb = 16; Gen = 50; Verified = $false; Pattern = 'RTX\s*5060\s*Ti'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rtx5070_12g';    Vendor = 'NVIDIA'; Series = 'RTX 50xx'; Label = 'RTX 5070 12GB';                    ShortModel = 'RTX 5070 12GB';        VramGb = 12; Gen = 50; Verified = $false; Pattern = 'RTX\s*5070(?!\s*Ti)'; VramHint = 12 },
    [PSCustomObject]@{ Id = 'rtx5080_16g';    Vendor = 'NVIDIA'; Series = 'RTX 50xx'; Label = 'RTX 5070 Ti / 5080 16GB';          ShortModel = 'RTX 5070 Ti / 5080';   VramGb = 16; Gen = 50; Verified = $false; Pattern = 'RTX\s*(5070\s*Ti|5080)'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rtx5090_32g';    Vendor = 'NVIDIA'; Series = 'RTX 50xx'; Label = 'RTX 5090 32GB';                    ShortModel = 'RTX 5090';             VramGb = 32; Gen = 50; Verified = $false; Pattern = 'RTX\s*5090'; VramHint = 32 },

    [PSCustomObject]@{ Id = 'rx6600_8g';      Vendor = 'AMD';    Series = 'RX 6000';  Label = 'RX 6600 / 6600 XT 8GB';            ShortModel = 'RX 6600 / XT';         VramGb = 8;  Gen = 60; Verified = $false; Pattern = 'RX\s*(6500|6600|6650)'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rx6700xt_12g';   Vendor = 'AMD';    Series = 'RX 6000';  Label = 'RX 6700 XT 12GB';                  ShortModel = 'RX 6700 XT';           VramGb = 12; Gen = 60; Verified = $false; Pattern = 'RX\s*(6700|6750)'; VramHint = 12 },
    [PSCustomObject]@{ Id = 'rx6800_16g';     Vendor = 'AMD';    Series = 'RX 6000';  Label = 'RX 6800 / 6800 XT / 6900 XT 16GB'; ShortModel = 'RX 6800 / XT';         VramGb = 16; Gen = 60; Verified = $false; Pattern = 'RX\s*(6800|6900|6950)'; VramHint = 16 },

    [PSCustomObject]@{ Id = 'rx7600_8g';      Vendor = 'AMD';    Series = 'RX 7000';  Label = 'RX 7600 8GB';                      ShortModel = 'RX 7600 8GB';          VramGb = 8;  Gen = 70; Verified = $false; Pattern = 'RX\s*7600(?!\s*XT)'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rx7600xt_16g';   Vendor = 'AMD';    Series = 'RX 7000';  Label = 'RX 7600 XT 16GB';                  ShortModel = 'RX 7600 XT 16GB';      VramGb = 16; Gen = 70; Verified = $false; Pattern = 'RX\s*7600\s*XT'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rx7700xt_12g';   Vendor = 'AMD';    Series = 'RX 7000';  Label = 'RX 7700 XT 12GB';                  ShortModel = 'RX 7700 XT';           VramGb = 12; Gen = 70; Verified = $false; Pattern = 'RX\s*7700'; VramHint = 12 },
    [PSCustomObject]@{ Id = 'rx7800xt_16g';   Vendor = 'AMD';    Series = 'RX 7000';  Label = 'RX 7800 XT / 7900 GRE 16GB';       ShortModel = 'RX 7800 XT';           VramGb = 16; Gen = 70; Verified = $false; Pattern = 'RX\s*(7800|7900\s*GRE)'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rx7900xt_20g';   Vendor = 'AMD';    Series = 'RX 7000';  Label = 'RX 7900 XT 20GB';                  ShortModel = 'RX 7900 XT';           VramGb = 20; Gen = 70; Verified = $false; Pattern = 'RX\s*7900\s*XT(?!X)'; VramHint = 20 },
    [PSCustomObject]@{ Id = 'rx7900xtx_24g';  Vendor = 'AMD';    Series = 'RX 7000';  Label = 'RX 7900 XTX 24GB';                 ShortModel = 'RX 7900 XTX';          VramGb = 24; Gen = 70; Verified = $false; Pattern = 'RX\s*7900\s*XTX'; VramHint = 24 },

    [PSCustomObject]@{ Id = 'rx9060xt_8g';    Vendor = 'AMD';    Series = 'RX 9000';  Label = 'RX 9060 XT 8GB';                   ShortModel = 'RX 9060 XT 8GB';       VramGb = 8;  Gen = 90; Verified = $false; Pattern = 'RX\s*9060'; VramHint = 8  },
    [PSCustomObject]@{ Id = 'rx9060xt_16g';   Vendor = 'AMD';    Series = 'RX 9000';  Label = 'RX 9060 XT 16GB';                  ShortModel = 'RX 9060 XT 16GB';      VramGb = 16; Gen = 90; Verified = $false; Pattern = 'RX\s*9060'; VramHint = 16 },
    [PSCustomObject]@{ Id = 'rx9070_16g';     Vendor = 'AMD';    Series = 'RX 9000';  Label = 'RX 9070 / 9070 XT 16GB';           ShortModel = 'RX 9070 / XT';         VramGb = 16; Gen = 90; Verified = $false; Pattern = 'RX\s*9070'; VramHint = 16 }
)

$Script:SeriesByVendor = @{
    'NVIDIA' = @('RTX 20xx', 'RTX 30xx', 'RTX 40xx', 'RTX 50xx')
    'AMD'    = @('RX 6000', 'RX 7000', 'RX 9000')
}

$Script:RamTiers = @(16, 24, 32, 48)

# ----------------------------------------------------------------------------
# 3. Hardware Detection
# ----------------------------------------------------------------------------
function Get-WizardHardwareInfo {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
    $cs = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue
    $cpus = @(Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue)
    $vcs = @(Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue)
    $pfs = @(Get-CimInstance -ClassName Win32_PageFileUsage -ErrorAction SilentlyContinue)
    $ntVer = Get-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue

    $cpuName = if ($cpus.Count -gt 0 -and $cpus[0].Name) { ($cpus[0].Name -replace '\s+', ' ').Trim() } else { "$([Environment]::ProcessorCount)-thread CPU" }
    $physCores = ($cpus | Measure-Object -Property NumberOfCores -Sum).Sum
    if (-not $physCores) { $physCores = [Math]::Max(1, [int]([Environment]::ProcessorCount / 2)) }
    $logThreads = ($cpus | Measure-Object -Property NumberOfLogicalProcessors -Sum).Sum
    if (-not $logThreads) { $logThreads = [Environment]::ProcessorCount }

    $ramBytes = if ($cs -and $cs.TotalPhysicalMemory) { [uint64]$cs.TotalPhysicalMemory } else { 0UL }
    $ramExactGiB = if ($ramBytes -gt 0) { [Math]::Round($ramBytes / 1GB, 1) } else { 32.0 }
    $ramRoundedGb = if ($ramBytes -gt 0) { [int][Math]::Round($ramBytes / 1GB) } else { 32 }

    $commitLimitGiB = if ($os -and $os.TotalVirtualMemorySize) { [Math]::Round($os.TotalVirtualMemorySize / 1MB, 1) } else { 0.0 }
    $commitFreeGiB = if ($os -and $os.FreeVirtualMemory) { [Math]::Round($os.FreeVirtualMemory / 1MB, 1) } else { 0.0 }
    $autoPagefile = if ($null -ne $cs) { [bool]$cs.AutomaticManagedPagefile } else { $false }
    $pageFileAllocMb = if ($pfs.Count -gt 0) { [int](($pfs | Measure-Object -Property AllocatedBaseSize -Sum).Sum) } else { 0 }

    $regPaths = @(
        'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*',
        'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*'
    )
    $gpus = @()
    foreach ($rp in $regPaths) {
        $items = @(Get-ItemProperty -Path $rp -ErrorAction SilentlyContinue | Where-Object { $_.DriverDesc })
        if ($items.Count -gt 0) {
            $gpus = $items | ForEach-Object {
                $qw = $_.'HardwareInformation.qwMemorySize'
                $mem32 = $_.'HardwareInformation.MemorySize'
                $vBytes = [uint64]0
                if ($qw -is [byte[]] -and $qw.Length -ge 8) { $vBytes = [BitConverter]::ToUInt64($qw, 0) }
                elseif ($null -ne $qw) { try { $vBytes = [uint64]$qw } catch {} }
                elseif ($mem32 -is [byte[]] -and $mem32.Length -ge 4) { $vBytes = [uint64][BitConverter]::ToUInt32($mem32, 0) }
                elseif ($null -ne $mem32) { try { $vBytes = [uint64]$mem32 } catch {} }
                $desc = [string]$_.DriverDesc
                $isVirtual = ($desc -match '(?i)Virtual|MuMu|Parsec|Basic Display|Indirect|RDP|Hyper-V|Citrix|Luminon')
                $isDiscrete = (-not $isVirtual) -and ($desc -match '(?i)NVIDIA|GeForce|RTX|GTX|Radeon|RX\s*\d|Arc\s*[AB]')
                [PSCustomObject]@{
                    Name = $desc.Trim(); DriverVer = [string]$_.DriverVersion
                    VramBytes = $vBytes; VramGb = [int][Math]::Round($vBytes / 1GB)
                    KmdReBar = $_.KMD_EnableGDIAcceleration; IsDiscrete = $isDiscrete; IsVirtual = $isVirtual
                }
            }
            break
        }
    }

    $sortedGpus = @($gpus | Sort-Object `
        @{ Expression = { -not $_.IsVirtual }; Descending = $true }, `
        @{ Expression = 'IsDiscrete'; Descending = $true }, `
        @{ Expression = 'VramBytes'; Descending = $true })
    $bestGpu = if ($sortedGpus.Count -gt 0) { $sortedGpus[0] } else { $null }
    $gpuName = if ($bestGpu) { $bestGpu.Name } elseif ($vcs.Count -gt 0) { [string]$vcs[0].Name.Trim() } else { 'Unknown GPU' }
    $vramGb = if ($bestGpu -and $bestGpu.VramGb -ge 2) { $bestGpu.VramGb } else { 0 }
    $driverVer = if ($bestGpu -and $bestGpu.DriverVer) { $bestGpu.DriverVer } elseif ($vcs.Count -gt 0) { [string]$vcs[0].DriverVersion } else { 'Unknown' }

    $matchedVc = $vcs | Where-Object { $_.Name -eq $gpuName -and $_.PNPDeviceID -match '^PCI\\' } | Select-Object -First 1
    if (-not $matchedVc) { $matchedVc = $vcs | Where-Object { $_.PNPDeviceID -match '^PCI\\' -and $_.Name -notmatch '(?i)Virtual|Basic' } | Select-Object -First 1 }
    $pnpId = if ($matchedVc) { [string]$matchedVc.PNPDeviceID } else { '' }

    $bar1MiB = 0; $hasLargeBar = $false
    if ($pnpId -and ('VictoryPnpBarProbe' -as [type])) {
        try {
            $refLarge = $false
            $maxBar = [VictoryPnpBarProbe]::GetMaxBarBytes($pnpId, [ref]$refLarge)
            if ($maxBar -gt 0) { $bar1MiB = [int][Math]::Round($maxBar / 1MB); $hasLargeBar = $refLarge }
        } catch {}
    }

    $nvBranch = ''
    $smiCmd = Get-Command nvidia-smi -ErrorAction SilentlyContinue
    if ($smiCmd -and ($gpuName -match '(?i)NVIDIA|GeForce|RTX|GTX')) {
        try {
            $row = & $smiCmd.Source --query-gpu=name,memory.total,driver_version --format=csv,noheader,nounits 2>$null | Select-Object -First 1
            if ($row -match '^\s*(.+?),\s*(\d+),\s*([\d.]+)\s*$') {
                $nvBranch = $Matches[3]
                if ($vramGb -lt 2) { $vramGb = [int][Math]::Round([double]::Parse($Matches[2], $inv) / 1024.0) }
            }
        } catch {}
    }
    if ($vramGb -lt 2) { $vramGb = 8 }

    $reBarEnabled = ($bar1MiB -gt 256 -or $hasLargeBar -or ($bestGpu -and $bestGpu.KmdReBar -eq 1))
    $reBarKnown = ($bar1MiB -gt 0 -or $hasLargeBar -or ($bestGpu -and $bestGpu.KmdReBar -eq 1))

    $dispVc = $vcs | Where-Object { $_.CurrentHorizontalResolution -gt 0 -and $_.CurrentVerticalResolution -gt 0 } |
        Sort-Object CurrentHorizontalResolution -Descending | Select-Object -First 1
    $monW = if ($dispVc) { [int]$dispVc.CurrentHorizontalResolution } else { 1920 }
    $monH = if ($dispVc) { [int]$dispVc.CurrentVerticalResolution } else { 1080 }
    $monHz = if ($dispVc -and $dispVc.CurrentRefreshRate) { [int]$dispVc.CurrentRefreshRate } else { 60 }

    $buildNum = if ($os -and $os.BuildNumber) { [int]$os.BuildNumber } else { 0 }
    $dispVer = if ($ntVer -and $ntVer.DisplayVersion) { [string]$ntVer.DisplayVersion } else { '' }
    $osCaption = if ($os -and $os.Caption) { [string]$os.Caption.Trim() } else { 'Windows' }
    $isWin11_24H2 = ($buildNum -ge 26100)

    $probePath = if ($GameDir) { $GameDir } else { $RootDir }
    $driveLetter = if ($probePath -match '^([A-Za-z]):') { $Matches[1].ToUpperInvariant() } else { 'C' }
    $mediaType = 'Unknown'
    try {
        $ld = Get-CimInstance -Query "ASSOCIATORS OF {Win32_LogicalDisk.DeviceID='${driveLetter}:'} WHERE AssocClass=Win32_LogicalDiskToPartition" -ErrorAction SilentlyContinue
        if ($ld) {
            $diskIdx = [int]$ld[0].DiskIndex
            $msft = Get-CimInstance -Namespace root\Microsoft\Windows\Storage -ClassName MSFT_PhysicalDisk -ErrorAction SilentlyContinue |
                Where-Object { [int]$_.DeviceId -eq $diskIdx } | Select-Object -First 1
            if ($msft) {
                if ($msft.MediaType -eq 3 -or ($msft.SpindleSpeed -gt 0 -and $msft.SpindleSpeed -lt 4294967295)) { $mediaType = 'HDD' }
                elseif ($msft.MediaType -eq 4 -or $msft.SpindleSpeed -eq 0 -or [int]$msft.BusType -eq 17) { $mediaType = 'SSD' }
            }
            if ($mediaType -eq 'Unknown') {
                $dd = Get-CimInstance -ClassName Win32_DiskDrive -ErrorAction SilentlyContinue | Where-Object { [int]$_.Index -eq $diskIdx } | Select-Object -First 1
                if ($dd -and $dd.Model -match '(?i)NVMe|SSD') { $mediaType = 'SSD' }
            }
        }
    } catch {}

    $detectedVendor = if ($gpuName -match '(?i)Radeon|AMD|\bRX\s*\d') { 'AMD' } else { 'NVIDIA' }

    return [PSCustomObject]@{
        GpuName = $gpuName; DetectedVendor = $detectedVendor; VramGb = $vramGb
        DriverVersion = $driverVer; NvBranch = $nvBranch
        ReBarEnabled = $reBarEnabled; ReBarKnown = $reBarKnown; Bar1MiB = $bar1MiB
        CpuName = $cpuName; PhysCores = $physCores; LogThreads = $logThreads
        RamExactGiB = $ramExactGiB; RamRoundedGb = $ramRoundedGb
        CommitLimitGiB = $commitLimitGiB; CommitFreeGiB = $commitFreeGiB
        PageFileAllocMb = $pageFileAllocMb; AutoPagefile = $autoPagefile
        OsCaption = $osCaption; DisplayVersion = $dispVer; BuildNumber = $buildNum; IsWin11_24H2 = $isWin11_24H2
        DriveLetter = $driveLetter; MediaType = $mediaType
        MonitorW = $monW; MonitorH = $monH; MonitorHz = $monHz
    }
}

function Resolve-NearestRamTier {
    param([int]$DetectedRamGb)
    if ($DetectedRamGb -le 19) { return 16 }
    if ($DetectedRamGb -le 27) { return 24 }
    if ($DetectedRamGb -le 40) { return 32 }
    return 48
}

function Resolve-DetectedGpuEntry {
    param($Hw)
    $vendorCandidates = @($Script:GpuCatalog | Where-Object { $_.Vendor -eq $Hw.DetectedVendor })
    $regexMatches = @($vendorCandidates | Where-Object { $Hw.GpuName -match "(?i)$($_.Pattern)" })
    if ($regexMatches.Count -gt 0) {
        return ($regexMatches | Sort-Object @{ Expression = { [Math]::Abs($_.VramHint - $Hw.VramGb) }; Ascending = $true } | Select-Object -First 1)
    }
    if ($Hw.DetectedVendor -eq 'AMD') {
        $seriesGuess = if ($Hw.GpuName -match '90\d\d') { 'RX 9000' } elseif ($Hw.GpuName -match '7\d\d\d') { 'RX 7000' } else { 'RX 6000' }
        return ($vendorCandidates | Where-Object { $_.Series -eq $seriesGuess } | Sort-Object @{ Expression = { [Math]::Abs($_.VramGb - $Hw.VramGb) }; Ascending = $true } | Select-Object -First 1)
    }
    $seriesGuess = if ($Hw.GpuName -match '50\d\d') { 'RTX 50xx' } elseif ($Hw.GpuName -match '40\d\d') { 'RTX 40xx' } elseif ($Hw.GpuName -match '20\d\d|16\d\d|10\d\d') { 'RTX 20xx' } else { 'RTX 30xx' }
    return ($vendorCandidates | Where-Object { $_.Series -eq $seriesGuess } | Sort-Object @{ Expression = { [Math]::Abs($_.VramGb - $Hw.VramGb) }; Ascending = $true } | Select-Object -First 1)
}

# ----------------------------------------------------------------------------
# 4. v3.0 Profile Generator (Creator's Verified Config vs Experimental Custom-PC)
#    Computes BOTH `user-overrides.txt` (.cmd engine flags) AND `victory-settings.txt` (F1 menu)
# ----------------------------------------------------------------------------
function New-WizardProfilePlan {
    param(
        [Parameter(Mandatory = $true)]$Hw,
        [Parameter(Mandatory = $true)][ValidateSet('Creator', 'Experimental')][string]$ProfileMode,
        [Parameter(Mandatory = $true)]$GpuEntry,
        [Parameter(Mandatory = $true)][int]$EffectiveVramGb,
        [Parameter(Mandatory = $true)][bool]$UsingAutoVram,
        [Parameter(Mandatory = $true)][int]$SelectedRamTierGb,
        [bool]$EnableFrameGen = $false,
        [bool]$IncludeF1Settings = $true
    )

    $stamp = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss', $inv)
    $effectiveRamGb = if ($SelectedRamTierGb -ge 48 -and $Hw.RamRoundedGb -gt 48) { $Hw.RamRoundedGb } else { $SelectedRamTierGb }

    # Pagefile & GPU architecture diagnostics
    $pagefileWarning = ''
    $pagefileCritical = $false
    if ($SelectedRamTierGb -le 16 -and $Hw.CommitLimitGiB -gt 0 -and $Hw.CommitLimitGiB -lt 32.0) {
        $pagefileCritical = $true
        $pagefileWarning = T `
            "CRITICAL (Pagefile): 16 GB RAM with Commit Limit $($Hw.CommitLimitGiB.ToString($inv)) GB (< 32 GB)! Game needs ~25 GB commit — enable 16-24 GB SSD Pagefile in sysdm.cpl -> Advanced -> Virtual Memory." `
            "КРИТИЧНО (Подкачка): 16 ГБ ОЗУ и Commit Limit $($Hw.CommitLimitGiB.ToString($inv)) ГБ (< 32 ГБ)! Игре нужно ~25 ГБ commit — включите файл подкачки 16-24 ГБ на SSD (sysdm.cpl -> Дополнительно -> Виртуальная память)."
    } elseif ($SelectedRamTierGb -le 16) {
        $pagefileWarning = T `
            "16 GB RAM note: keep your SSD Pagefile active (current Commit Limit: $($Hw.CommitLimitGiB.ToString($inv)) GB >= 32 GB OK; 4608 MiB pool recommended)." `
            "Памятка для 16 ГБ ОЗУ: не отключайте файл подкачки на SSD (текущий Commit Limit: $($Hw.CommitLimitGiB.ToString($inv)) ГБ >= 32 ГБ — норма; пул 4608 МБ)."
    } elseif ($Hw.CommitLimitGiB -gt 0 -and $Hw.CommitLimitGiB -lt 28.0) {
        $pagefileCritical = $true
        $pagefileWarning = T `
            "WARNING: System Commit Limit ($($Hw.CommitLimitGiB.ToString($inv)) GB) is below 28 GB! Enable system-managed Windows Pagefile to avoid E_OUTOFMEMORY." `
            "ВНИМАНИЕ: Commit Limit системы ($($Hw.CommitLimitGiB.ToString($inv)) ГБ) меньше 28 ГБ! Включите системный файл подкачки Windows, иначе возможен E_OUTOFMEMORY."
    }

    if ($UsingAutoVram -and ($Hw.GpuName -match '(?i)GTX\s*(9\d\d|10\d\d)|\bRX\s*(4\d\d|5\d\d|5\d00)\b|Vega')) {
        $pagefileCritical = $true
        $meshWarn = T `
            "UNSUPPORTED GPU: $($Hw.GpuName) lacks D3D12 Mesh Shaders Tier 1 (minimum: RTX 2060 / RX 6600)." `
            "НЕПОДДЕРЖИВАЕМАЯ GPU: $($Hw.GpuName) не поддерживает обязательные D3D12 Mesh Shaders Tier 1 (минимум: RTX 2060 / RX 6600)."
        $pagefileWarning = if ($pagefileWarning) { "$meshWarn | $pagefileWarning" } else { $meshWarn }
    }

    $kv = [ordered]@{}
    $f1 = [ordered]@{}

    if ($ProfileMode -eq 'Creator') {
        $statusBadge = T `
            "VERIFIED — Creator's Exact v3.0 Baseline (RTX 3060 12GB + R5 5600X + 32GB RAM · Stable 25+ FPS Native)" `
            "ПРОВЕРЕНО — Оригинальный эталон создателя v3.0 (RTX 3060 12ГБ + R5 5600X + 32ГБ ОЗУ · Стабильные 25+ FPS натив)"

        # Exact Creator v3.0 .cmd overrides (locks out dynamic Auto-Tune so user gets 100% author's tested build!)
        $kv['VICTORY_AUTO_TUNE'] = '0'
        $kv['VICTORY_HW_RT'] = '0'
        $kv['VICTORY_CONSOLE'] = 'series-x'
        $kv['VICTORY_NATIVE_1440P'] = '0'
        $kv['VICTORY_STREAM_POOL_MB'] = '6224'
        $kv['VICTORY_LS_HOST_RAM_FLOOR_MB'] = '768'
        $kv['VICTORY_LS_SUBRENDER'] = '8'
        $kv['VICTORY_THIN'] = '0'
        $kv['VICTORY_LAND_THREADS'] = '4'
        $kv['VICTORY_DSTORAGE_WORKERS'] = '4'
        $kv['VICTORY_DSTORAGE_PRIO_HDD'] = 'soft'
        $kv['VICTORY_BCPACK_CACHE_MB'] = '20480'
        $kv['VICTORY_SKIP_BVH'] = '3'
        $kv['VICTORY_RAGE_SR_FALLBACK'] = '1'
        $kv['VICTORY_RAYMISS_KEEP'] = '0'
        $kv['VICTORY_KEEP_ALPHA_RAYMISS'] = '1'
        $kv['VICTORY_QUAD_BASE_FALLBACK'] = '0'
        $kv['VICTORY_LS_TILED_SHADOW_PAIRS'] = '1'
        $kv['VICTORY_DLSS'] = '1'
        $kv['VICTORY_DLSS_MODE'] = 'performance'
        $kv['VICTORY_DLSS_PRESET'] = 'k'
        $kv['VICTORY_FRAMEGEN'] = '0'
        $kv['VICTORY_FSR_FRAMEGEN'] = '0'
        $kv['VICTORY_FRAMEGEN_X'] = '0'
        $kv['VICTORY_REFLEX'] = 'on'
        $kv['VICTORY_PANEL'] = '1'

        # Exact Creator F1 settings (`victory-settings.txt`)
        $f1['VICTORY_MENU_OUTPUT'] = '1920x1080'
        $f1['VICTORY_FRAMEGEN'] = '0'
        $f1['VICTORY_FSR_FRAMEGEN'] = '0'
        $f1['VICTORY_FRAMEGEN_X'] = '0'
        $f1['VICTORY_MENU_FRAMEGEN'] = '0'
        $f1['VICTORY_REFLEX'] = 'on'
        $f1['VICTORY_DLSS'] = '1'
        $f1['VICTORY_DLSS_MODE'] = 'performance'
        $f1['VICTORY_DLSS_PRESET'] = 'k'
        $f1['VICTORY_PANEL'] = '1'
        $f1['VICTORY_HW_RT'] = '0'
    } else {
        # Experimental Custom-PC Auto-Tune (tailors BOTH .cmd engine flags AND in-game F1 menu settings)
        $statusBadge = T `
            "EXPERIMENTAL — Custom Auto-Tune for $($GpuEntry.ShortModel) (${EffectiveVramGb}GB VRAM / ${SelectedRamTierGb}GB RAM / $($Hw.LogThreads)T CPU) [Reversible anytime via Setup!]" `
            "ЭКСПЕРИМЕНТАЛЬНО — Подбор под $($GpuEntry.ShortModel) (${EffectiveVramGb}ГБ VRAM / ${SelectedRamTierGb}ГБ ОЗУ / $($Hw.LogThreads)T CPU) [Всегда можно вернуть профиль создателя!]"

        $kv['VICTORY_AUTO_TUNE'] = '0'
        $kv['VICTORY_HW_RT'] = '0'

        # 1. Console, Output Resolution & VRAM Windows
        $consoleMode = 'series-x'
        $native1440 = '0'
        $seriesX1080 = '0'
        $menuOutput = '1920x1080'
        $windowMb = 3200
        $windowIdleMs = 20000
        $vramDiscard = $null

        if ($EffectiveVramGb -le 6) {
            $consoleMode = 'series-s'; $windowMb = 512; $windowIdleMs = 10000; $vramDiscard = '1'; $menuOutput = '1920x1080'
        } elseif ($EffectiveVramGb -le 9) {
            $consoleMode = 'series-s'; $windowMb = 1024; $windowIdleMs = 15000; $vramDiscard = '1'; $menuOutput = '1920x1080'
        } elseif ($EffectiveVramGb -le 13) {
            $consoleMode = 'series-x'
            $windowMb = if ($EffectiveVramGb -le 11) { 2560 } else { 3200 }
            $windowIdleMs = 20000
            if ($Hw.MonitorH -ge 1440 -and $EffectiveVramGb -ge 12 -and $GpuEntry.Gen -ge 40) {
                $native1440 = '1'; $menuOutput = '2560x1440'
            } else {
                $native1440 = '0'; $menuOutput = '1920x1080'
            }
        } elseif ($EffectiveVramGb -le 18) {
            $consoleMode = 'series-x'; $windowMb = 3584; $windowIdleMs = 0
            if ($Hw.MonitorH -ge 1440) {
                $native1440 = '1'; $menuOutput = '2560x1440'
            } else {
                $native1440 = '1'; $seriesX1080 = '1'; $menuOutput = '1920x1080'
            }
        } else {
            $consoleMode = 'series-x'; $windowMb = 5120; $windowIdleMs = 0; $native1440 = '1'
            if ($Hw.MonitorH -ge 2160) {
                $menuOutput = '3840x2160'
            } elseif ($Hw.MonitorH -ge 1440) {
                $menuOutput = '2560x1440'
            } else {
                $seriesX1080 = '1'; $menuOutput = '1920x1080'
            }
        }

        $kv['VICTORY_CONSOLE'] = $consoleMode
        $kv['VICTORY_NATIVE_1440P'] = $native1440
        $kv['VICTORY_SERIES_X_1080P'] = $seriesX1080
        $kv['VICTORY_CARD_WINDOWS_MB'] = "$windowMb"
        $kv['VICTORY_CARD_WINDOWS_IDLE_MS'] = "$windowIdleMs"
        if ($null -ne $vramDiscard) { $kv['VICTORY_VRAM_DISCARD_TEXTURES'] = $vramDiscard }

        # 2. RAM Streaming Pool & Host RAM Floor
        if ($effectiveRamGb -le 18) {
            $streamPoolMb = 4608; $hostRamFloor = 512; $commitFloor = 1024
        } elseif ($effectiveRamGb -le 28) {
            $streamPoolMb = 5120; $hostRamFloor = 768; $commitFloor = 1536
        } elseif ($effectiveRamGb -le 40) {
            $streamPoolMb = 6224; $hostRamFloor = 768; $commitFloor = 1536
        } else {
            $streamPoolMb = 6224; $hostRamFloor = 1024; $commitFloor = 1536
        }
        $kv['VICTORY_STREAM_POOL_MB'] = "$streamPoolMb"
        $kv['VICTORY_LS_HOST_RAM_FLOOR_MB'] = "$hostRamFloor"
        $kv['VICTORY_COMMIT_FLOOR_MB'] = "$commitFloor"

        # 3. CPU Subrender & DirectStorage Scaling
        $threads = [int]$Hw.LogThreads
        if ($threads -le 8) {
            $subrender = 5; $landT = 2; $dsWorkers = 2
        } elseif ($threads -le 14) {
            $subrender = 8; $landT = 4; $dsWorkers = 4
        } else {
            $subrender = 8; $landT = 4; $dsWorkers = if ($Hw.MediaType -eq 'HDD') { 4 } else { 6 }
        }
        $kv['VICTORY_THIN'] = '0'
        $kv['VICTORY_LS_SUBRENDER'] = "$subrender"
        $kv['VICTORY_LAND_THREADS'] = "$landT"
        $kv['VICTORY_DSTORAGE_WORKERS'] = "$dsWorkers"
        if ($Hw.MediaType -eq 'SSD') {
            $kv['VICTORY_DSTORAGE_PRIO_HDD'] = 'off'
            $kv['VICTORY_BCPACK_CACHE_MB'] = '12288'
        } else {
            $kv['VICTORY_DSTORAGE_PRIO_HDD'] = 'soft'
            $kv['VICTORY_BCPACK_CACHE_MB'] = '20480'
        }

        # 4. v3.0 Non-RT Reflection & Shadow Defaults
        $kv['VICTORY_SKIP_BVH'] = '3'
        $kv['VICTORY_RAGE_SR_FALLBACK'] = '1'
        $kv['VICTORY_RAYMISS_KEEP'] = '0'
        $kv['VICTORY_KEEP_ALPHA_RAYMISS'] = '1'
        $kv['VICTORY_QUAD_BASE_FALLBACK'] = '0'
        $kv['VICTORY_LS_TILED_SHADOW_PAIRS'] = '1'

        # 5. Vendor Upscaler, Frame Gen & Guardrails (BOTH .cmd and F1 settings!)
        $f1['VICTORY_MENU_OUTPUT'] = $menuOutput
        if ($GpuEntry.Vendor -eq 'NVIDIA') {
            $dlssMode = if ($EffectiveVramGb -le 12 -and $GpuEntry.Gen -le 30) {
                'performance'
            } elseif ($EffectiveVramGb -le 12 -or $menuOutput -eq '3840x2160') {
                'balanced'
            } else {
                'quality'
            }
            $kv['VICTORY_DLSS'] = '1'
            $kv['VICTORY_DLSS_MODE'] = $dlssMode
            $kv['VICTORY_DLSS_PRESET'] = 'k'
            $kv['VICTORY_REFLEX'] = 'on'

            $f1['VICTORY_DLSS'] = '1'
            $f1['VICTORY_DLSS_MODE'] = $dlssMode
            $f1['VICTORY_DLSS_PRESET'] = 'k'
            $f1['VICTORY_REFLEX'] = 'on'

            if ($EnableFrameGen -and $EffectiveVramGb -ge 8) {
                $kv['VICTORY_ASYNC_SUBMIT'] = '1'
                if ($GpuEntry.Gen -ge 40) {
                    $kv['VICTORY_FRAMEGEN'] = '1'
                    $kv['VICTORY_FSR_FRAMEGEN'] = '0'
                    $kv['VICTORY_FRAMEGEN_X'] = '2'
                    $f1['VICTORY_FRAMEGEN'] = '1'
                    $f1['VICTORY_FSR_FRAMEGEN'] = '0'
                    $f1['VICTORY_FRAMEGEN_X'] = '2'
                    $f1['VICTORY_MENU_FRAMEGEN'] = '2'
                } else {
                    $kv['VICTORY_FRAMEGEN'] = '0'
                    $kv['VICTORY_FSR_FRAMEGEN'] = '1'
                    $kv['VICTORY_FRAMEGEN_X'] = '2'
                    $f1['VICTORY_FRAMEGEN'] = '0'
                    $f1['VICTORY_FSR_FRAMEGEN'] = '1'
                    $f1['VICTORY_FRAMEGEN_X'] = '2'
                    $f1['VICTORY_MENU_FRAMEGEN'] = '2'
                }
            } else {
                $kv['VICTORY_FRAMEGEN'] = '0'
                $kv['VICTORY_FSR_FRAMEGEN'] = '0'
                $kv['VICTORY_FRAMEGEN_X'] = '0'
                $f1['VICTORY_FRAMEGEN'] = '0'
                $f1['VICTORY_FSR_FRAMEGEN'] = '0'
                $f1['VICTORY_FRAMEGEN_X'] = '0'
                $f1['VICTORY_MENU_FRAMEGEN'] = '0'
            }
        } else {
            # AMD RDNA2/3/4 safe path (native Wave64, no DLSS/NGX)
            $kv['VICTORY_AMD_SAFE'] = '1'
            $kv['VICTORY_DLSS'] = '0'
            $kv['VICTORY_DLSS_WINDOW_HOLD'] = '0'
            $kv['VICTORY_NAN_SCRUB'] = '0'
            $kv['VICTORY_LEAVE_OUT'] = 'none'
            $kv['VICTORY_FRAMEGEN'] = '0'
            $kv['VICTORY_FSR_FRAMEGEN'] = '0'
            $kv['VICTORY_FRAMEGEN_X'] = '0'

            $f1['VICTORY_DLSS'] = '0'
            $f1['VICTORY_FRAMEGEN'] = '0'
            $f1['VICTORY_FSR_FRAMEGEN'] = '0'
            $f1['VICTORY_FRAMEGEN_X'] = '0'
            $f1['VICTORY_MENU_FRAMEGEN'] = '0'
            $f1['VICTORY_REFLEX'] = 'off'
        }

        $kv['VICTORY_PANEL'] = '1'
        $f1['VICTORY_PANEL'] = '1'
        $f1['VICTORY_HW_RT'] = '0'
    }

    # Build user-overrides.txt text (UTF-8 without BOM)
    $sbOv = [System.Text.StringBuilder]::new()
    [void]$sbOv.AppendLine("# ============================================================================")
    [void]$sbOv.AppendLine("# Victory Hydra 3.0 (Stage 21) — Engine & Launcher Overrides (user-overrides.txt)")
    [void]$sbOv.AppendLine("# Generated : $stamp by Setup-HardwareWizard.ps1 (Mode: $ProfileMode)")
    [void]$sbOv.AppendLine("# Status    : $statusBadge")
    [void]$sbOv.AppendLine("# Hardware  : $($GpuEntry.Vendor) $($GpuEntry.ShortModel) (${EffectiveVramGb}GB VRAM) | $($Hw.CpuName) ($($Hw.PhysCores)C/$($Hw.LogThreads)T) | ${SelectedRamTierGb}GB RAM | $($Hw.DriveLetter):$($Hw.MediaType)")
    [void]$sbOv.AppendLine("# Rollback  : Re-run Setup-VIctory.cmd --tune-only anytime to restore Creator's Verified Config!")
    if ($pagefileWarning) { [void]$sbOv.AppendLine("# [!] $pagefileWarning") }
    [void]$sbOv.AppendLine("# ============================================================================")
    [void]$sbOv.AppendLine("")
    foreach ($entry in $kv.GetEnumerator()) {
        [void]$sbOv.AppendLine("$($entry.Key)=$($entry.Value)")
    }

    # Build victory-settings.txt text (UTF-8 without BOM, exact F1 menu format)
    $sbF1 = [System.Text.StringBuilder]::new()
    [void]$sbF1.AppendLine("# Saved by the VIctory-Hydra F1 menu; loaded automatically at startup.")
    [void]$sbF1.AppendLine("# Preset initialized by Setup-HardwareWizard.ps1 (v3.0 Mode: $ProfileMode, $stamp)")
    foreach ($entry in $f1.GetEnumerator()) {
        [void]$sbF1.AppendLine("$($entry.Key)=$($entry.Value)")
    }

    $previewSb = [System.Text.StringBuilder]::new()
    [void]$previewSb.AppendLine("==================== [1/2] user-overrides.txt (.cmd Engine Flags) ====================")
    [void]$previewSb.Append($sbOv.ToString())
    if ($IncludeF1Settings) {
        [void]$previewSb.AppendLine("")
        [void]$previewSb.AppendLine("==================== [2/2] victory-settings.txt (In-Game F1 Menu) ====================")
        [void]$previewSb.Append($sbF1.ToString())
    } else {
        [void]$previewSb.AppendLine("")
        [void]$previewSb.AppendLine("# [victory-settings.txt (F1 menu) will NOT be modified]")
    }

    return [PSCustomObject]@{
        ProfileMode      = $ProfileMode
        IsCreator        = ($ProfileMode -eq 'Creator')
        StatusBadge      = $statusBadge
        PagefileWarning  = $pagefileWarning
        PagefileCritical = $pagefileCritical
        EffectiveVramGb  = $EffectiveVramGb
        EffectiveRamGb   = $effectiveRamGb
        IncludeF1        = $IncludeF1Settings
        Variables        = $kv
        F1Variables      = $f1
        OverridesText    = $sbOv.ToString()
        F1Text           = $sbF1.ToString()
        CombinedPreview  = $previewSb.ToString()
    }
}

function Save-WizardProfile {
    param(
        [Parameter(Mandatory = $true)][string]$RootDir,
        [Parameter(Mandatory = $true)]$Plan
    )
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    $ovPath = Join-Path $RootDir 'user-overrides.txt'
    $ovBak = Join-Path $RootDir 'user-overrides.txt.bak'
    $f1Path = Join-Path $RootDir 'victory-settings.txt'
    $f1Bak = Join-Path $RootDir 'victory-settings.txt.bak'

    $ovBackedUp = $false
    if (Test-Path -LiteralPath $ovPath) {
        Copy-Item -LiteralPath $ovPath -Destination $ovBak -Force
        $ovBackedUp = $true
    }
    [System.IO.File]::WriteAllText($ovPath, $Plan.OverridesText, $utf8NoBom)

    $f1Written = $false
    $f1BackedUp = $false
    if ($Plan.IncludeF1) {
        if (Test-Path -LiteralPath $f1Path) {
            Copy-Item -LiteralPath $f1Path -Destination $f1Bak -Force
            $f1BackedUp = $true
        }
        [System.IO.File]::WriteAllText($f1Path, $Plan.F1Text, $utf8NoBom)
        $f1Written = $true
    }

    return [PSCustomObject]@{
        OverridesPath = $ovPath; OverridesBackup = if ($ovBackedUp) { $ovBak } else { '' }
        F1Path = if ($f1Written) { $f1Path } else { '' }; F1Backup = if ($f1BackedUp) { $f1Bak } else { '' }
    }
}

# ----------------------------------------------------------------------------
# 5. Initial Hardware Detection & CLI Resolution
# ----------------------------------------------------------------------------
$supportScriptPath = Join-Path $PSScriptRoot 'Collect-SupportBundle.ps1'
$hw = Get-WizardHardwareInfo
$autoGpuEntry = Resolve-DetectedGpuEntry -Hw $hw
$autoRamTierGb = Resolve-NearestRamTier -DetectedRamGb $hw.RamRoundedGb

$selectedEntry = $autoGpuEntry
$usingAutoGpu = $true
if ($Vendor -or $Series -or $Model) {
    $pool = @($Script:GpuCatalog)
    if ($Vendor) { $pool = @($pool | Where-Object { $_.Vendor -eq $Vendor }) }
    if ($Series) {
        $sPool = @($pool | Where-Object { $_.Series -eq $Series -or $_.Series -match [regex]::Escape($Series) })
        if ($sPool.Count -gt 0) { $pool = $sPool }
    }
    if ($Model) {
        $mPool = @($pool | Where-Object { $_.Label -eq $Model -or $_.ShortModel -eq $Model -or $_.Id -eq $Model -or $_.Label -match [regex]::Escape($Model) })
        if ($mPool.Count -gt 0) { $pool = $mPool }
    }
    if ($pool.Count -gt 0) {
        $selectedEntry = $pool[0]
        $usingAutoGpu = ($selectedEntry.Id -eq $autoGpuEntry.Id)
    }
}

$selectedRamTier = if ($RamGb -gt 0) { Resolve-NearestRamTier -DetectedRamGb $RamGb } else { $autoRamTierGb }
$effectiveVram = if ($usingAutoGpu -and $hw.VramGb -ge 4) { $hw.VramGb } else { $selectedEntry.VramGb }
$initialMode = if ($RestoreCreator) { 'Creator' } else { $Mode }

if ($RestoreCreator) {
    $creatorEntry = $Script:GpuCatalog | Where-Object { $_.Id -eq 'rtx3060_12g' } | Select-Object -First 1
    $plan = New-WizardProfilePlan -Hw $hw -ProfileMode 'Creator' -GpuEntry $creatorEntry -EffectiveVramGb 12 -UsingAutoVram $false -SelectedRamTierGb 32 -EnableFrameGen $false -IncludeF1Settings (-not $SkipF1Settings)
    $saved = Save-WizardProfile -RootDir $RootDir -Plan $plan
    Write-Host (T "[RESTORED] Creator's Verified Config restored to:" "[ВОССТАНОВЛЕНО] Оригинальный профиль создателя восстановлен в:") -ForegroundColor Green
    Write-Host "  $($saved.OverridesPath)"
    if ($saved.F1Path) { Write-Host "  $($saved.F1Path)" }
    exit 0
}

if ($PrintDetectedJson) {
    $plan = New-WizardProfilePlan -Hw $hw -ProfileMode $initialMode -GpuEntry $selectedEntry -EffectiveVramGb $effectiveVram -UsingAutoVram $usingAutoGpu -SelectedRamTierGb $selectedRamTier -EnableFrameGen ([bool]$WithFrameGen) -IncludeF1Settings (-not $SkipF1Settings)
    [ordered]@{
        lang          = $Script:CurLang
        mode          = $initialMode
        hardware      = $hw
        autoGpuId     = $autoGpuEntry.Id
        selectedGpu   = $selectedEntry
        effectiveVram = $effectiveVram
        selectedRamGb = $selectedRamTier
        statusBadge   = $plan.StatusBadge
        pagefileWarn  = $plan.PagefileWarning
        variables     = $plan.Variables
        f1Variables   = $plan.F1Variables
    } | ConvertTo-Json -Depth 5
    exit 0
}

if ($PreviewOnly) {
    $plan = New-WizardProfilePlan -Hw $hw -ProfileMode $initialMode -GpuEntry $selectedEntry -EffectiveVramGb $effectiveVram -UsingAutoVram $usingAutoGpu -SelectedRamTierGb $selectedRamTier -EnableFrameGen ([bool]$WithFrameGen) -IncludeF1Settings (-not $SkipF1Settings)
    Write-Output $plan.CombinedPreview
    exit 0
}

if ($ApplyProfile) {
    $plan = New-WizardProfilePlan -Hw $hw -ProfileMode $initialMode -GpuEntry $selectedEntry -EffectiveVramGb $effectiveVram -UsingAutoVram $usingAutoGpu -SelectedRamTierGb $selectedRamTier -EnableFrameGen ([bool]$WithFrameGen) -IncludeF1Settings (-not $SkipF1Settings)
    $saved = Save-WizardProfile -RootDir $RootDir -Plan $plan
    Write-Host "[Setup-HardwareWizard v3.0] Applied [$initialMode] -> $($saved.OverridesPath)"
    if ($saved.F1Path) { Write-Host "[Setup-HardwareWizard v3.0] F1 settings -> $($saved.F1Path)" }
    exit 0
}

# ----------------------------------------------------------------------------
# 6. Console TUI Fallback (-NoGui or headless)
# ----------------------------------------------------------------------------
function Invoke-ConsoleWizard {
    $curMode = $initialMode
    $curEntry = $selectedEntry
    $curAutoGpu = $usingAutoGpu
    $curRam = $selectedRamTier
    $curFg = [bool]$WithFrameGen
    $curF1 = (-not $SkipF1Settings)

    while ($true) {
        $curVram = if ($curAutoGpu -and $hw.VramGb -ge 4) { $hw.VramGb } else { $curEntry.VramGb }
        $plan = New-WizardProfilePlan -Hw $hw -ProfileMode $curMode -GpuEntry $curEntry -EffectiveVramGb $curVram -UsingAutoVram $curAutoGpu -SelectedRamTierGb $curRam -EnableFrameGen $curFg -IncludeF1Settings $curF1
        Write-Host ""
        Write-Host "============================================================================" -ForegroundColor Cyan
        Write-Host (T " Victory Hydra 3.0 — Setup & Profile Wizard (Console)" " Victory Hydra 3.0 — Мастер настройки профиля (Консоль)") -ForegroundColor Cyan
        Write-Host "============================================================================" -ForegroundColor Cyan
        Write-Host (" GPU : {0} ({1} GB) | CPU: {2} ({3}C/{4}T) | RAM: {5} GB | {6}:{7}" -f $hw.GpuName, $hw.VramGb, $hw.CpuName, $hw.PhysCores, $hw.LogThreads, $hw.RamExactGiB.ToString($inv), $hw.DriveLetter, $hw.MediaType)
        Write-Host (" Mode: [{0}] {1}" -f $curMode, $plan.StatusBadge) -ForegroundColor $(if ($curMode -eq 'Creator') { 'Green' } else { 'Yellow' })
        Write-Host (T " (Note: You can ALWAYS restore Creator's Verified Config anytime by re-running Setup-VIctory.cmd!)" " (Примечание: вы ВСЕГДА можете вернуть оригинальный профиль создателя, открыв Setup-VIctory.cmd заново!)") -ForegroundColor Gray
        Write-Host "----------------------------------------------------------------------------"
        Write-Host (T " [1] Use Creator's Verified Config (Recommended / Original Author Baseline)" " [1] Оригинальный профиль создателя (Рекомендуется — проверено автором)")
        Write-Host (T " [2] Use Experimental Auto-Tune for YOUR PC (Custom F1 + .cmd flags)" " [2] Экспериментальная автонастройка под ваш ПК (F1 + движковые флаги .cmd)")
        Write-Host (T " [3] Toggle Frame Gen in Experimental mode (Currently: $curFg)" " [3] Вкл/Выкл Frame Gen в экспериментальном режиме (Сейчас: $curFg)")
        Write-Host (T " [L] Switch Language (EN / RU)" " [L] Сменить язык (RU / EN)")
        Write-Host (T " [A] Apply Selected Profile (backs up old files to .bak)" " [A] Применить выбранный профиль (старые файлы сохранятся в .bak)")
        Write-Host (T " [R] Restore Creator's Verified Config Now" " [R] Вернуть оригинальный профиль создателя сейчас")
        Write-Host (T " [Q] Exit without saving" " [Q] Выйти без изменений")
        $ch = (Read-Host (T " Choice [Q]" " Выбор [Q]")).Trim()
        switch -Regex ($ch) {
            '^1$' { $curMode = 'Creator' }
            '^2$' { $curMode = 'Experimental' }
            '^3$' { $curFg = -not $curFg }
            '^[Ll]$' { $Script:CurLang = if ($Script:CurLang -eq 'ru') { 'en' } else { 'ru' } }
            '^[AaАа]$' {
                $saved = Save-WizardProfile -RootDir $RootDir -Plan $plan
                Write-Host (T " [DONE] Saved to $($saved.OverridesPath)" " [ГОТОВО] Сохранено в $($saved.OverridesPath)") -ForegroundColor Green
                return
            }
            '^[RrКк]$' {
                $cEntry = $Script:GpuCatalog | Where-Object { $_.Id -eq 'rtx3060_12g' } | Select-Object -First 1
                $cPlan = New-WizardProfilePlan -Hw $hw -ProfileMode 'Creator' -GpuEntry $cEntry -EffectiveVramGb 12 -UsingAutoVram $false -SelectedRamTierGb 32 -EnableFrameGen $false -IncludeF1Settings $true
                $saved = Save-WizardProfile -RootDir $RootDir -Plan $cPlan
                Write-Host (T " [RESTORED] Creator's Verified Config restored!" " [ВОССТАНОВЛЕНО] Оригинальный профиль создателя восстановлен!") -ForegroundColor Green
                return
            }
            default { return }
        }
    }
}

if ($NoGui -or (-not [Environment]::UserInteractive)) {
    Invoke-ConsoleWizard
    exit 0
}

# ----------------------------------------------------------------------------
# 7. Bilingual WinForms GUI (v3.0 — Creator's Verified Config vs Experimental PC Auto-Tune)
# ----------------------------------------------------------------------------
try {
    Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
    Add-Type -AssemblyName System.Drawing -ErrorAction Stop
} catch {
    Invoke-ConsoleWizard
    exit 0
}

try { [void][VictoryDpiHelper]::SetProcessDPIAware() } catch {}
[System.Windows.Forms.Application]::EnableVisualStyles()

$form = New-Object System.Windows.Forms.Form
$form.ClientSize = New-Object System.Drawing.Size(960, 820)
$form.MinimumSize = New-Object System.Drawing.Size(920, 780)
$form.StartPosition = [System.Windows.Forms.FormStartPosition]::CenterScreen
$form.BackColor = [System.Drawing.Color]::FromArgb(245, 247, 251)
$form.Font = New-Object System.Drawing.Font('Segoe UI', 9.25)

$fontBold = New-Object System.Drawing.Font('Segoe UI', 9.25, [System.Drawing.FontStyle]::Bold)
$fontHeader = New-Object System.Drawing.Font('Segoe UI Semibold', 9.75, [System.Drawing.FontStyle]::Bold)
$fontMono = New-Object System.Drawing.Font('Consolas', 8.75)

# Top Header Strip + Language Toggle
$lblTitle = New-Object System.Windows.Forms.Label
$lblTitle.Font = New-Object System.Drawing.Font('Segoe UI', 12.0, [System.Drawing.FontStyle]::Bold)
$lblTitle.ForeColor = [System.Drawing.Color]::FromArgb(185, 28, 28)
$lblTitle.Location = New-Object System.Drawing.Point(16, 10)
$lblTitle.Size = New-Object System.Drawing.Size(780, 26)
$form.Controls.Add($lblTitle)

$btnLang = New-Object System.Windows.Forms.Button
$btnLang.Font = $fontBold
$btnLang.Location = New-Object System.Drawing.Point(824, 8)
$btnLang.Size = New-Object System.Drawing.Size(120, 28)
$btnLang.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Right
$btnLang.BackColor = [System.Drawing.Color]::White
$form.Controls.Add($btnLang)

# --- Group 1: Auto-Detected Hardware ---
$grpDetect = New-Object System.Windows.Forms.GroupBox
$grpDetect.Font = $fontHeader
$grpDetect.Location = New-Object System.Drawing.Point(14, 42)
$grpDetect.Size = New-Object System.Drawing.Size(932, 166)
$grpDetect.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$form.Controls.Add($grpDetect)

$lblDetected = New-Object System.Windows.Forms.Label
$lblDetected.Font = $fontMono
$lblDetected.Location = New-Object System.Drawing.Point(14, 22)
$lblDetected.Size = New-Object System.Drawing.Size(904, 92)
$lblDetected.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$grpDetect.Controls.Add($lblDetected)

$lblPagefileBanner = New-Object System.Windows.Forms.Label
$lblPagefileBanner.Font = $fontBold
$lblPagefileBanner.Location = New-Object System.Drawing.Point(14, 118)
$lblPagefileBanner.Size = New-Object System.Drawing.Size(904, 38)
$lblPagefileBanner.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$lblPagefileBanner.Padding = New-Object System.Windows.Forms.Padding(8, 3, 8, 3)
$lblPagefileBanner.BorderStyle = [System.Windows.Forms.BorderStyle]::FixedSingle
$grpDetect.Controls.Add($lblPagefileBanner)

# --- Group 2: Profile Mode Choice (Creator's Verified Config vs Experimental Custom PC) ---
$grpMode = New-Object System.Windows.Forms.GroupBox
$grpMode.Font = $fontHeader
$grpMode.Location = New-Object System.Drawing.Point(14, 214)
$grpMode.Size = New-Object System.Drawing.Size(932, 114)
$grpMode.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$form.Controls.Add($grpMode)

$rbModeCreator = New-Object System.Windows.Forms.RadioButton
$rbModeCreator.Font = $fontBold
$rbModeCreator.ForeColor = [System.Drawing.Color]::FromArgb(20, 110, 45)
$rbModeCreator.Location = New-Object System.Drawing.Point(16, 24)
$rbModeCreator.Size = New-Object System.Drawing.Size(900, 24)
$rbModeCreator.Checked = ($initialMode -eq 'Creator')
$grpMode.Controls.Add($rbModeCreator)

$rbModeExperimental = New-Object System.Windows.Forms.RadioButton
$rbModeExperimental.Font = $fontBold
$rbModeExperimental.ForeColor = [System.Drawing.Color]::FromArgb(180, 83, 9)
$rbModeExperimental.Location = New-Object System.Drawing.Point(16, 52)
$rbModeExperimental.Size = New-Object System.Drawing.Size(900, 24)
$rbModeExperimental.Checked = ($initialMode -eq 'Experimental')
$grpMode.Controls.Add($rbModeExperimental)

$lblReversibleNote = New-Object System.Windows.Forms.Label
$lblReversibleNote.Font = New-Object System.Drawing.Font('Segoe UI', 8.75, [System.Drawing.FontStyle]::Italic)
$lblReversibleNote.ForeColor = [System.Drawing.Color]::FromArgb(55, 65, 81)
$lblReversibleNote.Location = New-Object System.Drawing.Point(18, 80)
$lblReversibleNote.Size = New-Object System.Drawing.Size(898, 28)
$grpMode.Controls.Add($lblReversibleNote)

# --- Group 3: Experimental Custom Hardware Controls ---
$grpSelect = New-Object System.Windows.Forms.GroupBox
$grpSelect.Font = $fontHeader
$grpSelect.Location = New-Object System.Drawing.Point(14, 334)
$grpSelect.Size = New-Object System.Drawing.Size(932, 170)
$grpSelect.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$form.Controls.Add($grpSelect)

$lblVendor = New-Object System.Windows.Forms.Label; $lblVendor.Font = $form.Font; $lblVendor.Location = New-Object System.Drawing.Point(16, 28); $lblVendor.Size = New-Object System.Drawing.Size(140, 22); $grpSelect.Controls.Add($lblVendor)
$cmbVendor = New-Object System.Windows.Forms.ComboBox; $cmbVendor.Font = $form.Font; $cmbVendor.DropDownStyle = [System.Windows.Forms.ComboBoxStyle]::DropDownList; $cmbVendor.Location = New-Object System.Drawing.Point(160, 24); $cmbVendor.Size = New-Object System.Drawing.Size(260, 26); [void]$cmbVendor.Items.Add('NVIDIA (Recommended)'); [void]$cmbVendor.Items.Add('AMD (Experimental)'); $grpSelect.Controls.Add($cmbVendor)

$lblSeries = New-Object System.Windows.Forms.Label; $lblSeries.Font = $form.Font; $lblSeries.Location = New-Object System.Drawing.Point(445, 28); $lblSeries.Size = New-Object System.Drawing.Size(120, 22); $grpSelect.Controls.Add($lblSeries)
$cmbSeries = New-Object System.Windows.Forms.ComboBox; $cmbSeries.Font = $form.Font; $cmbSeries.DropDownStyle = [System.Windows.Forms.ComboBoxStyle]::DropDownList; $cmbSeries.Location = New-Object System.Drawing.Point(570, 24); $cmbSeries.Size = New-Object System.Drawing.Size(344, 26); $grpSelect.Controls.Add($cmbSeries)

$lblModel = New-Object System.Windows.Forms.Label; $lblModel.Font = $form.Font; $lblModel.Location = New-Object System.Drawing.Point(16, 62); $lblModel.Size = New-Object System.Drawing.Size(140, 22); $grpSelect.Controls.Add($lblModel)
$cmbModel = New-Object System.Windows.Forms.ComboBox; $cmbModel.Font = $form.Font; $cmbModel.DropDownStyle = [System.Windows.Forms.ComboBoxStyle]::DropDownList; $cmbModel.Location = New-Object System.Drawing.Point(160, 58); $cmbModel.Size = New-Object System.Drawing.Size(490, 26); $grpSelect.Controls.Add($cmbModel)

$btnResetAuto = New-Object System.Windows.Forms.Button; $btnResetAuto.Font = $form.Font; $btnResetAuto.Location = New-Object System.Drawing.Point(664, 57); $btnResetAuto.Size = New-Object System.Drawing.Size(250, 28); $btnResetAuto.BackColor = [System.Drawing.Color]::White; $grpSelect.Controls.Add($btnResetAuto)

$lblRamTitle = New-Object System.Windows.Forms.Label; $lblRamTitle.Font = $form.Font; $lblRamTitle.Location = New-Object System.Drawing.Point(16, 98); $lblRamTitle.Size = New-Object System.Drawing.Size(140, 22); $grpSelect.Controls.Add($lblRamTitle)
$pnlRam = New-Object System.Windows.Forms.Panel; $pnlRam.Location = New-Object System.Drawing.Point(160, 94); $pnlRam.Size = New-Object System.Drawing.Size(420, 26); $grpSelect.Controls.Add($pnlRam)
$ramRadios = @{}
$rx = 0
foreach ($g in $Script:RamTiers) {
    $rb = New-Object System.Windows.Forms.RadioButton
    $rb.Font = $fontBold; $rb.Tag = [int]$g; $rb.Text = if ($g -ge 48) { '48+ GB' } else { "$g GB" }
    $rb.Location = New-Object System.Drawing.Point($rx, 2); $rb.Size = New-Object System.Drawing.Size(96, 22)
    $pnlRam.Controls.Add($rb); $ramRadios[[int]$g] = $rb; $rx += 102
}

$chkFrameGen = New-Object System.Windows.Forms.CheckBox
$chkFrameGen.Font = $fontBold; $chkFrameGen.Location = New-Object System.Drawing.Point(590, 96); $chkFrameGen.Size = New-Object System.Drawing.Size(326, 22); $chkFrameGen.Checked = [bool]$WithFrameGen
$grpSelect.Controls.Add($chkFrameGen)

$chkWriteF1 = New-Object System.Windows.Forms.CheckBox
$chkWriteF1.Font = $form.Font; $chkWriteF1.Location = New-Object System.Drawing.Point(16, 130); $chkWriteF1.Size = New-Object System.Drawing.Size(898, 24); $chkWriteF1.Checked = (-not $SkipF1Settings)
$grpSelect.Controls.Add($chkWriteF1)

# --- Group 4: Live Dual Preview (user-overrides.txt + victory-settings.txt) ---
$grpPreview = New-Object System.Windows.Forms.GroupBox
$grpPreview.Font = $fontHeader
$grpPreview.Location = New-Object System.Drawing.Point(14, 510)
$grpPreview.Size = New-Object System.Drawing.Size(932, 244)
$grpPreview.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Bottom -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$form.Controls.Add($grpPreview)

$txtPreview = New-Object System.Windows.Forms.TextBox
$txtPreview.Font = $fontMono; $txtPreview.Multiline = $true; $txtPreview.ReadOnly = $true
$txtPreview.ScrollBars = [System.Windows.Forms.ScrollBars]::Vertical; $txtPreview.WordWrap = $false
$txtPreview.BackColor = [System.Drawing.Color]::FromArgb(252, 253, 255)
$txtPreview.Location = New-Object System.Drawing.Point(14, 22); $txtPreview.Size = New-Object System.Drawing.Size(904, 210)
$txtPreview.Anchor = [System.Windows.Forms.AnchorStyles]::Top -bor [System.Windows.Forms.AnchorStyles]::Bottom -bor [System.Windows.Forms.AnchorStyles]::Left -bor [System.Windows.Forms.AnchorStyles]::Right
$grpPreview.Controls.Add($txtPreview)

# --- Bottom Action Buttons ---
$btnApply = New-Object System.Windows.Forms.Button
$btnApply.Font = $fontBold; $btnApply.Location = New-Object System.Drawing.Point(14, 764); $btnApply.Size = New-Object System.Drawing.Size(250, 44)
$btnApply.Anchor = [System.Windows.Forms.AnchorStyles]::Bottom -bor [System.Windows.Forms.AnchorStyles]::Left
$btnApply.BackColor = [System.Drawing.Color]::FromArgb(22, 130, 58); $btnApply.ForeColor = [System.Drawing.Color]::White; $btnApply.FlatStyle = [System.Windows.Forms.FlatStyle]::Flat
$form.Controls.Add($btnApply)

$btnRestore = New-Object System.Windows.Forms.Button
$btnRestore.Font = $fontBold; $btnRestore.Location = New-Object System.Drawing.Point(274, 764); $btnRestore.Size = New-Object System.Drawing.Size(236, 44)
$btnRestore.Anchor = [System.Windows.Forms.AnchorStyles]::Bottom -bor [System.Windows.Forms.AnchorStyles]::Left
$btnRestore.BackColor = [System.Drawing.Color]::FromArgb(254, 243, 199); $btnRestore.ForeColor = [System.Drawing.Color]::FromArgb(146, 64, 14); $btnRestore.FlatStyle = [System.Windows.Forms.FlatStyle]::Flat
$form.Controls.Add($btnRestore)

$btnKeepDefault = New-Object System.Windows.Forms.Button
$btnKeepDefault.Font = $form.Font; $btnKeepDefault.Location = New-Object System.Drawing.Point(520, 764); $btnKeepDefault.Size = New-Object System.Drawing.Size(176, 44)
$btnKeepDefault.Anchor = [System.Windows.Forms.AnchorStyles]::Bottom -bor [System.Windows.Forms.AnchorStyles]::Left
$btnKeepDefault.BackColor = [System.Drawing.Color]::White
$form.Controls.Add($btnKeepDefault)

$btnDiag = New-Object System.Windows.Forms.Button
$btnDiag.Font = $form.Font; $btnDiag.Location = New-Object System.Drawing.Point(706, 764); $btnDiag.Size = New-Object System.Drawing.Size(240, 44)
$btnDiag.Anchor = [System.Windows.Forms.AnchorStyles]::Bottom -bor [System.Windows.Forms.AnchorStyles]::Right
$btnDiag.BackColor = [System.Drawing.Color]::FromArgb(232, 240, 254)
$form.Controls.Add($btnDiag)

$form.CancelButton = $btnKeepDefault

$uiState = @{ SuppressEvents = $false; ModelItems = @(); CurrentEntry = $selectedEntry; CurrentPlan = $null }

$getSelectedVendorKey = { if ($cmbVendor.SelectedIndex -eq 1) { return 'AMD' }; return 'NVIDIA' }
$getSelectedRamTierGb = { foreach ($kvp in $ramRadios.GetEnumerator()) { if ($kvp.Value.Checked) { return [int]$kvp.Key } }; return 32 }

$applyLanguageText = {
    $form.Text = T 'Victory Hydra 3.0 (Stage 21) — Setup & Profile Wizard' 'Victory Hydra 3.0 (Stage 21) — Мастер настройки и выбора профиля'
    $lblTitle.Text = T 'Victory Hydra 3.0 (Stage 21) — Hardware & Profile Setup' 'Victory Hydra 3.0 (Stage 21) — Настройка под ваше оборудование'
    $btnLang.Text = if ($Script:CurLang -eq 'ru') { 'Language: EN' } else { 'Язык: RU' }
    $grpDetect.Text = T ' 1. Auto-Detected PC Hardware ' ' 1. Автоопределённое оборудование вашего ПК '
    $grpMode.Text = T ' 2. Choose Configuration Mode ' ' 2. Выберите режим настройки '
    $rbModeCreator.Text = T "Creator's Verified Config (Recommended — Author's exact v3.0 setup: 25+ FPS Native, 6224M pool, RT OFF)" "Оригинальный профиль создателя (Рекомендуется — точные настройки автора v3.0: 25+ FPS натив, пул 6224M, RT ВЫКЛ)"
    $rbModeExperimental.Text = T "Recommended Auto-Tune for YOUR PC (Experimental — tunes BOTH .cmd engine flags & F1 settings; may need tweaks)" "Рекомендованные настройки под ВАШ ПК (Экспериментально — настраивает и .cmd флаги, и F1; в теории может работать нестабильно)"
    $lblReversibleNote.Text = T "(You can ALWAYS return to the Creator's Verified Config anytime: just re-open Setup-VIctory.cmd and pick 'Creator's Verified Config' or click 'Restore Creator's Config' below!)" "(Вы ВСЕГДА можете вернуть оригинальные настройки создателя в любой момент: просто откройте Setup-VIctory.cmd заново и выберите профиль создателя или кнопку «Вернуть как у создателя» ниже!)"
    $grpSelect.Text = T ' 3. Custom PC Tuning Options (Active in Experimental Auto-Tune Mode) ' ' 3. Детальные параметры под ваш ПК (активны в экспериментальном режиме) '
    $lblVendor.Text = T 'GPU Vendor:' 'Производитель GPU:'
    $lblSeries.Text = T 'GPU Series:' 'Серия GPU:'
    $lblModel.Text = T 'GPU Model:' 'Модель GPU:'
    $btnResetAuto.Text = T 'Reset to Detected Hardware' 'Сбросить к автоопределению'
    $lblRamTitle.Text = T 'System RAM:' 'Объём ОЗУ:'
    $chkFrameGen.Text = T 'Enable Frame Gen 2x (+auto ASYNC_SUBMIT)' 'Вкл. Frame Gen 2x (+авто ASYNC_SUBMIT)'
    $chkWriteF1.Text = T 'Also write recommended in-game F1 settings (victory-settings.txt; old file backed up to .bak)' 'Также записать рекомендованные настройки меню F1 (victory-settings.txt; старый файл сохранится в .bak)'
    $grpPreview.Text = T ' 4. Live Preview — Exact Settings That Will Be Written (Play-VIctory.cmd stays untouched) ' ' 4. Предпросмотр — точные файлы, которые будут записаны (Play-VIctory.cmd не изменяется) '
    $btnApply.Text = T 'Apply Selected Profile' 'Применить выбранный профиль'
    $btnRestore.Text = T "Restore Creator's Config" 'Вернуть как у создателя'
    $btnKeepDefault.Text = T 'Keep Current / Exit' 'Выйти без записи'
    $btnDiag.Text = T 'Collect Logs (GitHub Issue)' 'Собрать отчёт (GitHub Issue)'

    $drvLabelText = if ($hw.NvBranch) { "$($hw.DriverVersion) (NVIDIA R$($hw.NvBranch))" } else { $hw.DriverVersion }
    $reBarTxt = if ($hw.ReBarEnabled) { T "ON (BAR1=$($hw.Bar1MiB) MB)" "ВКЛ (BAR1=$($hw.Bar1MiB) МБ)" } elseif ($hw.ReBarKnown) { T "OFF (BAR1=$($hw.Bar1MiB) MB)" "ВЫКЛ (BAR1=$($hw.Bar1MiB) МБ)" } else { T 'Auto' 'Авто' }
    $lblDetected.Text = @(
        (T "GPU / VRAM  : $($hw.GpuName) | $($hw.VramGb) GB VRAM | Driver: $drvLabelText" "Видеокарта  : $($hw.GpuName) | $($hw.VramGb) ГБ VRAM | Драйвер: $drvLabelText"),
        (T "CPU / ReBAR : $($hw.CpuName) ($($hw.PhysCores)C/$($hw.LogThreads)T) | PCIe ReBAR: $reBarTxt" "CPU / ReBAR : $($hw.CpuName) ($($hw.PhysCores)C/$($hw.LogThreads)T) | PCIe ReBAR: $reBarTxt"),
        (T "RAM / Commit: $($hw.RamExactGiB.ToString($inv)) GB RAM | Commit Limit: $($hw.CommitLimitGiB.ToString($inv)) GB (Free: $($hw.CommitFreeGiB.ToString($inv)) GB)" "ОЗУ / Commit: $($hw.RamExactGiB.ToString($inv)) ГБ ОЗУ | Commit Limit: $($hw.CommitLimitGiB.ToString($inv)) ГБ (Свободно: $($hw.CommitFreeGiB.ToString($inv)) ГБ)"),
        (T "OS / Drive  : $($hw.OsCaption) $($hw.DisplayVersion) (Build $($hw.BuildNumber)) | Drive $($hw.DriveLetter): $($hw.MediaType) | $($hw.MonitorW)x$($hw.MonitorH)@$($hw.MonitorHz)Hz" "ОС / Диск   : $($hw.OsCaption) $($hw.DisplayVersion) (Build $($hw.BuildNumber)) | Диск $($hw.DriveLetter): $($hw.MediaType) | $($hw.MonitorW)x$($hw.MonitorH)@$($hw.MonitorHz)Гц")
    ) -join "`r`n"
}

$refreshPreview = {
    if ($uiState.SuppressEvents) { return }
    $modeStr = if ($rbModeExperimental.Checked) { 'Experimental' } else { 'Creator' }
    $isExp = ($modeStr -eq 'Experimental')

    foreach ($ctl in @($cmbVendor, $cmbSeries, $cmbModel, $btnResetAuto, $pnlRam, $chkFrameGen)) {
        $ctl.Enabled = $isExp
    }

    $mIdx = $cmbModel.SelectedIndex
    $entry = if ($mIdx -ge 0 -and $mIdx -lt $uiState.ModelItems.Count) { $uiState.ModelItems[$mIdx] } else { $autoGpuEntry }
    $uiState.CurrentEntry = $entry
    $isAutoCard = ($entry.Id -eq $autoGpuEntry.Id)
    $effVram = if ($isAutoCard -and $hw.VramGb -ge 4) { $hw.VramGb } else { $entry.VramGb }
    $ramTier = & $getSelectedRamTierGb

    $plan = New-WizardProfilePlan -Hw $hw -ProfileMode $modeStr -GpuEntry $entry -EffectiveVramGb $effVram -UsingAutoVram $isAutoCard -SelectedRamTierGb $ramTier -EnableFrameGen $chkFrameGen.Checked -IncludeF1Settings $chkWriteF1.Checked
    $uiState.CurrentPlan = $plan

    if ($plan.PagefileCritical) {
        $lblPagefileBanner.Text = $plan.PagefileWarning
        $lblPagefileBanner.BackColor = [System.Drawing.Color]::FromArgb(255, 235, 235)
        $lblPagefileBanner.ForeColor = [System.Drawing.Color]::FromArgb(165, 20, 20)
    } elseif ($plan.PagefileWarning) {
        $lblPagefileBanner.Text = $plan.PagefileWarning
        $lblPagefileBanner.BackColor = [System.Drawing.Color]::FromArgb(255, 248, 225)
        $lblPagefileBanner.ForeColor = [System.Drawing.Color]::FromArgb(130, 80, 0)
    } else {
        $lblPagefileBanner.Text = T `
            "Memory & Pagefile OK: System Commit Limit = $($hw.CommitLimitGiB.ToString($inv)) GB (>= 32 GB). Remember: run Warm-Shaders.cmd once before playing!" `
            "Память и подкачка в норме: Commit Limit = $($hw.CommitLimitGiB.ToString($inv)) ГБ (>= 32 ГБ). Не забудьте один раз запустить Warm-Shaders.cmd перед игрой!"
        $lblPagefileBanner.BackColor = [System.Drawing.Color]::FromArgb(232, 245, 233)
        $lblPagefileBanner.ForeColor = [System.Drawing.Color]::FromArgb(25, 105, 44)
    }

    $txtPreview.Text = $plan.CombinedPreview
    $txtPreview.SelectionStart = 0
    $txtPreview.ScrollToCaret()
}

$populateModels = {
    param([string]$TargetModelId = "")
    $vKey = & $getSelectedVendorKey
    $sName = [string]$cmbSeries.SelectedItem
    $models = @($Script:GpuCatalog | Where-Object { $_.Vendor -eq $vKey -and $_.Series -eq $sName })
    $uiState.ModelItems = $models
    $cmbModel.BeginUpdate(); $cmbModel.Items.Clear()
    $pickIdx = 0
    for ($i = 0; $i -lt $models.Count; $i++) {
        [void]$cmbModel.Items.Add($models[$i].Label)
        if ($TargetModelId -and $models[$i].Id -eq $TargetModelId) { $pickIdx = $i }
    }
    if ($cmbModel.Items.Count -gt 0) { $cmbModel.SelectedIndex = $pickIdx }
    $cmbModel.EndUpdate()
}

$populateSeries = {
    param([string]$TargetSeries = "", [string]$TargetModelId = "")
    $vKey = & $getSelectedVendorKey
    $sList = $Script:SeriesByVendor[$vKey]
    $cmbSeries.BeginUpdate(); $cmbSeries.Items.Clear()
    $pickIdx = 0
    for ($i = 0; $i -lt $sList.Count; $i++) {
        [void]$cmbSeries.Items.Add($sList[$i])
        if ($TargetSeries -and $sList[$i] -eq $TargetSeries) { $pickIdx = $i }
    }
    if ($cmbSeries.Items.Count -gt 0) { $cmbSeries.SelectedIndex = $pickIdx }
    $cmbSeries.EndUpdate()
    & $populateModels -TargetModelId $TargetModelId
}

$applySelectionToControls = {
    param($GpuEntry, [int]$RamTier)
    $uiState.SuppressEvents = $true
    try {
        $cmbVendor.SelectedIndex = if ($GpuEntry.Vendor -eq 'AMD') { 1 } else { 0 }
        & $populateSeries -TargetSeries $GpuEntry.Series -TargetModelId $GpuEntry.Id
        if ($ramRadios.ContainsKey($RamTier)) { $ramRadios[$RamTier].Checked = $true } else { $ramRadios[32].Checked = $true }
    } finally {
        $uiState.SuppressEvents = $false
    }
    & $refreshPreview
}

$btnLang.Add_Click({
    $Script:CurLang = if ($Script:CurLang -eq 'ru') { 'en' } else { 'ru' }
    & $applyLanguageText
    & $refreshPreview
})
$rbModeCreator.Add_CheckedChanged({ if ($this.Checked) { & $refreshPreview } })
$rbModeExperimental.Add_CheckedChanged({ if ($this.Checked) { & $refreshPreview } })
$chkFrameGen.Add_CheckedChanged({ & $refreshPreview })
$chkWriteF1.Add_CheckedChanged({ & $refreshPreview })
$cmbVendor.Add_SelectedIndexChanged({
    if ($uiState.SuppressEvents) { return }
    $uiState.SuppressEvents = $true
    try {
        $vKey = & $getSelectedVendorKey
        & $populateSeries -TargetSeries $(if ($vKey -eq 'AMD') { 'RX 6000' } else { 'RTX 30xx' }) -TargetModelId $(if ($vKey -eq 'AMD') { 'rx6600_8g' } else { 'rtx3060_12g' })
    } finally { $uiState.SuppressEvents = $false }
    & $refreshPreview
})
$cmbSeries.Add_SelectedIndexChanged({
    if ($uiState.SuppressEvents) { return }
    $uiState.SuppressEvents = $true
    try { & $populateModels -TargetModelId '' } finally { $uiState.SuppressEvents = $false }
    & $refreshPreview
})
$cmbModel.Add_SelectedIndexChanged({ & $refreshPreview })
foreach ($rb in $ramRadios.Values) { $rb.Add_CheckedChanged({ if ($this.Checked) { & $refreshPreview } }) }
$btnResetAuto.Add_Click({ & $applySelectionToControls -GpuEntry $autoGpuEntry -RamTier $autoRamTierGb })

$btnApply.Add_Click({
    if ($null -eq $uiState.CurrentPlan) { & $refreshPreview }
    try {
        $saved = Save-WizardProfile -RootDir $RootDir -Plan $uiState.CurrentPlan
        $f1Line = if ($saved.F1Path) { "`r`n- $($saved.F1Path)" } else { '' }
        $msg = T `
            "Profile [$($uiState.CurrentPlan.ProfileMode)] saved:`r`n- $($saved.OverridesPath)$f1Line`r`n`r`nOld files were backed up to .bak. You can always restore Creator's Config anytime by re-running Setup-VIctory.cmd!" `
            "Профиль [$($uiState.CurrentPlan.ProfileMode)] сохранён:`r`n- $($saved.OverridesPath)$f1Line`r`n`r`nСтарые файлы сохранены в .bak. Вы всегда можете вернуть профиль создателя, открыв Setup-VIctory.cmd заново!"
        [System.Windows.Forms.MessageBox]::Show($form, $msg, 'Victory Hydra 3.0', [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Information) | Out-Null
        $form.DialogResult = [System.Windows.Forms.DialogResult]::OK
        $form.Close()
    } catch {
        [System.Windows.Forms.MessageBox]::Show($form, $_.Exception.Message, 'Victory Hydra 3.0', [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Error) | Out-Null
    }
})

$btnRestore.Add_Click({
    $creatorEntry = $Script:GpuCatalog | Where-Object { $_.Id -eq 'rtx3060_12g' } | Select-Object -First 1
    $cPlan = New-WizardProfilePlan -Hw $hw -ProfileMode 'Creator' -GpuEntry $creatorEntry -EffectiveVramGb 12 -UsingAutoVram $false -SelectedRamTierGb 32 -EnableFrameGen $false -IncludeF1Settings $true
    try {
        $saved = Save-WizardProfile -RootDir $RootDir -Plan $cPlan
        $msg = T `
            "Creator's Verified Config has been restored!`r`n- $($saved.OverridesPath)`r`n- $($saved.F1Path)`r`n`r`nPrevious configs backed up to .bak." `
            "Оригинальный профиль создателя восстановлен!`r`n- $($saved.OverridesPath)`r`n- $($saved.F1Path)`r`n`r`nПредыдущие файлы сохранены в .bak."
        [System.Windows.Forms.MessageBox]::Show($form, $msg, 'Victory Hydra 3.0', [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Information) | Out-Null
        $form.DialogResult = [System.Windows.Forms.DialogResult]::OK
        $form.Close()
    } catch {
        [System.Windows.Forms.MessageBox]::Show($form, $_.Exception.Message, 'Victory Hydra 3.0', [System.Windows.Forms.MessageBoxButtons]::OK, [System.Windows.Forms.MessageBoxIcon]::Error) | Out-Null
    }
})

$btnKeepDefault.Add_Click({ $form.DialogResult = [System.Windows.Forms.DialogResult]::Cancel; $form.Close() })

$btnDiag.Add_Click({
    if (-not (Test-Path -LiteralPath $supportScriptPath)) { return }
    try {
        $form.Cursor = [System.Windows.Forms.Cursors]::WaitCursor
        $zipPath = & $supportScriptPath -RootDir $RootDir -GameDir $GameDir -Quiet -PassThru | Select-Object -Last 1
        $form.Cursor = [System.Windows.Forms.Cursors]::Default
        $ans = [System.Windows.Forms.MessageBox]::Show($form, (T "Support bundle created:`r`n$zipPath`r`nOpen in Explorer?" "Архив диагностики создан:`r`n$zipPath`r`nОткрыть в Проводнике?"), 'Victory Hydra 3.0', [System.Windows.Forms.MessageBoxButtons]::YesNo, [System.Windows.Forms.MessageBoxIcon]::Information)
        if ($ans -eq [System.Windows.Forms.DialogResult]::Yes -and $zipPath -and (Test-Path -LiteralPath $zipPath)) {
            Start-Process -FilePath 'explorer.exe' -ArgumentList "/select,`"$zipPath`""
        }
    } catch {
        $form.Cursor = [System.Windows.Forms.Cursors]::Default
    }
})

& $applyLanguageText
& $applySelectionToControls -GpuEntry $selectedEntry -RamTier $selectedRamTier

[void]$form.ShowDialog()
$form.Dispose()
exit 0
