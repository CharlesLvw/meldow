#Requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateRange(1,2147483647)][int]$ViewerProcessId,
    [ValidateRange(20,300)][int]$TimeoutSeconds = 120,
    [string]$ReadyFile = 'receiver-trial.ready',
    [string]$OutFile = 'viewer-check.json',
    [switch]$SelfTest
)
$ErrorActionPreference = 'Stop'
$stage = 'setup'
$record = $null
$clock = [System.Diagnostics.Stopwatch]::StartNew()
if (!$SelfTest -and (!$ViewerProcessId -or (Test-Path -LiteralPath $OutFile))) {
    throw 'Provide the running viewer process ID and a new results file.'
}
try {
    Add-Type -Path (Join-Path $PSScriptRoot 'ViewerProbe.cs')
    if (![MeldowWindowTrial.Probe]::SelfTest()) { throw 'Layout or colour check failed.' }
    if ($SelfTest) { Write-Output 'OK'; return }
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
        !$env:MELDOW_TRIAL_OUT -or (Split-Path $ReadyFile -Parent) -ne $env:MELDOW_TRIAL_OUT) {
        throw 'Only a GitHub-hosted desktop with an active trial may run this probe.'
    }
    $stage = 'ready_signal'
    $viewer = Get-Process -Id $ViewerProcessId -ErrorAction Stop
    if ($viewer.ProcessName -ne 'meldow') { throw 'Unexpected process.' }
    while (!(Test-Path -LiteralPath $ReadyFile -PathType Leaf)) {
        if ($viewer.HasExited -or $clock.Elapsed.TotalSeconds -ge $TimeoutSeconds - 20) { throw 'Not ready.' }
        Start-Sleep -Milliseconds 125
    }
    $stage = 'desktop'
    if ($viewer.HasExited) { throw 'Viewer exited.' }
    $remaining = [int][math]::Floor($TimeoutSeconds - $clock.Elapsed.TotalSeconds)
    $record = [MeldowWindowTrial.Probe]::Verify($ViewerProcessId,$remaining)
} catch {
    if ($SelfTest) { throw 'Window probe self-test failed.' }
    $record = [ordered]@{status='failed'; stage=$stage; reason='setup_or_runtime_error'}
}
$record | ConvertTo-Json -Depth 2 | Out-File -FilePath $OutFile -Encoding ascii -NoClobber
if ($record.status -ne 'passed') { throw "Window check failed: $($record.stage) / $($record.reason)" }
Write-Output 'Four native viewers passed colour, click, drag, focus, frozen-frame, resume and close checks.'
