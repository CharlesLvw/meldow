#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$Binary,
    [Parameter(Mandatory=$true)][string]$Output
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Only a GitHub-hosted desktop may run the input probe.'
}
$exe = (Resolve-Path -LiteralPath $Binary).Path
if ((Split-Path $exe -Leaf) -ne 'meldow.exe') { throw 'Expected the instrumented viewer executable.' }
if (Test-Path -LiteralPath $Output) { throw 'A new results directory is required.' }
$out = (New-Item -ItemType Directory -Path $Output).FullName
$homePath = Join-Path ([IO.Path]::GetTempPath()) ('viewer-fixture-' + [guid]::NewGuid().ToString('N'))
$work = (New-Item -ItemType Directory -Path $homePath).FullName
$probe = Join-Path (Split-Path $PSScriptRoot -Parent) 'verify-viewers.ps1'
$ui = $null
$oldHome = $env:MELDOW_HOME
$oldOut = $env:MELDOW_TRIAL_OUT
$oldNative = $env:MELDOW_VIEWER_NATIVE
try {
    $env:MELDOW_HOME = Join-Path $work 'home'
    $env:MELDOW_TRIAL_OUT = $work
    $env:MELDOW_VIEWER_NATIVE = '1'
    & powershell.exe -NoProfile -File $probe -SelfTest
    if ($LASTEXITCODE -ne 0) { throw 'Viewer probe self-test failed.' }
    $bin = (New-Item -ItemType Directory -Path (Join-Path $work 'Meldow Test')).FullName
    Copy-Item -LiteralPath $exe -Destination $bin
    $exe = Join-Path $bin 'meldow.exe'
    $ui = Start-Process -PassThru -FilePath $exe -WorkingDirectory $work
    $ready = Join-Path $work 'receiver-trial.ready'
    $result = Join-Path $out 'viewer-check.json'
    $until = [DateTime]::UtcNow.AddSeconds(40)
    while (!(Test-Path -LiteralPath $ready) -and [DateTime]::UtcNow -lt $until -and !$ui.HasExited) {
        Start-Sleep -Milliseconds 200
    }
    if (Test-Path -LiteralPath $ready) {
        $measure = Join-Path (Split-Path $PSScriptRoot -Parent) 'measure-windows.ps1'
        & powershell.exe -NoProfile -File $measure -Seconds 195 -OutFile (Join-Path $out 'resources.csv')
        if ($LASTEXITCODE -ne 0) { throw 'Resource sampling failed.' }
        # The sampler creates a fresh CSV immediately before starting its timer.
        $start = (Get-Item -LiteralPath (Join-Path $out 'resources.csv')).CreationTimeUtc
        $offset = ($start - (Get-Item -LiteralPath $ready).LastWriteTimeUtc).TotalSeconds
        [ordered]@{sampler_offset_s=$offset;idle_s=6;one_s=60;four_s=60;balanced_s=60;rest_s=6} |
            ConvertTo-Json | Out-File -Encoding ascii -NoClobber -FilePath (Join-Path $out 'timing.json')
    }
    & powershell.exe -NoProfile -File $probe -ViewerProcessId $ui.Id -TimeoutSeconds 240 -ReadyFile $ready -OutFile $result
    if ($LASTEXITCODE -ne 0) {
        if (Test-Path -LiteralPath $result) { Get-Content -LiteralPath $result }
        throw 'Viewer acceptance failed.'
    }
    if (!$ui.WaitForExit(16000) -or $ui.ExitCode -ne 0) { throw 'The sender did not retire all viewer sessions.' }
    $state = Get-Content -LiteralPath (Join-Path $work 'receiver-summary.json') -Raw | ConvertFrom-Json
    if ($state.stage -ne 'complete' -or !$state.answered -or $state.transport_failures -ne 0) { throw 'Media control failed.' }
    foreach ($index in 0..3) {
        if (!$state.anchored[$index] -or !$state.ready[$index] -or !$state.stopped[$index] -or
            $state.sent[$index] -lt 1 -or $state.keyframes[$index] -lt 1 -or
            $state.rates[$index].presented -lt 1 -or $state.rates[$index].decoded -lt 1) {
            throw "No native presentation or incomplete retirement for slot $index."
        }
    }
    $hold = $state.retention
    if (!$hold.held_sent -or $hold.held_extra_frames -ne 0 -or $hold.hidden_count -ne 2 -or
        $hold.restored_count -ne 2 -or $hold.paused_after_ms -lt 60000 -or
        !$hold.resumed -or $hold.decoded_after_resume -lt 2) { throw 'Retained picture or resumed delivery failed.' }
    Write-Output 'All tracks played, a frozen picture survived focus and restoration, and a real click resumed video.'
} finally {
    if ($ui -and !$ui.HasExited) {
        if (!$ui.WaitForExit(3000)) {
            if (!$ui.HasExited -and $ui.Path -eq $exe) { $ui.Kill(); [void]$ui.WaitForExit(5000) }
        }
    }
    $env:MELDOW_HOME = $oldHome
    $env:MELDOW_TRIAL_OUT = $oldOut
    $env:MELDOW_VIEWER_NATIVE = $oldNative
    $summary = Join-Path $work 'receiver-summary.json'
    if (Test-Path -LiteralPath $summary) {
        Copy-Item -LiteralPath $summary -Destination $out
        Get-Content -LiteralPath $summary -Raw | ConvertFrom-Json | Select-Object -ExcludeProperty periods | ConvertTo-Json -Depth 5
    }
    Remove-Item -LiteralPath $work -Recurse -ErrorAction SilentlyContinue
}
