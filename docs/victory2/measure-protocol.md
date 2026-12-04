# Measuring a switch while the title runs

Every number this project quotes about a `VICTORY_*` switch that changes at run time — "the
stage goes 176.3 → 189.2 µs", "10 of 23 pairs slower" — comes from this page, or it is not
evidence. It has five parts: the gate that makes two runs comparable, the alternating phases
inside one run, the rule that decides how long a run is, the pairs those phases are read as,
and the fingerprint that says whether two runs were the same scene at all.

## Why one run an arm does not work

- **The title has no savegame on this machine**: `C:\Users\Administrator\AppData\Local\victory\data\7952987A\storage`
  holds `settings.xml` (3.9 KB) and nothing else, so a run starts at the main menu or at the
  prologue and nowhere else.
- **The prologue is a linear camera walk driven by a clock.** Run A and run B do not see the
  same shot at the same second: loading one run is not loading the next, and a faster frame
  goes further in the walk. Two runs compared by their total median compare two different
  scenes.
- **The work a frame does moves by itself.** In one configuration the draws a frame went
  2,791 to 8,120 between phases, and µs a draw moved 2 to 5 times. `E:\vt\t81` has four
  A/B runs where the phase-to-phase spread was ±50 % of the phase median.

So: both arms in one run, in the same scene, alternating; the phases anchored on the frame
the world began; and each ON phase read against the OFF phase right before it.

## The six parts

### 1. Event anchoring (`VICTORY_AB_GATE`)

`VICTORY_AB_GATE=<k>` holds the phases back until `k` frames **in a row** drew the world.
"the world" is `VICTORY_AB_WORLD_DRAWS` draws a frame, 1,000 unless given — the number the
`t81` runs used to tell gameplay from the menu. The anchor is an event, not a wall clock:
wherever the loading took longer, the phases begin at the same moment of the title's life.

While the gate waits the switches are all **off** and nothing is measured. The run says so:

```
A/B gate: waiting for 4 frames in a row with draws 1000 or more: 30 s, 180 frames, longest run 2, draws 3..840
A/B anchor at 42.31 s: 4 frames in a row drew 1000 or more (the last one ends the wait); waited 42.3 s
  over 512 frames, draws 3..4120, 10 phases would have turned by now; the phases begin here, every switch off
```

A run with **no anchor line** never reached gameplay and is void — its phases, if any, are
menu frames. `VICTORY_AB_GATE` unset means the old behaviour (phases begin at the first
present), which is only right for a run whose loading is known to be short.

How long the way in takes is not fixed either: the first frame that drew 1,000 or more came
at **55 s** of one run (`E:\vt\t81\off-ab.err`), **167 s** of another (`E:\vt\t86\control-1.err`)
and **201 s** of a third (`E:\vt\t72\c-240.err`). A run of a fixed 240 s therefore leaves
anywhere between 39 s and 185 s of measured gameplay, which is why the gate and not the clock
decides where the measurement begins.

### 2. Both arms in one run (`VICTORY_AB`)

`VICTORY_AB=<seconds>,<switch>`: every `<seconds>` seconds, at a present, the next phase
begins; switch *n* is on in the phases whose number has bit *n*. **One switch at a time**:
the phases then go OFF, ON, OFF, ON, and every ON has an OFF right before it. A switch named
here no longer goes by its own variable.

Each phase is logged as it ends, with what it measured and when it ran:

```
A/B phase 7 bits 1 on [VICTORY_READY_ONCE]: 39 frames, mean 104.2 ms, median 101.0, p90 128.4,
  3430 draws a frame, 133770 draws, from 70.31 s to 74.31 s
```

Four seconds a phase. Longer phases pair less often and drift more inside a pair; shorter
phases have too few frames for a median to mean anything.

### 3. How long a run is, and what may not be inside it

Two rules, and a watcher that enforces the second.

**The measured window is short.** A run of this title must not be trusted over minutes: the
title writes a checkpoint and a player profile to
`C:\Users\Administrator\AppData\Local\victory\data\7952987A\saves\` *while it runs* (3.9 KB
before the first run of 2026-12-03, 244,064 B written 11:38:35, 2,012 B written 12:45:31 —
every one of them inside a run's window). A save is an I/O spike and a change of the game's
state, so the world either side of it is not the same world. **Four to six 4 s phases — one
to two pairs, 16 to 24 s of measurement — is the window.** The way in still has to be
crossed (below), and the phases right after the anchor are usually void because the walk is
still moving fast; `VICTORY_AB_PAIRS` starts counting only the pairs that pass, so the run
reaches its window once the scene holds still and stops there.

**No save may be written inside a pair.** `scripts\measure-pairs.ps1` reads the watch file
the run leaves beside its log (`<tag>.saves`, one line a write: time, bytes, file) and voids
every pair whose span contains one, with the time and the size in the report. This is a
harder gate than the draws one: the draws can look the same across a checkpoint restore.

**A run ends itself** once it holds `n` pairs of the kind part 4 keeps (`VICTORY_AB_PAIRS`),
and prints

```
A/B enough: 2 pairs taken at 141.8 s of the run (the last one ON - OFF -2.13 ms);
  the run stops here, at VICTORY_AB_PAIRS=2
```

The harness keeps a ceiling beside it for the scene that never holds still at all.

**How long the way in takes** is measured on every run (`A/B anchor ... reached at 67.35 s of
the run`): six runs of one binary on 2026-12-03 reached the world at **61.2, 67.4, 67.8,
187.9, 191.8 and 195.9 s**. The fast ones came after the checkpoint at 11:38 was on disk, so
the title's own Continue path is probably what is doing it; the menu was never driven by
hand here, and the numbers are what they are.

### 4. Adjacent pairs (`scripts\measure-pairs.ps1`)

Each OFF phase with the ON phase right after it is one pair; the pair's number is the
difference of their phase medians. The script prints every pair, the median and mean of the
differences, how many pairs were slower and how many faster, a seeded 95 % bootstrap interval
for the median, and whether that interval holds 0.

**A pair is void, and is excluded and counted, when**

- either phase drew fewer than 1,000 draws a frame (not the world), or
- either phase has fewer than 8 frames, or
- **a save was written inside the pair** (part 3's watcher), or
- **the two phases drew more than 5 % different draws a frame** — the scene moved, and the
  frame time of a phase is a property of its scene before it is a property of a switch.

The draws gate is the protocol's, not a preference: at `t81`, the run whose two arms drew
15.9 % different draws was the run whose pairing said the opposite of the others.

### 5. The scene fingerprint (`VICTORY_AB_FINGERPRINT`)

Every 60 s (the default; `0` turns it off) a run prints what scene it has been in:

```
scene fingerprint at 187 s: 2832 frames seen, 267 of them the world (1000 draws or more);
  the first world frame drew 8471; the world's first 30 s: draws median 2505, p90 5825 over 267 frames
```

**Two** numbers are compared with the reference run: the draws of the first world frame, and
the median of the draws over **the world's first 30 seconds**. **More than 5 % away in either
and the run is not comparable** — it saw a different scene and its pairs are not to be pooled
with the reference's. The line still prints the p90, and the gate does not use it: the opening
spike of the world sits on the 90th percentile, so the p90 moved 3,996 to 6,020 between two
runs of one binary while the median of the same window moved 2,164 to 2,530 (`t89`).

Thirty **seconds**, not a number of frames: the walk is driven by a clock, so a window of 120
frames covered 12 s of walk in one run and 13.2 s in the next and the two runs' medians came
out 7.7 % apart, while the same two runs over a window of 30 s agreed to 1.4 % (median).

Not a hash of the frame's pixels, and this is the gate's blind spot: **two runs that drew the
same number of draws can still have shown different pictures** — a switch can change what is
drawn without changing how much, and a different camera moment a frame later looks different
while drawing the same. The draws fingerprint catches the scene moving under the measurement
(which is what has ruined runs here); it does not catch a switch that changes the picture.
The pixel comparison is not available instead: the walk is a clock, so two runs reach the same
frame number at a different moment of the walk and the same moment at a different frame number
(`t81` measured the same world-relative frames of two arms 0.4 to 45 apart in mean pixel
value). Until a run can be captured at a scene-relative moment that both runs share, a
correctness claim needs a screenshot looked at by a person, not this gate.

### 6. The same gates, on the stage's own counters

A frame median answers "was the frame slower", and on this title that is a ±2 ms instrument
(part 4's intervals were 3.8 to 4.0 ms wide). A stage's own counters answer "was *this* stage
slower", and they are what a change to that stage has to be judged by. The four gates apply to
them unchanged: the layer prints its counters as `key=value` lines with a timestamp
(`victory_gpu::host::copies_work` and `refresh_work`), each sample is put in the phase its
timestamp falls in, the median of each counter over a phase is taken, and those medians are
paired OFF → ON exactly like frame times — same draws gate, same saves gate, same bootstrap.

`scripts\measure-pairs.ps1 -Counters <names>` does it; the default list is
`copies_total_us_frame`, `copies_taken_us_frame`, `copies_the_list_us_frame`,
`copies_compare_us_frame`, `copies_what_changed_us_frame`, `refresh_front_steps_us_frame`,
`refresh_front_nothing_us_frame`, `refresh_front_copy_us_frame` — microseconds a frame each.
Any `key=value` name in those two lines can be asked for.

**What it resolves.** Twelve pairs of one run, over the copies stage: `copies_taken` ±90 µs a
frame, `copies_the_list` ±145, `copies_what_changed` ±247, `refresh_front_copy` ±334,
`copies_total` ±400. The copies stage is 5.2 ms a frame in the same run, so **the instrument
sees about 8 % of the stage and 5 % of the 7.6 ms that is the target** — where the frame
median sees 2 % of a frame and more than a quarter of the target.

**That it reports a known effect.** `VICTORY2_LANE=1` moves the copy off the submitting
thread and back as a wait in the list, priced at +2.8 to +3.1 ms a frame in `t67`. Paired
under the same gates (`VICTORY_AB=4,VICTORY2_LANE`): `copies_taken_us_frame` **−2,992 µs a
frame (−96 %)**, `copies_the_list_us_frame` **+3,150 µs (+366 %)** — the wait inside the
list, three pairs of three — and `copies_total` +265 µs. The sign and the size `t67`
measured, from the counters and not from the frame clock.

## Getting to the world quickly

The anchor is an event, but how long it takes to happen decides what a run costs. This title's
way in is 42 to 204 s depending on how the run goes, and the difference is measurable: the
runs that took 188 to 204 s ran their pre-world phase at **6.3 to 9.5 frames a second**, the
ones that took 42 to 68 s at **20 to 28**. The same number of frames (1,070 to 1,860)
passed either way; only their price differed.

**The keys are not what decides it.** One binary with
`VICTORY_KEYS=22:Enter,34:Enter,46:Enter,62:Enter,82:Enter` was slow at 12:18 and fast at
12:44 with the same schedule, and a run that pressed nothing before 200 s still reached the
world in 43 s. What the dense schedule buys is that a run is not slow *because* a menu
appeared while nobody pressed anything: `Enter` every four seconds from 8 s to 48 s covers
every arrival the title has shown.

```powershell
# the way in: Enter every 4 s while the title loads its menus, nothing after 48 s
$env:VICTORY_KEYS = '8:Enter,12:Enter,16:Enter,20:Enter,24:Enter,28:Enter,32:Enter,36:Enter,40:Enter,44:Enter,48:Enter'
```

Five runs with it reached the world at **43.45, 42.81, 56.71, 46.99 and 42.82 s** — five of
five inside 70 s, where the sparse schedule gave six of nine. The whole launch is the hundred
lines of `E:\vt\t88\one.ps1`: the `t72` settings, the three `VICTORY_AB*` variables,
`VICTORY_LOG`, the game directory, and `taskkill /F /IM victory.exe /T` at the end. No menu key
beyond `Enter` was found to do anything: `Continue` was never identified by name, and no run
needed it — the title reaches the same first world frame either way (the anchor's first frame
drew 8.2 to 8.5 thousand draws in every run, slow and fast alike).

## The commands

```powershell
# one run: both arms of VICTORY_READY_ONCE, held back until the world begins, stopped
# once it has 12 pairs the protocol keeps (the harness kills at 360 s at the latest)
$env:VICTORY_AB = '4,VICTORY_READY_ONCE'
$env:VICTORY_AB_GATE = '4'
$env:VICTORY_AB_PAIRS = '12'
$env:VICTORY_AB_FINGERPRINT = '60'
$env:VICTORY_LOG = 'warn,victory_gpu::ab=info,victory_gpu::host=info'

# then, on the logs (two runs of the same binary, same scene)
scripts\measure-pairs.ps1 -Log E:\vt\t88\pairs-1.err, E:\vt\t88\pairs-2.err
# with a reference fingerprint written by an earlier run:
scripts\measure-pairs.ps1 -Log ... -Ref E:\vt\t88\ref.json
# the tool's own test: a known effect must come back, a shifted pair must be thrown out
scripts\measure-pairs.ps1 -SelfTest
```

`VICTORY_LOG` matters: `info` writes 35 to 50 MB a run, and the protocol needs only
`victory_gpu::ab`. The two deciding runs keep `victory_gpu::host` too, for the frame line
that shows fps, ms a frame and draws; a pilot does not.

## Reading the result

- **Direction**: the sign of the median difference. One run's pairs decide one run; the
  protocol's claim is that a second run of the same binary gives the same sign.
- **Resolution**: the 95 % interval. If it holds 0 the run does not separate the arms, and
  "not resolvable at this run's length" is the honest answer — the interval is how wide that
  is in ms. Do not quote a median whose interval holds 0 as a saving. **What this title
  gives**: 12 pairs at 4 s phases gave intervals **3.8 to 4.0 ms wide** when the pairs came
  from a stretch where the walk held still (`t88`, `span-1`, `span-2`, 107 ms a frame), and
  **37.9 ms wide** when the same count was taken across the whole walk (`pairs-1`). With two
  pairs in a short window the interval is wider, not narrower: about 10 ms. A difference
  below 4 ms a frame cannot be claimed from a pair of 12-pair runs; below 10 ms from two short
  windows. `docs/victory2/state.md` has the runs.
- **How many pairs are needed**: about 8 kept pairs to see a 2 ms difference at 4 s phases,
  which is 64 s of gameplay. Fewer pairs means a bigger difference must be there to be seen.
- **What a void pair may not do**: be dropped silently. The count and the reason go in the
  report (`VOID 5 -> 6: draws differ by -8.0 %, over the 5 % gate`).

## What voids a whole run

- No `A/B anchor` line: the world was never reached.
- The fingerprint more than 5 % from the reference's.
- Fewer than 8 kept pairs after the gate (the run is not an answer, it is a pilot).
- A device loss, an exception or a panic in the log: `measure-pairs.ps1` does not look for
  these; grep the log for `device removed`, `0x887A`, `panicked`.
- More than one `victory.exe` alive when it started: the machine is exclusive.

## Traps this page exists to stop

- **µs a frame is not ms a frame.** `copies_*_us_frame` and friends are microseconds a frame;
  they were named `_ms_frame` until `t67` and read as 1,000 times too big.
- **The frame line's draws is an average over a second**, the phase line's is the average over
  the phase. Pair on the phase line, not one frame against one frame.
- **A phase's median is not the switch's cost** when the phases saw different scenes. That is
  what parts 3 and 4 are for.
- **The first second of a phase is left out of its samples** (the switch's change is not
  instant); a 4 s phase therefore measures about 3 s of frames.
- **Time numbers are printed, never asserted.** No test in this tree asserts a wall clock.

## The coarse screen: is a switch worth a measurement at all?

The gates above are the right instrument for a candidate that is already believed in, and the
wrong one for choosing among ten. A deciding run is 3 to 5 minutes and resolves +/- 2 ms a
frame, which is about 2 % of a heavy frame; ten candidates is most of a day, and the effects
this fork is chasing are 0.3 to 11 % of a frame, inside that instrument's noise. So there are
two tiers, and only one of them is allowed to guess:

- **The screen** (`scripts\screen.ps1`): one run, one candidate, 180 s, no instrumentation,
  fps and microseconds a draw and nothing else. It answers *"is this worth the four gates"*.
- **The four gates** (the rest of this page): the winner of a screen, measured the way a claim
  is measured.

The screen does not check the picture, does not pair phases, and does not conclude anything.
A screen result is a note that says "spend the next hour here", and the note is allowed to be
wrong: every switch it screens is off by default and reversible, so a false "worth trying"
costs an hour, while a missed gain costs a day.

### What one run is

```powershell
# a baseline first, then the candidate, then the grade (one candidate a run)
scripts\screen.ps1 -Run -Tag base-1
scripts\screen.ps1 -Run -Tag skip-1 -Set @{VICTORY_SKIP_PIPELINES='5cf00dc39042edaf'} -Baseline base-1
# grade two records made earlier, or read runs that already exist as logs
scripts\screen.ps1 -Compare -Baseline base-1 -Tag skip-1
scripts\screen.ps1 -Read -Log E:\vt\t84\pipes-2.err, E:\vt\t84\pipes-skip.err -Tag pipes-2, pipes-skip
```

180 seconds, the keys of the way in (`VICTORY_KEYS`, under "Getting to the world quickly"),
`VICTORY_LOG=warn` with only
`victory_gpu::host=info` for the frame line, and **no instrumentation**: `VICTORY_GPU_PIPES`,
`VICTORY_DESC_WORK`, `VICTORY_LATE_WAIT` and the `VICTORY_AB*` phases all cost more than most
switches save (the pipeline timestamps alone are +38 % of a frame on this scene, below), so a
screen that left one on would be measuring it. The one exception is a candidate that *is* an
instrument: `-Set @{VICTORY_GPU_PIPES='1'}` is allowed, and the tool says so in its output.

The command checks that the machine is exclusive before the run, waits for another member's
run to end (up to `-WaitFor` seconds), kills the title at the end, waits for `victory.exe` to
be gone, and writes `start=`, the binary's `sha256`, every `VICTORY_*` setting, `pid=` and
`end=... left=0` into `<tag>.out.meta` beside the log.

**A run is void** when it reached the world zero times (no frame line drew `-WorldDraws`, 1000,
or more) or fewer than `-MinSamples` (5) times: the way in takes 42 to 204 s, so a 180 s run
can be all menu. A void run is reported as void, not as a number.

### The three numbers, and the band

| number | what it is |
|---|---|
| `fps` | median of the run's world frame lines |
| `us/draw frame` | median over the world frame lines of `ms a frame / draws a frame` |
| `us/draw prep` | the same with the line's **preparing** milliseconds (the submit thread's copies, textures and everything before the wait) |
| `us/draw copies` | printed for information only: the line's copies milliseconds a draw |

The medians are taken over per-line ratios, so they are not the ratio of the medians; say
which one is quoted. `us/draw copies` is the stage this fork is paying for and is printed to
watch it move, not to grade on.

**The draws band goes with every number.** A frame carries a fixed cost and the draws divide
it, so `us/draw` is a property of the band before it is a property of a switch. This is not
theory: two baseline runs of *one* binary with *nothing* changed, 180 s each, half an hour
apart, came out **49.08 and 25.59 us/draw (-47.9 %)** because one drew 3,692 draws a frame
and the other 4,561. Bands are `menu` (< 1000), `1k-2k`, `2k-3k`, `3k-4k`, `4k-6k`, `6k-9k`,
`9k+`, and the record keeps the run's draws median, its range and its band.

Within one band, two runs of one binary are much steadier: four runs of one binary in `t81`
spanned 29.3 to 32.9 us/draw a frame, about **+/- 5 %** either side of the median.

**So the rule for using the screen is the band, not the threshold: two baselines for every
band, and a candidate is read only against a baseline in its own band.** A band with one
baseline has nothing to compare against; a candidate that lands in a band nobody has a
baseline for is a run to repeat later, not a result. The 48 % above is larger than every
effect the screen is meant to find, so a cross-band delta is not a weak measurement, it is a
measurement of something else.

The screen's policy on a mismatch is the team's, not the protocol's: a comparison across two
bands, or across two executables, is **warned about and still graded** (a false "worth
trying" is cheap), and `-Strict` turns that warning into a refusal. The binary's `sha256` is
checked for the same reason as the band: the diag build is rebuilt by whoever is working in
the tree, and it changed under this screen's own batch (`D789C390...` to `482696E3...` between
the third and the fourth run). A delta across two binaries has the layer's changes in it as
well as the switch's.

### The rule

| \|delta us/draw\| | verdict | what it means |
|---|---|---|
| >= 5 % | **send-to-precise** | worth the four gates; the run is written to the provisional list |
| < 5 % | **drop** | not worth the time |

**Five per cent, not twenty.** The first version of this section drew the line at 20 %, and on
this title that sends nothing that exists: every effect the project has priced is 0.3 to 11 %
of a frame (the four calibrated ones are in the table below). Twenty was a guess; 5 % is the
measured scale of the things being screened. A delta of 5 to 20 % is labelled **moderate** in
the report, and the label means exactly what it says: the four gates still have to judge it,
and the screen's number is not the answer.

The larger of the two `us/draw` deltas decides, because a switch can be cheap on one side of
the frame and dear on the other (`VICTORY2_LANE` moves microseconds from the submit thread's
preparing into the list's wait, and the two metrics disagree in sign). fps is printed and is
not graded: on this title it moves with `us/draw frame` and the draws folded in, and it is
noisier. `-SendCut` (5 %) is the line that decides; `-KeepCut` (20 %) only labels a delta as
**big** rather than **moderate**.

**A switch that makes the frame worse is graded the same way as one that makes it better**:
the size of the delta is what sends it to the gates, and its sign says which direction the
price is in.

### A screen win is not a result

A line in the provisional list (`E:\vt\screen\wins.tsv` by default: when, tag, switches,
metric, delta %, draws band, seconds, sha256, `UNCONFIRMED`) means *worth the time*, never
*true*. The path from there, and it is the only path:

1. **screen** a candidate (minutes);
2. it lands on the provisional list, marked `UNCONFIRMED`;
3. when the direction of the work has converged, the survivors go through the four gates of
   this page — scene fingerprint, saves gate, a resolution;
4. only then may a switch be turned on by default, and only with a picture checked by a
   person (part 5's blind spot).

Nothing on the list may be quoted as a saving. The list exists so that a screen's arithmetic
stays visible later, not so that it becomes a claim.

### The four known effects, predicted and measured

The screen is only worth using if it grades effects whose size is already known the way the
book says. Four such switches exist. Predicted is what the project's earlier runs priced;
measured is what the screen reads out of a run (`E:\vt\screen\<tag>.json`, 180 s, one run a
side, 2026-12-03).

| # | candidate | predicted | measured (same band and binary) | screen verdict |
|---|---|---|---|---|
| 1 | `VICTORY_SKIP_PIPELINES=5cf00dc39042edaf` | card -8 % (`t84`: 84.5 to 77.7 ms) | **-5.3 %** us/draw frame, -2.4 % preparing (`t84` same-binary pair, 270 s, both `3k-4k`) | **needs-precise** |
| 2 | `VICTORY_GPU_PIPES=1` | +11 % (the instrument's own cost, `t86`) | **+38.5 %** frame, +25.4 % preparing (screen `base-3` to `pipes-1`, both `4k-6k`, one binary) | **send-to-precise** |
| 3 | `VICTORY_REFRESH_KERNEL=1` | -2.4 ms (-2 %) | **+366 %** frame, **+890 %** preparing, 1.2 fps (clean commit `7a04d2c`, binary `81F9CFFB`, both `4k-6k`: 44.22 to 206.09 us/draw). The dirty tree read +431 %/+1124 %: same story | **send-to-precise** |
| 4 | `VICTORY2_S1_UPLOAD=1` | -0.3 ms | **+3.1 %** frame, +3.2 % preparing (`t81`: four runs a side, one binary, both `3k-4k`, pooled by hand from the four records `-Read` writes) | **drop** |

The screen's own runs, for the record:

| tag | switch | world lines | draws median | band | fps | us/draw frame | us/draw prep | sha256 |
|---|---|---|---|---|---|---|---|---|
| `base-1` | - | 23 | 3462 | 3k-4k | 7.8 | 45.25 | 16.936 | D789C390 |
| `skip-1` | SKIP_PIPELINES | 22 | 4798 | 4k-6k | 8.7 | 31.11 | 16.514 | D789C390 |
| `refresh-1` | REFRESH_KERNEL | 20 | 3645 | 3k-4k | 1.2 | 240.45 | 207.274 | D789C390 |
| `s1-1` | S1_UPLOAD | 25 | 4770 | 4k-6k | 6.2 | 35.08 | 16.729 | D789C390 |
| `base-2` | - | 25 | 3692 | 3k-4k | 7.8 | 49.08 | 16.210 | 482696E3 |
| `base-3` | - | 27 | 4561 | 4k-6k | 9.4 | 25.59 | 12.817 | 482696E3 |
| `pipes-1` | GPU_PIPES | 23 | 4516 | 4k-6k | 7.0 | 35.43 | 16.073 | 482696E3 |

`clean-base-1` and `clean-refresh-1` (not in the table above; `E:t\screen-clean`) are the
same two runs on the clean commit, one band and one binary: 44.22 and 206.09 us/draw a frame.

Rows 1 and 4 are the archive's same-binary pairs, because the screen's own runs for those two
landed in a different band from their baseline (`skip-1` and `s1-1` drew 4,798 and 4,770 a
frame against `base-1`'s 3,462), and the cross-band delta there is -31 % and -22 % for two
switches whose measured effects are 5 % and 3 %: the band does that, not the switch.

The archive rows are not read by eye: `scripts\screen.ps1 -Read -Log <a.err>, <b.err>` writes
the same records the screen writes, and `-Compare` grades them. Run on `t84`'s own pair it
gives `pipes-2` 62.95 us/draw at 3,436 draws and `pipes-skip` 59.63 at 3,368 -- -5.28 %, the
number in row 1 -- from two runs of one binary in one band.

### What the calibration says

**Two of the four come out the way the project expected, two do not, and both misses are the
rule's arithmetic or the tree, not a fault in the tool.**

- **The floor is 5 %, and it took a measurement to set it.** The four known effects are
  0.3 % to 11 % of a frame, so a screen whose "worth the gates" line was 20 % could not
  certify an 8 % lever: `VICTORY_SKIP_PIPELINES` measured -5.3 % and graded `needs-precise`,
  where the request that asked for this screen expected `send-to-precise`. The 20 % was a
  guess about the noise, and the noise turned out to be elsewhere (the band, below): within a
  band the same binary moves about +/- 5 %, so 5 % is the smallest line that is worth drawing.
  At `-SendCut 5` all four known effects come out exactly as that request's table says
  (5.3 % sends, 38 % sends, 2.2 % drops, 3 % drops), and `-SelfTest` pins that.
- **`VICTORY_REFRESH_KERNEL=1` is not a -2 % switch: it is a four-times regression, and it is
  not the dirty tree's fault.** The first pair was read on a working tree that carried other
  members' uncommitted refresh work, so it was repeated the way it has to be repeated: `HEAD`
  exported with `git archive` to `E:t	90-clean`, built into its own target directory
  (`E:t-cfd-t90`, binary `81F9CFFB`), one run off and one on. Off: 44.22 us/draw a frame
  and 19.02 of preparing at 7.7 fps. On: 206.09 and 188.40 at 1.2 fps, **+366 % and +890 %**,
  in the same band and the same binary. So the kernel's answer is not merely unprofitable in
  this tree, it costs about four frames' worth of time, and the -2.4 ms price belongs to a
  different shape of the switch. **Do not turn it on; the next step is a profile of the
  kernel query, not the four gates.**
- **The instrument is not free.** `VICTORY_GPU_PIPES=1` read +38.5 % of a frame here, against
  the +11 % an earlier paired run priced (`t86`: 89.15 against 79.75 ms of card time). Either
  the timestamps cost more on this scene, or the two runs saw different moments of the walk;
  they are one band and one binary, so the honest reading is "at least +11 %, up to +38 %,
  needs a repeat". Either way: instrumentation stays off in timed runs.
- **A drop is a drop.** `VICTORY2_S1_UPLOAD=1` was priced at -0.3 ms before and reads +3 % now;
  both are under the floor, and the switch stays off (`t81` had already rejected it).

### First round: five candidates to screen

The four known effects double as the screen's calibration; the fifth is the lever this fork is
actually chasing. The expected magnitudes are the earlier runs' prices, not hopes.

| # | switch | expected magnitude | if it screens as a win |
|---|---|---|---|
| 1 | `VICTORY_SKIP_PIPELINES=5cf00dc39042edaf` | card -8 %, frame -5 to -6 % | the top compute is 9.4 ms a frame (10 %), and the three 57,600-group computes are 12.8 ms together (15 %): merge them into one dispatch (`t86`), then screen again |
| 2 | `VICTORY_GPU_PIPES=1` | +11 % of a frame (measured +38 % once) | nothing to adopt: it is the instrument's price list, and its answer is that instrumentation stays off in timed runs |
| 3 | `VICTORY_REFRESH_KERNEL=1` | -2.4 ms by the book, **+366 % on a clean commit** (settled) | not a lever: profile the kernel query before anything else; the four gates would only confirm a cost nobody wants |
| 4 | `VICTORY2_S1_UPLOAD=1` | -0.3 ms | nothing: already rejected (`t81`); keep it as the screen's "must drop" control |
| 5 | `VICTORY2_LANE=1` | copies off the submit thread: -4 to -11 % of preparing | the copies accounting is then not the submit thread's cost at all, and the next block is `lists' steps` (16.7 ms). Screen `VICTORY_HEAP_SYNC_SEND=1` (6 to 11 ms of waiting) next, after the fence bug of `t18` is fixed |

### Traps this section exists to stop

- **A screen number is not a saving.** It is a decision to spend an hour. Never quote one in a
  design note without `UNCONFIRMED` and its band.
- **`us/draw` across bands is a picture of the band.** Two baselines of one binary, nothing
  changed, read -47.9 % between bands. Compare inside a band or not at all (the tool warns;
  `-Strict` refuses).
- **Runs of two binaries are two layers.** Check the `sha256` in the record; the diag build is
  rebuilt by whoever is in the tree, and it changed inside one batch.
- **`preparing` is the submit thread, not the frame.** A 128 ms frame can hold 65 ms of
  preparing and 20 ms on the card; the copies stage's 23.5 ms in `base-1` is 18 % of the frame
  and is where this fork's target sits.
- **A 180 s run can be all menu.** 42 to 204 s is the way in; a void run says so.
- **An instrument's cost is a candidate, not a setting.** Screen it once with `-Set`, and never
  leave it on in another candidate's run.
