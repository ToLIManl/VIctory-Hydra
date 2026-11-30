param([string]$GameDir = "")

# Hardware auto-tune for Play-VIctory.cmd. Prints VICTORY_*=value lines on stdout (the launcher applies them only
# when the variable is not already set) and a human-readable summary on the host. Skip with VICTORY_AUTOTUNE=0.
#
# Provenance: the 12-thread / HDD / 12 GB row is the reference rig (RTX 3060 12 GB, Ryzen 5 5600X, HDD) and was
# measured. The other tiers are extrapolations from it and have NOT been measured on that hardware.

$ErrorActionPreference = 'SilentlyContinue'
$out = [ordered]@{}

# --- CPU: logical threads -> submission / translation workers ------------------------------------------------
$logical = [int]$env:NUMBER_OF_PROCESSORS
if ($logical -lt 2) { $logical = 8 }
if ($logical -ge 20)     { $cpu = @{ thin = 6; land = 4; view = 6; pipe = 6; tier = 'high (20+ threads)' } }
elseif ($logical -ge 16) { $cpu = @{ thin = 6; land = 4; view = 5; pipe = 5; tier = 'high (16-19 threads)' } }
elseif ($logical -ge 12) { $cpu = @{ thin = 4; land = 3; view = 4; pipe = 4; tier = 'reference (12-15 threads)' } }
elseif ($logical -ge 8)  { $cpu = @{ thin = 3; land = 2; view = 3; pipe = 3; tier = 'mid (8-11 threads)' } }
else                     { $cpu = @{ thin = 2; land = 2; view = 2; pipe = 2; tier = 'low (<8 threads)' } }
$out['VICTORY_THIN_THREADS']     = $cpu.thin
$out['VICTORY_LAND_THREADS']     = $cpu.land
$out['VICTORY_VIEW_THREADS']     = $cpu.view
$out['VICTORY_PIPELINE_WORKERS'] = $cpu.pipe

# --- Storage: HDD vs SSD of the game drive -> streaming workers ----------------------------------------------
$media = 'Unknown'
if ($GameDir -and (Test-Path $GameDir)) {
    $letter = (Get-Item $GameDir).PSDrive.Name
    if ($letter -and $letter.Length -eq 1) {
        # Seek-penalty query on the volume: works without admin rights and tells a spinning disk from flash.
        Add-Type -ErrorAction SilentlyContinue -TypeDefinition @'
using System; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class SeekPenalty {
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
  static extern SafeFileHandle CreateFile(string n, uint a, uint s, IntPtr sa, uint d, uint f, IntPtr t);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool DeviceIoControl(SafeFileHandle h, uint c, byte[] i, uint il, byte[] o, uint ol, out uint r, IntPtr ov);
  // 1 = incurs seek penalty (HDD), 0 = none (SSD), -1 = unknown
  public static int Query(char letter) {
    using (var h = CreateFile("\\\\.\\" + letter + ":", 0, 7, IntPtr.Zero, 3, 0, IntPtr.Zero)) {
      if (h.IsInvalid) return -1;
      byte[] q = new byte[12]; BitConverter.GetBytes(7).CopyTo(q, 0); // StorageDeviceSeekPenaltyProperty, PropertyStandardQuery
      byte[] o = new byte[12]; uint r;
      if (!DeviceIoControl(h, 0x2D1400, q, 12, o, 12, out r, IntPtr.Zero) || r < 12) return -1;
      return BitConverter.ToUInt32(o, 8) != 0 ? 1 : 0;
    }
  }
}
'@
        $sp = [SeekPenalty]::Query([char]$letter)
        if ($sp -eq 1) { $media = 'HDD' } elseif ($sp -eq 0) { $media = 'SSD' }
    }
}
switch ($media) {
    'HDD' { $out['VICTORY_DSTORAGE_WORKERS'] = 2; $out['VICTORY_DSTORAGE_DECODE_WORKERS'] = 2; $out['VICTORY_PIPELINE_LOWEST'] = 1; $out['VICTORY_TEXTURE_STAGE_MS'] = 12; $out['VICTORY_TEXSPK_PASS_MS'] = 12 }
    'SSD' { $out['VICTORY_DSTORAGE_WORKERS'] = 4; $out['VICTORY_DSTORAGE_DECODE_WORKERS'] = 4; $out['VICTORY_PIPELINE_LOWEST'] = 0 }
    default { $out['VICTORY_DSTORAGE_WORKERS'] = 3; $out['VICTORY_DSTORAGE_DECODE_WORKERS'] = 3; $out['VICTORY_PIPELINE_LOWEST'] = 0 }
}

# --- GPU: NVIDIA / AMD / Intel VRAM & vendor detection -> residency share & vendor guardrails ----------------
$vramMb = 0; $gpuName = 'unknown'; $vendor = 'UNKNOWN'
$smi = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
if ($smi) {
    $line = & $smi.Source --query-gpu=name,memory.total --format=csv,noheader,nounits 2>$null | Select-Object -First 1
    if ($line -match '^(.+),\s*(\d+)\s*$') {
        $gpuName = $Matches[1].Trim()
        $vramMb = [int]$Matches[2]
        $vendor = 'NVIDIA'
    }
}

if ($vendor -eq 'UNKNOWN') {
    # Map Registry HardwareInformation.qwMemorySize by MatchingDeviceId / DriverDesc (WMI AdapterRAM caps at 4 GiB)
    $regVramByDesc = @{}
    $regClass = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
    Get-ChildItem $regClass -ErrorAction SilentlyContinue | ForEach-Object {
        $p = Get-ItemProperty $_.PSPath -ErrorAction SilentlyContinue
        if ($p -and $p.DriverDesc -and $p.'HardwareInformation.qwMemorySize') {
            $mb = [int]([uint64]$p.'HardwareInformation.qwMemorySize' / 1MB)
            if ($mb -gt 0) { $regVramByDesc[$p.DriverDesc.Trim()] = $mb }
        }
    }
    $gpus = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Where-Object {
        $_.Name -and $_.Name -notmatch 'Microsoft Basic|Parsec|Virtual|Remote|Meta|Oculus'
    })
    $gpuVram = {
        param($g)
        $n = $g.Name.Trim()
        if ($regVramByDesc.ContainsKey($n)) { return [int]$regVramByDesc[$n] }
        if ($g.AdapterRAM) { return [int]([uint64]$g.AdapterRAM / 1MB) }
        return 0
    }
    $discrete = @($gpus | Where-Object { (& $gpuVram $_) -ge 2048 })
    $pool = if ($discrete.Count -gt 0) { $discrete } else { $gpus }
    $pick = $pool | Sort-Object @{
        Expression = {
            if ($_.Name -match 'NVIDIA|RTX|GTX') { 3 }
            elseif ($_.Name -match 'AMD|Radeon') { 2 }
            elseif ($_.Name -match 'Intel') { 1 }
            else { 0 }
        }; Descending = $true
    }, @{
        Expression = { & $gpuVram $_ }; Descending = $true
    } | Select-Object -First 1
    if ($pick) {
        $gpuName = $pick.Name.Trim()
        if ($gpuName -match 'NVIDIA|GeForce|RTX|GTX|Quadro') { $vendor = 'NVIDIA' }
        elseif ($gpuName -match 'AMD|Radeon|ATI') { $vendor = 'AMD' }
        elseif ($gpuName -match 'Intel|Arc|UHD|Iris') { $vendor = 'INTEL' }
        $vramMb = & $gpuVram $pick
    }
}

$out['VICTORY_GPU_VENDOR'] = $vendor
$note = ''
if ($vramMb -ge 11000) {
    $out['VICTORY_TEXTURE_ROOM_PERCENT'] = 88
} elseif ($vramMb -ge 7500) {
    $out['VICTORY_TEXTURE_ROOM_PERCENT'] = 78
    $out['VICTORY_CARD_BUFFERS_MB'] = 768
    $out['VICTORY_CARD_WINDOWS_MB'] = 512
} elseif ($vramMb -gt 0) {
    $out['VICTORY_TEXTURE_ROOM_PERCENT'] = 70
    $out['VICTORY_CARD_BUFFERS_MB'] = 512
    $out['VICTORY_CARD_WINDOWS_MB'] = 256
    $note = 'Under 8 GB VRAM: Play-VIctory-4GB.cmd is the better starting point.'
} else {
    # Conservative 8 GB fallback when VRAM size cannot be queried (never leave 12 GB defaults on unknown GPUs).
    $out['VICTORY_TEXTURE_ROOM_PERCENT'] = 78
    $out['VICTORY_CARD_BUFFERS_MB'] = 768
    $out['VICTORY_CARD_WINDOWS_MB'] = 512
    $note = 'VRAM size unknown: applied conservative 8 GB budget (override in victory.user.cmd if you have 12+ GB).'
}
if ($vendor -eq 'AMD') {
    # Avoid keeping AMD's async compute queue busy between submissions if not explicitly requested.
    $out['VICTORY_CARD_AWAKE'] = 0
}

# --- Host RAM: avoid frequent 1.5 GB pipeline-library disk flushes on 16 GB systems --------------------------
$ramGb = 0
$cs = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue
if ($cs -and $cs.TotalPhysicalMemory) {
    $ramGb = [int][math]::Round([double]$cs.TotalPhysicalMemory / 1GB)
}
if ($ramGb -gt 0 -and $ramGb -le 18) {
    $out['VICTORY_LIBRARY_SAVE_S'] = 600
    $out['VICTORY_WINDOW_KB'] = 1024
    $out['VICTORY_WINDOW_TAILS'] = 1
    $out['VICTORY_ALLOCATOR_TRIM'] = 1
    $out['VICTORY_ALLOCATOR_TRIM_S'] = 30
    $ramNote = '16 GB RAM detected: 1024 KB upload windows + tails, staggered 30s allocator trim, and 600s library saves enabled to trim host RAM (set a 32+ GB pagefile on SSD if textures stall).'
    $note = if ($note) { "$note $ramNote" } else { $ramNote }
}

foreach ($k in $out.Keys) { Write-Output ("{0}={1}" -f $k, $out[$k]) }

[Console]::Error.WriteLine(("autotune: {0} logical threads -> {1}; RAM: {2} GB; game drive: {3}; GPU: {4} [{5}] ({6} MB)" -f $logical, $cpu.tier, $ramGb, $media, $gpuName, $vendor, $vramMb))
if ($note) { [Console]::Error.WriteLine("autotune: " + $note) }
