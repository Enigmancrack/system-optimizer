<#
.SYNOPSIS
  Install the Windows agent as a background process that starts at logon.

.DESCRIPTION
  There is no systemd on Windows, and a real service needs an admin install
  plus a service wrapper. A hidden PowerShell process started by a per-user
  scheduled task is the closest thing that works without elevation:

    * runs at logon, in your session (powercfg works per user)
    * no console window (WindowStyle Hidden)
    * restarts if it dies (task setting)
    * uninstall is one command and touches nothing else

  Run it as your normal user, not as admin, unless you also want the agent to
  raise priorities of processes owned by other users.

.PARAMETER Profile
  auto | performance | balanced | saver (default auto)

.PARAMETER Uninstall
  Remove the task and stop the agent.
#>
[CmdletBinding()]
param(
    [ValidateSet('auto', 'performance', 'balanced', 'saver')]
    [string]$Profile = 'auto',
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'

Write-Host ''
Write-Host '  DISCLAIMER' -ForegroundColor Yellow
Write-Host '  This Windows agent has never been run on a real Windows machine.' -ForegroundColor Yellow
Write-Host '  It parses and the CI runs install/uninstall, but the behaviour' -ForegroundColor Yellow
Write-Host '  (power scheme switching, priority, WMI thermal read) is unverified.' -ForegroundColor Yellow
Write-Host '  First run: powershell -NoProfile -File agent.ps1 -Once' -ForegroundColor Yellow
Write-Host '  and check that it reports your hardware and one PROFILE change.' -ForegroundColor Yellow
Write-Host '  Uninstall at any time: .\install.ps1 -Uninstall' -ForegroundColor Yellow
Write-Host ''

$TaskName = 'system-optimizer-agent'
$Script = Join-Path $PSScriptRoot 'agent.ps1'
$LogDir = Join-Path $env:LOCALAPPDATA 'system-optimizer'

if ($Uninstall) {
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "removed scheduled task $TaskName"
    }
    Get-Process powershell -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -like '*agent.ps1*' } |
        ForEach-Object { $_.Kill() }
    & powercfg.exe /setactive 381b4222-f694-41f0-9685-ff5bb260df2e 2>&1 | Out-Null
    Write-Host "scheme restored to Balanced"
    exit 0
}

if (-not (Test-Path $Script)) { throw "agent.ps1 not found next to this script" }
New-Item -ItemType Directory -Path $LogDir -Force | Out-Null

$action = New-ScheduledTaskAction -Execute 'powershell.exe' `
    -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$Script`" -Profile $Profile" `
    -WorkingDirectory $PSScriptRoot
$trigger = New-ScheduledTaskTrigger -AtLogOn
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
$principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" `
    -LogonType Interactive -RunLevel Highest

Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
    -Settings $settings -Principal $principal `
    -Description 'Hardware-aware CPU/power profile manager (background)' -Force | Out-Null

Write-Host "installed: task '$TaskName' (hidden PowerShell at logon)"
Write-Host "status:    $LogDir\status.json"
Write-Host "uninstall: .\install.ps1 -Uninstall"
