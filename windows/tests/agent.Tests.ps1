#requires -Version 5.1
<#
  Pester tests for the Windows agent's decision logic.

  The agent is dot-sourced, so only the functions load and the main loop does
  not run. Everything tested here is pure: no powercfg, no WMI, no hardware.
  Run: Invoke-Pester -Path windows/tests
#>

BeforeAll {
    . (Join-Path $PSScriptRoot '..' 'agent.ps1')
    $script:Settings = Get-DefaultSettings
}

Describe 'Get-WatchedNames' {
    It 'matches exact process names' {
        Get-WatchedNames -Names @('steam', 'explorer', 'cs2') -Watch @('steam', 'cs2') |
            Should -Be @('cs2', 'steam')
    }

    It 'matches wildcards and is case-insensitive' {
        Get-WatchedNames -Names @('MinecraftLauncher', 'steam') -Watch @('minecraft*') |
            Should -Be @('MinecraftLauncher')
    }

    It 'returns each name once even when two patterns match' {
        (Get-WatchedNames -Names @('steam') -Watch @('steam', 'ste*')).Count | Should -Be 1
    }

    It 'does not clobber the automatic $Matches variable' {
        'abc123' -match '(\d+)' | Out-Null
        Get-WatchedNames -Names @('steam') -Watch @('steam') | Out-Null
        $Matches[1] | Should -Be '123'
    }

    It 'returns nothing when no process matches' {
        Get-WatchedNames -Names @('explorer', 'svchost') -Watch @('cs2') | Should -BeNullOrEmpty
    }
}

Describe 'Convert-KelvinTenths' {
    It 'converts plausible ACPI values to Celsius' {
        Convert-KelvinTenths 3231.5 | Should -Be 50
        Convert-KelvinTenths 3000 | Should -Be 26.9
    }

    It 'rejects junk sensors' {
        Convert-KelvinTenths 0 | Should -BeNullOrEmpty
        Convert-KelvinTenths 99999 | Should -BeNullOrEmpty
        Convert-KelvinTenths 'N/A' | Should -BeNullOrEmpty
        Convert-KelvinTenths $null | Should -BeNullOrEmpty
    }
}

Describe 'Merge-Settings' {
    It 'keeps default keys that the profile does not mention' {
        $base = [ordered]@{ thermal = [ordered]@{ limit_c = 90; recover_c = 82 }; watch = @('a') }
        $merged = Merge-Settings $base ([ordered]@{ thermal = [ordered]@{ limit_c = 95 } })
        $merged.thermal.limit_c | Should -Be 95
        $merged.thermal.recover_c | Should -Be 82
        $merged.watch | Should -Be @('a')
    }

    It 'replaces arrays instead of appending' {
        $base = [ordered]@{ watch = @('a', 'b') }
        $merged = Merge-Settings $base ([ordered]@{ watch = @('c') })
        $merged.watch | Should -Be @('c')
    }
}

Describe 'Update-AutoState' {
    BeforeAll {
        $script:AutoCfg = $script:Settings.auto
        $script:T0 = [datetime]'2026-12-03T12:00:00'
    }

    It 'does not boost before enter_s of sustained load' {
        $s = Update-AutoState -State $null -LoadPct 95 -Now $script:T0 -Settings $script:AutoCfg
        $s.boost | Should -BeFalse
        $s = Update-AutoState -State $s -LoadPct 95 -Now $script:T0.AddSeconds(2) -Settings $script:AutoCfg
        $s.boost | Should -BeFalse
    }

    It 'boosts after enter_s above enter_pct' {
        $s = $null
        foreach ($t in 0, 2, 4) {
            $s = Update-AutoState -State $s -LoadPct 95 -Now $script:T0.AddSeconds($t) -Settings $script:AutoCfg
        }
        $s.boost | Should -BeTrue
    }

    It 'keeps boosting during the minimum hold even when load drops' {
        $s = Update-AutoState -State $null -LoadPct 95 -Now $script:T0 -Settings $script:AutoCfg
        $s = Update-AutoState -State $s -LoadPct 95 -Now $script:T0.AddSeconds(4) -Settings $script:AutoCfg
        $s = Update-AutoState -State $s -LoadPct 5 -Now $script:T0.AddSeconds(8) -Settings $script:AutoCfg
        $s.boost | Should -BeTrue
    }

    It 'releases after hold_s below exit_pct and starts a cooldown' {
        # Boost first, then feed the same 5 s cadence the agent loop uses.
        $s = $null
        foreach ($t in 0, 5) {
            $s = Update-AutoState -State $s -LoadPct 95 -Now $script:T0.AddSeconds($t) -Settings $script:AutoCfg
        }
        $s.boost | Should -BeTrue
        $t = 10
        while ($s.boost -and $t -lt 120) {
            $s = Update-AutoState -State $s -LoadPct 5 -Now $script:T0.AddSeconds($t) -Settings $script:AutoCfg
            $t += 5
        }
        $s.boost | Should -BeFalse
        $s.cooldown_until | Should -Not -BeNullOrEmpty
    }

    It 'does not re-enter during the cooldown' {
        $s = $null
        foreach ($t in 0, 5) {
            $s = Update-AutoState -State $s -LoadPct 95 -Now $script:T0.AddSeconds($t) -Settings $script:AutoCfg
        }
        $t = 10
        while ($s.boost -and $t -lt 120) {
            $s = Update-AutoState -State $s -LoadPct 5 -Now $script:T0.AddSeconds($t) -Settings $script:AutoCfg
            $t += 5
        }
        $releasedAt = $s.cooldown_until
        $s = Update-AutoState -State $s -LoadPct 95 -Now ([datetime]$releasedAt).AddSeconds(-5) -Settings $script:AutoCfg
        $s.boost | Should -BeFalse
    }
}

Describe 'Get-Decision' {
    BeforeAll {
        $script:S = Get-DefaultSettings
        function New-Decision([hashtable]$Overrides) {
            $params = @{
                Requested   = 'auto'
                Games       = @()
                TempC       = 50.0
                OnAc        = $true
                ChargePct   = 100
                GuardTripped = $false
                AutoBoost   = $false
                Settings    = $script:S
            }
            foreach ($k in $Overrides.Keys) { $params[$k] = $Overrides[$k] }
            Get-Decision @params
        }
    }

    It 'idles at balanced' {
        $d = New-Decision @{}
        $d.Mode | Should -Be 'balanced'
        $d.Reason | Should -Be 'idle: no watched process, no sustained load'
    }

    It 'holds performance while a watched game runs' {
        $d = New-Decision @{ Games = @('cs2') }
        $d.Mode | Should -Be 'performance'
        $d.Reason | Should -Be 'watcher: cs2'
    }

    It 'honours an explicit manual profile' {
        $d = New-Decision @{ Requested = 'performance'; Games = @() }
        $d.Mode | Should -Be 'performance'
        $d.Reason | Should -Be "manual profile 'performance'"
    }

    It 'trips the guard at the limit and falls back to balanced' {
        $d = New-Decision @{ Games = @('cs2'); TempC = 91.0 }
        $d.Mode | Should -Be 'balanced'
        $d.GuardTripped | Should -BeTrue
        $d.Reason | Should -Match 'guard'
    }

    It 'keeps the guard latched between recover and limit (hysteresis)' {
        $d = New-Decision @{ Games = @('cs2'); TempC = 85.0; GuardTripped = $true }
        $d.Mode | Should -Be 'balanced'
        $d.GuardTripped | Should -BeTrue
    }

    It 'releases the guard below recover' {
        $d = New-Decision @{ Games = @('cs2'); TempC = 81.0; GuardTripped = $true }
        $d.GuardTripped | Should -BeFalse
        $d.Mode | Should -Be 'performance'
    }

    It 'caps performance on battery' {
        $d = New-Decision @{ Games = @('cs2'); OnAc = $false; ChargePct = 55 }
        $d.Mode | Should -Be 'balanced'
        $d.Reason | Should -Be 'watcher: cs2 (capped on battery)'
    }

    It 'allows performance on battery only with the explicit switch' {
        $d = New-Decision @{ Games = @('cs2'); OnAc = $false; ChargePct = 55; AllowPerformanceOnBattery = $true }
        $d.Mode | Should -Be 'performance'
    }

    It 'drops to saver under 30 % on battery' {
        $d = New-Decision @{ OnAc = $false; ChargePct = 25 }
        $d.Mode | Should -Be 'saver'
        $d.Reason | Should -Match 'battery'
    }

    It 'does not override an explicit saver on AC' {
        $d = New-Decision @{ Requested = 'saver'; OnAc = $true }
        $d.Mode | Should -Be 'saver'
    }

    It 'boosts on sustained load from auto-boost' {
        $d = New-Decision @{ AutoBoost = $true }
        $d.Mode | Should -Be 'performance'
        $d.Reason | Should -Be 'auto: sustained load'
    }

    It 'never beats the guard with auto-boost' {
        $d = New-Decision @{ AutoBoost = $true; TempC = 95.0 }
        $d.Mode | Should -Be 'balanced'
        $d.GuardTripped | Should -BeTrue
    }

    It 'treats a missing temperature as no trip' {
        $d = New-Decision @{ Games = @('cs2'); TempC = $null }
        $d.Mode | Should -Be 'performance'
        $d.GuardTripped | Should -BeFalse
    }

    It 'keeps saver on battery under 30 % even for a manual performance' {
        $d = New-Decision @{ Requested = 'performance'; OnAc = $false; ChargePct = 20 }
        $d.Mode | Should -Be 'saver'
    }
}

Describe 'machine profiles' {
    It 'ships at least one profile and every file is valid JSON' {
        $dir = Join-Path $PSScriptRoot '..' 'machines'
        $files = @(Get-ChildItem -Path $dir -Filter '*.json')
        $files.Count | Should -BeGreaterThan 0
        foreach ($f in $files) {
            $json = Get-Content -Raw -Path $f.FullName | ConvertFrom-Json
            $json.name | Should -Not -BeNullOrEmpty
            $json.match.model | Should -Not -BeNullOrEmpty
            $json.match.cpu | Should -Not -BeNullOrEmpty
        }
    }

    It 'the OMEN profile overrides the guard limits' {
        $json = Get-Content -Raw -Path (Join-Path $PSScriptRoot '..' 'machines' 'omen-17-cm2.json') | ConvertFrom-Json
        $json.thermal.limit_c | Should -Be 90
        $json.thermal.recover_c | Should -Be 82
        $json.power.performance.min_ac | Should -Be 50
        $json.power.performance.boost_ac | Should -Be 2
    }
}
