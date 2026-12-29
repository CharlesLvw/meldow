#Requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateRange(1,3600)][int]$Seconds = 120,
    [string]$OutFile = 'windows-samples.csv',
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
$invariant = [System.Globalization.CultureInfo]::InvariantCulture
$processorCount = [Environment]::ProcessorCount

function Select-TrialProcesses {
    param([object[]]$Processes, [int]$ServiceProcess)
    $selected = @{}
    foreach ($p in $Processes) {
        $name = [string]$p.Name
        $imagePath = [string]$p.ExecutablePath
        if ($name -notmatch '^meldow(?:-backend|-agent|-service|-crash-collector|-update-worker)?\.exe$') { continue }
        if ($imagePath -match '\\Meldow Test\\[^\\]+$' -or
            ($name -eq 'meldow-service.exe' -and $ServiceProcess -gt 0 -and $p.ProcessId -eq $ServiceProcess)) {
            $selected[[int]$p.ProcessId] = $p
        }
    }
    # A viewer can own several WebView2 children. Follow only this application's tree.
    do {
        $changed = $false
        foreach ($p in $Processes) {
            if ($p.Name -ne 'msedgewebview2.exe' -or $selected.ContainsKey([int]$p.ProcessId)) { continue }
            $parent = $selected[[int]$p.ParentProcessId]
            if ($null -ne $parent -and $parent.CreationDate -le $p.CreationDate) {
                $selected[[int]$p.ProcessId] = $p
                $changed = $true
            }
        }
    } while ($changed)
    return $selected
}

function Get-TrialProcesses {
    $filter = "Name LIKE 'meldow%.exe' OR Name='msedgewebview2.exe'"
    $fields = @('Name','ExecutablePath','ProcessId','ParentProcessId','CreationDate',
                'KernelModeTime','UserModeTime','WorkingSetSize')
    $processes = @(Get-CimInstance -ClassName Win32_Process -Filter $filter -Property $fields)
    $service = Get-CimInstance -ClassName Win32_Service -Filter "Name='MeldowTestInput'" -Property ProcessId -ErrorAction SilentlyContinue
    return Select-TrialProcesses -Processes $processes -ServiceProcess ([int]$service.ProcessId)
}

function Read-TrialCpuPackage {
    # Optional existing sensor provider. ACPI zones and motherboard temperatures do not measure the CPU package.
    foreach ($namespace in @('root/LibreHardwareMonitor','root/OpenHardwareMonitor')) {
        try {
            $sensors = @(Get-CimInstance -Namespace $namespace -ClassName Sensor -Filter "SensorType='Temperature'" `
                           -Property Identifier,Name,Value -OperationTimeoutSec 2 -ErrorAction Stop)
            $values = @($sensors | Where-Object {
                $_.Identifier -match '^/(intelcpu|amdcpu)/[0-9]+/temperature/' -and
                $_.Name -match '^(CPU Package|Core \(Tctl/Tdie\)|CPU \(Tctl/Tdie\))$' -and
                $null -ne $_.Value -and $_.Value -gt 0 -and $_.Value -lt 125
            } | ForEach-Object { [double]$_.Value })
            if ($values.Count -gt 0) {
                return [pscustomobject]@{ C = [double](($values | Measure-Object -Maximum).Maximum); Source = $namespace }
            }
        } catch { continue }
    }
    return $null
}

function Get-TrialDelta {
    param([hashtable]$Previous, [hashtable]$Current, [double]$Duration)
    $ok = $Previous.Count -eq $Current.Count -and $Current.Count -gt 0 -and $Duration -gt 0
    $ticks = 0.0
    $rss = 0.0
    $web = 0
    foreach ($key in $Current.Keys) {
        $p = $Current[$key]
        $prior = $Previous[$key]
        if ($p.Name -eq 'msedgewebview2.exe') { $web++ }
        $rss += [double]$p.WorkingSetSize
        if ($null -eq $prior -or $null -eq $p.CreationDate -or $prior.CreationDate -ne $p.CreationDate -or
            $null -eq $p.KernelModeTime -or $null -eq $p.UserModeTime -or
            $null -eq $prior.KernelModeTime -or $null -eq $prior.UserModeTime) { $ok = $false; continue }
        $delta = ([double]$p.KernelModeTime + [double]$p.UserModeTime) - ([double]$prior.KernelModeTime + [double]$prior.UserModeTime)
        if ($delta -lt 0) { $ok = $false; continue }
        $ticks += $delta
    }
    $result = [ordered]@{ Count = $Current.Count; Web = $web; CPU = $null; RSS = $null; Status = 'no_process' }
    if ($Current.Count -gt 0) {
        $result.RSS = $rss / 1MB
        $result.Status = 'process_change'
        if ($ok) { $result.CPU = 100.0 * $ticks / (10000000.0 * $Duration); $result.Status = 'ok' }
    }
    return [pscustomobject]$result
}

function Format-TrialMetric {
    param([object]$Value)
    if ($null -eq $Value) { return '' }
    return ([double]$Value).ToString('F3', $invariant)
}

if ($SelfTest) {
    $samples = @(
        [pscustomobject]@{ProcessId=10;ParentProcessId=1;Name='meldow.exe';ExecutablePath='X:\Meldow Test\meldow.exe';CreationDate=10},
        [pscustomobject]@{ProcessId=11;ParentProcessId=1;Name='meldow.exe';ExecutablePath='X:\Meldow\meldow.exe';CreationDate=10},
        [pscustomobject]@{ProcessId=12;ParentProcessId=11;Name='msedgewebview2.exe';CreationDate=12},
        [pscustomobject]@{ProcessId=13;ParentProcessId=14;Name='msedgewebview2.exe';CreationDate=14},
        [pscustomobject]@{ProcessId=14;ParentProcessId=10;Name='msedgewebview2.exe';CreationDate=13},
        [pscustomobject]@{ProcessId=15;ParentProcessId=1;Name='meldow-service.exe';CreationDate=10}
    )
    $tree = Select-TrialProcesses $samples 15
    if ($tree.Count -ne 4 -or !$tree.ContainsKey(13) -or $tree.ContainsKey(11)) { throw 'Tree check failed' }
    $old = @{1=[pscustomobject]@{CreationDate=1;UserModeTime=10;KernelModeTime=30;WorkingSetSize=1MB}}
    $new = @{1=[pscustomobject]@{CreationDate=1;UserModeTime=5000010;KernelModeTime=30;WorkingSetSize=2MB}}
    $row = Get-TrialDelta $old $new 1
    if ($row.CPU -ne 50 -or $row.RSS -ne 2 -or $row.Status -ne 'ok') { throw 'CPU check failed' }
    $new[1].CreationDate = 2
    if ((Get-TrialDelta $old $new 1).Status -ne 'process_change') { throw 'PID reuse check failed' }
    if ((Get-TrialDelta @{} @{} 1).Status -ne 'no_process') { throw 'Empty process check failed' }
    Write-Output 'OK'
    return
}

$probe = Read-TrialCpuPackage
if ($null -eq $probe) { Write-Warning 'CPU package temperature unavailable. Values will remain blank.' }
$last = Get-TrialProcesses
if ($last.Count -eq 0) { Write-Warning 'Waiting for Meldow Test. Unavailable process values will remain blank.' }
$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutFile)
$file = [System.IO.File]::Open($destination,[System.IO.FileMode]::CreateNew,[System.IO.FileAccess]::Write,[System.IO.FileShare]::Read)
$writer = [System.IO.StreamWriter]::new($file,[System.Text.Encoding]::ASCII)
$valid = 0
try {
    $writer.AutoFlush = $true
    $writer.WriteLine('elapsed_s,processes,cpu_one_core_pct,cpu_machine_pct,rss_mib,webview_processes,thermal_pressure,cpu_package_c,temperature_source,status')
    Write-Output "Sampling for $Seconds seconds."
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    $previousTime = 0.0
    for ($i = 1; $i -le $Seconds; $i++) {
        $delay = $i - $watch.Elapsed.TotalSeconds
        if ($delay -gt 0) { Start-Sleep -Milliseconds ([int][math]::Ceiling($delay * 1000)) }
        $current = Get-TrialProcesses
        $now = $watch.Elapsed.TotalSeconds
        $sample = Get-TrialDelta $last $current ($now - $previousTime)
        $last = $current
        $previousTime = $now
        $machine = $null
        if ($sample.Status -eq 'ok') { $machine = $sample.CPU / $processorCount; $valid++ }
        $sensor = if ($null -ne $probe) { Read-TrialCpuPackage } else { $null }
        $source = if ($null -eq $sensor) { 'unavailable' } else { $sensor.Source }
        $row = @((Format-TrialMetric $now),$sample.Count,(Format-TrialMetric $sample.CPU),
                 (Format-TrialMetric $machine),(Format-TrialMetric $sample.RSS),$sample.Web,
                 'unavailable',(Format-TrialMetric $sensor.C),$source,$sample.Status)
        $writer.WriteLine($row -join ',')
        if ($now -ge $Seconds) { break }
    }
} finally {
    $writer.Dispose()
}
if (!$valid) { throw 'No valid Meldow Test CPU sample. Verify the application is running.' }
Write-Output "Complete. Valid process samples $valid."
