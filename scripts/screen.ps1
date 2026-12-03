# The coarse screen: is a switch worth a precise measurement at all?
#
# One run, one candidate, 180 seconds, no instrumentation. Out of the run come
# three numbers -- fps, microseconds a draw over the whole frame, microseconds a
# draw over the submit thread's preparing time -- and the draws band the run was
# in. A candidate is graded against a baseline run by |delta| of its us/draw:
#
#   >= 5 %    send to the four gates of docs/victory2/measure-protocol.md
#   < 5 %     drop
#
# Five per cent and not twenty: every known effect of this fork is 0.3 to 11 % of
# a frame (the four calibrated ones are listed in the page's "four known effects"
# table), so a 20 % floor sends nothing that exists. A delta between 5 and 20 % is
# labelled "moderate" and the report says so -- the four gates still have to
# judge it, this is not a result.
#
# The screen decides "worth the time", never "this is true": it does not check
# the picture and it does not do the gates. Its winners go on a provisional list
# (E:\vt\screen\wins.tsv by default) marked UNCONFIRMED.
#
# ASCII only: a BOM-less .ps1 is read as ANSI by Windows PowerShell.
#
#   # one candidate: a baseline run first, then the switch, then the grade
#   scripts\screen.ps1 -Run -Tag base-1
#   scripts\screen.ps1 -Run -Tag skip-1 -Set @{VICTORY_SKIP_PIPELINES='5cf00dc39042edaf'} -Baseline base-1
#
#   # grade two runs that were made earlier (their tags, or paths to the .json)
#   scripts\screen.ps1 -Compare -Baseline base-1 -Tag skip-1
#   scripts\screen.ps1 -Compare -Baseline E:\vt\screen\base-1.json -Tag E:\vt\screen\skip-1.json
#
#   # read runs that already exist as logs (the archive of an earlier day)
#   scripts\screen.ps1 -Read -Log E:\vt\t84\pipes-2.err, E:\vt\t84\pipes-skip.err -Tag pipes-2, pipes-skip
#
#   # the tool's own test: known effects and a band mismatch against the rule
#   scripts\screen.ps1 -SelfTest
#
# What a run costs: 180 s of the title plus about 25 s of start and teardown, the
# machine exclusive for that time. The world is reached at 42 to 204 s depending
# on the run (measure-protocol.md, "Getting to the world quickly"), so a 180 s
# run can come back with no world frames at all; that run is void and says so.
param(
    [string]$Tag = '',
    [switch]$Run,
    [switch]$Compare,
    [switch]$Read,
    [switch]$SelfTest,
    [string[]]$Log = @(),
    [string]$Baseline = '',
    [int]$Seconds = 180,
    # The candidate: one or more VICTORY_* settings (VICTORY_SKIP_PIPELINES='5cf0...').
    [hashtable]$Set = @{},
    [string]$Exe = 'E:\vt-cfd\diag\victory.exe',
    [string]$Game = '',
    [string]$Root = 'E:\vt\screen',
    # The keys of the title's way in (measure-protocol.md). The dense Enter
    # schedule is the one that reached the world in 42 to 70 s in five runs of
    # five; the sparser one is what the task book names.
    [string]$Keys = '8:Enter,12:Enter,16:Enter,20:Enter,24:Enter,28:Enter,32:Enter,36:Enter,40:Enter,44:Enter,48:Enter,62:Enter,82:Enter,110-118:Up',
    # A frame that drew this many draws or more is the world; below it is a menu.
    [double]$WorldDraws = 1000,
    # The grading rule: >= SendCut sends a candidate to the precise measurement,
    # under it the candidate is dropped. SendCut is 5 % because the known effects
    # are 0.3 to 11 % of a frame (20 % was a guess and sent nothing that exists).
    [double]$SendCut = 5.0,
    # Only a label: a delta at or above it is reported as a "big" one, and one
    # between SendCut and it as "moderate" (the four gates still judge it).
    [double]$KeepCut = 20.0,
    # Refuse a comparison across two draws bands instead of warning about it.
    # The default follows the team's later policy: record the bands, do not
    # refuse, because a wrong "worth trying" is cheap and a missed gain is not.
    [switch]$Strict,
    [string]$Wins = '',
    [int]$MinSamples = 5,
    # Wait this long for the machine to be free before a run (another member's
    # run may be in flight); 0 throws at once. The machine is exclusive either way.
    [int]$WaitFor = 180,
    [switch]$Quiet
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

# The frame line of `victory_gpu::host` (host.rs, the Meter's line_due), which
# carries the four things the screen reads: fps, ms a frame, the preparing
# split and the draws a frame.
$script:FrameRe = [regex]'victory_gpu::host: ([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing: copies ([\d.]+) ms ([\d.]+) MB, textures ([\d.]+) ms ([\d.]+) MB; ([\d.]+) on the GPU; ([\d.]+) copying back ([\d.]+) MB\), ([\d.]+) draws/frame'

# The title's way in, when VICTORY_GAME_DIR is not set: the game the team runs.
function Get-GameExe {
    if ($Game -ne '') { return $Game }
    $dir = $env:VICTORY_GAME_DIR
    if ([string]::IsNullOrEmpty($dir)) {
        $dir = 'F:\' + [char]0x8FC5 + [char]0x96F7 + [char]0x4E0B + [char]0x8F7D + '\GTA6.Xbox.v1.0.2.1-CYBERLEEK'
    }
    return (Join-Path $dir 'game_scarlett_master.exe')
}

# ------------------------------------------------------------------ statistics

# A signed percentage for the report: "+4.2" or "-31.05".
function Get-Signed([double]$Value, [string]$Format) {
    if ($Value -lt 0) { return $Value.ToString($Format) }
    return '+' + $Value.ToString($Format)
}

function Get-Median([double[]]$Values) {
    if ($null -eq $Values -or $Values.Count -eq 0) { return [double]::NaN }
    $s = @($Values | Sort-Object)
    $n = $s.Count
    if ($n % 2 -eq 1) { return [double]$s[($n - 1) / 2] }
    return ([double]$s[$n / 2 - 1] + [double]$s[$n / 2]) / 2.0
}

# The draws band a run is in. us/draw is a property of the band it was measured
# in -- a frame carries a fixed cost and the draws divide it -- so the band is
# written down with every number, and two runs in different bands are not the
# same measurement.
function Get-Band([double]$Draws) {
    if ($Draws -lt 1000) { return 'menu' }
    if ($Draws -lt 2000) { return '1k-2k' }
    if ($Draws -lt 3000) { return '2k-3k' }
    if ($Draws -lt 4000) { return '3k-4k' }
    if ($Draws -lt 6000) { return '4k-6k' }
    if ($Draws -lt 9000) { return '6k-9k' }
    return '9k+'
}

# --------------------------------------------------------------------- reading

function Read-Frames([string]$Path) {
    $rows = New-Object System.Collections.Generic.List[object]
    if (-not (Test-Path $Path)) { throw "no log at $Path" }
    foreach ($line in [System.IO.File]::ReadLines($Path)) {
        if (-not $line.Contains('ms/frame')) { continue }
        $m = $script:FrameRe.Match($line)
        if (-not $m.Success) { continue }
        $g = $m.Groups
        $rows.Add([pscustomobject]@{
                Fps = [double]$g[1].Value; Ms = [double]$g[2].Value; Prep = [double]$g[3].Value
                CopiesMs = [double]$g[4].Value; CopiesMb = [double]$g[5].Value
                TexturesMs = [double]$g[6].Value; GpuMs = [double]$g[8].Value
                Draws = [double]$g[11].Value
            }) | Out-Null
    }
    $rows
}

function Read-Meta([string]$Path) {
    $m = @{}
    if (-not (Test-Path $Path)) { return $m }
    $i = 0
    foreach ($line in [System.IO.File]::ReadLines($Path)) {
        $i++
        if ($i -eq 1) {
            if ($line -match 'start=(\S+) exe=(\S+) seconds=(\d+)') {
                $m['start'] = $Matches[1]; $m['exe'] = $Matches[2]; $m['seconds'] = [int]$Matches[3]
            }
            continue
        }
        if ($i -eq 2 -and $line -match '^[0-9A-Fa-f]{64}$') { $m['sha256'] = $line.ToUpperInvariant(); continue }
        if ($line -match '^([A-Za-z0-9_]+)=(.*)$') { $m[$Matches[1]] = $Matches[2] }
    }
    $m
}

# A run's record: the three numbers, the band, and what the run was.
function Get-RunRecord([string]$RunTag, [string]$LogPath) {
    $frames = @(Read-Frames $LogPath)
    $world = @($frames | Where-Object { $_.Draws -ge $WorldDraws })
    $metaPath = [System.IO.Path]::ChangeExtension($LogPath, '.out.meta')
    $meta = Read-Meta $metaPath

    $rec = [pscustomobject]@{
        Tag = $RunTag; At = ''; Exe = ''; Sha256 = ''; Seconds = $Seconds; Log = $LogPath
        Switches = ''; Samples = $frames.Count; World = $world.Count
        Fps = [double]::NaN; Ms = [double]::NaN; MsMin = [double]::NaN; MsMax = [double]::NaN
        Prep = [double]::NaN; CopiesMs = [double]::NaN; GpuMs = [double]::NaN
        Draws = [double]::NaN; DrawsMin = [double]::NaN; DrawsMax = [double]::NaN
        UsDrawFrame = [double]::NaN; UsDrawPrep = [double]::NaN; UsDrawCopies = [double]::NaN
        Band = 'none'; Void = ''; Candidate = ''
    }
    if ($meta.ContainsKey('start')) { $rec.At = $meta['start'] }
    if ($meta.ContainsKey('exe')) { $rec.Exe = $meta['exe'] }
    if ($meta.ContainsKey('sha256')) { $rec.Sha256 = $meta['sha256'] }
    if ($meta.ContainsKey('seconds')) { $rec.Seconds = $meta['seconds'] }
    $switches = @()
    foreach ($k in ($meta.Keys | Sort-Object)) {
        if ($k -like 'VICTORY*') { $switches += "$k=$($meta[$k])" }
    }
    $rec.Switches = ($switches -join ';')

    if ($world.Count -eq 0) {
        $rec.Void = "no world frame: $($frames.Count) frame lines, none drew $WorldDraws or more"
        return $rec
    }
    if ($world.Count -lt $MinSamples) {
        $rec.Void = "only $($world.Count) world frame lines (needs $MinSamples): the run spent too little time in the world"
        return $rec
    }
    $ms = @($world | ForEach-Object { $_.Ms })
    $draws = @($world | ForEach-Object { $_.Draws })
    $rec.Fps = Get-Median @($world | ForEach-Object { $_.Fps })
    $rec.Ms = Get-Median $ms
    $rec.Prep = Get-Median @($world | ForEach-Object { $_.Prep })
    $rec.CopiesMs = Get-Median @($world | ForEach-Object { $_.CopiesMs })
    $rec.GpuMs = Get-Median @($world | ForEach-Object { $_.GpuMs })
    $rec.Draws = Get-Median $draws
    $rec.MsMin = ($ms | Measure-Object -Minimum).Minimum
    $rec.MsMax = ($ms | Measure-Object -Maximum).Maximum
    $rec.DrawsMin = ($draws | Measure-Object -Minimum).Minimum
    $rec.DrawsMax = ($draws | Measure-Object -Maximum).Maximum
    $rec.UsDrawFrame = Get-Median @($world | ForEach-Object { $_.Ms * 1000.0 / $_.Draws })
    $rec.UsDrawPrep = Get-Median @($world | ForEach-Object { $_.Prep * 1000.0 / $_.Draws })
    $rec.UsDrawCopies = Get-Median @($world | ForEach-Object { $_.CopiesMs * 1000.0 / $_.Draws })
    $rec.Band = Get-Band $rec.Draws
    $rec
}

function Save-Run($Record, [string]$Path) {
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $json = $Record | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText($Path, $json, [System.Text.Encoding]::UTF8)
}

function Resolve-RunPath([string]$Name) {
    if ($Name -eq '') { throw 'no run named' }
    if ($Name -match '\.json$') {
        if (-not (Test-Path $Name)) { throw "no run record at $Name" }
        return $Name
    }
    $path = Join-Path $Root "$Name.json"
    if (-not (Test-Path $path)) { throw "no run record at $path (tag '$Name')" }
    return $path
}

function Load-Run([string]$Name) {
    $path = Resolve-RunPath $Name
    (Get-Content -Raw -Path $path | ConvertFrom-Json)
}

# --------------------------------------------------------------------- grading

# One rule for every candidate: the larger of the two us/draw deltas decides,
# because a switch can be cheap on one side of the frame and dear on the other
# (`VICTORY2_LANE` moves us from the submit thread's preparing into the list's
# wait, and the two metrics disagree in sign).
function Get-Grade($Base, $Cand, [bool]$RefuseBand) {
    if ($Base.Void -ne '') { throw "the baseline run is void: $($Base.Void)" }
    if ($Cand.Void -ne '') { throw "the candidate run is void: $($Cand.Void)" }
    if ($Base.UsDrawFrame -le 0 -or $Cand.UsDrawPrep -le 0) { throw 'a run has no us/draw to compare' }

    $dFrame = 0.0; $dPrep = 0.0; $dFps = 0.0
    if ($Base.UsDrawFrame -gt 0) { $dFrame = ($Cand.UsDrawFrame - $Base.UsDrawFrame) / $Base.UsDrawFrame * 100.0 }
    if ($Base.UsDrawPrep -gt 0) { $dPrep = ($Cand.UsDrawPrep - $Base.UsDrawPrep) / $Base.UsDrawPrep * 100.0 }
    if ($Base.Fps -gt 0) { $dFps = ($Cand.Fps - $Base.Fps) / $Base.Fps * 100.0 }

    $metric = 'us/draw frame'; $delta = $dFrame
    if ([math]::Abs($dPrep) -gt [math]::Abs($dFrame)) { $metric = 'us/draw preparing'; $delta = $dPrep }

    $sameBand = ($Base.Band -eq $Cand.Band)
    if (-not $sameBand -and $RefuseBand) {
        throw ("draws bands differ: baseline '$($Base.Band)' ($([math]::Round($Base.Draws))) against candidate '$($Cand.Band)' ($([math]::Round($Cand.Draws))) -- us/draw is not comparable across bands; run again in the same band or drop -Strict")
    }
    # Two runs of two different executables are two different layers: the diag
    # binary is rebuilt by whoever is working in the tree, and it changed under
    # this screen's own batch (see the calibration table). The sha256 is in every
    # record for exactly this reason.
    $sameBin = $true
    if ($Base.Sha256 -ne '' -and $Cand.Sha256 -ne '' -and $Base.Sha256 -ne $Cand.Sha256) { $sameBin = $false }
    if (-not $sameBin -and $RefuseBand) {
        throw ("different executables: baseline {0} against candidate {1} -- the layer is not the same layer; compare runs of one sha256 only, or drop -Strict" -f $Base.Sha256.Substring(0, 16), $Cand.Sha256.Substring(0, 16))
    }

    $mag = [math]::Abs($delta)
    if ($mag -ge $SendCut) { $verdict = 'send-to-precise' } else { $verdict = 'drop' }
    $size = if ($mag -ge $KeepCut) { 'big' } elseif ($mag -ge $SendCut) { 'moderate' } else { 'small' }

    [pscustomobject]@{
        Verdict = $verdict; Metric = $metric; Delta = $delta; DeltaFrame = $dFrame; DeltaPrep = $dPrep
        DeltaFps = $dFps; BandBase = $Base.Band; BandCand = $Cand.Band; SameBand = $sameBand
        SameBin = $sameBin; Size = $size
    }
}

function Show-Run($Record) {
    Write-Host ("run   {0}" -f $Record.Tag)
    Write-Host ("  log   {0}" -f $Record.Log)
    if ($Record.Exe -ne '') {
        Write-Host ("  exe   {0}  sha256 {1}" -f $Record.Exe, $(if ($Record.Sha256 -ne '') { $Record.Sha256.Substring(0, 16) } else { '?' }))
    }
    if ($Record.Void -ne '') {
        Write-Host ("  VOID  {0}" -f $Record.Void) -ForegroundColor Yellow
        return
    }
    Write-Host ("  window {0} s, {1} world frame lines (draws >= {2}), draws median {3} (band {4}, range {5}..{6})" -f `
            $Record.Seconds, $Record.World, $WorldDraws, [math]::Round($Record.Draws), $Record.Band, `
            [math]::Round($Record.DrawsMin), [math]::Round($Record.DrawsMax))
    Write-Host ("  fps              {0,8:N1}" -f $Record.Fps)
    Write-Host ("  us/draw frame    {0,8:N2}   (the whole frame: ms a frame / draws a frame)" -f $Record.UsDrawFrame)
    Write-Host ("  us/draw prep     {0,8:N3}   (the submit thread's preparing ms / draws a frame)" -f $Record.UsDrawPrep)
    Write-Host ("  us/draw copies   {0,8:N3}   (for information: the copies stage's ms / draws a frame)" -f $Record.UsDrawCopies)
}

function Show-Grade($Base, $Cand, $Grade) {
    $arrow = if ($Grade.Delta -lt 0) { 'faster' } else { 'slower' }
    Write-Host ''
    Write-Host ("baseline {0} (band {1}, draws {2})  ->  candidate {3} (band {4}, draws {5})" -f `
            $Base.Tag, $Base.Band, [math]::Round($Base.Draws), $Cand.Tag, $Cand.Band, [math]::Round($Cand.Draws))
    Write-Host ("  fps            {0,8:N1} -> {1,8:N1}   {2} %" -f $Base.Fps, $Cand.Fps, (Get-Signed $Grade.DeltaFps '0.0'))
    Write-Host ("  us/draw frame  {0,8:N2} -> {1,8:N2}   {2} %" -f $Base.UsDrawFrame, $Cand.UsDrawFrame, (Get-Signed $Grade.DeltaFrame '0.00'))
    Write-Host ("  us/draw prep   {0,8:N3} -> {1,8:N3}   {2} %" -f $Base.UsDrawPrep, $Cand.UsDrawPrep, (Get-Signed $Grade.DeltaPrep '0.00'))
    Write-Host ("  deciding: {0}, {1:0.00} % ({2})" -f $Grade.Metric, $Grade.Delta, $arrow)
    if (-not $Grade.SameBin) {
        Write-Host ("  DIFFERENT EXECUTABLES: {0} against {1} -- the diag binary was rebuilt between the runs; the delta has the layer's changes in it as well as the switch's (-Strict refuses it)" -f $Base.Sha256.Substring(0, 16), $Cand.Sha256.Substring(0, 16)) -ForegroundColor Yellow
    }
    if (-not $Grade.SameBand) {
        Write-Host ("  BAND MISMATCH: '{0}' against '{1}' -- us/draw is a property of the band (up to 6x across bands); this delta is not a measurement of the switch (-Strict refuses it)" -f $Grade.BandBase, $Grade.BandCand) -ForegroundColor Yellow
    }
    $colour = switch ($Grade.Verdict) {
        'send-to-precise' { 'Green' }
        default { 'DarkGray' }
    }
    $explain = switch ($Grade.Verdict) {
        'send-to-precise' {
            if ($Grade.Size -eq 'big') {
                "worth the four gates: |{0:0.00} %| >= {1} %" -f $Grade.Delta, $KeepCut
            } else {
                "sent to the four gates, in the {0}-{1} % band: they must still judge it, this is NOT a result" -f $SendCut, $KeepCut
            }
        }
        default { "dropped: |{0:0.00} %| < {1} %" -f $Grade.Delta, $SendCut }
    }
    Write-Host ("  verdict: {0} ({1}) -- {2}" -f $Grade.Verdict, $Grade.Size, $explain) -ForegroundColor $colour
}

# The provisional list. A line here means "worth the time", never "true": the
# four gates and the picture gate have not been run.
function Add-Win([string]$Path, $Cand, $Grade) {
    if ($Path -eq '') { $Path = Join-Path $Root 'wins.tsv' }
    $dir = Split-Path -Parent $Path
    if ($dir -ne '' -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    if (-not (Test-Path $Path)) {
        "when`ttag`tswitches`tmetric`tdelta_pct`tdraws_band`tseconds`tsha256`tstatus" | Out-File -Encoding utf8 $Path
    }
    # The band and the binary are in the note: a line whose two runs were in
    # different bands (or were two executables) is weaker than one that was not,
    # and the list must show which it is.
    $note = 'UNCONFIRMED - screen only, the four gates have not been run'
    if (-not $Grade.SameBand) { $note += "; bands $($Grade.BandBase) -> $($Grade.BandCand)" }
    if (-not $Grade.SameBin) { $note += "; two executables" }
    $line = (@(
            (Get-Date).ToString('o'), $Cand.Tag, $(if ($Cand.Candidate -ne '') { $Cand.Candidate } else { $Cand.Switches }), $Grade.Metric, ('{0:0.00}' -f $Grade.Delta),
            $Cand.Band, $Cand.Seconds, $Cand.Sha256, $note
        ) -join "`t")
    $line | Out-File -Append -Encoding utf8 $Path
    Write-Host ("  provisional win written to {0} (UNCONFIRMED)" -f $Path)
    $Path
}

# ------------------------------------------------------------------ one run

# The settings every run is made with: the set the team measures the diag build
# with (scripts\play.ps1, the t72 set), the keys of the way in, and the frame
# line's level. Instrumentation is off: nothing here turns on VICTORY_GPU_PIPES,
# VICTORY_DESC_WORK, the A/B phases or any other timing of the layer, because
# their own cost would be the thing being screened.
function Get-BaseSettings {
    $s = @{
        VICTORY_AMBIENT = '0.8'; VICTORY_CARD_AWAKE = '1'; VICTORY_CARD_REHASH_RUNS = '1'
        VICTORY_CARD_STEPS = '2'; VICTORY_D3D12_DRED = 'light'; VICTORY_INDIRECT_BATCH = '2'
        VICTORY_INDIRECT_WINDOW = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_JOIN_PARTS = '8'
        VICTORY_MAP_THREADS = '1'; VICTORY_RELAY = '2'; VICTORY_RELAY_COPY = '1'
        VICTORY_SHOW_AFTER = '1'; VICTORY_SKIP_PIPELINES = 'none'; VICTORY_TEXTURE_NO_WAIT = '1'
        VICTORY_THIN = '1'; VICTORY_TITLE_PRIORITIES = '0'; VICTORY_UPLOAD_AHEAD = '1'
        VICTORY_WIDE_BACK = '1'; VICTORY_KEYS = $Keys
        VICTORY_LOG = 'warn,victory_gpu::host=info'
    }
    $s
}

function Assert-NoOtherVictory {
    $deadline = (Get-Date).AddSeconds($WaitFor)
    while ($true) {
        $running = @(Get-Process victory -ErrorAction SilentlyContinue)
        if ($running.Count -eq 0) { return }
        if ((Get-Date) -ge $deadline) {
            throw ('the machine is not free: victory.exe ' + (($running | ForEach-Object { $_.Id }) -join ',') + ' is running')
        }
        Write-Host ('  waiting for the machine: victory.exe ' + (($running | ForEach-Object { $_.Id }) -join ',') + ' is running')
        Start-Sleep -Seconds 5
    }
}

function Invoke-OneRun([string]$RunTag, [hashtable]$Extra) {
    if ($RunTag -eq '') { throw 'a run needs a -Tag' }
    if (-not (Test-Path $Exe)) { throw "no executable at $Exe (build it first: README.md)" }
    $game = Get-GameExe
    if (-not (Test-Path $game)) { throw "no title at $game" }

    $dir = $Root
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $out = Join-Path $dir "$RunTag.out"
    $err = Join-Path $dir "$RunTag.err"
    $meta = "$out.meta"

    # The machine is exclusive: nothing else may be running the title.
    Assert-NoOtherVictory

    # Everything VICTORY_* left in this window goes, then the set is written.
    $paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR'
    Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -notin $paths } |
        ForEach-Object { Remove-Item "Env:$($_.Name)" }
    $settings = Get-BaseSettings
    foreach ($k in $Extra.Keys) { $settings[$k] = [string]$Extra[$k] }
    $env:VICTORY_GAME_DIR = Split-Path $game -Parent
    $env:TEMP = 'E:\destop\test\gt6\vt-tmp'
    $env:TMP = 'E:\destop\test\gt6\vt-tmp'

    # Instrumentation is off unless the candidate itself is an instrument: the
    # layer's own timings cost more than most switches save (VICTORY_GPU_PIPES
    # was +11 % of the card's time), so a screen that left one on would be
    # measuring it. It is allowed through only when -Set names it, which is how
    # the "what does the instrument cost" candidate is screened.
    $instrumentation = @('VICTORY_GPU_PIPES', 'VICTORY_DESC_WORK', 'VICTORY_AB', 'VICTORY_AB_GATE', 'VICTORY_LATE_WAIT')
    $inherited = @($instrumentation | Where-Object { (Test-Path "Env:$_") -and -not $Extra.ContainsKey($_) })
    if ($inherited.Count -gt 0) { throw ('instrumentation is on: ' + ($inherited -join ',')) }
    $asCandidate = @($instrumentation | Where-Object { $Extra.ContainsKey($_) })
    if ($asCandidate.Count -gt 0) {
        Write-Host ("  note: the candidate itself is instrumentation ({0}): its own cost is what is being measured" -f ($asCandidate -join ','))
    }

    foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }

    $started = Get-Date
    "start=$($started.ToString('o')) exe=$Exe seconds=$Seconds" | Out-File -Encoding utf8 $meta
    (Get-FileHash -Algorithm SHA256 $Exe).Hash | Out-File -Append -Encoding utf8 $meta
    Get-ChildItem Env: | Where-Object { $_.Name -like 'VICTORY*' } | Sort-Object Name |
        ForEach-Object { "$($_.Name)=$($_.Value)" } | Out-File -Append -Encoding utf8 $meta

    Write-Host ("run {0}: {1} s, {2}" -f $RunTag, $Seconds, $Exe)
    $pairs = @($Extra.Keys | Sort-Object | ForEach-Object { "$_=$($Extra[$_])" })
    Write-Host ("  switches: " + ($pairs -join ' '))
    $p = Start-Process -FilePath $Exe -ArgumentList @('run', $game, '--console', 'series-x', '--execute') `
        -WorkingDirectory (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) `
        -RedirectStandardOutput $out -RedirectStandardError $err -PassThru
    "pid=$($p.Id)" | Out-File -Append -Encoding utf8 $meta

    for ($t = 0; $t -lt $Seconds; $t += 1) {
        Start-Sleep -Seconds 1
        if ($p.HasExited) { break }
    }
    # The title is killed whether it ended itself or not, then its exit is waited
    # for, so that the next run starts on a free machine.
    & cmd.exe /c 'taskkill /F /IM victory.exe /T >NUL 2>NUL' | Out-Null
    for ($k = 0; $k -lt 15; $k++) {
        Start-Sleep -Seconds 1
        $left = @(Get-Process victory -ErrorAction SilentlyContinue)
        if ($left.Count -eq 0) { break }
        & cmd.exe /c 'taskkill /F /IM victory.exe /T >NUL 2>NUL' | Out-Null
    }
    Start-Sleep -Seconds 2
    $left = @(Get-Process victory -ErrorAction SilentlyContinue)
    $released = Get-Date
    ('end=' + $released.ToString('o') + ' exited=' + $p.HasExited + ' left=' + $left.Count) | Out-File -Append -Encoding utf8 $meta
    Write-Host ("  machine released at {0} (victory.exe left: {1})" -f $released.ToString('o'), $left.Count)
    if ($left.Count -gt 0) { throw "victory.exe is still alive after the run: $(($left | ForEach-Object { $_.Id }) -join ',')" }
    $err
}

# ---------------------------------------------------------------------- modes

function Invoke-RunMode {
    if ($Tag -eq '') { throw 'a run needs a -Tag (the name its record and log are kept under)' }
    $err = Invoke-OneRun $Tag $Set
    $record = Get-RunRecord $Tag $err
    if ($Set.Count -gt 0) {
        $record.Candidate = (@($Set.Keys | Sort-Object | ForEach-Object { "$_=$($Set[$_])" }) -join ';')
    }
    $json = Join-Path $Root "$Tag.json"
    Save-Run $record $json
    if (-not $Quiet) { Show-Run $record }
    if ($Baseline -ne '') {
        $base = Load-Run $Baseline
        $grade = Get-Grade $base $record ([bool]$Strict)
        Show-Grade $base $record $grade
        if ($grade.Verdict -eq 'send-to-precise') { Add-Win $Wins $record $grade | Out-Null }
    }
    return $null
}

function Invoke-ReadMode {
    if ($Log.Count -eq 0) { throw '-Read needs -Log <path>[, <path>]' }
    # -Tag a, b arrives as one string ("a b"): a [string] parameter joins an
    # argument list's items, so both separators are split here.
    $tags = @($Tag -split '[,\s]+' | Where-Object { $_ -ne '' })
    $i = 0
    $records = @()
    foreach ($path in $Log) {
        $name = if ($tags.Count -eq $Log.Count) { $tags[$i] } else { [System.IO.Path]::GetFileNameWithoutExtension($path) }
        $record = Get-RunRecord $name ([System.IO.Path]::GetFullPath($path))
        Save-Run $record (Join-Path $Root "$name.json")
        if (-not $Quiet) { Show-Run $record }
        $records += $record
        $i++
    }
    if ($Baseline -ne '' -and $records.Count -gt 0) {
        $base = Load-Run $Baseline
        foreach ($record in $records) {
            $grade = Get-Grade $base $record ([bool]$Strict)
            Show-Grade $base $record $grade
        }
    }
    return $records
}

function Invoke-CompareMode {
    if ($Baseline -eq '') { throw '-Compare needs -Baseline <tag or .json>' }
    if ($Tag -eq '') { throw '-Compare needs -Tag <tag or .json> (the candidate)' }
    $base = Load-Run $Baseline
    $cand = Load-Run $Tag
    if (-not $Quiet) { Show-Run $base; Show-Run $cand }
    $grade = Get-Grade $base $cand ([bool]$Strict)
    Show-Grade $base $cand $grade
    if ($grade.Verdict -eq 'send-to-precise') { Add-Win $Wins $cand $grade | Out-Null }
    $grade
}

# ------------------------------------------------------------------- self test

# The known effects, as runs: the rule must grade them the way the rule says.
# This tests the tool, not the machine -- the numbers are made up here, so that
# the grading can be checked without the title.
function Invoke-SelfTest {
    $dir = Join-Path $Root 'selftest'
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $script:checks = 0
    $script:failures = 0

    function Write-Fixture([string]$Name, [double]$Ms, [double]$Prep, [double]$Draws, [int]$Lines = 20) {
        $path = Join-Path $dir "$Name.err"
        $body = New-Object System.Collections.Generic.List[string]
        for ($i = 0; $i -lt $Lines; $i++) {
            $fps = 1000.0 / $Ms
            $body.Add(('2026-12-03T10:00:{0:D2}.000000Z  INFO victory_gpu::host: {1:0.0} fps, {2:0.0} ms/frame ({3:0.0} preparing: copies 12.0 ms 30.0 MB, textures 1.0 ms 3.0 MB; {4:0.0} on the GPU; 0.0 copying back 0.0 MB), {5:0} draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect; heap buffers 0.0 passes 0.0 ms' -f `
                    ($i % 60), $fps, $Ms, $Prep, ($Ms * 0.6), $Draws))
        }
        [System.IO.File]::WriteAllLines($path, $body)
        $path
    }

    function Check([string]$Name, [string]$Expected, $Grade) {
        $script:checks++
        if ($Grade.Verdict -eq $Expected) {
            Write-Host ("  PASS {0}: {1} ({2:N2} % on {3})" -f $Name, $Grade.Verdict, $Grade.Delta, $Grade.Metric)
        } else {
            $script:failures++
            Write-Host ("  FAIL {0}: expected {1}, got {2} ({3:N2} % on {4})" -f $Name, $Expected, $Grade.Verdict, $Grade.Delta, $Grade.Metric) -ForegroundColor Red
        }
    }

    # A baseline in the band the team measures in: 108 ms a frame, 3,400 draws.
    $baseMs = 108.0; $basePrep = 46.0; $baseDraws = 3400.0
    $basePath = Write-Fixture 'baseline' $baseMs $basePrep $baseDraws
    $base = Get-RunRecord 'baseline' $basePath

    # The four known effects, priced on the frame the way the earlier runs priced
    # them: the top pipeline skipped (8 % of the card's time), the pipeline
    # timestamps on (11 % overhead), the refresh kernel (2.4 ms), one upload (0.3 ms).
    $cases = @(
        @{ Name = 'skip-pipelines -8% of the card'; Ms = $baseMs * 0.92; Prep = $basePrep; Draws = $baseDraws; Expect = 'send-to-precise' }
        @{ Name = 'gpu-pipes +11% overhead'; Ms = $baseMs * 1.11; Prep = $basePrep; Draws = $baseDraws; Expect = 'send-to-precise' }
        @{ Name = 'refresh-kernel -2.4 ms'; Ms = $baseMs - 2.4; Prep = $basePrep; Draws = $baseDraws; Expect = 'drop' }
        @{ Name = 's1-upload -0.3 ms'; Ms = $baseMs - 0.3; Prep = $basePrep + 0.3; Draws = $baseDraws; Expect = 'drop' }
        @{ Name = 'a lever worth the gates -30%'; Ms = $baseMs * 0.70; Prep = $basePrep; Draws = $baseDraws; Expect = 'send-to-precise' }
        @{ Name = 'a preparing-side lever -22% of preparing'; Ms = $baseMs; Prep = $basePrep * 0.78; Draws = $baseDraws; Expect = 'send-to-precise' }
    )
    Write-Host 'the grading rule, against known effects'
    foreach ($case in $cases) {
        $path = Write-Fixture ($case.Name -replace '[^A-Za-z0-9]+', '-') $case.Ms $case.Prep $case.Draws
        $cand = Get-RunRecord $case.Name $path
        $grade = Get-Grade $base $cand $false
        Check $case.Name $case.Expect $grade
    }

    # A candidate in another draws band: warned about, and refused with -Strict.
    $bandPath = Write-Fixture 'other-band' $baseMs 46.0 5500.0
    $bandRun = Get-RunRecord 'other-band' $bandPath
    $bandGrade = Get-Grade $base $bandRun $false
    Write-Host ("  band mismatch: {0} against {1}, same={2}, verdict {3} (warned, not refused)" -f $bandGrade.BandBase, $bandGrade.BandCand, $bandGrade.SameBand, $bandGrade.Verdict)
    $script:checks++
    if ($bandGrade.SameBand) { $script:failures++; Write-Host '  FAIL the bands came out the same' -ForegroundColor Red }
    $refused = $false
    try { Get-Grade $base $bandRun $true | Out-Null } catch { $refused = $true }
    $script:checks++
    if ($refused) { Write-Host '  PASS -Strict refuses a comparison across bands' }
    else { $script:failures++; Write-Host '  FAIL -Strict did not refuse a comparison across bands' -ForegroundColor Red }

    # A run that never reached the world is void, not a number.
    $menuPath = Write-Fixture 'menu-only' 33.3 0.5 10.0
    $menu = Get-RunRecord 'menu-only' $menuPath
    $script:checks++
    if ($menu.Void -ne '') { Write-Host ("  PASS a menu-only run is void: {0}" -f $menu.Void) }
    else { $script:failures++; Write-Host '  FAIL a menu-only run came back with a number' -ForegroundColor Red }

    Write-Host ''
    Write-Host ("self test: {0} checks, {1} failed" -f $script:checks, $script:failures)
    if ($script:failures -gt 0) { throw "self test failed: $script:failures check(s)" }
}

# ------------------------------------------------------------------------ main

if ($SelfTest) { Invoke-SelfTest; return }
if ($Run) { Invoke-RunMode; return }
if ($Read -or ($Log.Count -gt 0 -and -not $Compare)) { Invoke-ReadMode | Out-Null; return }
if ($Compare) { Invoke-CompareMode | Out-Null; return }

Write-Host @'
scripts\screen.ps1: is a switch worth a precise measurement? fps and us/draw, one run, 180 s.

  -Run        one run of one candidate, then (with -Baseline) its grade
              -Tag <name> [-Set @{VICTORY_X='1'}] [-Baseline <tag>]
  -Read       the same numbers out of runs that already exist as logs
              -Log <a.err>[, <b.err>] [-Tag <tagA>, <tagB>]
  -Compare    grade two records made earlier
              -Baseline <tag or .json> -Tag <tag or .json> [-Strict]
  -SelfTest   the grading rule against the four known effects and a band mismatch

The rule: |us/draw delta| >= 5 % send-to-precise, < 5 % drop. A delta of 5 to 20 % is
labelled "moderate": the four gates still have to judge it and it is not a result.
A screen says "worth the time", never "true": no picture gate, no four gates.
'@
