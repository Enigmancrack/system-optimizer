<#
.SYNOPSIS
  system-optimizer agent for Windows — the same policy as the Linux daemon,
  implemented with what Windows actually offers, including GPU control where
  the driver exposes it.

.DESCRIPTION
  Windows has no sysfs: no governor, no EPP, no drop_caches. What it does have
  is a power scheme with per-setting AC/DC indexes, per-process priority, WMI
  thermal zones, nvidia-smi for NVIDIA GPUs and EmptyWorkingSet in psapi. The
  agent maps the Linux policy onto those:

    profile   -> an agent-owned power scheme (never a built-in one)
    tuning    -> PROCTHROTTLEMIN/MAX, PERFBOOSTMODE, SYSCOOLPOL (AC + DC)
    watcher   -> Get-Process against the machine profile's watch list
    guard     -> max(CPU, GPU) temperature, 90/82 C with hysteresis
    battery   -> on battery, performance is capped; under 30 % -> saver
    auto      -> sustained CPU load (enter/exit/hold/cooldown)
    priority  -> High for watched games, the original value is restored
    RAM       -> EmptyWorkingSet (a trim, not drop_caches)
    gpu       -> detect every adapter; NVIDIA power limit / clock lock only
                 when the driver accepts it and the shell is elevated
    status    -> JSON with capabilities and the reason for every decision

  Nothing is hardcoded to one machine. A machine profile in machines/*.json
  applies only when its model/cpu wildcards match; otherwise safe defaults are
  used and the log says so. Anything Windows cannot do is reported as
  unavailable with a reason instead of being faked.

.PARAMETER Profile
  auto | performance | balanced | saver. `auto` (default) decides from the
  watcher list, sustained load, the thermal guard and the battery state.

.PARAMETER Once
  Apply one tick and exit. Without -Keep the machine is put back as it was
  found: that is what the installer and CI run.

.PARAMETER Keep
  With -Once: keep the applied scheme and tuning instead of restoring.

.PARAMETER Restore
  Put the machine back: original scheme active, agent schemes deleted,
  priorities and GPU power limits restored.

.PARAMETER DryRun
  Read and decide, change nothing. Every intended change is logged.

.PARAMETER AllowPerformanceOnBattery
  Do not cap performance while on battery (the user asked for it explicitly).

.PARAMETER GpuPowerLimit
  Explicit NVIDIA power limit in watts, applied only if the driver accepts it
  and the shell is elevated. Restored on -Restore / without -Keep.

.PARAMETER GpuClockLock
  Explicit NVIDIA graphics clock lock, "min,max" in MHz. Elevated only.
  Cleared with nvidia-smi -rgc on restore.

.PARAMETER NoGpuControl
  Detect and report the GPU, but never write to the driver in this run.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File agent.ps1 -Once -DryRun

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File agent.ps1 -Profile performance -Once -Keep
#>
[CmdletBinding()]
param(
    [ValidateSet('auto', 'performance', 'balanced', 'saver')]
    [string]$Profile = 'auto',
    [int]$IntervalSeconds = 5,
    [switch]$Once,
    [switch]$Keep,
    [switch]$Restore,
    [switch]$DryRun,
    [switch]$AllowPerformanceOnBattery,
    [int]$GpuPowerLimit = 0,
    [string]$GpuClockLock = '',
    [switch]$NoGpuControl,
    [string]$StatusPath = ''
)

$ErrorActionPreference = 'Stop'
$script:Version = '1.0.0'
$script:Schema = 1
$script:LogMaxBytes = 1MB

# Power scheme GUIDs are stable since Windows 7; the names are localised, so
# only the GUID is a safe handle. These are templates, never written to.
$script:SchemeBase = [ordered]@{
    performance = '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c'
    balanced    = '381b4222-f694-41f0-9685-ff5bb260df2e'
    saver       = 'a1841308-3541-4fab-bc81-f71556f20b4a'
}
$script:SchemePrefix = 'system-optimizer '

# ── paths, log, state ───────────────────────────────────────────────────────

function Get-StateDir {
    $dir = Join-Path $env:LOCALAPPDATA 'system-optimizer'
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $dir
}

function Get-LogPath {
    if ($script:LogPath) { return $script:LogPath }
    $script:LogPath = Join-Path (Get-StateDir) 'agent.log'
    $script:LogPath
}

function Get-AgentStatusPath {
    if ($StatusPath) { return $StatusPath }
    Join-Path (Get-StateDir) 'status.json'
}

function Get-StatePath { Join-Path (Get-StateDir) 'state.json' }
function Get-PidPath { Join-Path (Get-StateDir) 'agent.pid' }
function Get-StopPath { Join-Path (Get-StateDir) 'stop.flag' }

# Log with rotation: an agent that runs for months must not grow a 200 MB file.
function Write-Log([string]$Message) {
    $line = '{0} {1}' -f (Get-Date -Format 'HH:mm:ss'), $Message
    try {
        $path = Get-LogPath
        if (Test-Path $path) {
            if ((Get-Item -Path $path).Length -gt $script:LogMaxBytes) {
                Move-Item -Path $path -Destination "$path.1" -Force
            }
        }
        Add-Content -Path $path -Value $line -Encoding UTF8
    } catch { }
    Write-Host $line
}

function Read-State {
    $state = @{
        original_scheme = $null
        schemes         = @{}
        priorities      = @{}
        gpu             = @{}
    }
    $path = Get-StatePath
    if (Test-Path $path) {
        try {
            $json = Get-Content -Raw -Path $path | ConvertFrom-Json
            if ($json.original_scheme) { $state.original_scheme = [string]$json.original_scheme }
            if ($json.schemes) {
                foreach ($p in $json.schemes.PSObject.Properties) { $state.schemes[$p.Name] = [string]$p.Value }
            }
            if ($json.priorities) {
                foreach ($p in $json.priorities.PSObject.Properties) { $state.priorities[$p.Name] = [string]$p.Value }
            }
            if ($json.gpu) {
                foreach ($p in $json.gpu.PSObject.Properties) { $state.gpu[$p.Name] = $p.Value }
            }
        } catch {
            Write-Log "state: unreadable state.json ($($_.Exception.Message)); starting fresh"
        }
    }
    $state
}

function Save-State($State) {
    $payload = [ordered]@{
        schema          = $script:Schema
        original_scheme = $State.original_scheme
        schemes         = $State.schemes
        priorities      = $State.priorities
        gpu             = $State.gpu
    }
    $json = $payload | ConvertTo-Json -Depth 5
    [System.IO.File]::WriteAllText((Get-StatePath), $json, (New-Object System.Text.UTF8Encoding($false)))
}

function Write-Status([hashtable]$Status) {
    $payload = [ordered]@{
        schema          = $script:Schema
        version         = $script:Version
        platform        = 'windows'
        updated         = (Get-Date).ToString('o')
        machine_profile = $Status.machine_profile
        mode            = $Status.mode
        scheme          = $Status.scheme
        reason          = $Status.reason
        temperature_c   = $Status.temperature_c
        gpu_temperature_c = $Status.gpu_temperature_c
        load_pct        = $Status.load_pct
        games           = @($Status.games)
        battery         = $Status.battery
        guard           = $Status.guard
        ram             = $Status.ram
        gpu             = $Status.gpu
        capabilities    = $Status.capabilities
        hardware        = $Status.hardware
        log             = (Get-LogPath)
    }
    $json = $payload | ConvertTo-Json -Depth 8
    $path = Get-AgentStatusPath
    $tmp = "$path.tmp"
    [System.IO.File]::WriteAllText($tmp, $json, (New-Object System.Text.UTF8Encoding($false)))
    Move-Item -Path $tmp -Destination $path -Force
}

# ── small helpers ───────────────────────────────────────────────────────────

function Test-Elevated {
    try {
        $id = [Security.Principal.WindowsIdentity]::GetCurrent()
        $pr = New-Object Security.Principal.WindowsPrincipal($id)
        return $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    } catch { return $false }
}

function ConvertTo-Hashtable($Object) {
    if ($null -eq $Object) { return $null }
    if ($Object -is [System.Collections.IDictionary]) { return $Object }
    if ($Object -is [System.Management.Automation.PSCustomObject]) {
        $h = [ordered]@{}
        foreach ($p in $Object.PSObject.Properties) {
            $v = $p.Value
            if ($v -is [System.Management.Automation.PSCustomObject]) { $h[$p.Name] = ConvertTo-Hashtable $v }
            elseif ($v -is [System.Collections.IEnumerable] -and $v -isnot [string]) {
                $h[$p.Name] = @($v | ForEach-Object { $_ })
            } else { $h[$p.Name] = $v }
        }
        return $h
    }
    $Object
}

function Merge-Settings($Base, $Override) {
    if ($null -eq $Override) { return $Base }
    foreach ($key in $Override.Keys) {
        $ov = $Override[$key]
        if ($ov -is [System.Collections.IDictionary] -and $Base.Contains($key) -and $Base[$key] -is [System.Collections.IDictionary]) {
            Merge-Settings $Base[$key] $ov | Out-Null
        } else {
            $Base[$key] = $ov
        }
    }
    $Base
}

function ConvertTo-Num($Value) {
    $s = "$Value".Trim()
    if (-not $s) { return $null }
    if ($s -match 'N/A|Not Supported|Insufficient') { return $null }
    $d = 0.0
    if ([double]::TryParse($s, [System.Globalization.NumberStyles]::Float, [System.Globalization.CultureInfo]::InvariantCulture, [ref]$d)) {
        return $d
    }
    $null
}

function Convert-KelvinTenths($Raw) {
    $v = ConvertTo-Num $Raw
    if ($null -eq $v) { return $null }
    if ($v -lt 2000 -or $v -gt 5000) { return $null }   # 200–500 K, plausible sensors only
    $c = $v / 10.0 - 273.15
    if ($c -lt -10 -or $c -gt 150) { return $null }
    [math]::Round($c, 1)
}

# ── machine profile ─────────────────────────────────────────────────────────

function Get-DefaultSettings {
    [ordered]@{
        thermal    = [ordered]@{ limit_c = 90; recover_c = 82 }
        power      = [ordered]@{
            performance = [ordered]@{ min_ac = 50; min_dc = 20; max_ac = 100; max_dc = 100; boost_ac = 2; boost_dc = 1; cool_ac = 0; cool_dc = 0 }
            balanced    = [ordered]@{ min_ac = 5;  min_dc = 5;  max_ac = 100; max_dc = 100; boost_ac = 1; boost_dc = 1; cool_ac = 0; cool_dc = 0 }
            saver       = [ordered]@{ min_ac = 5;  min_dc = 5;  max_ac = 60;  max_dc = 50;  boost_ac = 0; boost_dc = 0; cool_ac = 1; cool_dc = 1 }
        }
        watch      = @('steam', 'steamwebhelper', 'cs2', 'dota2', 'javaw', 'Minecraft*', 'dummynation')
        auto       = [ordered]@{ enter_pct = 70; enter_s = 3; exit_pct = 40; exit_s = 20; hold_s = 15; cooldown_s = 10 }
        ram_relief = [ordered]@{
            enabled         = $true
            min_avail_pct   = 10
            release_pct     = 16
            commit_pct      = 92
            min_process_mb  = 300
            deep_process_mb = 100
            max_processes   = 24
            budget_mb       = 1536
            deep_budget_mb  = 4096
            cooldown_s      = 120
            escalate_after  = 2
            protect_foreground = $true
            protected       = @('System', 'Idle', 'Registry', 'Memory Compression', 'csrss', 'wininit',
                'winlogon', 'services', 'lsass', 'smss', 'dwm', 'explorer', 'powershell', 'pwsh',
                'system-optimizer*', 'MsMpEng', 'audiodg')
        }
        gpu        = [ordered]@{
            enabled          = $true
            control          = $true
            power_limit_w    = 0
            game_power_limit_w = 0
            guard_power_limit_w = 0
            clock_lock       = ''
            game_clock_lock  = ''
        }
    }
}

function Get-MachineProfile([hashtable]$Hardware) {
    $settings = Get-DefaultSettings
    $dir = Join-Path $PSScriptRoot 'machines'
    if (-not (Test-Path $dir)) {
        Write-Log 'profile: no machines/ directory, using defaults'
        return @{ Name = $null; Settings = $settings }
    }
    foreach ($file in (Get-ChildItem -Path $dir -Filter '*.json' | Sort-Object Name)) {
        try {
            $raw = Get-Content -Raw -Path $file.FullName | ConvertFrom-Json
        } catch {
            Write-Log "profile: $($file.Name) is not valid JSON, skipped"
            continue
        }
        $modelOk = $true
        $cpuOk = $true
        if ($raw.match -and $raw.match.model) { $modelOk = ($Hardware.model -like [string]$raw.match.model) }
        if ($raw.match -and $raw.match.cpu) { $cpuOk = ($Hardware.cpu -like [string]$raw.match.cpu) }
        if (-not ($modelOk -and $cpuOk)) { continue }

        $name = $file.BaseName
        if ($raw.name) { $name = [string]$raw.name }
        $override = ConvertTo-Hashtable $raw
        foreach ($section in @('thermal', 'power', 'watch', 'auto', 'ram_relief', 'gpu')) {
            if ($override.Contains($section)) {
                if ($override[$section] -is [System.Collections.IDictionary] -and $settings[$section] -is [System.Collections.IDictionary]) {
                    Merge-Settings $settings[$section] $override[$section] | Out-Null
                } else {
                    $settings[$section] = $override[$section]
                }
            }
        }
        Write-Log "profile: machine profile '$name' matched"
        return @{ Name = $name; Settings = $settings }
    }
    Write-Log 'profile: no machine profile matched, using defaults'
    @{ Name = $null; Settings = $settings }
}

# ── hardware, capabilities ──────────────────────────────────────────────────

function Get-Hardware {
    if ($script:Hardware) { return $script:Hardware }
    $cs = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue
    $cpu = Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
    $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
    $gpus = @()
    foreach ($a in (Get-CimInstance -ClassName Win32_VideoController -ErrorAction SilentlyContinue)) {
        $vendor = 'unknown'
        if ($a.PNPDeviceID -match 'VEN_([0-9A-F]{4})') {
            switch ($Matches[1]) {
                '10DE' { $vendor = 'nvidia' }
                '1002' { $vendor = 'amd' }
                '8086' { $vendor = 'intel' }
                '1414' { $vendor = 'microsoft' }
            }
        }
        $vram = 0
        if ($a.AdapterRAM -ne $null) { $vram = [math]::Round([double]$a.AdapterRAM / 1GB, 1) }
        $gpus += [ordered]@{
            name    = [string]$a.Name
            vendor  = $vendor
            driver  = [string]$a.DriverVersion
            vram_gb = $vram
            status  = [string]$a.Status
        }
    }
    $discrete = $gpus | Where-Object { $_.vendor -in @('nvidia', 'amd') } | Select-Object -First 1
    $primary = $gpus | Select-Object -First 1
    $primaryName = $null
    if ($discrete) { $primaryName = $discrete.name } elseif ($primary) { $primaryName = $primary.name }

    $battery = Get-CimInstance -ClassName Win32_Battery -ErrorAction SilentlyContinue
    $model = 'unknown'
    if ($cs -and $cs.Model) { $model = [string]$cs.Model }
    if ($cs -and $cs.Manufacturer -and $model -notlike "$($cs.Manufacturer)*") {
        $model = '{0} {1}' -f $cs.Manufacturer, $model
    }

    $script:Hardware = [ordered]@{
        os      = [string]$os.Caption
        build   = [string]$os.Version
        model   = $model
        cpu     = [string]$cpu.Name
        cores   = [int]$cpu.NumberOfCores
        threads = [int]$cpu.NumberOfLogicalProcessors
        ram_gb  = [math]::Round([double]$cs.TotalPhysicalMemory / 1GB, 1)
        gpu     = $primaryName
        gpus    = @($gpus)
        battery = [bool]$battery
    }
    $script:Hardware
}

# Temperature sources, cheapest first. Localised Windows can rename counters,
# so every source is tried and the one that works is remembered.
function Get-CpuTemperature {
    if ($script:TempSource -eq 'off') { return $null }
    if (-not $script:TempSource -or $script:TempSource -eq 'perf-class') {
        try {
            $z = Get-CimInstance -ClassName Win32_PerfFormattedData_Counters_ThermalZoneInformation -ErrorAction Stop |
                Where-Object { $_.Temperature -gt 0 }
            if ($z) {
                $max = ($z | ForEach-Object { Convert-KelvinTenths $_.Temperature } | Where-Object { $null -ne $_ } | Measure-Object -Maximum).Maximum
                if ($null -ne $max) { $script:TempSource = 'perf-class'; return [double]$max }
            }
        } catch { }
    }
    if (-not $script:TempSource -or $script:TempSource -eq 'counter') {
        try {
            $s = Get-Counter -Counter '\Thermal Zone Information(*)\Temperature' -SampleInterval 1 -MaxSamples 1 -ErrorAction Stop
            $vals = $s.CounterSamples | ForEach-Object { Convert-KelvinTenths $_.CookedValue } | Where-Object { $null -ne $_ }
            if ($vals) { $script:TempSource = 'counter'; return [double](($vals | Measure-Object -Maximum).Maximum) }
        } catch { }
    }
    if (-not $script:TempSource -or $script:TempSource -eq 'acpi') {
        try {
            $zones = Get-CimInstance -Namespace 'root/WMI' -ClassName MSAcpi_ThermalZoneTemperature -ErrorAction Stop
            $vals = $zones | ForEach-Object { Convert-KelvinTenths $_.CurrentTemperature } | Where-Object { $null -ne $_ }
            if ($vals) { $script:TempSource = 'acpi'; return [double](($vals | Measure-Object -Maximum).Maximum) }
        } catch { }
    }
    $script:TempSource = 'off'
    $null
}

function Get-NvidiaSmi {
    if ($script:NvSmiChecked) { return $script:NvSmiPath }
    $script:NvSmiChecked = $true
    $cmd = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
    if ($cmd) { $script:NvSmiPath = $cmd.Source; return $script:NvSmiPath }
    $alt = Join-Path $env:ProgramFiles 'NVIDIA Corporation\NVSMI\nvidia-smi.exe'
    if (Test-Path $alt) { $script:NvSmiPath = $alt }
    $script:NvSmiPath
}

function Invoke-NvidiaSmi([string[]]$Arguments) {
    $exe = Get-NvidiaSmi
    if (-not $exe) { return $null }
    try {
        $out = & $exe @Arguments 2>&1
        [pscustomobject]@{ Output = (($out | ForEach-Object { "$_" }) -join "`n"); Code = $LASTEXITCODE }
    } catch {
        [pscustomobject]@{ Output = "$($_.Exception.Message)"; Code = 1 }
    }
}

function Get-NvidiaField([string]$Query) {
    $r = Invoke-NvidiaSmi @('--query-gpu=' + $Query, '--format=csv,noheader,nounits')
    if (-not $r -or $r.Code -ne 0 -or -not $r.Output.Trim()) { return $null }
    @($r.Output -split "`n" | Where-Object { $_.Trim() } | ForEach-Object { $_.Trim() })
}

function Update-GpuInventory {
    if ($script:GpuInventory) { return $script:GpuInventory }
    $hw = Get-Hardware
    $nv = [ordered]@{
        present      = $false
        smi          = [bool](Get-NvidiaSmi)
        cards        = @()
        power_min_w  = $null
        power_max_w  = $null
        power_now_w  = $null
        clock_max_mhz = $null
    }
    if ($nv.smi) {
        $names = Get-NvidiaField 'index,name,memory.total,driver_version'
        if ($names) {
            $nv.present = $true
            foreach ($line in $names) {
                $p = $line -split '\s*,\s*'
                if ($p.Count -ge 4) {
                    $nv.cards += [ordered]@{ index = $p[0]; name = $p[1]; vram_mb = (ConvertTo-Num $p[2]); driver = $p[3] }
                }
            }
        }
        $lim = Get-NvidiaField 'power.min_limit,power.max_limit,power.limit'
        if ($lim -and $lim.Count -gt 0) {
            $p = $lim[0] -split '\s*,\s*'
            if ($p.Count -ge 3) {
                $nv.power_min_w = ConvertTo-Num $p[0]
                $nv.power_max_w = ConvertTo-Num $p[1]
                $nv.power_now_w = ConvertTo-Num $p[2]
            }
        }
        $clk = Get-NvidiaField 'clocks.max.graphics'
        if ($clk -and $clk.Count -gt 0) { $nv.clock_max_mhz = ConvertTo-Num $clk[0] }
    }

    $controls = [ordered]@{
        power_limit = $false
        clock_lock  = $false
        reason      = 'nvidia-smi not found'
    }
    if ($nv.smi -and $nv.present) {
        if (-not (Test-Elevated)) {
            $controls.reason = 'needs an elevated shell'
        } elseif ($null -ne $nv.power_min_w -and $null -ne $nv.power_max_w -and $nv.power_max_w -gt $nv.power_min_w) {
            $controls.power_limit = $true
            $controls.clock_lock = $true
            if ($nv.clock_max_mhz -le 0) { $controls.clock_lock = $false }
            $controls.reason = 'nvidia-smi reports settable limits'
            if ($nv.cards.Count -eq 0) { $controls.power_limit = $false; $controls.clock_lock = $false; $controls.reason = 'nvidia-smi lists no GPU name' }
        } else {
            $controls.reason = 'driver exposes no power/clock range (typical on laptop GPUs)'
        }
    }

    $script:GpuInventory = [ordered]@{
        adapters = @($hw.gpus)
        nvidia   = $nv
        controls = $controls
    }
    $script:GpuInventory
}

function Update-GpuTelemetry {
    if ($script:GpuTick -eq $script:Tick) { return $script:GpuTelemetry }
    $script:GpuTick = $script:Tick
    $t = [ordered]@{ temp_c = $null; util_pct = $null; mem_used_mb = $null; clock_mhz = $null; power_w = $null; available = $false }
    $inv = Update-GpuInventory
    if (-not $inv.nvidia.present) { $script:GpuTelemetry = $t; return $t }
    $line = Get-NvidiaField 'temperature.gpu,utilization.gpu,memory.used,clocks.gr,power.draw'
    if ($line -and $line.Count -gt 0) {
        $p = $line[0] -split '\s*,\s*'
        if ($p.Count -ge 5) {
            $t.temp_c = ConvertTo-Num $p[0]
            $t.util_pct = ConvertTo-Num $p[1]
            $t.mem_used_mb = ConvertTo-Num $p[2]
            $t.clock_mhz = ConvertTo-Num $p[3]
            $t.power_w = ConvertTo-Num $p[4]
            $t.available = $true
        }
    }
    $script:GpuTelemetry = $t
    $t
}

function Get-GpuTemperature {
    $t = Update-GpuTelemetry
    $t.temp_c
}

function Set-GpuPowerLimit([int]$Watts) {
    $inv = Update-GpuInventory
    if ($Watts -le 0 -or -not $inv.controls.power_limit) {
        Write-Log ("gpu: power limit {0} W not applied ({1})" -f $Watts, $inv.controls.reason)
        return $false
    }
    $w = [math]::Min([math]::Max($Watts, [int]$inv.nvidia.power_min_w), [int]$inv.nvidia.power_max_w)
    if ($w -ne $Watts) { Write-Log ("gpu: power limit {0} W clamped to {1} W (driver range {2}-{3} W)" -f $Watts, $w, $inv.nvidia.power_min_w, $inv.nvidia.power_max_w) }
    $state = Read-State
    if (-not $state.gpu.ContainsKey('original_power_limit_w') -and $null -ne $inv.nvidia.power_now_w) {
        $state.gpu['original_power_limit_w'] = $inv.nvidia.power_now_w
        Save-State $state
    }
    if ($DryRun) {
        Write-Log "DRY-RUN: would set GPU power limit $w W"
        return $false
    }
    $r = Invoke-NvidiaSmi @('-i', '0', '-pl', "$w")
    if (-not $r -or $r.Code -ne 0) {
        $why = 'unknown error'
        if ($r) { $why = ($r.Output -split "`n" | Select-Object -First 1) }
        Write-Log "gpu: power limit $w W rejected by the driver ($why)"
        return $false
    }
    $read = Get-NvidiaField 'power.limit'
    $verified = $false
    if ($read -and $read.Count -gt 0) {
        $now = ConvertTo-Num $read[0]
        if ($null -ne $now -and [math]::Abs($now - $w) -le 1) { $verified = $true }
    }
    Write-Log ("gpu: power limit -> {0} W ({1})" -f $w, $(if ($verified) { 'verified via nvidia-smi' } else { 'readback mismatch' }))
    $verified
}

function Set-GpuClockLock([string]$Lock) {
    if (-not $Lock) { return $false }
    $inv = Update-GpuInventory
    if (-not $inv.controls.clock_lock) {
        Write-Log "gpu: clock lock '$Lock' not applied ($($inv.controls.reason))"
        return $false
    }
    if ($DryRun) {
        Write-Log "DRY-RUN: would lock GPU graphics clocks to $Lock MHz"
        return $false
    }
    $r = Invoke-NvidiaSmi @('-i', '0', '-lgc', $Lock)
    if (-not $r -or $r.Code -ne 0) {
        $why = 'unknown error'
        if ($r) { $why = ($r.Output -split "`n" | Select-Object -First 1) }
        Write-Log "gpu: clock lock '$Lock' rejected by the driver ($why)"
        return $false
    }
    $state = Read-State
    $state.gpu['clock_lock'] = $Lock
    Save-State $state
    Write-Log "gpu: graphics clocks locked to $Lock MHz (driver accepted; lock state is not reported back, so UNVERIFIED)"
    $true
}

function Restore-Gpu {
    $inv = Update-GpuInventory
    $state = Read-State
    $restored = $false
    if ($state.gpu.ContainsKey('clock_lock') -and $state.gpu['clock_lock']) {
        if ($DryRun) {
            Write-Log "DRY-RUN: would clear the GPU clock lock"
        } else {
            $r = Invoke-NvidiaSmi @('-i', '0', '-rgc')
            if ($r -and $r.Code -eq 0) { Write-Log 'gpu: clock lock cleared'; $restored = $true }
            else { Write-Log 'gpu: clearing the clock lock failed (driver refused -rgc)' }
        }
        $state.gpu.Remove('clock_lock')
    }
    if ($state.gpu.ContainsKey('original_power_limit_w')) {
        $orig = $state.gpu['original_power_limit_w']
        if ($DryRun) {
            Write-Log "DRY-RUN: would restore the GPU power limit to $orig W"
        } elseif ($inv.controls.power_limit -and $null -ne $orig) {
            $r = Invoke-NvidiaSmi @('-i', '0', '-pl', "$([int]$orig)")
            if ($r -and $r.Code -eq 0) { Write-Log "gpu: power limit restored to $orig W"; $restored = $true }
            else { Write-Log "gpu: restoring the power limit to $orig W failed" }
        }
        $state.gpu.Remove('original_power_limit_w')
    }
    Save-State $state
    $restored
}

function Get-Capabilities {
    $inv = Update-GpuInventory
    $thermalCpu = $false
    if ($script:TempSource -ne 'off') {
        $thermalCpu = $null -ne (Get-CpuTemperature)
    }
    $ramRelief = $false
    try {
        if (-not ('So.Native' -as [type])) {
            Add-Type -Namespace So -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("psapi.dll")]
public static extern bool EmptyWorkingSet(System.IntPtr hProcess);
'@ -ErrorAction Stop
        }
        $ramRelief = $true
    } catch { $ramRelief = $false }

    [ordered]@{
        scheme      = [bool](Get-Command powercfg.exe -ErrorAction SilentlyContinue)
        priority    = $true
        thermal_cpu = $thermalCpu
        thermal_gpu = [bool]$inv.nvidia.present
        gpu         = ($inv.adapters.Count -gt 0)
        gpu_control = [bool]($inv.controls.power_limit -or $inv.controls.clock_lock)
        governor    = $false
        epp         = $false
        ram_relief  = $ramRelief
    }
}

# ── load, battery, memory ───────────────────────────────────────────────────

function Get-LoadPercent {
    try {
        $p = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction Stop
        if ($p -and $null -ne $p.PercentProcessorTime) { return [double]$p.PercentProcessorTime }
    } catch { }
    try {
        $s = Get-Counter -Counter '\Processor(_Total)\% Processor Time' -SampleInterval 1 -MaxSamples 1 -ErrorAction Stop
        return [double]$s.CounterSamples[0].CookedValue
    } catch { }
    try {
        $avg = Get-CimInstance -ClassName Win32_Processor -ErrorAction Stop |
            Measure-Object -Property LoadPercentage -Average
        return [double]$avg.Average
    } catch { }
    0.0
}

function Get-BatteryState {
    $bs = Get-CimInstance -Namespace 'root/WMI' -ClassName BatteryStatus -ErrorAction SilentlyContinue
    $wb = Get-CimInstance -ClassName Win32_Battery -ErrorAction SilentlyContinue
    $present = [bool]($bs -or $wb)
    $onAc = $true
    $charge = $null
    if ($bs) {
        $onAc = [bool]$bs.PowerOnline
    } elseif ($wb) {
        $onAc = ([int]$wb.BatteryStatus -eq 2)
    }
    if ($wb -and $null -ne $wb.EstimatedChargeRemaining) { $charge = [double]$wb.EstimatedChargeRemaining }
    [ordered]@{ present = $present; on_ac = $onAc; charge_pct = $charge }
}

function Get-MemoryStatus {
    try {
        $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop
        $totalKb = [double]$os.TotalVisibleMemorySize
        $freeKb = [double]$os.FreePhysicalMemory
        $commitPct = 0.0
        if ($os.TotalVirtualMemorySize -gt 0) {
            $commitPct = [math]::Round((1.0 - ([double]$os.FreeVirtualMemory / [double]$os.TotalVirtualMemorySize)) * 100.0, 1)
        }
        if ($totalKb -le 0) { return [ordered]@{ total_mb = 0; available_mb = 0; avail_pct = 100.0; commit_pct = 0.0 } }
        [ordered]@{
            total_mb     = [math]::Round($totalKb / 1024, 0)
            available_mb = [math]::Round($freeKb / 1024, 0)
            avail_pct    = [math]::Round($freeKb / $totalKb * 100.0, 1)
            commit_pct   = $commitPct
        }
    } catch {
        [ordered]@{ total_mb = 0; available_mb = 0; avail_pct = 100.0; commit_pct = 0.0 }
    }
}

function Get-AvailableMemoryPct { (Get-MemoryStatus).avail_pct }

# ── watcher and priority ────────────────────────────────────────────────────

# Pure: names in, matched names out. (The old code assigned $matches, which is
# the automatic regex variable — it clobbered the match result. Never again.)
function Get-WatchedNames([string[]]$Names, [string[]]$Watch) {
    $hits = New-Object System.Collections.Generic.List[string]
    foreach ($n in $Names) {
        foreach ($w in $Watch) {
            if ($n -like $w) {
                if (-not $hits.Contains($n)) { $hits.Add($n) }
                break
            }
        }
    }
    @($hits | Sort-Object)
}

function Get-WatchedProcesses([string[]]$Watch) {
    $procs = Get-Process -ErrorAction SilentlyContinue
    if (-not $procs) { return @() }
    Get-WatchedNames -Names @($procs | Select-Object -ExpandProperty ProcessName -Unique) -Watch $Watch
}

function Set-GamePriority([string[]]$Names) {
    if (-not $Names -or $Names.Count -eq 0) { return }
    $state = Read-State
    $changed = $false
    foreach ($name in $Names) {
        foreach ($p in (Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            try {
                if (-not $state.priorities.ContainsKey($name)) {
                    $state.priorities[$name] = [string]$p.PriorityClass
                    $changed = $true
                }
                if ([string]$p.PriorityClass -ne 'High') {
                    $p.PriorityClass = [System.Diagnostics.ProcessPriorityClass]::High
                    Write-Log "$name priority: High"
                }
            } catch {
                Write-Log "PRIORITY: $name refused High ($($_.Exception.Message))"
            }
        }
    }
    if ($changed) { Save-State $state }
}

function Restore-Priority {
    $state = Read-State
    if ($state.priorities.Count -eq 0) { return }
    foreach ($name in @($state.priorities.Keys)) {
        $target = [string]$state.priorities[$name]
        foreach ($p in (Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            try {
                $p.PriorityClass = [System.Diagnostics.ProcessPriorityClass]$target
                Write-Log "$name priority: restored to $target"
            } catch {
                Write-Log "PRIORITY: $name could not be restored to $target ($($_.Exception.Message))"
            }
        }
    }
    $state.priorities = @{}
    Save-State $state
}

# ── RAM relief ──────────────────────────────────────────────────────────────
#
# EmptyWorkingSet is a trim, not a cache purge: the pages go to the standby
# list and the process faults them back in if it needs them. It is therefore
# safe, but it is also nearly free to overdo, so the agent uses a ladder:
#
#   L1: processes above min_process_mb, budget max_processes / budget_mb
#   L2: also processes above deep_process_mb, budget deep_budget_mb
#
# L2 is only used when L1 did not relieve the pressure (two consecutive hits).
# The foreground window's process is never trimmed, the protected list holds
# the Windows core, and the agent never kills anything.

function Get-ForegroundPid {
    try {
        if (-not ('So.Win32' -as [type])) {
            Add-Type -Namespace So -Name Win32 -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern System.IntPtr GetForegroundWindow();
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern uint GetWindowThreadProcessId(System.IntPtr hWnd, out uint processId);
'@ -ErrorAction Stop
        }
        $hwnd = [So.Win32]::GetForegroundWindow()
        if ($hwnd -eq [System.IntPtr]::Zero) { return 0 }
        $procId = 0
        [void][So.Win32]::GetWindowThreadProcessId($hwnd, [ref]$procId)
        [int]$procId
    } catch { 0 }
}

function Trim-WorkingSets($Settings, [int]$Level) {
    $ram = $Settings.ram_relief
    $minMb = if ($Level -ge 2) { [double]$ram.deep_process_mb } else { [double]$ram.min_process_mb }
    $budgetMb = if ($Level -ge 2) { [double]$ram.deep_budget_mb } else { [double]$ram.budget_mb }
    $maxProcs = [int]$ram.max_processes
    $foregroundPid = 0
    if ($ram.protect_foreground) { $foregroundPid = Get-ForegroundPid }
    $protected = @($ram.protected)

    $candidates = @()
    foreach ($p in (Get-Process -ErrorAction SilentlyContinue)) {
        try {
            if ($p.Id -eq $PID -or $p.Id -eq $foregroundPid) { continue }
            if ($p.WorkingSet64 -lt ($minMb * 1MB)) { continue }
            $skip = $false
            foreach ($pat in $protected) { if ($p.ProcessName -like $pat) { $skip = $true; break } }
            if ($skip) { continue }
            $candidates += $p
        } catch { }
    }
    $candidates = @($candidates | Sort-Object -Property WorkingSet64 -Descending)

    $count = 0
    $freed = 0.0
    $usedMb = 0.0
    $names = @()
    foreach ($p in $candidates) {
        if ($count -ge $maxProcs) { break }
        if ($usedMb -ge $budgetMb) { break }
        try {
            $before = [double]$p.WorkingSet64
            if ([So.Native]::EmptyWorkingSet($p.Handle)) {
                $p.Refresh()
                $delta = [math]::Max(0.0, $before - [double]$p.WorkingSet64)
                $freed += $delta
                $usedMb += ($delta / 1MB)
                $count++
                $names += $p.ProcessName
            }
        } catch { }
    }
    [pscustomobject]@{ Count = $count; FreedMb = [math]::Round($freed / 1MB, 1); Names = @($names) }
}

function Invoke-RamRelief($Settings) {
    $ram = $Settings.ram_relief
    if (-not $ram.enabled) { return $null }

    if (-not $script:RamState) {
        $script:RamState = @{ level = 1; hits = 0; latched = $false; last_run = $null; runs = 0; freed_total_mb = 0.0; last_reason = '' }
    }
    $rs = $script:RamState
    $now = Get-Date
    $mem = Get-MemoryStatus

    # Hysteresis: once latched, stay quiet until memory recovered past
    # release_pct. Without it the agent trims every cooldown forever.
    if ($rs.latched -and $mem.avail_pct -ge [double]$ram.release_pct) {
        $rs.latched = $false
        $rs.level = 1
        $rs.hits = 0
    }

    $pressure = ($mem.avail_pct -le [double]$ram.min_avail_pct) -or ($mem.commit_pct -ge [double]$ram.commit_pct)
    if (-not $pressure -or $rs.latched) { return $null }
    if ($rs.last_run -and ($now - $rs.last_run).TotalSeconds -lt [double]$ram.cooldown_s) { return $null }

    $rs.hits++
    $level = 1
    if ($rs.hits -ge [int]$ram.escalate_after) { $level = 2 }
    $rs.level = $level

    if ($DryRun) {
        Write-Log ('DRY-RUN: would trim working sets at level {0} (available {1}% < {2}%, commit {3}%)' -f `
                $level, $mem.avail_pct, $ram.min_avail_pct, $mem.commit_pct)
        return $null
    }

    $trim = Trim-WorkingSets -Settings $Settings -Level $level
    $rs.last_run = $now
    $rs.runs++
    $rs.freed_total_mb = [math]::Round($rs.freed_total_mb + $trim.FreedMb, 1)
    $rs.latched = $true
    $why = if ($mem.avail_pct -le [double]$ram.min_avail_pct) { 'available {0:N1}% < {1}%' -f $mem.avail_pct, $ram.min_avail_pct } else { 'commit {0:N1}% >= {1}%' -f $mem.commit_pct, $ram.commit_pct }
    $rs.last_reason = 'L{0}: {1}' -f $level, $why

    if ($trim.Count -gt 0) {
        Write-Log ('ram: L{0} trimmed {1} process(es), freed {2:N1} MB ({3})' -f $level, $trim.Count, $trim.FreedMb, $rs.last_reason)
        # A level that freed real memory resets the escalation ladder.
        if ($trim.FreedMb -ge 64) { $rs.hits = 0 }
    } else {
        Write-Log ('ram: L{0} found nothing to trim ({1})' -f $level, $rs.last_reason)
    }

    [ordered]@{
        level        = $level
        processes    = $trim.Count
        freed_mb     = $trim.FreedMb
        freed_total_mb = $rs.freed_total_mb
        runs         = $rs.runs
        available_pct = $mem.avail_pct
        commit_pct   = $mem.commit_pct
        reason       = $rs.last_reason
        processes_names = @($trim.Names)
    }
}

# ── powercfg ────────────────────────────────────────────────────────────────

function Invoke-Powercfg([string[]]$Arguments) {
    $out = & powercfg.exe @Arguments 2>&1
    [pscustomobject]@{ Output = (($out | ForEach-Object { "$_" }) -join "`n"); Code = $LASTEXITCODE }
}

function Get-PowerSchemes {
    $r = Invoke-Powercfg @('/list')
    $list = @()
    foreach ($line in ($r.Output -split "`n")) {
        if ($line -match '([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})') {
            $guid = $Matches[1].ToLower()
            $name = ''
            if ($line -match '\(([^)]+)\)') { $name = $Matches[1] }
            $list += [pscustomobject]@{ Guid = $guid; Name = $name; Active = $line.TrimEnd().EndsWith('*') }
        }
    }
    $list
}

function Get-ActiveSchemeGuid {
    $r = Invoke-Powercfg @('/getactivescheme')
    if ($r.Output -match '([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})') {
        return $Matches[1].ToLower()
    }
    $null
}

function Get-SchemeLabel([string]$Guid) {
    if (-not $Guid) { return 'unknown' }
    $state = Read-State
    foreach ($key in $state.schemes.Keys) {
        if ([string]$state.schemes[$key] -eq $Guid) { return [string]$key }
    }
    foreach ($key in $script:SchemeBase.Keys) {
        if ($script:SchemeBase[$key] -eq $Guid) { return $key }
    }
    'unknown'
}

function Ensure-AgentScheme([string]$Name) {
    $state = Read-State
    if ($state.schemes.ContainsKey($Name)) {
        $known = [string]$state.schemes[$Name]
        $exists = Get-PowerSchemes | Where-Object { $_.Guid -eq $known }
        if ($exists) { return $known }
        $state.schemes.Remove($Name)
        Save-State $state
    }
    $base = $script:SchemeBase[$Name]
    if (-not $base) { throw "unknown scheme '$Name'" }
    $r = Invoke-Powercfg @('/duplicatescheme', $base)
    if ($r.Code -ne 0) { throw "powercfg /duplicatescheme failed for $Name (exit $($r.Code))" }
    $guid = $null
    if ($r.Output -match '([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})') {
        $guid = $Matches[1].ToLower()
    }
    if (-not $guid -or $guid -eq $base) { throw "powercfg /duplicatescheme returned no new GUID for $Name" }
    $null = Invoke-Powercfg @('/changename', $guid, "$($script:SchemePrefix)$Name")
    $state.schemes[$Name] = $guid
    Save-State $state
    Write-Log "scheme: created '$Name' as $guid"
    $guid
}

function Set-ActiveScheme([string]$Guid) {
    $r = Invoke-Powercfg @('/setactive', $Guid)
    if ($r.Code -ne 0) { throw "powercfg /setactive failed (exit $($r.Code)): $($r.Output)" }
    $now = Get-ActiveSchemeGuid
    if ($now -ne $Guid) { throw "powercfg /setactive did not stick (active is $now)" }
}

function Get-TuningIndex([string]$Guid, [string]$Alias) {
    $r = Invoke-Powercfg @('/qh', $Guid, 'SUB_PROCESSOR', $Alias)
    $ac = $null
    $dc = $null
    if ($r.Output -match '(?im)Current AC Power Setting Index:\s*0x([0-9a-f]+)') { $ac = [Convert]::ToInt32($Matches[1], 16) }
    if ($r.Output -match '(?im)Current DC Power Setting Index:\s*0x([0-9a-f]+)') { $dc = [Convert]::ToInt32($Matches[1], 16) }
    [pscustomobject]@{ Ac = $ac; Dc = $dc }
}

function Set-ProcessorTuning([string]$Guid, [string]$Name) {
    $t = $script:Settings.power[$Name]
    if (-not $t) { return }
    $spec = @(
        @{ Alias = 'PROCTHROTTLEMIN'; Ac = [int]$t.min_ac; Dc = [int]$t.min_dc },
        @{ Alias = 'PROCTHROTTLEMAX'; Ac = [int]$t.max_ac; Dc = [int]$t.max_dc },
        @{ Alias = 'PERFBOOSTMODE';  Ac = [int]$t.boost_ac; Dc = [int]$t.boost_dc },
        @{ Alias = 'SYSCOOLPOL';     Ac = [int]$t.cool_ac; Dc = [int]$t.cool_dc }
    )
    $fails = 0
    foreach ($s in $spec) {
        $ra = Invoke-Powercfg @('/setacvalueindex', $Guid, 'SUB_PROCESSOR', $s.Alias, "$($s.Ac)")
        if ($ra.Code -ne 0) { $fails++; Write-Log "tuning: $($s.Alias) AC write failed (exit $($ra.Code))" }
        $rd = Invoke-Powercfg @('/setdcvalueindex', $Guid, 'SUB_PROCESSOR', $s.Alias, "$($s.Dc)")
        if ($rd.Code -ne 0) { $fails++; Write-Log "tuning: $($s.Alias) DC write failed (exit $($rd.Code))" }
    }
    $null = Invoke-Powercfg @('/setactive', $Guid)
    $parts = @()
    $mismatch = 0
    foreach ($s in $spec) {
        $v = Get-TuningIndex $Guid $s.Alias
        $parts += ('{0} AC 0x{1:x2} DC 0x{2:x2}' -f $s.Alias, $(if ($null -ne $v.Ac) { $v.Ac } else { 0 }), $(if ($null -ne $v.Dc) { $v.Dc } else { 0 }))
        if ($null -eq $v.Ac -or $v.Ac -ne $s.Ac) { $mismatch++ }
        if ($null -eq $v.Dc -or $v.Dc -ne $s.Dc) { $mismatch++ }
    }
    Write-Log ('tuning: ' + ($parts -join ' | '))
    if ($mismatch -eq 0 -and $fails -eq 0) { Write-Log 'tuning: verified via powercfg /qh' }
    else { Write-Log "tuning: $mismatch value(s) did not read back as requested" }
}

# ── decisions (pure, unit-tested) ───────────────────────────────────────────

function Update-AutoState {
    param(
        $State,
        [double]$LoadPct,
        [datetime]$Now,
        $Settings
    )
    $alpha = 0.3
    if ($null -eq $State -or $null -eq $State.ema) { $ema = $LoadPct } else { $ema = [double]$State.ema + $alpha * ($LoadPct - [double]$State.ema) }
    $out = [ordered]@{
        ema       = $ema
        since     = $null
        boost     = $false
        boost_since = $null
        cooldown_until = $null
    }
    if ($State) {
        foreach ($k in @('since', 'boost', 'boost_since', 'cooldown_until')) {
            if ($State.Contains($k)) { $out[$k] = $State[$k] }
        }
        if ($null -ne $State.ema) { $out.ema = $ema }
    }
    $cooldown = $null
    if ($out.cooldown_until) { $cooldown = [datetime]$out.cooldown_until }

    if (-not $out.boost) {
        if ($ema -ge [double]$Settings.enter_pct) {
            if (-not $out.since) { $out.since = $Now }
            $held = ($Now - [datetime]$out.since).TotalSeconds
            $free = (-not $cooldown) -or ($Now -ge $cooldown)
            if ($held -ge [double]$Settings.enter_s -and $free) {
                $out.boost = $true
                $out.boost_since = $Now
                $out.cooldown_until = $null
            }
        } else {
            $out.since = $null
        }
    } else {
        $heldFor = ($Now - [datetime]$out.boost_since).TotalSeconds
        if ($heldFor -ge [double]$Settings.hold_s -and $ema -le [double]$Settings.exit_pct) {
            $out.boost = $false
            $out.boost_since = $null
            $out.cooldown_until = $Now.AddSeconds([double]$Settings.cooldown_s)
        }
    }
    $out
}

function Get-Decision {
    param(
        [string]$Requested = 'auto',
        [string[]]$Games = @(),
        $TempC = $null,
        [bool]$OnAc = $true,
        $ChargePct = $null,
        [bool]$AllowPerformanceOnBattery = $false,
        [bool]$GuardTripped = $false,
        [bool]$AutoBoost = $false,
        $Settings
    )
    $limit = [double]$Settings.thermal.limit_c
    $recover = [double]$Settings.thermal.recover_c
    $tripped = $GuardTripped
    if ($null -ne $TempC) {
        if (-not $tripped -and [double]$TempC -ge $limit) { $tripped = $true }
        elseif ($tripped -and [double]$TempC -le $recover) { $tripped = $false }
    }

    if ($Requested -ne 'auto') {
        $mode = $Requested
        $reason = "manual profile '$Requested'"
    } elseif (@($Games).Count -gt 0) {
        $mode = 'performance'
        $reason = 'watcher: ' + (@($Games) -join ', ')
    } elseif ($AutoBoost) {
        $mode = 'performance'
        $reason = 'auto: sustained load'
    } else {
        $mode = 'balanced'
        $reason = 'idle: no watched process, no sustained load'
    }

    if ($tripped -and $mode -eq 'performance') {
        $mode = 'balanced'
        $reason = 'guard: {0:N1} C >= {1:N1} C' -f [double]$TempC, $limit
    }

    if (-not $OnAc -and -not $AllowPerformanceOnBattery) {
        if ($null -ne $ChargePct -and [double]$ChargePct -lt 30) {
            if ($mode -ne 'saver') {
                $mode = 'saver'
                $reason = 'battery: {0:N0}% < 30%, switching to saver' -f [double]$ChargePct
            }
        } elseif ($mode -eq 'performance') {
            $mode = 'balanced'
            $reason = $reason + ' (capped on battery)'
        }
    }

    [pscustomobject]@{
        Mode         = $mode
        Reason       = $reason
        GuardTripped = $tripped
    }
}

# ── tick ────────────────────────────────────────────────────────────────────

function Restore-All {
    $state = Read-State
    $deleted = 0
    if ($DryRun) {
        $orig = $state.original_scheme
        if ($orig) { Write-Log "DRY-RUN: would restore original scheme $orig" }
        $owned = @(Get-PowerSchemes | Where-Object { $_.Name -like "$($script:SchemePrefix)*" })
        if ($owned.Count -gt 0) { Write-Log "DRY-RUN: would delete $($owned.Count) agent-owned scheme(s)" }
        Write-Log 'DRY-RUN: would restore process priorities'
        Restore-Gpu | Out-Null
        return
    }

    if ($state.original_scheme) {
        try {
            Set-ActiveScheme $state.original_scheme
            Write-Log "restore: original scheme $($state.original_scheme) is active again"
        } catch {
            Write-Log "restore: could not reactivate the original scheme ($($_.Exception.Message))"
        }
    }

    $owned = @{}
    foreach ($guid in @($state.schemes.Values)) { if ($guid) { $owned[[string]$guid] = $true } }
    foreach ($s in (Get-PowerSchemes)) {
        if ($s.Name -like "$($script:SchemePrefix)*") { $owned[$s.Guid] = $true }
    }
    $active = Get-ActiveSchemeGuid
    foreach ($guid in @($owned.Keys)) {
        if ($guid -eq $active) { continue }
        $r = Invoke-Powercfg @('/delete', $guid)
        if ($r.Code -eq 0) { $deleted++ }
        else { Write-Log "restore: could not delete scheme $guid (exit $($r.Code))" }
    }
    if ($deleted -gt 0) { Write-Log "restore: deleted $deleted agent-owned scheme(s)" }

    Restore-Priority
    Restore-Gpu | Out-Null

    $state.schemes = @{}
    Save-State $state
}

function Invoke-Tick {
    $hw = Get-Hardware
    $settings = $script:Settings
    $gpuEnabled = $settings.gpu.enabled

    $games = Get-WatchedProcesses -Watch @($settings.watch)
    $cpuTemp = Get-CpuTemperature
    $gpuTemp = $null
    if ($gpuEnabled) { $gpuTemp = Get-GpuTemperature }
    $maxTemp = $cpuTemp
    if ($null -ne $gpuTemp -and ($null -eq $maxTemp -or $gpuTemp -gt $maxTemp)) { $maxTemp = $gpuTemp }

    $load = Get-LoadPercent
    $now = Get-Date
    $script:AutoState = Update-AutoState -State $script:AutoState -LoadPct $load -Now $now -Settings $settings.auto
    $battery = Get-BatteryState

    $decision = Get-Decision -Requested $Profile -Games $games -TempC $maxTemp `
        -OnAc $battery.on_ac -ChargePct $battery.charge_pct `
        -AllowPerformanceOnBattery ([bool]$AllowPerformanceOnBattery) `
        -GuardTripped $script:GuardTripped -AutoBoost ([bool]$script:AutoState.boost) `
        -Settings $settings

    if ($decision.GuardTripped -and -not $script:GuardTripped) {
        Write-Log ('GUARD: {0:N1} C >= {1:N1} C, holding balanced' -f [double]$maxTemp, [double]$settings.thermal.limit_c)
    } elseif (-not $decision.GuardTripped -and $script:GuardTripped) {
        Write-Log ('GUARD: released at {0:N1} C <= {1:N1} C' -f [double]$maxTemp, [double]$settings.thermal.recover_c)
    }
    $script:GuardTripped = $decision.GuardTripped

    $target = $decision.Mode
    $current = Get-SchemeLabel (Get-ActiveSchemeGuid)
    $schemeName = $target
    $applied = $null

    if ($DryRun) {
        if ($current -ne $target) {
            Write-Log "DRY-RUN: would switch $current -> $target ($($decision.Reason))"
        }
        $applied = $target
    } elseif ($current -ne $target) {
        $guid = Ensure-AgentScheme $target
        Set-ActiveScheme $guid
        Set-ProcessorTuning $guid $target
        Write-Log "PROFILE: $current -> $target ($($decision.Reason))"
        $applied = $target
    } else {
        $applied = $target
    }

    if (-not $DryRun) {
        if ($games.Count -gt 0) { Set-GamePriority $games }
        if ($gpuEnabled -and -not $NoGpuControl -and $settings.gpu.control) {
            $limitW = 0
            if ($games.Count -gt 0) { $limitW = [int]$settings.gpu.game_power_limit_w }
            if ($limitW -eq 0) { $limitW = [int]$settings.gpu.power_limit_w }
            if ($decision.GuardTripped -and [int]$settings.gpu.guard_power_limit_w -gt 0) { $limitW = [int]$settings.gpu.guard_power_limit_w }
            if ($limitW -gt 0) { Set-GpuPowerLimit $limitW | Out-Null }
            $lock = ''
            if ($games.Count -gt 0) { $lock = [string]$settings.gpu.game_clock_lock }
            if (-not $lock) { $lock = [string]$settings.gpu.clock_lock }
            if ($lock) { Set-GpuClockLock $lock | Out-Null }
        } elseif ($gpuEnabled) {
            $inv = Update-GpuInventory
            if (-not $inv.controls.power_limit) { Write-Log "gpu: control skipped ($($inv.controls.reason))" }
        }
    }

    $ram = Invoke-RamRelief $settings

    $status = @{
        machine_profile   = $script:ProfileName
        mode              = $applied
        scheme            = $schemeName
        reason            = $decision.Reason
        temperature_c     = $cpuTemp
        gpu_temperature_c = $gpuTemp
        load_pct          = [math]::Round($load, 1)
        games             = @($games)
        battery           = $battery
        guard             = [ordered]@{ tripped = $decision.GuardTripped; limit_c = [double]$settings.thermal.limit_c; recover_c = [double]$settings.thermal.recover_c }
        ram               = $ram
        gpu               = [ordered]@{
            enabled      = $gpuEnabled
            adapters     = @((Update-GpuInventory).adapters)
            telemetry    = (Update-GpuTelemetry)
            capabilities = (Update-GpuInventory).controls
        }
        capabilities      = (Get-Capabilities)
        hardware          = $hw
    }
    Write-Status $status

    Write-Log ('tick: mode={0} scheme={1} temp={2} load={3}%' -f $applied, $schemeName,
        $(if ($null -ne $maxTemp) { '{0:N1}' -f [double]$maxTemp } else { 'n/a' }),
        '{0:N0}' -f $load)

    [pscustomobject]@{
        Mode      = $applied
        Scheme    = $schemeName
        TempC     = $maxTemp
        LoadPct   = [math]::Round($load, 1)
        Games     = @($games)
    }
}

# ── main ────────────────────────────────────────────────────────────────────

function Invoke-Main {
    $hw = Get-Hardware
    $profile = Get-MachineProfile -Hardware $hw
    $script:Settings = $profile.Settings
    $script:ProfileName = $profile.Name

    Write-Log "system-optimizer $($script:Version) (windows) on $($hw.os) build $($hw.build)"
    Write-Log ('machine: {0} | {1} | {2}c/{3}t | {4} GB | {5} | battery={6}' -f `
            $hw.model, $hw.cpu, $hw.cores, $hw.threads, $hw.ram_gb, $hw.gpu, $hw.battery)
    if ($hw.gpus.Count -gt 0) {
        $adapters = ($hw.gpus | ForEach-Object { '{0} [{1}]' -f $_.name, $_.vendor }) -join ', '
        Write-Log "gpu: $($hw.gpus.Count) adapter(s): $adapters"
    }

    $caps = Get-Capabilities
    $capText = ($caps.Keys | ForEach-Object { '{0}={1}' -f $_, $(if ($caps[$_]) { 'yes' } else { 'no' }) }) -join ' '
    Write-Log "capability: $capText"
    $inv = Update-GpuInventory
    if ($inv.nvidia.present) {
        Write-Log ('gpu: nvidia-smi ok, power limit {0}-{1} W (now {2} W), max graphics clock {3} MHz' -f `
                $inv.nvidia.power_min_w, $inv.nvidia.power_max_w, $inv.nvidia.power_now_w, $inv.nvidia.clock_max_mhz)
        Write-Log "gpu: control available: $($inv.controls.power_limit)/$($inv.controls.clock_lock) ($($inv.controls.reason))"
    }

    if ($DryRun) { Write-Log 'DRY-RUN: nothing will be changed' }

    if ($Restore) {
        Restore-All
        Write-Log 'restore: done'
        return 0
    }

    # Explicit GPU limits from the command line, applied once before the tick.
    if (-not $DryRun -and $GpuPowerLimit -gt 0) { Set-GpuPowerLimit $GpuPowerLimit | Out-Null }
    if (-not $DryRun -and $GpuClockLock) { Set-GpuClockLock $GpuClockLock | Out-Null }

    if ($Once) {
        $result = Invoke-Tick
        Write-Log ('once: mode={0} scheme={1} temp={2} load={3}%' -f $result.Mode, $result.Scheme,
            $(if ($null -ne $result.TempC) { '{0:N1}' -f [double]$result.TempC } else { 'n/a' }),
            '{0:N0}' -f $result.LoadPct)
        if (-not $Keep) { Restore-All }
        return 0
    }

    # Background mode: pid file for the installer, stop.flag for a graceful stop.
    try { Set-Content -Path (Get-PidPath) -Value $PID -Encoding ASCII } catch { }
    if (Test-Path (Get-StopPath)) { Remove-Item -Path (Get-StopPath) -Force }
    Write-Log "watching every ${IntervalSeconds}s; stop: create stop.flag or send Ctrl+C"

    $stopping = $false
    try {
        while (-not $stopping) {
            $null = Invoke-Tick
            for ($i = 0; $i -lt [math]::Max(1, $IntervalSeconds); $i++) {
                if (Test-Path (Get-StopPath)) {
                    Write-Log 'stop: stop.flag seen, shutting down cleanly'
                    $stopping = $true
                    break
                }
                Start-Sleep -Seconds 1
            }
        }
    } finally {
        if (-not $Keep) { Restore-All }
        try { Remove-Item -Path (Get-PidPath) -Force -ErrorAction SilentlyContinue } catch { }
        try { Remove-Item -Path (Get-StopPath) -Force -ErrorAction SilentlyContinue } catch { }
    }
    return 0
}

# Dot-sourcing (Pester) must only load the functions, never run the agent.
if ($MyInvocation.InvocationName -ne '.') {
    try {
        $code = Invoke-Main
        exit $code
    } catch {
        Write-Log "fatal: $($_.Exception.Message)"
        exit 1
    }
}
