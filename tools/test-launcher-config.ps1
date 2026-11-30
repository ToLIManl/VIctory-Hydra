param(
    [string]$SourceRoot = (Join-Path $PSScriptRoot '..'),
    [string]$ArtifactDir
)
$ErrorActionPreference = 'Stop'
$SourceRoot = [IO.Path]::GetFullPath($SourceRoot)
$tempBase = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$testRoot = Join-Path $tempBase ('hydra-launch-config-' + [Guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($testRoot) | Out-Null
$utf8 = New-Object Text.UTF8Encoding($false)
$unicode = ([char]0x6D4B).ToString() + [char]0x8BD5
$results = New-Object 'Collections.Generic.List[object]'

function New-Directory([string]$Path) {
    [IO.Directory]::CreateDirectory($Path) | Out-Null
    return $Path
}
function New-Cache([string]$Path) {
    New-Directory (Join-Path $Path 'pipelines') | Out-Null
    [IO.File]::WriteAllBytes((Join-Path $Path 'pipelines\known-pipelines.bin'), [byte[]]@())
    return $Path
}
function New-Game([string]$Path) {
    New-Directory $Path | Out-Null
    [IO.File]::WriteAllBytes((Join-Path $Path 'game_scarlett_master.exe'), [byte[]]@())
    return $Path
}
function Write-Config([string]$Path, [string]$Game, [string]$Cache) {
    New-Directory ([IO.Path]::GetDirectoryName($Path)) | Out-Null
    $text = "[paths]" + [Environment]::NewLine + "game_dir = '$Game'" +
        [Environment]::NewLine + "cache_dir = '$Cache'" + [Environment]::NewLine
    [IO.File]::WriteAllText($Path, $text, $utf8)
}
function Assert-Equal($Actual, $Expected, [string]$Label) {
    if ($Actual -cne $Expected) { throw "$Label expected <$Expected>, got <$Actual>" }
}
function Invoke-Launcher([string]$Script, [string]$Caller, [hashtable]$Environment) {
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $env:ComSpec
    $start.Arguments = '/d /s /c ""' + $Script + '" --launcher-test"'
    $start.WorkingDirectory = $Caller
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.RedirectStandardInput = $true
    foreach ($key in @($start.EnvironmentVariables.Keys)) {
        if ($key -like 'VICTORY_*') { $start.EnvironmentVariables.Remove($key) }
    }
    $start.EnvironmentVariables['VICTORY_AUTOTUNE'] = '0'
    $start.EnvironmentVariables['VICTORY_PIPELINE_WORKERS'] = '1'
    $start.EnvironmentVariables['VICTORY_GPU_VENDOR'] = 'AMD'
    foreach ($key in $Environment.Keys) { $start.EnvironmentVariables[$key] = $Environment[$key] }
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $start
    try {
        [void]$process.Start()
        $process.StandardInput.Close()
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(30000)) {
            $process.Kill()
            throw 'Launcher regression exceeded 30 seconds'
        }
        return [PSCustomObject]@{ ExitCode = $process.ExitCode; Stdout = $stdout.Result; Stderr = $stderr.Result }
    } finally {
        $process.Dispose()
    }
}

try {
    $probePath = Join-Path $testRoot 'probe.exe'
    $probe = @'
using System;
using System.Text;
internal static class HydraLauncherProbe
{
    private static void Write(string key, string value)
    {
        Console.WriteLine("PROBE_" + key + "=" +
            Convert.ToBase64String(Encoding.UTF8.GetBytes(value ?? "")));
    }
    public static int Main(string[] args)
    {
        for (int i = 0; i < args.Length; i++) Write("ARG_" + i, args[i]);
        foreach (string key in new[] { "VICTORY_CONFIG", "VICTORY_GAME_DIR", "VICTORY_CACHE_DIR" })
            Write(key, Environment.GetEnvironmentVariable(key));
        return 37;
    }
}
'@
    Add-Type -TypeDefinition $probe -OutputAssembly $probePath -OutputType ConsoleApplication

    $cases = @('external', 'relative', 'local-default', 'env-overrides', 'empty-selector',
               'no-config', 'missing-selected-file', 'config-exe-path')
    foreach ($case in $cases) {
        $caseRoot = New-Directory (Join-Path $testRoot $case)
        $launcher = New-Directory (Join-Path $caseRoot 'launcher')
        $caller = New-Directory (Join-Path $caseRoot 'unrelated-cwd')
        New-Directory (Join-Path $launcher 'scripts') | Out-Null
        New-Directory (Join-Path $launcher 'D3D12') | Out-Null
        foreach ($name in @('Play-VIctory.cmd', 'Warm-Shaders.cmd', 'scripts\shader-env.cmd')) {
            [IO.File]::Copy((Join-Path $SourceRoot $name), (Join-Path $launcher $name))
        }
        [IO.File]::Copy($probePath, (Join-Path $launcher 'victory.exe'))
        [IO.File]::WriteAllBytes((Join-Path $launcher 'D3D12\D3D12Core.dll'), [byte[]]@())
        $game = New-Game (Join-Path $caseRoot ('game files (' + $unicode + ')'))
        $cache = New-Cache (Join-Path $caseRoot ('cache files (' + $unicode + ')'))
        $wrongGame = New-Game (Join-Path $caseRoot 'other-game')
        $wrongCache = New-Cache (Join-Path $caseRoot 'other-cache')
        $config = Join-Path $caseRoot ("config files (" + $unicode + ")\user's [1].toml")
        $localConfig = Join-Path $launcher 'victory.toml'
        $environment = @{ LOCALAPPDATA = (Join-Path $caseRoot 'local-app-data') }
        $gameInConfig = $game
        if ($case -eq 'config-exe-path') { $gameInConfig = Join-Path $game 'game_scarlett_master.exe' }
        Write-Config $config $gameInConfig $cache
        Write-Config $localConfig $wrongGame $wrongCache
        $expectedConfig = $config
        $expectedGame = $game
        $expectedCache = $cache
        $environment['VICTORY_CONFIG'] = $config

        switch ($case) {
            'relative' {
                $expectedConfig = "..\config files (" + $unicode + ")\user's [1].toml"
                $environment['VICTORY_CONFIG'] = $expectedConfig
            }
            'local-default' {
                $environment.Remove('VICTORY_CONFIG')
                Write-Config $localConfig $game $cache
                $expectedConfig = $localConfig
            }
            'empty-selector' {
                $environment['VICTORY_CONFIG'] = ''
                Write-Config $localConfig $game $cache
                $expectedConfig = $localConfig
            }
            'env-overrides' {
                $expectedGame = New-Game (Join-Path $caseRoot "override game's files (test)")
                $expectedCache = New-Cache (Join-Path $caseRoot "override cache's files (test)")
                $environment['VICTORY_GAME_DIR'] = $expectedGame
                $environment['VICTORY_CACHE_DIR'] = $expectedCache
            }
            'no-config' {
                [IO.File]::Delete($localConfig)
                $environment.Remove('VICTORY_CONFIG')
                $environment['VICTORY_GAME_DIR'] = $game
                $expectedConfig = ''
                $expectedCache = New-Cache (Join-Path $environment.LOCALAPPDATA 'VIctory\cache-pareto')
            }
            'missing-selected-file' {
                $expectedConfig = Join-Path $caseRoot 'missing.toml'
                $environment['VICTORY_CONFIG'] = $expectedConfig
                $environment['VICTORY_GAME_DIR'] = $game
                $environment['VICTORY_CACHE_DIR'] = $cache
            }
        }

        foreach ($script in @('Play-VIctory.cmd', 'Warm-Shaders.cmd')) {
            $run = Invoke-Launcher (Join-Path $launcher $script) $caller $environment
            $failure = $null
            try {
                Assert-Equal $run.ExitCode 37 'runtime sentinel exit'
                $observed = @{}
                foreach ($line in ($run.Stdout -split '\r?\n')) {
                    if ($line -match '^PROBE_([^=]+)=(.*)$') {
                        $observed[$Matches[1]] = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Matches[2]))
                    }
                }
                Assert-Equal $observed.VICTORY_CONFIG $expectedConfig 'runtime config selector'
                Assert-Equal $observed.VICTORY_CACHE_DIR $expectedCache 'runtime cache directory'
                if ($script -eq 'Play-VIctory.cmd') {
                    Assert-Equal $observed.VICTORY_GAME_DIR $expectedGame 'runtime game directory'
                    $expectedArgs = @('run', (Join-Path $expectedGame 'game_scarlett_master.exe'),
                                      '--console', 'series-s', '--execute', '--launcher-test')
                } else {
                    $expectedWarmGame = ''
                    if ($environment.ContainsKey('VICTORY_GAME_DIR')) { $expectedWarmGame = $environment['VICTORY_GAME_DIR'] }
                    Assert-Equal $observed.VICTORY_GAME_DIR $expectedWarmGame 'warm game override'
                    $expectedArgs = @('warm', '--used', '--jobs', '1', '--launcher-test')
                }
                $actualArgs = @($observed.Keys | Where-Object { $_ -like 'ARG_*' } |
                    Sort-Object { [int]$_.Substring(4) } | ForEach-Object { $observed[$_] })
                Assert-Equal ($actualArgs -join [Environment]::NewLine) ($expectedArgs -join [Environment]::NewLine) 'runtime arguments'
            } catch { $failure = $_.Exception.Message }
            $results.Add([PSCustomObject]@{ Case = $case; Script = $script; Passed = ($null -eq $failure);
                Failure = $failure; ExitCode = $run.ExitCode; Stdout = $run.Stdout; Stderr = $run.Stderr })
            if ($failure) { Write-Host "FAIL $case / $script - $failure" }
            else { Write-Host "PASS $case / $script" }
        }
    }
    if ($ArtifactDir) {
        New-Directory $ArtifactDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $ArtifactDir 'results.json'), ($results | ConvertTo-Json -Depth 5), $utf8)
    }
    $failed = @($results | Where-Object { -not $_.Passed })
    if ($failed.Count) { throw "$($failed.Count) of $($results.Count) launcher cases failed" }
    Write-Host "PASS $($results.Count) launcher cases; synthetic runner only, no game or GPU."
} finally {
    $fullRoot = [IO.Path]::GetFullPath($testRoot)
    if (-not $fullRoot.StartsWith($tempBase, [StringComparison]::OrdinalIgnoreCase) -or
        [IO.Path]::GetFileName($fullRoot) -notlike 'hydra-launch-config-*') {
        throw 'Refusing cleanup outside the test temporary directory'
    }
    if (Test-Path -LiteralPath $fullRoot) { Remove-Item -LiteralPath $fullRoot -Recurse -Force }
}
