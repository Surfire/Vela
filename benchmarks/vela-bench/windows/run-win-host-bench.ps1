# One-command Windows 11 host shootout collector (pure ASCII, zero auto-download).
# Safe by default: use -DryRun to inspect actions; requires -ConfirmLiveHost for real collection.
# Never hardcodes usernames, hostnames, IPs, or private paths.

[CmdletBinding()]
param(
    [string]$WorkDir = (Join-Path $env:TEMP 'vela-shootout-work'),
    [string]$OutDir = '',
    [string[]]$Candidates = @('vela', 'rustdesk', 'moonlight_sunshine', 'parsec', 'lianliankong'),
    [int]$IdleSeconds = 60,
    [string]$InstallerManifest = '',
    [switch]$DryRun,
    [switch]$ConfirmLiveHost
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

if (-not $DryRun -and -not $ConfirmLiveHost) {
    throw 'Safety guard: pass -DryRun to preview or -ConfirmLiveHost to execute live measurements on the Windows host.'
}

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $WorkDir 'out'
}

$candidateSpecs = @{
    vela = @{
        display_name = 'Vela v0.8.0-rc.2'
        process_names = @('vela-win')
        install_dirs = @(
            'C:\Program Files\Vela',
            (Join-Path $env:LOCALAPPDATA 'Programs\Vela')
        )
    }
    rustdesk = @{
        display_name = 'RustDesk'
        process_names = @('rustdesk')
        install_dirs = @('C:\Program Files\RustDesk')
    }
    moonlight_sunshine = @{
        display_name = 'Moonlight + Sunshine'
        process_names = @('sunshine', 'sunshinesvc')
        install_dirs = @('C:\Program Files\Sunshine')
    }
    parsec = @{
        display_name = 'Parsec'
        process_names = @('parsecd', 'pservice')
        install_dirs = @('C:\Program Files\Parsec')
    }
    lianliankong = @{
        display_name = 'LianLianKong'
        process_names = @('LianLianKong', 'llksvc')
        install_dirs = @(
            'C:\Program Files\LianLianKong',
            'C:\Program Files (x86)\LianLianKong'
        )
    }
}

$manifestData = @{}
if (-not [string]::IsNullOrWhiteSpace($InstallerManifest)) {
    if (-not (Test-Path -LiteralPath $InstallerManifest -PathType Leaf)) {
        throw "InstallerManifest not found: $InstallerManifest"
    }
    $parsed = Get-Content -LiteralPath $InstallerManifest -Raw | ConvertFrom-Json
    foreach ($prop in $parsed.PSObject.Properties) {
        $manifestData[$prop.Name] = $prop.Value
    }
}

if ($DryRun) {
    Write-Host '[vela-bench] DRY RUN (no host changes, no process probes executed)'
    Write-Host "[vela-bench] WorkDir=$WorkDir"
    Write-Host "[vela-bench] OutDir=$OutDir"
    Write-Host "[vela-bench] IdleSeconds=$IdleSeconds"
    Write-Host "[vela-bench] Candidates=$($Candidates -join ',')"
    foreach ($cid in $Candidates) {
        if (-not $candidateSpecs.ContainsKey($cid)) {
            throw "Unknown candidate id: $cid"
        }
        Write-Host "[vela-bench] Would inspect: $cid ($($candidateSpecs[$cid].display_name))"
    }
    exit 0
}

$safeWork = Ensure-BenchWorkspace -WorkDir $WorkDir
$safeOut = Assert-SafeWorkDir -Path $OutDir
$rawDir = Join-Path $safeOut 'raw'
New-Item -ItemType Directory -Path $rawDir -Force | Out-Null

# Snapshot pre-existing services BEFORE any test action so cleanup can verify zero regression.
$baselinePath = Join-Path $safeWork 'baseline_services.json'
$baselineServices = Get-ServiceBaselineSnapshot
Write-JsonUtf8NoBom -Path $baselinePath -Data $baselineServices

# Ensure temp-install ledger exists (never records pre-existing software).
$tempManifestPath = Join-Path $safeWork 'installed_temp_manifest.json'
if (-not (Test-Path -LiteralPath $tempManifestPath -PathType Leaf)) {
    Write-JsonUtf8NoBom -Path $tempManifestPath -Data @()
}

# Collect redacted hardware/OS specs (no hostname, username, IP, or serial).
$osInfo = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
$cpuInfo = Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
$gpuInfo = Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Select-Object -First 1
$hostSpec = [ordered]@{
    collected_at  = (Get-Date).ToUniversalTime().ToString('o')
    os_caption    = if ($osInfo) { $osInfo.Caption } else { 'Windows 11' }
    os_build      = if ($osInfo) { $osInfo.BuildNumber } else { 'unknown' }
    cpu_name      = if ($cpuInfo) { $cpuInfo.Name.Trim() } else { 'unknown' }
    logical_cores = [Environment]::ProcessorCount
    gpu_name      = if ($gpuInfo) { $gpuInfo.Name.Trim() } else { 'unknown' }
}
Write-JsonUtf8NoBom -Path (Join-Path $safeOut 'host_spec_redacted.json') -Data $hostSpec

foreach ($cid in $Candidates) {
    if (-not $candidateSpecs.ContainsKey($cid)) {
        throw "Unknown candidate id: $cid"
    }
    $spec = $candidateSpecs[$cid]
    $override = if ($manifestData.ContainsKey($cid)) { $manifestData[$cid] } else { $null }

    $installerMb = $null
    if ($override -and $override.installer_path) {
        $installerMb = Get-FileSizeMb -FilePath $override.installer_path
    }

    $installDir = $null
    if ($override -and $override.install_dir -and (Test-Path -LiteralPath $override.install_dir -PathType Container)) {
        $installDir = $override.install_dir
    } else {
        foreach ($d in $spec.install_dirs) {
            if (-not [string]::IsNullOrWhiteSpace($d) -and (Test-Path -LiteralPath $d -PathType Container)) {
                $installDir = $d
                break
            }
        }
    }
    $installedMb = if ($installDir) { Get-DirectorySizeMb -DirectoryPath $installDir } else { $null }

    $version = 'unknown'
    if ($override -and $override.version) {
        $version = [string]$override.version
    } elseif ($installDir) {
        $exe = Get-ChildItem -LiteralPath $installDir -Filter '*.exe' -File -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($exe -and $exe.VersionInfo -and $exe.VersionInfo.ProductVersion) {
            $version = $exe.VersionInfo.ProductVersion.Trim()
        }
    }

    $idle = Measure-ProcessIdleWindow -ProcessNames $spec.process_names -DurationSec $IdleSeconds

    $record = [ordered]@{
        id           = $cid
        display_name = $spec.display_name
        version      = $version
        collected_at = (Get-Date).ToUniversalTime().ToString('o')
        footprint    = [ordered]@{
            installer_mb = if ($null -ne $installerMb) {
                [ordered]@{ value = $installerMb; unit = 'MB'; status = 'measured'; source = 'win-host-bench'; note = '' }
            } else {
                [ordered]@{ value = $null; unit = 'MB'; status = 'na'; source = ''; note = 'installer_path not provided' }
            }
            installed_dir_mb = if ($null -ne $installedMb) {
                [ordered]@{ value = $installedMb; unit = 'MB'; status = 'measured'; source = 'win-host-bench'; note = '' }
            } else {
                [ordered]@{ value = $null; unit = 'MB'; status = 'na'; source = ''; note = 'install_dir not found' }
            }
            idle_private_ws_mib = if ($null -ne $idle) {
                [ordered]@{ value = $idle.idle_private_ws_mib; unit = 'MiB'; status = 'measured'; source = $idle.memory_method; note = '' }
            } else {
                [ordered]@{ value = $null; unit = 'MiB'; status = 'na'; source = ''; note = 'process not running during idle probe' }
            }
            idle_cpu_60s_pct = if ($null -ne $idle) {
                [ordered]@{ value = $idle.idle_cpu_pct; unit = '%'; status = 'measured'; source = "win-host-bench-$($idle.duration_sec)s"; note = '' }
            } else {
                [ordered]@{ value = $null; unit = '%'; status = 'na'; source = ''; note = 'process not running during idle probe' }
            }
        }
        lan = [ordered]@{
            profile            = 'lan_1080p120'
            target_fps         = 120
            first_frame_ms     = [ordered]@{ value = $null; unit = 'ms'; status = 'manual'; source = ''; note = 'requires live client capture' }
            steady_fps         = [ordered]@{ value = $null; unit = 'fps'; status = 'manual'; source = ''; note = 'requires live client capture' }
            e2e_latency_p50_ms = [ordered]@{ value = $null; unit = 'ms'; status = 'manual'; source = ''; note = 'requires live client capture' }
            e2e_latency_p95_ms = [ordered]@{ value = $null; unit = 'ms'; status = 'manual'; source = ''; note = 'requires live client capture' }
            drop_pct           = [ordered]@{ value = $null; unit = '%'; status = 'manual'; source = ''; note = 'requires live client capture' }
        }
        weaknet = [ordered]@{
            profile            = 'weaknet_5m_100ms_3pct'
            target_fps         = 60
            first_frame_ms     = [ordered]@{ value = $null; unit = 'ms'; status = 'manual'; source = ''; note = 'requires controlled shaper run' }
            steady_fps         = [ordered]@{ value = $null; unit = 'fps'; status = 'manual'; source = ''; note = 'requires controlled shaper run' }
            e2e_latency_p50_ms = [ordered]@{ value = $null; unit = 'ms'; status = 'manual'; source = ''; note = 'requires controlled shaper run' }
            e2e_latency_p95_ms = [ordered]@{ value = $null; unit = 'ms'; status = 'manual'; source = ''; note = 'requires controlled shaper run' }
            drop_pct           = [ordered]@{ value = $null; unit = '%'; status = 'manual'; source = ''; note = 'requires controlled shaper run' }
        }
        evidence_files = @("raw/$cid.json")
    }

    Write-JsonUtf8NoBom -Path (Join-Path $rawDir "$cid.json") -Data $record
    Write-Host "[vela-bench] Collected $cid -> raw/$cid.json"
}

$manifestOut = Write-Sha256Sums -RootDir $safeOut
Write-Host "[vela-bench] Evidence sealed: $manifestOut"
