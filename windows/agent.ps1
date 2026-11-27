<#
.SYNOPSIS
  system-optimizer agent for Windows — the same policy as the Linux daemon,
  implemented with what Windows actually has.

.DESCRIPTION
  There is no sysfs on Windows: the CPU governor does not exist, EPP does not
  exist, and writing "performance" into a file is not a thing. What does exist
  is a power scheme, per-process priority and a thermal reading from WMI. So
  this agent maps the same three ideas onto those:

    profile   -> powercfg scheme (High performance / Balanced / Power saver)
    watcher   -> process list; while a known game runs, the fast scheme is held
    guard     -> ACPI thermal zone above the limit drops back to Balanced

  Anything Windows cannot do is reported as unsupported instead of faked.

.PARAMETER Profile
  auto | performance | balanced | saver. `auto` is the default: the agent
  decides from the watcher list.

.PARAMETER Once
  Apply once and exit — used by the installer to prove it works, and by CI.

.PARAMETER StatusPath
  Where to write the JSON status. Default: %LOCALAPPDATA%\system-optimizer\status.json

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File agent.ps1 -Once
#>
[CmdletBinding()]
param(
    [ValidateSet('auto', 'performance', 'balanced', 'saver')]
    [string]$Profile = 'auto',
    [int]$IntervalSeconds = 5,
    [double]$TempLimitC = 85,
    [switch]$Once,
    [string]$StatusPath = "$env:LOCALAPPDATA\system-optimizer\status.json",
    [string[]]$Watch = @('steam', 'steamwebhelper', 'javaw', 'Minecraft*', 'dummynation', 'cs2', 'dota2', 'rust')
)

$ErrorActionPreference = 'Stop'
$script:Version = '0.2.0'

# Power scheme GUIDs are stable since Windows 7 and are localised names, so the
# GUID is the only safe handle.
$Schemes = @{
    performance = '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c'
    balanced    = '381b4222-f694-41f0-9685-ff5bb260df2e'
    saver       = 'a1841308-3541-4fab-bc81-f71556f20b4a'
}

function Write-Log([string]$Message) {
    $line = '{0} {1}' -f (Get-Date -Format 'HH:mm:ss'), $Message
    $dir = Split-Path -Parent $StatusPath
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    Add-Content -Path (Join-Path $dir 'agent.log') -Value $line
    Write-Host $line
}

function Get-Hardware {
    $cpu = Get-CimInstance -ClassName Win32_Processor | Select-Object -First 1
    $ram = (Get-CimInstance -ClassName Win32_ComputerSystem).TotalPhysicalMemory
    $gpu = Get-CimInstance -ClassName Win32_VideoController |
        Select-Object -First 1 -ExpandProperty Name
    $battery = Get-CimInstance -ClassName Win32_Battery -ErrorAction SilentlyContinue
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    [ordered]@{
        os = $os.Caption
        build = $os.Version
        cpu = $cpu.Name
        cores = $cpu.NumberOfCores
        threads = $cpu.NumberOfLogicalProcessors
        ram_gb = [math]::Round($ram / 1GB, 1)
        gpu = $gpu
        battery = [bool]$battery
        # Capabilities, not guesses.
        governor = $false
        epp = $false
        thermal = [bool](Get-CimInstance -Namespace 'root/WMI' -ClassName MSAcpi_ThermalZoneTemperature -ErrorAction SilentlyContinue)
        power_scheme = $true
        process_priority = $true
        ram_relief = $false   # Windows has no drop_caches equivalent
    }
}

function Get-Temperature {
    $zones = Get-CimInstance -Namespace 'root/WMI' -ClassName MSAcpi_ThermalZoneTemperature -ErrorAction SilentlyContinue
    if (-not $zones) { return $null }
    ($zones | ForEach-Object { ($_.CurrentTemperature / 10) - 273.15 } | Measure-Object -Maximum).Maximum
}

function Set-Scheme([string]$Name) {
    $guid = $Schemes[$Name]
    & powercfg.exe /setactive $guid 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "powercfg failed for $Name ($LASTEXITCODE)" }
}

function Get-Scheme {
    $out = & powercfg.exe /getactivescheme
    if ($out -match '([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})') {
        $guid = $Matches[1]
        foreach ($key in $Schemes.Keys) {
            if ($Schemes[$key] -eq $guid) { return $key }
        }
        return $guid
    }
    'unknown'
}

function Test-GameRunning {
    $procs = Get-Process -ErrorAction SilentlyContinue
    $matches = foreach ($pattern in $Watch) {
        $procs | Where-Object { $_.ProcessName -like $pattern } | Select-Object -ExpandProperty ProcessName
    }
    @($matches | Sort-Object -Unique)
}

function Set-GamePriority([string[]]$Names) {
    foreach ($name in $Names) {
        Get-Process -Name $name -ErrorAction SilentlyContinue | ForEach-Object {
            try {
                $_.PriorityClass = [System.Diagnostics.ProcessPriorityClass]::High
            } catch {
                Write-Log "PRIORITY: $($_.ProcessName) refused High ($($_.Exception.Message))"
            }
        }
    }
}

function Write-Status($Hw, $Games, $Temp, $Scheme, $Mode) {
    $dir = Split-Path -Parent $StatusPath
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $payload = [ordered]@{
        version = $script:Version
        updated = (Get-Date).ToString('o')
        mode = $Mode
        scheme = $Scheme
        temperature_c = $Temp
        games = @($Games)
        hardware = $Hw
    }
    $payload | ConvertTo-Json -Depth 5 | Set-Content -Path $StatusPath -Encoding UTF8
}

function Invoke-Tick($Hw, [string]$Requested) {
    $games = Test-GameRunning
    $temp = Get-Temperature
    $mode = $Requested

    if ($mode -eq 'auto') { $mode = if ($games.Count -gt 0) { 'performance' } else { 'balanced' } }

    if ($temp -ne $null -and $temp -ge $TempLimitC -and $mode -eq 'performance') {
        Write-Log ("GUARD: {0:N1} C >= {1} C -> balanced" -f $temp, $TempLimitC)
        $mode = 'balanced'
    }

    $current = Get-Scheme
    if ($current -ne $mode) {
        Set-Scheme $mode
        Write-Log "PROFILE: $current -> $mode$(if ($games.Count) { " (games: $($games -join ', '))" })"
    }

    if ($games.Count -gt 0) { Set-GamePriority $games }
    Write-Status $Hw $games $temp $mode $mode
    return $mode
}

# ── main ────────────────────────────────────────────────────────────────────
$hw = Get-Hardware
Write-Log "DISCLAIMER: untested on real Windows - treat the first run as a test"
Write-Log "system-optimizer $($script:Version) on $($hw.os)"
Write-Log ("detect: {0} | {1}c/{2}t | {3} GB | gpu {4} | battery {5}" -f `
        $hw.cpu, $hw.cores, $hw.threads, $hw.ram_gb, $hw.gpu, $hw.battery)
Write-Log ("capability: governor=no epp=no thermal={0} scheme=yes priority=yes ram_relief=no" -f `
    ($(if ($hw.thermal) { 'yes' } else { 'no' })))

if ($Once) {
    $mode = Invoke-Tick $hw $Profile
    Write-Log "once: applied $mode"
    exit 0
}

Write-Log "watching every ${IntervalSeconds}s; Ctrl+C stops it"
try {
    while ($true) {
        Invoke-Tick $hw $Profile | Out-Null
        Start-Sleep -Seconds $IntervalSeconds
    }
}
finally {
    # Leave the machine as we found it: a tuning tool that walks away in
    # High performance is a battery drain nobody asked for.
    if ($Profile -eq 'auto') {
        try { Set-Scheme 'balanced'; Write-Log 'exit: scheme restored to balanced' } catch { }
    }
}
