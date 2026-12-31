#Requires -Version 5.1
<#
.SYNOPSIS
    Windows scheduled task "Nuage": runs a sync every 15 min + at logon.
    Uses the packaged Rust exe (rust\target\release\nuage.exe, dist\Nuage.exe,
    or a Nuage.exe next to this script).
#>
$ErrorActionPreference = 'Stop'
$Root = $PSScriptRoot | Split-Path -Parent
$candidates = @(
    (Join-Path $Root 'rust\target\release\nuage.exe'),
    (Join-Path $Root 'dist\Nuage.exe'),
    (Join-Path $PSScriptRoot 'Nuage.exe')
)
$Exe = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $Exe) {
    throw "Nuage exe not found — build it first: cd rust; cargo build --release --features embed-rclone"
}
$action = New-ScheduledTaskAction -Execute $Exe -Argument '--cli sync'

$triggerRepeat = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) `
    -RepetitionInterval (New-TimeSpan -Minutes 15) -RepetitionDuration (New-TimeSpan -Days 3650)
$triggerLogon  = New-ScheduledTaskTrigger -AtLogOn

Register-ScheduledTask -TaskName 'Nuage' -Action $action -Trigger @($triggerRepeat, $triggerLogon) `
    -Description 'Sync game saves to the cloud' -Force | Out-Null

Write-Host "Scheduled task 'Nuage' created: sync every 15 min + at logon."
Write-Host "Remove it with: Unregister-ScheduledTask -TaskName 'Nuage' -Confirm:$false"
