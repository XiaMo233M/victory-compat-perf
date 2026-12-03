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

## The five parts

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

Three numbers are compared with the reference run: the draws of the first world frame, and
the median and the p90 of the draws over **the world's first 30 seconds**. **More than 5 %
away in any of them and the run is not comparable** — it saw a different scene and its pairs
are not to be pooled with the reference's.

Thirty **seconds**, not a number of frames: the walk is driven by a clock, so a window of 120
frames covered 12 s of walk in one run and 13.2 s in the next and the two runs' medians came
out 7.7 % apart, while the same two runs over a window of 30 s agreed to 1.4 % (median) and
3.0 % (p90). What is comparable between runs is the same span of the walk.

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
