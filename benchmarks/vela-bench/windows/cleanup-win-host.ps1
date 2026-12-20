# Mandatory zero-garbage cleanup script for Windows 11 shootout host (pure ASCII).
# 1. Disconnects any active Vela benchmark tunnel (never uninstalls Vela).
# 2. Uninstalls ONLY temporary competitor apps listed in installed_temp_manifest.json.
# 3. Deletes the dedicated temporary WorkDir (requires .vela-bench-workspace marker).
# 4. Re-verifies pre-existing baseline services (e.g. VelaHostService) and zero Session-0 adb.exe.

[CmdletBinding()]
param(
    [string]$WorkDir = (Join-Path $env:TEMP 'vela-shootout-work'),
    [string]$ReportPath = '',
    [string]$TunnelDisconnectCmd = '',
    [string]$TunnelDisconnectArgs = '',
    [switch]$RestartVelaService,
    [switch]$KeepOutDir,
    [switch]$DryRun,
    [switch]$ConfirmLiveHost
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

if (-not $DryRun -and -not $ConfirmLiveHost) {
    throw 'Safety guard: pass -DryRun to preview or -ConfirmLiveHost to execute host cleanup.'
}

$safeWork = Assert-SafeWorkDir -Path $WorkDir
$marker = Join-Path $safeWork '.vela-bench-workspace'
$tempManifestPath = Join-Path $safeWork 'installed_temp_manifest.json'
$baselinePath = Join-Path $safeWork 'baseline_services.json'

if ($DryRun) {
    Write-Host '[vela-bench-cleanup] DRY RUN (zero destructive actions executed)'
    Write-Host "[vela-bench-cleanup] Would disconnect active Vela benchmark tunnel (cmd='$TunnelDisconnectCmd', restartService=$RestartVelaService)"
    Write-Host "[vela-bench-cleanup] Would uninstall entries listed in: $tempManifestPath"
    Write-Host "[vela-bench-cleanup] Would verify marker before removing: $marker"
    Write-Host "[vela-bench-cleanup] Would verify baseline services from: $baselinePath"
    exit 0
}

$issues = New-Object System.Collections.Generic.List[string]
$removedApps = New-Object System.Collections.Generic.List[string]
$tunnelAction = 'manual_client_disconnect_required'

# Step 1: Disconnect active Vela benchmark session/tunnel without uninstalling Vela.
# Note: vela-win.exe does not expose a bulk-disconnect CLI flag; never pass unverified flags.
if (-not [string]::IsNullOrWhiteSpace($TunnelDisconnectCmd)) {
    if (Test-Path -LiteralPath $TunnelDisconnectCmd -PathType Leaf) {
        $proc = Start-Process -FilePath $TunnelDisconnectCmd -ArgumentList $TunnelDisconnectArgs -Wait -PassThru -NoNewWindow
        if ($proc.ExitCode -eq 0) {
            $tunnelAction = 'disconnected_via_custom_cmd'
        } else {
            $tunnelAction = "custom_cmd_exit_$($proc.ExitCode)"
            $issues.Add("tunnel disconnect command failed (exit=$($proc.ExitCode))")
        }
    } else {
        $issues.Add("tunnel disconnect command not found: $TunnelDisconnectCmd")
        $tunnelAction = 'custom_cmd_missing'
    }
} elseif ($RestartVelaService) {
    $svc = Get-Service -Name 'VelaHostService' -ErrorAction SilentlyContinue
    if ($null -ne $svc) {
        Restart-Service -Name 'VelaHostService' -Force
        (Get-Service -Name 'VelaHostService').WaitForStatus('Running', [TimeSpan]::FromSeconds(15))
        $tunnelAction = 'vela_service_restarted'
    } else {
        $tunnelAction = 'vela_service_not_installed'
    }
}

# Step 2: Stop & uninstall ONLY temporary competitors recorded in installed_temp_manifest.json.
if (Test-Path -LiteralPath $tempManifestPath -PathType Leaf) {
    $entries = @(Get-Content -LiteralPath $tempManifestPath -Raw | ConvertFrom-Json)
    foreach ($entry in $entries) {
        if ($null -eq $entry) { continue }
        $name = [string]$entry.name
        if ($entry.process_names) {
            foreach ($pn in @($entry.process_names)) {
                Get-Process -Name ([string]$pn) -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
            }
        }
        $cmd = [string]$entry.uninstall_cmd
        $argsList = if ($entry.uninstall_args) { [string]$entry.uninstall_args } else { '' }
        if (-not [string]::IsNullOrWhiteSpace($cmd) -and (Test-Path -LiteralPath $cmd -PathType Leaf)) {
            $proc = Start-Process -FilePath $cmd -ArgumentList $argsList -Wait -PassThru -NoNewWindow
            if ($proc.ExitCode -ne 0) {
                $issues.Add("uninstall failed for $name (exit=$($proc.ExitCode))")
            } else {
                $removedApps.Add($name)
            }
        } elseif (-not [string]::IsNullOrWhiteSpace($name)) {
            $issues.Add("missing uninstaller path for temp app: $name")
        }
    }
}

# Step 3: Verify pre-existing services remain intact (especially VelaHostService).
$serviceChecks = @{}
if (Test-Path -LiteralPath $baselinePath -PathType Leaf) {
    $baseline = Get-Content -LiteralPath $baselinePath -Raw | ConvertFrom-Json
    $current = Get-ServiceBaselineSnapshot -ServiceNames @($baseline.PSObject.Properties.Name)
    foreach ($prop in $baseline.PSObject.Properties) {
        $svcName = $prop.Name
        $before = $prop.Value
        $after = $current[$svcName]
        $ok = $true
        if ($before.installed -and $before.status -eq 'Running' -and $after.status -ne 'Running') {
            $ok = $false
            $issues.Add("baseline service regression: $svcName was Running, now $($after.status)")
        }
        $serviceChecks[$svcName] = [ordered]@{
            before = $before.status
            after  = $after.status
            ok     = $ok
        }
    }
} else {
    $curVela = Get-Service -Name 'VelaHostService' -ErrorAction SilentlyContinue
    $status = if ($curVela) { $curVela.Status.ToString() } else { 'NotInstalled' }
    $serviceChecks['VelaHostService'] = [ordered]@{
        before = 'unknown'
        after  = $status
        ok     = $true
    }
}

# Step 4: Verify zero orphan adb.exe under Session 0 / SYSTEM.
$s0Adb = @(Get-CimInstance Win32_Process -Filter "Name='adb.exe'" -ErrorAction SilentlyContinue |
    Where-Object { [int]$_.SessionId -eq 0 })
if ($s0Adb.Count -gt 0) {
    $issues.Add("found $($s0Adb.Count) Session-0 adb.exe process(es)")
}

# Step 5: Remove temporary workspace ONLY when marker exists.
$removedWorkDir = $false
if (Test-Path -LiteralPath $safeWork -PathType Container) {
    if (-not (Test-Path -LiteralPath $marker -PathType Leaf)) {
        $issues.Add("refusing to delete WorkDir without .vela-bench-workspace marker: $safeWork")
    } elseif ($KeepOutDir) {
        Get-ChildItem -LiteralPath $safeWork -Force |
            Where-Object { $_.Name -ne 'out' -and $_.Name -ne '.vela-bench-workspace' } |
            Remove-Item -Recurse -Force -ErrorAction Stop
        $removedWorkDir = $false
    } else {
        Remove-Item -LiteralPath $safeWork -Recurse -Force -ErrorAction Stop
        $removedWorkDir = $true
    }
}

$report = [ordered]@{
    cleaned_at        = (Get-Date).ToUniversalTime().ToString('o')
    clean             = ($issues.Count -eq 0)
    tunnel_action     = $tunnelAction
    removed_temp_apps = @($removedApps)
    removed_work_dir  = $removedWorkDir
    session0_adb      = $s0Adb.Count
    service_checks    = $serviceChecks
    issues            = @($issues)
}

if (-not [string]::IsNullOrWhiteSpace($ReportPath)) {
    Write-JsonUtf8NoBom -Path $ReportPath -Data $report
}

Write-Host ($report | ConvertTo-Json -Depth 8)
if ($issues.Count -gt 0) {
    exit 1
}
exit 0
