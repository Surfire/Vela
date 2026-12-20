# Shared pure-ASCII PowerShell helpers for Vela same-machine Windows host shootout.
# Never hardcode usernames, IPs, hostnames, or private repository names.

Set-StrictMode -Version Latest

function Assert-SafeWorkDir {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path
    )
    if ([string]::IsNullOrWhiteSpace($Path)) {
        throw "WorkDir must not be empty."
    }
    $full = [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    $root = [System.IO.Path]::GetPathRoot($full).TrimEnd('\', '/')
    if ([string]::Equals($full, $root, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "Refusing to operate on drive root: $full"
    }
    $forbidden = @(
        $env:SystemRoot,
        $env:ProgramFiles,
        ${env:ProgramFiles(x86)},
        $env:ProgramData,
        $env:USERPROFILE,
        $env:LOCALAPPDATA,
        $env:APPDATA
    ) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) } | ForEach-Object {
        [System.IO.Path]::GetFullPath($_).TrimEnd('\', '/')
    }
    foreach ($f in $forbidden) {
        if ([string]::Equals($full, $f, [System.StringComparison]::OrdinalIgnoreCase)) {
            throw "Refusing to operate on protected system directory: $full"
        }
    }
    return $full
}

function Ensure-BenchWorkspace {
    param(
        [Parameter(Mandatory = $true)]
        [string]$WorkDir
    )
    $safe = Assert-SafeWorkDir -Path $WorkDir
    if (-not (Test-Path -LiteralPath $safe)) {
        New-Item -ItemType Directory -Path $safe -Force | Out-Null
    }
    $marker = Join-Path $safe '.vela-bench-workspace'
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) {
        Set-Content -LiteralPath $marker -Value 'vela-shootout-workspace-v1' -Encoding Ascii
    }
    return $safe
}

function Get-DirectorySizeMb {
    param(
        [Parameter(Mandatory = $true)]
        [string]$DirectoryPath
    )
    if (-not (Test-Path -LiteralPath $DirectoryPath -PathType Container)) {
        return $null
    }
    $sum = (Get-ChildItem -LiteralPath $DirectoryPath -Recurse -File -Force -ErrorAction SilentlyContinue |
        Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) {
        $sum = 0
    }
    return [math]::Round(([double]$sum / 1MB), 2)
}

function Get-FileSizeMb {
    param(
        [Parameter(Mandatory = $true)]
        [string]$FilePath
    )
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) {
        return $null
    }
    $len = (Get-Item -LiteralPath $FilePath -ErrorAction Stop).Length
    return [math]::Round(([double]$len / 1MB), 2)
}

function Get-ServiceBaselineSnapshot {
    param(
        [string[]]$ServiceNames = @('VelaHostService', 'SunshineService', 'RustDesk', 'Parsec')
    )
    $snap = @{}
    foreach ($name in $ServiceNames) {
        $svc = Get-Service -Name $name -ErrorAction SilentlyContinue
        if ($null -ne $svc) {
            $snap[$name] = [ordered]@{
                installed = $true
                status    = $svc.Status.ToString()
                startType = $svc.StartType.ToString()
            }
        } else {
            $snap[$name] = [ordered]@{
                installed = $false
                status    = 'NotInstalled'
                startType = 'None'
            }
        }
    }
    return $snap
}

function Get-PrivateWorkingSetMiB {
    param(
        [Parameter(Mandatory = $true)]
        [int[]]$ProcessIds
    )
    $totalBytes = [double]0
    $method = 'WorkingSet64_fallback'
    $counterOk = $false
    try {
        $samples = Get-Counter '\Process(*)\ID Process', '\Process(*)\Working Set - Private' -ErrorAction Stop
        $idMap = @{}
        $wsMap = @{}
        foreach ($s in $samples.CounterSamples) {
            if ($s.Path -like '*\id process') {
                $idMap[$s.InstanceName] = [int]$s.CookedValue
            } elseif ($s.Path -like '*\working set - private') {
                $wsMap[$s.InstanceName] = [double]$s.CookedValue
            }
        }
        foreach ($inst in $idMap.Keys) {
            if ($ProcessIds -contains $idMap[$inst] -and $wsMap.ContainsKey($inst)) {
                $totalBytes += $wsMap[$inst]
                $counterOk = $true
            }
        }
        if ($counterOk) {
            $method = 'perf_counter_working_set_private'
        }
    } catch {
        $counterOk = $false
    }
    if (-not $counterOk) {
        foreach ($procId in $ProcessIds) {
            $p = Get-Process -Id $procId -ErrorAction SilentlyContinue
            if ($null -ne $p) {
                $totalBytes += [double]$p.PrivateMemorySize64
            }
        }
        $method = 'PrivateMemorySize64_fallback'
    }
    return [ordered]@{
        mib    = [math]::Round(($totalBytes / 1MB), 2)
        method = $method
    }
}

function Measure-ProcessIdleWindow {
    param(
        [Parameter(Mandatory = $true)]
        [string[]]$ProcessNames,
        [int]$DurationSec = 60
    )
    $cores = [math]::Max(1, [Environment]::ProcessorCount)
    $startProcs = @()
    foreach ($name in $ProcessNames) {
        $found = @(Get-Process -Name $name -ErrorAction SilentlyContinue)
        if ($found.Count -gt 0) {
            $startProcs += $found
        }
    }
    if ($startProcs.Count -eq 0) {
        return $null
    }
    $startCpu = [double]0
    $pids = @()
    foreach ($p in $startProcs) {
        $pids += $p.Id
        try { $startCpu += [double]$p.TotalProcessorTime.TotalSeconds } catch {}
    }
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds ([math]::Max(1, $DurationSec))
    $sw.Stop()
    $elapsed = [math]::Max(0.1, $sw.Elapsed.TotalSeconds)

    $endCpu = [double]0
    $endPids = @()
    foreach ($name in $ProcessNames) {
        foreach ($p in @(Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            $endPids += $p.Id
            try { $endCpu += [double]$p.TotalProcessorTime.TotalSeconds } catch {}
        }
    }
    $cpuDelta = [math]::Max(0.0, ($endCpu - $startCpu))
    $cpuPct = [math]::Round((($cpuDelta / ($elapsed * $cores)) * 100.0), 3)
    $mem = Get-PrivateWorkingSetMiB -ProcessIds ($endPids | Sort-Object -Unique)

    return [ordered]@{
        duration_sec        = [math]::Round($elapsed, 2)
        logical_cores       = $cores
        process_count       = @($endPids | Sort-Object -Unique).Count
        idle_cpu_pct        = $cpuPct
        idle_private_ws_mib = $mem.mib
        memory_method       = $mem.method
    }
}

function Write-JsonUtf8NoBom {
    param(
        [Parameter(Mandatory = $true)]
        [string]$Path,
        [Parameter(Mandatory = $true)]
        [object]$Data
    )
    $parent = Split-Path -Parent $Path
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    $json = $Data | ConvertTo-Json -Depth 12
    $enc = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $json + "`n", $enc)
}

function Write-Sha256Sums {
    param(
        [Parameter(Mandatory = $true)]
        [string]$RootDir,
        [string]$ManifestName = 'SHA256SUMS.txt'
    )
    $root = [System.IO.Path]::GetFullPath($RootDir).TrimEnd('\', '/')
    $files = Get-ChildItem -LiteralPath $root -Recurse -File -Force |
        Where-Object { $_.Name -ne $ManifestName } |
        Sort-Object { $_.FullName }
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($f in $files) {
        $rel = $f.FullName.Substring($root.Length + 1).Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $lines.Add("$hash  $rel")
    }
    $enc = New-Object System.Text.UTF8Encoding($false)
    $outPath = Join-Path $root $ManifestName
    [System.IO.File]::WriteAllText($outPath, (($lines -join "`n") + "`n"), $enc)
    return $outPath
}
