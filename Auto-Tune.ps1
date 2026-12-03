param(
    [string]$GameDir = ""
)

$ErrorActionPreference = 'SilentlyContinue'

# 1. Physical RAM (GiB)
$ramBytes = (Get-CimInstance -ClassName Win32_ComputerSystem).TotalPhysicalMemory
$ramGb = if ($ramBytes) { [int][math]::Round($ramBytes / 1GB) } else { 32 }

# 2. CPU Logical Threads & Name
$threads = [Environment]::ProcessorCount
$cpuName = ((Get-CimInstance -ClassName Win32_Processor | Select-Object -First 1).Name)
if (-not $cpuName) { $cpuName = "$threads-thread CPU" }
$cpuName = $cpuName.Trim()

# 3. Discrete GPU Name & Exact 64-bit VRAM (GiB) from Windows display registry
$gpuName = "Unknown GPU"
$vramGb = 12
$regPath = 'HKLM:\SYSTEM\ControlSet001\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0*'
$gpus = Get-ItemProperty -Path $regPath -ErrorAction SilentlyContinue |
    Where-Object { $_.DriverDesc -and $_.'HardwareInformation.qwMemorySize' } |
    ForEach-Object {
        $raw = $_.'HardwareInformation.qwMemorySize'
        $bytes = if ($raw -is [byte[]]) { [BitConverter]::ToUInt64($raw, 0) } else { [uint64]$raw }
        $gb = [int][math]::Round($bytes / 1GB)
        $isDiscrete = ($_.DriverDesc -match 'NVIDIA|GeForce|Radeon RX|RTX|GTX|Arc')
        [PSCustomObject]@{ Name = [string]$_.DriverDesc; VramGb = $gb; Discrete = $isDiscrete }
    } |
    Sort-Object @{ Expression = 'Discrete'; Descending = $true }, @{ Expression = 'VramGb'; Descending = $true }

if ($gpus) {
    $best = $gpus | Select-Object -First 1
    $gpuName = $best.Name.Trim()
    if ($best.VramGb -ge 4) { $vramGb = $best.VramGb }
}

# 4. Game Drive Media Type (SSD / HDD — works without Admin via CIM Storage / Win32_DiskDrive)
$driveLetter = if ($GameDir -and $GameDir.Length -ge 1) { $GameDir.Substring(0, 1).ToUpper() } else { "C" }
$mediaType = "Unknown"
try {
    $ld = Get-CimInstance -Query "ASSOCIATORS OF {Win32_LogicalDisk.DeviceID='${driveLetter}:'} WHERE AssocClass=Win32_LogicalDiskToPartition"
    if ($ld) {
        $diskIdx = [int]$ld[0].DiskIndex
        $msft = Get-CimInstance -Namespace root\Microsoft\Windows\Storage -ClassName MSFT_PhysicalDisk |
            Where-Object { [int]$_.DeviceId -eq $diskIdx } | Select-Object -First 1
        if ($msft) {
            if ($msft.MediaType -eq 3 -or ($msft.SpindleSpeed -gt 0 -and $msft.SpindleSpeed -lt 4294967295)) {
                $mediaType = "HDD"
            } elseif ($msft.MediaType -eq 4 -or $msft.SpindleSpeed -eq 0) {
                $mediaType = "SSD"
            }
        }
        if ($mediaType -eq "Unknown") {
            $dd = Get-CimInstance -ClassName Win32_DiskDrive | Where-Object { [int]$_.Index -eq $diskIdx } | Select-Object -First 1
            if ($dd -and $dd.Model -match 'NVMe|SSD') { $mediaType = "SSD" }
        }
    }
} catch {}
$isHdd = ($mediaType -eq 'HDD')
$isSsd = ($mediaType -eq 'SSD')

# 5. Compute Golden-Middle Profile
# RAM tier -> RAGE 9 physical streaming pool & commit floor
if ($ramGb -le 18) {
    $streamPoolMb = 4608
    $commitFloorMb = 1024
    $sweepMs = 10000
} elseif ($ramGb -le 28) {
    $streamPoolMb = 5376
    $commitFloorMb = 1536
    $sweepMs = 12000
} else {
    $streamPoolMb = 0
    $commitFloorMb = 1536
    $sweepMs = 15000
}

# GPU VRAM tier -> VRAM window budget, idle recycle, resolution
if ($vramGb -le 8) {
    $windowMb = 1024
    $windowIdleMs = 15000
    $native1440 = 0
} elseif ($vramGb -le 12) {
    $windowMb = 3200
    $windowIdleMs = 20000
    $native1440 = 0
} elseif ($vramGb -le 18) {
    $windowMb = 3584
    $windowIdleMs = 0
    $native1440 = 1
} else {
    $windowMb = 5120
    $windowIdleMs = 0
    $native1440 = 1
}

# GPU Generation -> Frame Generation backend (RTX 40/50 = DLSS FG; RTX 20/30 = FSR 3 FG)
if ($gpuName -match 'RTX\s*(40|50)\d\d') {
    $dlssFg = 1
    $fsrFg = 0
    $fgLabel = "DLSS FG"
} else {
    $dlssFg = 0
    $fsrFg = 1
    $fgLabel = "FSR 3 FG"
}

# CPU Thread tier -> Pipeline & DirectStorage workers
if ($threads -le 8) {
    $pipeWorkers = 2
    $dsWorkers = 2
} elseif ($threads -le 14) {
    $pipeWorkers = 4
    $dsWorkers = 4
} else {
    $pipeWorkers = 6
    $dsWorkers = 6
}

# Storage tier -> SSD BCPack cache size & HDD serialization
if ($isSsd) {
    $cacheMb = 12288
    $hddSerialize = 0
    $driveLabel = "${driveLetter}: SSD"
} elseif ($isHdd) {
    $cacheMb = 20480
    $hddSerialize = 1
    $driveLabel = "${driveLetter}: HDD (20GB SSD cache)"
} else {
    $cacheMb = 20480
    $hddSerialize = $null
    $driveLabel = "${driveLetter}: Auto"
}

$poolLabel = if ($streamPoolMb -eq 0) { "Stock 6236MB" } else { "${streamPoolMb}MB" }
$summary = "$gpuName (${vramGb}GB) | ${threads}T CPU | ${ramGb}GB RAM | $driveLabel -> VRAMWin=${windowMb}MB, Pool=$poolLabel, Workers=$pipeWorkers, $fgLabel"

Write-Output "VICTORY_STREAM_POOL_MB=$streamPoolMb"
Write-Output "VICTORY_COMMIT_FLOOR_MB=$commitFloorMb"
Write-Output "VICTORY_SWEEP_EVERY_MS=$sweepMs"
Write-Output "VICTORY_CARD_WINDOWS_MB=$windowMb"
Write-Output "VICTORY_CARD_WINDOWS_IDLE_MS=$windowIdleMs"
Write-Output "VICTORY_NATIVE_1440P=$native1440"
Write-Output "VICTORY_FRAMEGEN=$dlssFg"
Write-Output "VICTORY_FSR_FRAMEGEN=$fsrFg"
Write-Output "VICTORY_PIPELINE_WORKERS=$pipeWorkers"
Write-Output "VICTORY_DSTORAGE_WORKERS=$dsWorkers"
Write-Output "VICTORY_BCPACK_CACHE_MB=$cacheMb"
if ($null -ne $hddSerialize) { Write-Output "VICTORY_DSTORAGE_HDD_SERIALIZE=$hddSerialize" }
Write-Output "VICTORY_AUTOTUNE_SUMMARY=$summary"
