# Reads the logs of the A/B runs made by docs/victory2/measure-protocol.md and
# prints what a decision may be made on: each run's scene fingerprint, and the
# adjacent OFF -> ON pairs, with every pair whose two sides drew more than 5 %
# different draws thrown out and counted.
#
# ASCII only: a BOM-less .ps1 is read as ANSI by Windows PowerShell.
#
#   scripts\measure-pairs.ps1 -Log E:\vt\t88\gated-1.err, E:\vt\t88\gated-2.err
#   scripts\measure-pairs.ps1 -Log ... -Ref E:\vt\t88\ref.json -Json E:\vt\t88\run.json
#   scripts\measure-pairs.ps1 -SelfTest
#
# What it reads, and nothing else (the lines "crates/victory-gpu/src/ab.rs" prints):
#
#   scene fingerprint at 62 s: 1180 frames seen, 900 of them the world (1000
#     draws or more); the first world frame drew 1204; draws of a world frame:
#     median 3430, p90 4100
#   A/B phase 3 bits 1 on [VICTORY_X]: 20 frames, mean 101.2 ms, median 100.5,
#     p90 120.4, 3430 draws a frame, 68600 draws, from 12.00 s to 16.00 s
#   A/B anchor at 42.31 s: 4 frames in a row drew 1000 or more (...)
#   A/B gate: waiting for 4 frames in a row with draws 1000 or more: 30 s, ...
#
# The draws gate is the protocol's, not a preference: two phases that drew more
# than 5 % different draws are two different scenes, and the frame time of a
# phase is a property of its scene before it is a property of a switch.
param(
    [string[]]$Log,
    # The switch the run changed, for the report only.
    [string]$Switch = '',
    # A phase counts as the world at this many draws a frame.
    [int]$Draws = 1000,
    # A phase needs this many frames to be measured at all: the first second of
    # a phase is left out, so eight frames is about three seconds of it at the
    # 400 ms a frame this title's heavy part runs at.
    [int]$MinFrames = 8,
    # Pairs whose two sides differ by more than this in draws a frame are void.
    [double]$DrawsGate = 5.0,
    # Reference fingerprint: a file this script wrote with -Json. Without one,
    # the first log given is the reference for the others.
    [string]$Ref = '',
    # The stage counters the same gates are put on. Each is read from the
    # key=value lines the layer prints (`copies_work`, `refresh_work`), given
    # to the phase its timestamp falls in, and paired OFF -> ON like a phase
    # median. Microseconds a frame unless the name says otherwise.
    [string[]]$Counters = @(
        'copies_total_us_frame', 'copies_taken_us_frame', 'copies_the_list_us_frame',
        'copies_compare_us_frame', 'copies_what_changed_us_frame', 'copies_pairs_us_frame',
        'refresh_front_steps_us_frame', 'refresh_front_nothing_us_frame', 'refresh_front_copy_us_frame'
    ),
    [string]$Json = '',
    [switch]$SelfTest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

# The counters asked for, as a set the line parser tests against.
$script:CounterSet = New-Object 'System.Collections.Generic.HashSet[string]'
foreach ($c in $Counters) { $script:CounterSet.Add($c) | Out-Null }

# ---------------------------------------------------------------- statistics

function Get-Median([double[]]$Values) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return [double]::NaN }
    $s = @($Values | Sort-Object)
    $n = $s.Count
    if ($n % 2 -eq 1) { return [double]$s[($n - 1) / 2] }
    return ([double]$s[$n / 2 - 1] + [double]$s[$n / 2]) / 2.0
}

function Get-Percentile([double[]]$Sorted, [double]$P) {
    if ($Sorted.Count -eq 0) { return [double]::NaN }
    $at = [int][math]::Round($P * ($Sorted.Count - 1))
    if ($at -lt 0) { $at = 0 }
    if ($at -gt $Sorted.Count - 1) { $at = $Sorted.Count - 1 }
    return [double]$Sorted[$at]
}

# A bootstrap interval for the median of the differences. Seeded, so that two
# people reading the same log read the same interval.
function Get-MedianInterval([double[]]$Values, [double]$Level = 0.95, [int]$Resamples = 2000) {
    $n = $Values.Count
    if ($n -lt 2) { return @([double]::NaN, [double]::NaN) }
    $seed = [long]20261203
    $medians = New-Object 'double[]' $Resamples
    $sample = New-Object 'double[]' $n
    for ($r = 0; $r -lt $Resamples; $r++) {
        for ($i = 0; $i -lt $n; $i++) {
            $seed = (1103515245L * $seed + 12345L) -band 0x7FFFFFFFL
            $sample[$i] = $Values[[int](($seed / 2147483648.0) * $n)]
        }
        $medians[$r] = Get-Median $sample
    }
    $sorted = @($medians | Sort-Object)
    $tail = (1.0 - $Level) / 2.0
    return @((Get-Percentile $sorted $tail), (Get-Percentile $sorted (1.0 - $tail)))
}

# ------------------------------------------------------------------- parsing

$PhaseRe = 'A/B phase (\d+) bits (\d+) on \[([^\]]*)\]: (\d+) frames, mean ([\d.]+) ms, median ([\d.]+), p90 ([\d.]+), (\d+) draws a frame(?:, (\d+) draws, from ([\d.]+) s to ([\d.]+) s)?'
# The fingerprint of the world's first 30 seconds (the span the two runs can be
# held against one another over), and the two shapes the runs before it printed.
$PrintRe = "scene fingerprint at ([\d.]+) s: (\d+) frames seen, (\d+) of them the world \((\d+) draws or more\); the first world frame drew (\d+); the world's first ([\d.]+) s: draws median (\d+), p90 (\d+) over (\d+) frames"
$PrintOldRe = 'scene fingerprint at ([\d.]+) s: (\d+) frames seen, (\d+) of them the world \((\d+) draws or more\); the first world frame drew (\d+); draws of a world frame: median (\d+), p90 (\d+)'
$PrintWinRe = 'scene fingerprint at ([\d.]+) s: (\d+) frames seen, (\d+) of them the world \((\d+) draws or more\); the first world frame drew (\d+); the first (\d+) world frames. draws: median (\d+), p90 (\d+)'
$AnchorRe = 'A/B anchor at ([\d.]+) s: (\d+) frames in a row drew (\d+) or more.*waited ([\d.]+) s over (\d+) frames, draws (\d+)\.\.(\d+), (\d+) phases would have turned'
$WaitRe = 'A/B gate: waiting for (\d+) frames in a row with draws (\d+) or more: ([\d.]+) s, (\d+) frames, longest run (\d+), draws (\d+)\.\.(\d+)'

function Read-Saves([string]$Path) {
    $writes = New-Object System.Collections.Generic.List[object]
    if (-not (Test-Path $Path)) { return $writes }
    foreach ($line in [System.IO.File]::ReadLines($Path)) {
        if ($line -notmatch '^(\d{4}-\d\d-\d\dT[\d:.]+[+-Z][\d:]*Z?) (\d+) (.*)$') { continue }
        $at = [datetime]::Parse($Matches[1], [System.Globalization.CultureInfo]::InvariantCulture,
            [System.Globalization.DateTimeStyles]::RoundtripKind).ToUniversalTime()
        $writes.Add([pscustomobject]@{ At = $at; Bytes = [long]$Matches[2]; File = $Matches[3] }) | Out-Null
    }
    $writes
}

function Read-Run([string]$Path) {
    $phases = New-Object System.Collections.Generic.List[object]
    $prints = New-Object System.Collections.Generic.List[object]
    $anchors = New-Object System.Collections.Generic.List[object]
    $waits = New-Object System.Collections.Generic.List[object]
    $samples = New-Object System.Collections.Generic.List[object]
    foreach ($line in [System.IO.File]::ReadLines($Path)) {
        # The line's own clock, for the saves gate (the log stamps are UTC).
        $at = [datetime]::MinValue
        if ($line.Length -gt 24 -and $line[10] -eq 'T') {
            $at = [datetime]::Parse($line.Substring(0, 24), [System.Globalization.CultureInfo]::InvariantCulture,
                [System.Globalization.DateTimeStyles]::AdjustToUniversal -bor [System.Globalization.DateTimeStyles]::AssumeUniversal)
        }
        # The stage counters: key=value lines from `copies_work` and
        # `refresh_work`, kept only for the counters asked for.
        if ($script:CounterSet.Count -gt 0 -and $line.Contains('=') -and
            ($line.Contains('victory_gpu::host::copies_work') -or $line.Contains('victory_gpu::host::refresh_work') -or
             $line.Contains('victory_gpu::host::front_work') -or $line.Contains('victory_gpu::host::add_work'))) {
            $values = @{}
            foreach ($pair in [regex]::Matches($line, '([a-z][a-z0-9_]*)=(-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)')) {
                $name = $pair.Groups[1].Value
                if (-not $script:CounterSet.Contains($name)) { continue }
                $value = 0.0
                if ([double]::TryParse($pair.Groups[2].Value, [System.Globalization.NumberStyles]::Float,
                        [System.Globalization.CultureInfo]::InvariantCulture, [ref]$value)) {
                    $values[$name] = $value
                }
            }
            if ($values.Count -gt 0 -and $at -ne [datetime]::MinValue) {
                $samples.Add([pscustomobject]@{ At = $at; Values = $values }) | Out-Null
            }
        }
        if ($line -match $PhaseRe) {
            $frames = [int]$Matches[4]
            $perFrame = [double]$Matches[8]
            $total = $frames * $perFrame
            if ($Matches[9]) { $total = [double]$Matches[9] }
            $from = [double]::NaN
            $to = [double]::NaN
            if ($Matches[10]) { $from = [double]$Matches[10]; $to = [double]$Matches[11] }
            $phases.Add([pscustomobject]@{
                Number = [int]$Matches[1]; Bits = [int]$Matches[2]; On = $Matches[3]
                Frames = $frames; Mean = [double]$Matches[5]; Median = [double]$Matches[6]; P90 = [double]$Matches[7]
                DrawsAFrame = $perFrame; Draws = $total; From = $from; To = $to; At = $at
            }) | Out-Null
            continue
        }
        if ($line -match $PrintRe) {
            $prints.Add([pscustomobject]@{
                At = [double]$Matches[1]; Frames = [int]$Matches[2]; World = [int]$Matches[9]
                Threshold = [int]$Matches[4]; First = [int]$Matches[5]; Window = [double]$Matches[6]
                Median = [int]$Matches[7]; P90 = [int]$Matches[8]
            }) | Out-Null
            continue
        }
        if ($line -match $PrintWinRe) {
            $prints.Add([pscustomobject]@{
                At = [double]$Matches[1]; Frames = [int]$Matches[2]; World = [int]$Matches[3]
                Threshold = [int]$Matches[4]; First = [int]$Matches[5]; Window = [int]$Matches[6]
                Median = [int]$Matches[7]; P90 = [int]$Matches[8]
            }) | Out-Null
            continue
        }
        if ($line -match $PrintOldRe) {
            $prints.Add([pscustomobject]@{
                At = [double]$Matches[1]; Frames = [int]$Matches[2]; World = [int]$Matches[3]
                Threshold = [int]$Matches[4]; First = [int]$Matches[5]; Window = [int]$Matches[3]
                Median = [int]$Matches[6]; P90 = [int]$Matches[7]
            }) | Out-Null
            continue
        }
        if ($line -match $AnchorRe) {
            $anchors.Add([pscustomobject]@{
                At = [double]$Matches[1]; Run = [int]$Matches[2]; Threshold = [int]$Matches[3]
                Waited = [double]$Matches[4]; Frames = [int]$Matches[5]
                Least = [int]$Matches[6]; Most = [int]$Matches[7]; Would = [int]$Matches[8]
            }) | Out-Null
            continue
        }
        if ($line -match $WaitRe) {
            $waits.Add([pscustomobject]@{
                K = [int]$Matches[1]; Threshold = [int]$Matches[2]; At = [double]$Matches[3]
                Frames = [int]$Matches[4]; Run = [int]$Matches[5]
                Least = [int]$Matches[6]; Most = [int]$Matches[7]
            }) | Out-Null
        }
    }
    [pscustomobject]@{
        Path = $Path; Name = [System.IO.Path]::GetFileNameWithoutExtension($Path)
        Phases = $phases; Prints = $prints; Anchors = $anchors; Waits = $waits
        Saves = @(Read-Saves ($Path -replace '\.(err|error\.log|log)$', '.saves'))
        Samples = $samples
    }
}

# ------------------------------------------------------------------ the pairs

function Get-Pairs($Run, [int]$Draws, [int]$MinFrames, [double]$DrawsGate) {
    $kept = New-Object System.Collections.Generic.List[object]
    $void = New-Object System.Collections.Generic.List[object]
    $phases = $Run.Phases
    for ($i = 0; $i -lt $phases.Count - 1; $i++) {
        $a = $phases[$i]
        $b = $phases[$i + 1]
        # One switch: the pair is the phase with the bit off and the phase
        # right after it with the bit on. (Two switches have four phases in a
        # cycle; this protocol measures one at a time.)
        if ($a.Bits -ne 0 -or $b.Bits -ne 1) { continue }
        $why = New-Object System.Collections.Generic.List[string]
        if ($a.DrawsAFrame -lt $Draws) { $why.Add("OFF is not the world ($([int]$a.DrawsAFrame) draws a frame)") | Out-Null }
        if ($b.DrawsAFrame -lt $Draws) { $why.Add("ON is not the world ($([int]$b.DrawsAFrame) draws a frame)") | Out-Null }
        if ($a.Frames -lt $MinFrames) { $why.Add("OFF has $($a.Frames) frames, under $MinFrames") | Out-Null }
        if ($b.Frames -lt $MinFrames) { $why.Add("ON has $($b.Frames) frames, under $MinFrames") | Out-Null }
        $deltaDraws = 0.0
        if ($a.DrawsAFrame -gt 0) { $deltaDraws = ($b.DrawsAFrame - $a.DrawsAFrame) / $a.DrawsAFrame * 100.0 }
        if ([math]::Abs($deltaDraws) -gt $DrawsGate) {
            $why.Add(("draws differ by {0:N1} %, over the {1:N0} % gate" -f $deltaDraws, $DrawsGate)) | Out-Null
        }
        # The harder gate: a save written inside the pair is both an I/O spike
        # and a change of the game's state, so the two phases are not the same
        # world any more, whatever the draws say.
        if ($null -ne $Run.Saves -and $Run.Saves.Count -gt 0 -and $a.At -ne [datetime]::MinValue) {
            $pairFrom = $a.At.AddSeconds(-($a.To - $a.From))
            foreach ($w in $Run.Saves) {
                if ($w.At -ge $pairFrom -and $w.At -le $b.At) {
                    $why.Add(("a save was written at {0} inside the pair ({1:N0} B)" -f `
                        $w.At.ToLocalTime().ToString('HH:mm:ss'), $w.Bytes)) | Out-Null
                }
            }
        }
        $pair = [pscustomobject]@{
            Phases = "$($a.Number) -> $($b.Number)"
            Off = $a; On = $b
            Delta = [double]$b.Median - [double]$a.Median
            DeltaDraws = [double]$deltaDraws
            Why = @($why)
        }
        if ($why.Count -gt 0) { $void.Add($pair) | Out-Null } else { $kept.Add($pair) | Out-Null }
    }
    [pscustomobject]@{ Kept = $kept; Void = $void }
}

function Show-Pairs($Run, [int]$Draws, [int]$MinFrames, [double]$DrawsGate) {
    $p = Get-Pairs $Run $Draws $MinFrames $DrawsGate
    $delta = [double[]]@($p.Kept | ForEach-Object { $_.Delta })
    $slower = @($p.Kept | Where-Object { $_.Delta -gt 0 }).Count
    $faster = @($p.Kept | Where-Object { $_.Delta -lt 0 }).Count
    $same = @($p.Kept | Where-Object { $_.Delta -eq 0 }).Count
    $median = Get-Median $delta
    $interval = Get-MedianInterval $delta
    $lo = $interval[0]
    $hi = $interval[1]
    $separates = ($p.Kept.Count -ge 2) -and (($lo -gt 0) -or ($hi -lt 0))
    Write-Host ("  pairs kept {0}, void {1} (of {2} OFF and {3} ON phases)" -f `
        $p.Kept.Count, $p.Void.Count,
        @($Run.Phases | Where-Object { $_.Bits -eq 0 }).Count,
        @($Run.Phases | Where-Object { $_.Bits -eq 1 }).Count)
    foreach ($v in $p.Void) {
        Write-Host (Fmt '    VOID {0}: draws {1} % -- {2}' @($v.Phases, (Signed $v.DeltaDraws 1), ($v.Why -join '; ')))
    }
    if ($p.Kept.Count -eq 0) {
        Write-Host '    no pair survived the gate: this run cannot answer the question'
        return $null
    }
    foreach ($k in $p.Kept) {
        Write-Host (Fmt '    pair {0}: OFF {1,7:N2} ms {2,5:N0} draws | ON {3,7:N2} ms {4,5:N0} draws ({5} %) | {6} ms' @(
            $k.Phases, $k.Off.Median, $k.Off.DrawsAFrame, $k.On.Median, $k.On.DrawsAFrame,
            (Signed $k.DeltaDraws 1), (Signed $k.Delta 2)))
    }
    Write-Host (Fmt '    ON - OFF: median {0} ms, mean {1} ms, 95 % interval [{2}, {3}]; ON slower in {4} of {5} pairs, faster in {6}' @(
        (Signed $median 2), (Signed (($delta | Measure-Object -Average).Average) 2), (Signed $lo 2), (Signed $hi 2),
        $slower, $p.Kept.Count, $faster))
    if ($separates) {
        Write-Host "    RESOLUTION: the pairs separate ON from OFF --- the interval does not hold 0"
    } else {
        Write-Host "    RESOLUTION: not enough to separate ON from OFF at this run's length --- the interval holds 0"
    }
    [pscustomobject]@{
        Kept = $p.Kept.Count; Void = $p.Void.Count
        Median = $median; Lo = $lo; Hi = $hi; Slower = $slower; Faster = $faster; Same = $same
        Separates = $separates; VoidWhy = @($p.Void | ForEach-Object { "$($_.Phases): $($_.Why -join '; ')" })
        KeptPairs = $p.Kept
    }
}

# The stage counters through the same gates: the median of each counter over
# the samples whose timestamp falls inside a phase, and then the same kept
# pairs. A counter is only as good as its sampling: this title prints the
# copies blocks once per 120 submissions, which is several samples a phase.
function Get-PhaseCounters($Run, [string[]]$Names) {
    $out = @{}
    foreach ($ph in $Run.Phases) {
        if ($ph.At -eq [datetime]::MinValue -or [double]::IsNaN($ph.To)) { continue }
        $from = $ph.At.AddSeconds(-($ph.To - $ph.From))
        $vals = @{}
        foreach ($s in $Run.Samples) {
            if ($s.At -lt $from -or $s.At -ge $ph.At) { continue }
            foreach ($n in $Names) {
                if (-not $s.Values.ContainsKey($n)) { continue }
                if (-not $vals.ContainsKey($n)) { $vals[$n] = New-Object System.Collections.Generic.List[double] }
                $vals[$n].Add($s.Values[$n]) | Out-Null
            }
        }
        $med = @{}
        foreach ($n in $Names) {
            if ($vals.ContainsKey($n)) { $med[$n] = Get-Median ([double[]]$vals[$n].ToArray()) }
        }
        $out[$ph.Number] = $med
    }
    $out
}

function Show-Counters($Run, $Kept, [string[]]$Names) {
    if ($null -eq $Kept -or $Kept.Count -eq 0 -or $Run.Samples.Count -eq 0) { return $null }
    $med = Get-PhaseCounters $Run $Names
    Write-Host '  stage counters, same kept pairs (microseconds a frame unless the name says otherwise):'
    $rows = New-Object System.Collections.Generic.List[object]
    foreach ($n in $Names) {
        $deltas = New-Object System.Collections.Generic.List[double]
        $offs = New-Object System.Collections.Generic.List[double]
        foreach ($k in $Kept) {
            $o = $med[$k.Off.Number]
            $on = $med[$k.On.Number]
            if ($null -eq $o -or $null -eq $on) { continue }
            if (-not $o.ContainsKey($n) -or -not $on.ContainsKey($n)) { continue }
            $deltas.Add($on[$n] - $o[$n]) | Out-Null
            $offs.Add($o[$n]) | Out-Null
        }
        if ($deltas.Count -lt 2) {
            Write-Host (Fmt '    {0,-32} no samples in the kept pairs' @($n))
            continue
        }
        $d = [double[]]$deltas.ToArray()
        $m = Get-Median $d
        $ci = Get-MedianInterval $d
        $cat = [double](Get-Median ([double[]]$offs.ToArray()))
        $higher = @($d | Where-Object { $_ -gt 0 }).Count
        $lower = @($d | Where-Object { $_ -lt 0 }).Count
        $pct = 0.0
        if ($cat -ne 0) { $pct = $m / $cat * 100.0 }
        Write-Host (Fmt '    {0,-32} {1,3} pairs  ON - OFF {2} ({3} %)  95 % [{4}, {5}]  higher in {6}/{7}  OFF {8}' @(
            $n, $deltas.Count, (Signed $m 2), (Signed $pct 1), (Signed $ci[0] 2), (Signed $ci[1] 2),
            $higher, $deltas.Count, (Signed $cat 2)))
        $rows.Add([pscustomobject]@{
            Name = $n; Pairs = $deltas.Count; Median = $m; Lo = $ci[0]; Hi = $ci[1]
            Higher = $higher; Lower = $lower; OffMedian = $cat; Percent = $pct
        }) | Out-Null
    }
    $rows
}

# --------------------------------------------------------------- fingerprint

function Compare-Print($Run, $Against) {
    $mine = $Run.Prints[$Run.Prints.Count - 1]
    $out = New-Object System.Collections.Generic.List[object]
    $worst = 0.0
    foreach ($field in @('First', 'Median')) {
        $a = [double]$mine.$field
        $b = [double]$Against.$field
        $d = 0.0
        if ($b -ne 0) { $d = ($a - $b) / $b * 100.0 }
        if ([math]::Abs($d) -gt [math]::Abs($worst)) { $worst = $d }
        $out.Add([pscustomobject]@{ Field = $field; Run = $a; Ref = $b; Diff = $d }) | Out-Null
    }
    [pscustomobject]@{
        Comparable = [math]::Abs($worst) -le 5.0
        Worst = $worst
        Fields = $out
        Print = $mine
    }
}

function Show-Print($Run, $Against) {
    if ($Run.Prints.Count -eq 0) {
        Write-Host '  fingerprint: NONE --- this run printed no "scene fingerprint" line, so it cannot be held against a reference'
        return $null
    }
    $mine = $Run.Prints[$Run.Prints.Count - 1]
    Write-Host (Fmt "  fingerprint at {0:N0} s of the run: first world frame {1:N0} draws; the world's first {2:N1} s: draws median {3:N0}, p90 {4:N0} over {5:N0} frames ({6:N0} frames of the run were the world)" @(
        $mine.At, $mine.First, $mine.Window, $mine.Median, $mine.P90, $mine.World, $mine.Frames))
    if (-not $Against) { return $null }
    $c = Compare-Print $Run $Against
    foreach ($f in $c.Fields) {
        Write-Host (Fmt '    {0,-6} {1,8:N0} against {2,8:N0}: {3} %' @($f.Field, $f.Run, $f.Ref, (Signed $f.Diff 1)))
    }
    if ($c.Comparable) {
        Write-Host (Fmt '  SCENE: comparable with the reference (worst {0} %, within 5 %)' @((Signed $c.Worst 1)))
    } else {
        Write-Host (Fmt '  SCENE: NOT comparable --- {0} % away from the reference, over the 5 % gate' @((Signed $c.Worst 1)))
    }
    $c
}

# ---------------------------------------------------------------------- report

function Show-Run([string]$Path, $Against) {
    $run = Read-Run $Path
    Write-Host "== $($run.Name)  ($Path)"
    if ($run.Anchors.Count -eq 0) {
        if ($run.Waits.Count -gt 0) {
            Write-Host ("  anchor: NONE --- the gate was on and waited ({0} lines, the last at {1:N0} s) but the world was never reached: this run is void" -f `
                $run.Waits.Count, $run.Waits[$run.Waits.Count - 1].At)
        } else {
            Write-Host '  anchor: none --- the phases began at the first present (the gate is off in this run)'
        }
    } else {
        $a = $run.Anchors[$run.Anchors.Count - 1]
        Write-Host ("  anchor: {0} frames in a row at {1} draws or more, reached at {2:N2} s of the run, after {3:N1} s and {4:N0} frames of waiting (draws {5:N0}..{6:N0}); {7} phases would have turned by then" -f `
            $a.Run, $a.Threshold, $a.At, $a.Waited, $a.Frames, $a.Least, $a.Most, $a.Would)
        if ($run.Waits.Count -gt 0) {
            $last = $run.Waits[$run.Waits.Count - 1]
            Write-Host ("  gate: {0} waiting lines, the last at {1:N0} s ({2:N0} frames, longest run {3}, draws {4:N0}..{5:N0})" -f `
                $run.Waits.Count, $last.At, $last.Frames, $last.Run, $last.Least, $last.Most)
        }
    }
    Write-Host ("  phases: {0} ({1} OFF, {2} ON)" -f `
        $run.Phases.Count,
        @($run.Phases | Where-Object { $_.Bits -eq 0 }).Count,
        @($run.Phases | Where-Object { $_.Bits -eq 1 }).Count)
    if ($run.Saves.Count -eq 0) {
        Write-Host '  saves: no write seen (or no watch file beside the log)'
    } else {
        foreach ($w in $run.Saves) {
            Write-Host (Fmt '  SAVE at {0} ({1:N0} B): {2}' @($w.At.ToLocalTime().ToString('HH:mm:ss'), $w.Bytes, (Split-Path $w.File -Leaf)))
        }
    }
    $print = Show-Print $run $Against
    $pairs = Show-Pairs $run $Draws $MinFrames $DrawsGate
    $stage = $null
    if ($null -ne $pairs) { $stage = Show-Counters $run $pairs.KeptPairs $script:Counters }
    [pscustomobject]@{ Run = $run; Pairs = $pairs; Print = $print; Counters = $stage }
}

# ------------------------------------------------------------------- selftest

function Fmt([string]$Format, [object[]]$Values) {
    [string]::Format([System.Globalization.CultureInfo]::InvariantCulture, $Format, $Values)
}

# A signed number with no "-0.00" and no "+-0": the difference of two runs is
# printed with its sign because the sign is what the protocol reads.
function Signed([double]$Value, [int]$Decimals = 2) {
    $v = [math]::Round($Value, $Decimals)
    if ($v -eq 0) { $v = 0.0 }
    $text = $v.ToString('F' + $Decimals, [System.Globalization.CultureInfo]::InvariantCulture)
    if ($v -gt 0) { return "+$text" }
    return $text
}

function New-SyntheticLog([string]$Path, [int]$Pairs, [double]$Effect, [double]$Noise, [switch]$DriftOne) {
    $lines = New-Object System.Collections.Generic.List[string]
    # The gate: a wait, then the anchor.
    $lines.Add('2026-12-03T12:00:01.000000Z  INFO victory_gpu::ab: A/B gate: waiting for 4 frames in a row with draws 1000 or more: 30 s, 180 frames, longest run 2, draws 3..840') | Out-Null
    $lines.Add('2026-12-03T12:00:11.000000Z  INFO victory_gpu::ab: A/B anchor at 42.31 s: 4 frames in a row drew 1000 or more (the last one ends the wait); waited 42.3 s over 512 frames, draws 3..4120, 10 phases would have turned by now; the phases begin here, every switch off') | Out-Null
    $script:seed = [long]777
    $t = 42.31
    $clock = [datetime]::new(2026, 12, 3, 12, 0, 0, [System.DateTimeKind]::Utc)
    for ($i = 0; $i -lt $Pairs; $i++) {
        $base = 98.0 + 8.0 * (($i % 3) - 1)
        $drawsOff = 3000 + 40 * $i
        $drawsOn = $drawsOff
        if ($DriftOne -and $i -eq 0) { $drawsOn = [int]($drawsOff * 1.08) }
        $script:seed = (1103515245L * $script:seed + 12345L) -band 0x7FFFFFFFL
        $r1 = $script:seed / 2147483648.0
        $script:seed = (1103515245L * $script:seed + 12345L) -band 0x7FFFFFFFL
        $r2 = $script:seed / 2147483648.0
        $off = $base + 2.0 * $r1
        $on = $off + $Effect + $Noise * (2.0 * $r2 - 1.0)
        $frames = 20
        $duration = 4.0
        $stampOff = $clock.AddSeconds($t + $duration).ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ', [System.Globalization.CultureInfo]::InvariantCulture)
        $lines.Add((Fmt '{9}  INFO victory_gpu::ab: A/B phase {0} bits 0 on []: {1} frames, mean {2:N1} ms, median {3:N2}, p90 {4:N2}, {5} draws a frame, {6} draws, from {7:N2} s to {8:N2} s' @(
            (2 * $i), $frames, $off, $off, ($off + 20), $drawsOff, ($frames * $drawsOff), $t, ($t + $duration), $stampOff))) | Out-Null
        $t += $duration
        $stampOn = $clock.AddSeconds($t + $duration).ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ', [System.Globalization.CultureInfo]::InvariantCulture)
        $lines.Add((Fmt '{9}  INFO victory_gpu::ab: A/B phase {0} bits 1 on [VICTORY_SYNTH]: {1} frames, mean {2:N1} ms, median {3:N2}, p90 {4:N2}, {5} draws a frame, {6} draws, from {7:N2} s to {8:N2} s' @(
            (2 * $i + 1), $frames, $on, $on, ($on + 20), $drawsOn, ($frames * $drawsOn), $t, ($t + $duration), $stampOn))) | Out-Null
        $t += $duration
    }
    $lines.Add((Fmt '2026-12-03T12:05:00.000000Z  INFO victory_gpu::ab: scene fingerprint at 300 s: 900 frames seen, {0} of them the world (1000 draws or more); the first world frame drew 3000; the world''s first 30 s: draws median 3180, p90 3600 over 200 frames' @(($Pairs * 2 * 20)))) | Out-Null
    [System.IO.File]::WriteAllLines($Path, $lines)
}

function Invoke-SelfTest([string]$Folder) {
    Write-Host 'measure-pairs -- self test: a known effect must come back, a pair whose scene moved must be thrown out,'
    Write-Host '                 and an effect of nothing must not be claimed as one.'
    $failures = 0
    New-Item -ItemType Directory -Force -Path $Folder | Out-Null

    # 1. A real effect of +3 ms, scenes matched.
    $a = Join-Path $Folder 'synth-effect.error.log'
    New-SyntheticLog $a 12 3.0 1.0
    $run = Read-Run $a
    $p = Get-Pairs $run 1000 5 5.0
    $delta = [double[]]@($p.Kept | ForEach-Object { $_.Delta })
    $median = Get-Median $delta
    $ci = Get-MedianInterval $delta
    $ok = ($p.Kept.Count -eq 12) -and ([math]::Abs($median - 3.0) -lt 0.6) -and ($ci[0] -gt 0)
    if ($ok) { Write-Host (Fmt '  PASS 1  +3 ms injected over 12 matched pairs: median {0:N2} ms, interval [{1:N2}, {2:N2}] -- above 0' @($median, $ci[0], $ci[1])) }
    else { $failures++; Write-Host (Fmt '  FAIL 1  expected median about 3 ms with an interval above 0, got {0:N2} [{1:N2}, {2:N2}] over {3} pairs' @($median, $ci[0], $ci[1], $p.Kept.Count)) }

    # 2. One pair whose ON phase drew 8 % more: it must be void, and named.
    $b = Join-Path $Folder 'synth-drift.error.log'
    New-SyntheticLog $b 12 3.0 1.0 -DriftOne
    $run = Read-Run $b
    $p = Get-Pairs $run 1000 5 5.0
    $ok = ($p.Void.Count -eq 1) -and ($p.Kept.Count -eq 11)
    if ($ok) { Write-Host (Fmt '  PASS 2  a pair whose draws moved 8 % is void and counted: kept {0}, void {1} ({2})' @($p.Kept.Count, $p.Void.Count, ($p.Void[0].Why -join '; '))) }
    else { $failures++; Write-Host (Fmt '  FAIL 2  expected 11 kept and 1 void, got {0} kept and {1} void' @($p.Kept.Count, $p.Void.Count)) }

    # 3. No effect: the interval must hold 0, and the report must say so.
    $c = Join-Path $Folder 'synth-null.error.log'
    New-SyntheticLog $c 12 0.0 2.0
    $run = Read-Run $c
    $p = Get-Pairs $run 1000 5 5.0
    $delta = [double[]]@($p.Kept | ForEach-Object { $_.Delta })
    $ci = Get-MedianInterval $delta
    $ok = ($ci[0] -le 0) -and ($ci[1] -ge 0)
    if ($ok) { Write-Host (Fmt '  PASS 3  no effect: interval [{0:N2}, {1:N2}] holds 0 -- not claimed as a win' @($ci[0], $ci[1])) }
    else { $failures++; Write-Host (Fmt '  FAIL 3  expected an interval holding 0, got [{0:N2}, {1:N2}]' @($ci[0], $ci[1])) }

    # 4. A run that never reached the world: no pairs at all, not menu frames as an arm.
    $d = Join-Path $Folder 'synth-menu.error.log'
    $lines = @(
        '2026-12-03T12:00:01.000000Z  INFO victory_gpu::ab: A/B phase 0 bits 0 on []: 30 frames, mean 33.3 ms, median 33.3, p90 34.0, 12 draws a frame, from 0.00 s to 4.00 s',
        '2026-12-03T12:00:05.000000Z  INFO victory_gpu::ab: A/B phase 1 bits 1 on [VICTORY_SYNTH]: 30 frames, mean 33.3 ms, median 33.3, p90 34.0, 12 draws a frame, from 4.00 s to 8.00 s'
    )
    [System.IO.File]::WriteAllLines($d, $lines)
    $run = Read-Run $d
    $p = Get-Pairs $run 1000 5 5.0
    $ok = ($p.Kept.Count -eq 0) -and ($p.Void.Count -eq 1)
    if ($ok) { Write-Host '  PASS 4  menu phases (12 draws a frame) are void, not an arm' }
    else { $failures++; Write-Host (Fmt '  FAIL 4  expected the menu pair void, got {0} kept and {1} void' @($p.Kept.Count, $p.Void.Count)) }

    # 5. The old phase line (no draws, no times) still parses.
    $e = Join-Path $Folder 'synth-old.error.log'
    [System.IO.File]::WriteAllLines($e, @(
        '2026-12-03T12:00:01.000000Z  INFO victory_gpu::ab: A/B phase 0 bits 0 on []: 20 frames, mean 99.9 ms, median 99.5, p90 101.0, 3400 draws a frame',
        '2026-12-03T12:00:05.000000Z  INFO victory_gpu::ab: A/B phase 1 bits 1 on [VICTORY_SYNTH]: 20 frames, mean 101.0 ms, median 100.5, p90 102.0, 3400 draws a frame'
    ))
    $run = Read-Run $e
    $p = Get-Pairs $run 1000 5 5.0
    $ok = ($p.Kept.Count -eq 1) -and ([math]::Abs($p.Kept[0].Delta - 1.0) -lt 0.001)
    if ($ok) { Write-Host '  PASS 5  the older phase line (draws a frame, no totals) parses and pairs' }
    else { $failures++; Write-Host '  FAIL 5  the older phase line did not pair as expected' }

    # 6. A save written inside a pair voids it, whatever the draws say: the
    #    harder gate, and the time it happened is named.
    $f = Join-Path $Folder 'synth-save.error.log'
    New-SyntheticLog $f 4 3.0 1.0
    $clock = [datetime]::new(2026, 12, 3, 12, 0, 0, [System.DateTimeKind]::Utc)
    $stamp = $clock.AddSeconds(46).ToString('o')
    [System.IO.File]::WriteAllLines((Join-Path $Folder 'synth-save.saves'), @(
        'watch from 2026-12-03T12:00:00.0000000+00:00 over the saves, 3 files',
        "$stamp 2048 C:\saves\foo\0"
    ))
    $run = Read-Run $f
    $p = Get-Pairs $run 1000 8 5.0
    $named = ($p.Void.Count -ge 1) -and (($p.Void[0].Why -join '; ') -match 'a save was written')
    $ok = $named -and ($p.Kept.Count -eq 3)
    if ($ok) { Write-Host (Fmt '  PASS 6  a save inside a pair voids it: kept {0}, void {1} ({2})' @($p.Kept.Count, $p.Void.Count, ($p.Void[0].Why -join '; '))) }
    else { $failures++; Write-Host (Fmt '  FAIL 6  expected the pair with the save in it void and named, got {0} kept, {1} void' @($p.Kept.Count, $p.Void.Count)) }

    if ($failures -eq 0) { Write-Host 'self test: all six pass'; return 0 }
    Write-Host (Fmt 'self test: {0} failed' @($failures))
    return 1
}

# ----------------------------------------------------------------------- main

if ($SelfTest) {
    $folder = Join-Path ([System.IO.Path]::GetTempPath()) 'measure-pairs-selftest'
    exit (Invoke-SelfTest $folder)
}

if (-not $Log -or $Log.Count -eq 0) {
    'usage: measure-pairs.ps1 -Log <file>[,<file>] [-Switch NAME] [-Ref file.json] [-Json out.json]'
    exit 2
}

$reference = $null
if ($Ref) {
    $reference = (Get-Content -Raw $Ref | ConvertFrom-Json).Fingerprint
}

$results = New-Object System.Collections.Generic.List[object]
$i = 0
foreach ($path in $Log) {
    if (-not (Test-Path $path)) { "no such log: $path"; exit 2 }
    $ref = $reference
    if ($null -eq $ref -and $i -gt 0) {
        # Without a reference file, the first run is the reference for the others.
        $first = $results[0].Run
        if ($first.Prints.Count -gt 0) { $ref = $first.Prints[$first.Prints.Count - 1] }
    }
    $results.Add((Show-Run $path $ref)) | Out-Null
    ''
    $i++
}

# What the two runs say together: the same direction, or not.
if ($results.Count -ge 2) {
    '== the runs together'
    $signs = New-Object System.Collections.Generic.List[int]
    $separating = 0
    foreach ($r in $results) {
        if ($null -eq $r.Pairs) { Write-Host ("  {0}: no pairs" -f $r.Run.Name); continue }
        Write-Host (Fmt '  {0}: median {1} ms [{2}, {3}], slower {4}/{5}' @(
            $r.Run.Name, (Signed $r.Pairs.Median 2), (Signed $r.Pairs.Lo 2), (Signed $r.Pairs.Hi 2),
            $r.Pairs.Slower, $r.Pairs.Kept))
        $signs.Add([math]::Sign($r.Pairs.Median)) | Out-Null
        if ($r.Pairs.Separates) { $separating++ }
    }
    if ($signs.Count -ge 2 -and (@($signs | Select-Object -Unique).Count -eq 1)) {
        Write-Host '  the runs agree on the direction of the effect'
    } elseif ($signs.Count -ge 2) {
        Write-Host '  the runs do NOT agree on the direction of the effect: one run cannot be used'
    }
    Write-Host (Fmt '  intervals clear of 0: {0} of {1} runs' @($separating, $signs.Count))
}

if ($Json) {
    $doc = [pscustomobject]@{
        Switch = $Switch; Draws = $Draws; MinFrames = $MinFrames; DrawsGate = $DrawsGate
        Runs = @($results | ForEach-Object {
            [pscustomobject]@{
                Name = $_.Run.Name; Path = $_.Run.Path
                Fingerprint = if ($_.Run.Prints.Count -gt 0) { $_.Run.Prints[$_.Run.Prints.Count - 1] } else { $null }
                Phases = @($_.Run.Phases)
                Pairs = if ($null -ne $_.Pairs) { $_.Pairs } else { $null }
                Counters = if ($null -ne $_.Counters) { @($_.Counters) } else { $null }
            }
        })
    }
    $doc | ConvertTo-Json -Depth 6 | Out-File -Encoding utf8 $Json
    "wrote $Json"
}
