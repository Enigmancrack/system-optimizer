<#
.SYNOPSIS
  Install the Windows agent as a background process that starts at logon.

.DESCRIPTION
  There is no systemd on Windows, and a real service needs an admin install
  plus a service wrapper. A hidden PowerShell process started by a per-user
  scheduled task is the closest thing that works without elevation:

    * runs at logon, in the user's session (powercfg works per user)
    * no console window (WindowStyle Hidden)
    * restarts if it dies (task setting)
    * graceful stop through agent.pid + stop.flag, force-kill only as a last
      resort after 30 s and only for that exact PID
    * uninstall removes the task, stops the agent and calls agent.ps1 -Restore

  Run it as your normal user. `RunLevel Highest` is requested only when the
  current shell is already elevated: registering a Highest task from a
  non-elevated shell fails on Windows, and there is nothing in the agent that
  needs admin except optional nvidia-smi power/clock control.

.PARAMETER Profile
  auto | performance | balanced | saver (default auto)

.PARAMETER Uninstall
  Remove the task, stop the agent and restore the original power scheme.

.PARAMETER DryRun
  Print what would be registered and run the agent once in dry-run mode.
  Nothing is registered, nothing is changed. This is what CI uses.

.PARAMETER NoTest
  Skip the post-install `agent.ps1 -Once -DryRun` verification run.
#>
[CmdletBinding()]
param(
    [ValidateSet('auto', 'performance', 'balanced', 'saver')]
    [string]$Profile = 'auto',
    [switch]$Uninstall,
    [switch]$DryRun,
    [switch]$NoTest,
    [switch]$Keep
)

$ErrorActionPreference = 'Stop'

$TaskName = 'system-optimizer-agent'
$Script = Join-Path $PSScriptRoot 'agent.ps1'
$LogDir = Join-Path $env:LOCALAPPDATA 'system-optimizer'
$PidFile = Join-Path $LogDir 'agent.pid'
$StopFile = Join-Path $LogDir 'stop.flag'

function Test-Admin {
    try {
        $id = [Security.Principal.WindowsIdentity]::GetCurrent()
        $pr = New-Object Security.Principal.WindowsPrincipal($id)
        return $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch { return $false }
}

function Get-AgentPid {
    if (-not (Test-Path $PidFile)) { return 0 }
    $raw = Get-Content -Path $PidFile -ErrorAction SilentlyContinue | Select-Object -First 1
    $pidValue = 0
    if ([int]::TryParse("$raw".Trim(), [ref]$pidValue)) { return $pidValue }
    0
}

function Stop-AgentGracefully {
    $agentPid = Get-AgentPid
    if ($agentPid -le 0 -or $agentPid -eq $PID) {
        Write-Host 'agent: no pid file, nothing to stop'
        return
    }
    $proc = Get-Process -Id $agentPid -ErrorAction SilentlyContinue
    if (-not $proc) {
        Write-Host "agent: pid $agentPid is not running (stale pid file)"
        Remove-Item -Path $PidFile -Force -ErrorAction SilentlyContinue
        return
    }
    New-Item -ItemType Directory -Path $LogDir -Force | Out-Null
    Set-Content -Path $StopFile -Value '1' -Encoding ASCII
    $deadline = (Get-Date).AddSeconds(30)
    $stopped = $false
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Id $agentPid -ErrorAction SilentlyContinue)) { $stopped = $true; break }
        Start-Sleep -Seconds 1
    }
    if ($stopped) {
        Write-Host "agent $agentPid stopped cleanly"
    } else {
        # Last resort: kill exactly this PID, never a name pattern (that is how
        # the old uninstall killed itself when the command line contained
        # agent.ps1).
        $proc = Get-Process -Id $agentPid -ErrorAction SilentlyContinue
        if ($proc) {
            try {
                $proc.Kill()
                Write-Host "agent $agentPid did not stop within 30 s, killed"
            } catch {
                Write-Host "agent $agentPid could not be killed: $($_.Exception.Message)"
            }
        }
    }
    Remove-Item -Path $StopFile -Force -ErrorAction SilentlyContinue
    Remove-Item -Path $PidFile -Force -ErrorAction SilentlyContinue
}

if (-not (Test-Path $Script)) { throw 'agent.ps1 not found next to this script' }
New-Item -ItemType Directory -Path $LogDir -Force | Out-Null

if ($Uninstall) {
    if ($DryRun) {
        Write-Host 'DRY-RUN: would stop the agent, unregister the task and run agent.ps1 -Restore'
        return
    }
    Stop-AgentGracefully
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
        Write-Host "removed scheduled task $TaskName"
    } else {
        Write-Host "task $TaskName was not registered"
    }
    & $Script -Restore
    Write-Host 'uninstall: done (original power scheme restored)'
    return
}

$elevated = Test-Admin
$runLevel = if ($elevated) { 'Highest' } else { 'Limited' }
$argList = "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$Script`" -Profile $Profile"

if ($DryRun) {
    Write-Host 'DRY-RUN: would register the scheduled task with:'
    Write-Host "  name:       $TaskName"
    Write-Host "  command:    powershell.exe $argList"
    Write-Host "  trigger:    at logon"
    Write-Host "  run level:  $runLevel (elevated shell: $elevated)"
    Write-Host "  work dir:   $PSScriptRoot"
    Write-Host "  status:     $LogDir\status.json"
    if (-not $NoTest) {
        Write-Host 'DRY-RUN: verification run:'
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $Script -Once -DryRun
        if ($LASTEXITCODE -ne 0) { throw "agent verification run failed (exit $LASTEXITCODE)" }
    }
    return
}

# Verification before registration: the installer should not install an agent
# that cannot even complete one dry tick.
if (-not $NoTest) {
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File $Script -Once -DryRun
    if ($LASTEXITCODE -ne 0) { throw "agent verification run failed (exit $LASTEXITCODE), not installing" }
}

$action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $argList -WorkingDirectory $PSScriptRoot
$trigger = New-ScheduledTaskTrigger -AtLogOn
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) `
    -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
$principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" `
    -LogonType Interactive -RunLevel $runLevel

Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger `
    -Settings $settings -Principal $principal `
    -Description 'Hardware-aware CPU/power/GPU profile manager (background)' -Force | Out-Null

Start-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
Write-Host "installed: task '$TaskName' (hidden PowerShell at logon, run level $runLevel)"
Write-Host "status:    $LogDir\status.json"
Write-Host "log:       $LogDir\agent.log"
Write-Host 'uninstall: .\install.ps1 -Uninstall'
