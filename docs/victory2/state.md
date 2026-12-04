# victory2: where it stands

A second compatibility layer, written against the first one's measured costs rather than
around them. This page is the state of it: what is built, what is proven on the machine,
what is deliberately not started, and what the next step is. It is meant to be read first
by whoever continues.

## How a switch is measured

Every number below that compares the two sides of a switch comes from one run with both
sides in the same scene: the phases are held back until the frame the world begins
(`VICTORY_AB_GATE`), they alternate every four seconds, each ON phase is read against the
OFF phase right before it, a pair whose two sides drew more than 5 % different draws is
void, **a pair with a save written inside it is void** (the title writes checkpoints while
it runs), and the run prints a scene fingerprint — the world's first 30 s of draws — that
has to be within 5 % of the reference's before its numbers are used at all. The protocol is
`docs/victory2/measure-protocol.md`; the tool that reads a run's log is
`scripts/measure-pairs.ps1` (`-SelfTest` checks the tool itself against a known effect, a
shifted pair, a save inside a pair, and an effect of nothing).

## What is built, and tested

Seven crates of rules and machinery, and two that touch the device. **67 tests in a
`cargo test --workspace` run, 70 with `victory2-lane`'s `device` feature on**, all green,
`cargo test --workspace` exit 0.

| crate | what it decides | tests |
|---|---|---|
| `victory2-oracle` | records what the title asks of the layer; compares two recordings call by call | 6 |
| `victory2-mem` | where a resource lives: video memory first; mapped only for a resource rewritten every frame and read once front to back whose copy cannot ride the frame's own submission, and then only below 64 KiB | 11 |
| `victory2-desc` | identity slots, and only the entries that changed, with a threshold for a whole copy | 6 |
| `victory2-measure` | a frame's distribution (p25/median/p75/p95) and two configurations inside one run | 10 |
| `victory2-lane` | the title hands a frame over and has control back; any wait is reported — and, since S2, measured on a real copy queue and on two threads driving S1's prelude, with the wait's two shapes and its segments; since S2 v0.3 the same window for the bytes an upload must move through the CPU (`carry`), measured in the game and kept off | 14 `+ 3 device (feature)` |
| `victory2-rt` | ray tracing in three states, the third so the price is known before it is paid | 6 |
| `victory2-dev` | a device, a mapped round trip, the copy engine's bandwidth, a compiling shader, a compute dispatch read back, and the card's read of video memory against a mapping | 11 |
| `victory2-s1` | one resource in video memory, written by the title through a page upload: the page list, the 3/4 rule, and the four timers of that upload | 10 |

## What is proven on this machine

- **A device** at feature level 12.0 is created (0.35 s).
- **The title's bytes go to the card and come back**: a mapped upload buffer, a copy on the
  card, a fence, the bytes read back, equal to what was written. This is the machinery
  decision A rests on, without a shader.
- **The copy engine's bandwidth**: 12.7 GB/s at 4 MB, 16.2 at 64 MB, 18.7 at 256 MB, timed
  on the card. The 4 MB figure agrees with the first layer's own measurement of what it
  moves a frame (12.8 GB/s over 326 MB), from an independent path — which says both are
  right.
- **The card reads video memory 57 to 104 times faster than a mapped upload buffer** (S1):
  the same kernel over the same bytes, only the heap changed, five independent processes —
  1,447.9 GB/s against 23.9 at 1 MiB, 713.5 against 12.5 at 256 MiB. A copy from the upload
  heap into video memory runs at 34 to 40 GB/s on its own engine, so for a resource the title
  rewrites every frame a copy is cheaper in card time than a mapped read at every size
  measured (1 MiB: 30.8 µs against 43.9 µs). `docs/victory2/bandwidth.md`.
- **And the CPU half of that trade is measured, in wall clock on the submit thread** (S1, five
  processes, 40 reps a step): the write costs the same in both routes, and the whole difference
  is what happens after it. One `CopyBufferRegion` inside a list the frame already submits is
  **0.80 µs at 64 KiB, 1.00 at 1 MiB, 1.60 at 4 MiB**; a list and submission of the copy's own
  is 10.0 / 16.2 / 20.5 µs. Against the card time the copy wins back — 12.4 µs at 1 MiB, 130.7
  at 4 MiB — the command is never the bigger half, which is why `MAPPED_UP_TO` is 0. A fence
  waited for is 43.4 to 148.4 µs, 38 to 42 µs of it the engine's round trip and not the bytes,
  so it is named apart from the bookkeeping. `crates/victory2-dev`, `docs/victory2/bandwidth.md`.
- **A compute shader compiles** (`cs_5_1`), and its reads are shaped to be a bandwidth kernel:
  64 threads, each reading 4096 words, writing its own slot.
- **S1 v0: the page the title writes reaches video memory in one copy** (`victory2-s1`,
  design §6). One 4 MiB resource created once in video memory; frame 0 uploads all of it
  (creation is one path, not a special case); frame 1 writes one 4 KiB page with the upload
  switch on and records **exactly one** `CopyBufferRegion` of exactly that page; frame 2
  writes nothing and records **zero**; after every frame the card's whole 4 MiB is compared
  **byte for byte** with the title's and is equal. The test is falsified on purpose: the same
  page with the run dropped makes the comparison fail at exactly that page and nowhere else,
  and the kept run turns it green again. Four timers are printed by the test, from real
  submissions — one page a frame costs 0.1–0.2 µs of page walk, 0.1 µs of memcpy, 6.7–9.8 µs
  of recording, and 137–171 µs of submit-and-wait, which is card time on the CPU and belongs
  to the lane, not to the accounting (`docs/victory2/bench-shapes.md`). What it does **not**
  prove: the page list is declared by the test, not by the kernel's write watch.
- **S2 v0: the lane's promise holds on a real card** (`victory2-lane`, `--features device`).
  A D3D12 copy queue, one command list per in-flight slot and one fence behind the `Backend`
  trait; `tests/device.rs` hands a 64 MiB frame over and reads the clock twice — `submit`
  returned in **14 to 46 µs** (three runs), the fence behind that same frame was reached
  **3,612 to 3,845 µs later**, and at the moment `submit` returned the card had *not* reached
  the value the frame had just signalled. At 128 MiB: 38 to 42 µs against 6,836 to 7,498 µs.
  With the lane at capacity 2, the third submission blocked **2,609 to 4,057 µs for one
  frame** — the oldest, `[101]` in the backend's own record, one wait in the lane's count —
  the other frame was still in flight, and the pair then drained in 3,037 to 4,872 µs more, so
  the wait plus the drain is the card time of *both*. Numbers and the traps behind them:
  `docs/victory2/bench-shapes.md`. **Not on `victory.exe`'s path**: the crate has no
  dependents and the device is behind a non-default feature.
- **S2 v0.1: the lane drives S1's real prelude, from two threads** (`victory2-lane`,
  `--features device`, `tests/end_to_end.rs`). The title's thread hands 24 frames of 16 MiB over
  while *our* thread records each one as S1's page upload — barrier, 4,096 `CopyBufferRegion`s,
  barrier, execute, signal — into a resident in video memory. A hand-over with room in the
  window costs **0.2 to 0.3 µs**, which is 1/7,000 to 1/11,000 of one card frame (2.1 to 2.3 ms)
  and 1/8,600 to 1/15,300 of what recording that frame on the title's own thread costs (2.6 to
  3.1 ms). A hand-over with the window full costs one card frame, which is the design's own
  trade and what `waited()` reports. Asserted, not timed: exactly `capacity` frames go over
  without a wait; the lane's wait count and total equal the sum of its `Took::Waited`; both
  halves see the same window; completions come back in order; 384 MiB of copies were recorded;
  four pages read back are the title's bytes. **One number is not explained**: about 1 ms of
  each full-window hand-over is the title's thread not running (every segment of the hand-over's
  own code measures 0 µs, 28 cores were free, and a sleeping service thread changes nothing).
  `docs/victory2/bench-shapes.md`, "S2 v0.1".
- **S2 v0.3: the upload's bytes leave the submitting thread, and the first layer's own path
  has the seam** (`victory2-lane::carry`, `VICTORY2_LANE=1`, **off by default, and it stays
  off**). The one thing a frame must move through the CPU as well as through the card is the
  upload's memcpy. `carry::Carrier` is S2's window with *ranges* for a frame — raw addresses
  and a length, so no device object crosses a thread — and `crates/victory-gpu/src/host/send.rs`
  hands the submission's ranges over as soon as it has laid them out. **Off is the code that
  was there**: `shadow::copy_all` on the submitting thread, the upload list executed where it
  always was.
  What the in-game A/B says (`docs/victory2/state.md` §"S2 v0.3, measured in the game" below,
  one run, `VICTORY_AB=4,VICTORY2_LANE`, both sides interleaved in the same scene, matched
  work): **the copy does not disappear — it comes back as a wait.** Per submission, the stage
  goes 176.3 → 189.2 µs and per frame 5.29 → 5.68 ms, a loss of **+0.39 ms a frame**. Inside
  it, `taken` falls 91.7 → 9.1 µs (the memcpy left `take`) and `the_list` rises 56.5 → 150.8,
  of which **100.9 µs is the lane's `turn_in`** and the rest (49.9 against 56.5) is the
  recording, unchanged. The reason that wait has nowhere to hide: **the relay is on by
  default** (`VICTORY_RELAY=2`), and there the upload list must go to the queue right where it
  always did, so the switch's end-of-`card_before` deferral never runs in a game — the wait
  lands inside the recording's own block. And what the title waits for is the hand-over's
  round trip, not the bytes: the lane's own clock has the copy at about 24 µs a hand-over
  (which does not reconcile with 4.7 MB handed over, so that clock is not trusted) while the
  title waits ~101 µs a submission by two independent counters — a thread asleep on a condvar,
  woken under everything else the layer keeps on the fast cores. **The list's recording is
  deliberately not on the lane**: a command list is recorded by the thread that owns its
  allocator and must be executed on the frame's own queue just before the frame's lists, and
  by the time the dirty ranges are known the title has the compare to plan anyway. What could
  make it a win is the submission itself leaving the title's thread (S3) — and then the round
  trip must still be cheaper than the copy it saves, which at these numbers (≈480 µs a
  hand-over against 92 µs of memcpy a submission) it is not.

## S2 v0.3, measured in the game

One run, `target\diag\victory.exe` (sha256 `94f5dd87…`), 220 s, `VICTORY_AB=4,VICTORY2_LANE`
so that the two sides alternate every 4 s **in the same scene** — the walk the game is driven
by is a clock, so two runs see different scenes (the first phase-2 attempt had 3,290 and 3,691
draws a frame and could not be compared). `E:\vt\t67\b-ab4.err`, `b-ab4.out.meta`.
The 20 s alternation of the other run (`a-ab20.err`) drifted with the scene (draws 1,669 to
4,735 between neighbouring phases), which is why 4 s is the one quoted.

Gameplay windows only (dirty ranges > 20), 131 off and 135 on, medians; the work is the same
on both sides (1.05 against 1.07 MB a submission, 92 against 89 ranges, 6.11 against 5.90
passes, 30 submissions a frame on both):

| a submission | lane off | lane on |
|---|---|---|
| `copies_taken_us` | 91.67 | **9.12** |
| `copies_the_list_us` | 56.52 | **150.78** |
| └ `copies_wait_in_list_us` (the lane's `turn_in`) | 0.03 | **100.87** |
| └ the recording (list − wait) | 56.49 | 49.91 |
| `copies_compare_us` | 28.09 | 29.27 |
| the stage (taken + list + compare) | **176.27** | **189.18** |
| per frame (× 30 submissions) | **5.29 ms** | **5.68 ms** |

The minutes the reading depends on: **`copies_*_us_frame` are microseconds a frame, not
milliseconds.** `copies_work`'s `us_frame` is `nanoseconds / 1e3 / frames` — the same unit as
`us()` a submission — and the fields were named `_ms_frame` until t67, which read as a
thousand times the cost (`copies_taken_ms_frame = 2,630` is 2.63 ms a frame, and 42 MB at
≈16 GB/s is 2.6 ms, which is how the trap was found). `refresh_*_ms_frame` (the refresh line)
had the same name over the same arithmetic and was renamed too; the other `ms_frame` closures
(`/1e6`) were right.

- **The card reads the bytes the CPU wrote** (S3, the machinery decision A rests on). A
  256-word upload buffer, one descriptor table of two ranges (a raw SRV at `t0`, a raw UAV at
  `u0`), one group of 64 threads, each adding four words and storing into its own slot; the
  sums go to a readback buffer and are mapped. All 64 lanes are compared one by one, not a
  total. The test was falsified once on purpose: `+ 1` inside the kernel made it fail at
  lane 0 (`1165` against `1164`), so it compares the shader's arithmetic, not the CPU's bytes.

## The numbers that shaped the decisions

| | |
|---|---|
| the first layer's preparing | 40 to 60 ms a frame |
| of that, the host-copy refresh | 22 ms: 7.4 GB *checked*, 86 to 100 MB *changed* |
| of that, descriptor mirroring | 12 to 13 ms: about 200 entries a draw at 25 ns — a remembered back-computation, never measured (§"The first layer's descriptor work, split") |
| the same work, measured on a quiet machine | **6.66 µs a draw on each of 8 list threads = 17.16 ms a thread a frame**, 1.4× the remembered figure; the driver's copy is 0.5 % of it and `keep`, the per-slot lock, is 200 ns of the entry's 1,618 ns (§"t74") |
| the whole working set on the card | 24 GB (15.9 dedicated + 7.8 shared) |
| of which the title's own textures | about 11 GB |
| of which the layer's own allocations and heaps | about 4.4 GB |
| the card's own time, per pipeline | 33 to 54.6 ms |
| the card's copy bandwidth here | 12.7 to 18.7 GB/s |
| the card's read of video memory against a mapped upload buffer | 57 to 104 times |
| what a copy costs the CPU that a mapping does not | 0.80 to 1.60 µs when the copy rides the frame's list; 10.0 to 20.5 µs with a list and submission of its own |
| card time the same copy wins back | 12.4 µs at 1 MiB, 130.7 µs at 4 MiB |
| the lane's hand-over against the card's time behind it | 14 to 61 µs of `submit`, against 3.6 to 3.8 ms at 64 MiB and 6.8 to 7.5 ms at 128 MiB |
| the two-thread lane, a 16 MiB prelude a frame | hand-over **0.2 to 0.3 µs** with the window open, 2.1 to 2.7 ms with it full (one card frame: 1.1 to 1.3 ms of fence and 0.6 to 1.4 ms of our own `yield_now` retry — not the thread being off-CPU, see S2 v0.2); our thread records in 2.1 to 2.3 ms; recording it on the title's own thread instead is 2.6 to 3.1 ms |
| the upload's memcpy, a frame of the first layer | 42 MB in 24 submissions of 90 ranges: 121 µs a submission, **2.9 ms a frame** on the submitting thread (`copies_taken_us`, t5) |
| the title's own work beside it, a submission | the upload list's recording and its queue submit 56.5, the compare's plan and recording 28.1 (t67, lane off, medians) |
| the same stage with the lane on, a submission | 189.2 µs against 176.3: `taken` 91.7 → 9.1, `the_list` 56.5 → 150.8 with **100.9 µs of it the lane's wait** — a loss of **+0.39 ms a frame** (t67, one run, both sides in the same scene) |

The working set exceeding 16 GB is **duplication**, not assets that do not fit: the title's
11 GB alone would fit. That is why decision A is "video memory first", and why the thing to
build is not a smaller copy but a cheaper answer to *which bytes changed*.

## The first layer's descriptor work, split

The row above, "descriptor mirroring, 12 to 13 ms", has never been measured: it is a
remembered figure with a remembered explanation ("about 200 entries a draw, about 25 ns
each"). `14cdd6d` then measured what a descriptor copy costs — 2.5 ns an entry and 5.8 ns a
call into a shader-visible heap — and 2,800 draws of one `Simple(200)` came to 1.65 ms,
which leaves most of 12 to 13 ms unexplained. `docs/victory2/design.md` names the one
experiment that settles it: *time the first layer's table construction against its
`CopyDescriptors`*. This is that experiment.

`VICTORY_DESC_WORK=1` (**diagnostics builds only, off by default**) times `State::tables`,
the old layer's per-binding descriptor work, block by block
(`crates/victory-gpu/src/host/descwork.rs`). Off, no clock is read at all; on, one line every
8,192 calls carries every block's microseconds a call, its share, its microseconds a call's
entries, the counts, and the price of a copy measured in the same process.

One run: `E:\vt-cfd\diag\victory.exe` (sha256 `41442b31…`), 240 s, heavy scene,
`VICTORY_KEYS=22:Enter,34:Enter,46:Enter,62:Enter,82:Enter`, the settings of the t67 run
(`VICTORY_RELAY=2`, `VICTORY_CARD_STEPS=2`, `VICTORY_LOG=info`, …), log
`E:\vt\t72\c-240.err`. The heavy scene begins at 200 s: **3,122 draws a frame, 2.62 table
calls a draw, 250 to 340 ms a frame (4 fps)**. 113 windows of 8,192 calls each, medians,
from 200 s into the run to its end (log `01:41:48` to `01:42:29`, UTC). A window is one
frame at that rate, so a frame figure from it is one frame's; µs a call and µs a draw are
what to compare.

### Measured

| block | µs a call | share of the call | µs a draw |
|---|---|---|---|
| the snapshot decisions | 0.10 | 0.005 | 0.28 |
| the direct entries (a table the draw needs no copy of) | 4.68 | 0.236 | 12.45 |
| └ the title's slot mirrored (`HostHeap::mirror`) | 1.54 | 0.077 | 4.10 |
| └ the reads declared (`readable`) | 1.63 | 0.087 | 4.33 |
| └ the slot marked as read | 0.13 | 0.006 | 0.34 |
| └ (the rest of an entry) | 1.10 | 0.055 | 2.93 |
| a group's checks, the selected indices | 0.06 / 0.12 | 0.009 | 0.47 |
| the record key (the title's 32 bytes a descriptor, hashed) | 1.09 | 0.053 | 2.90 |
| a table this list built before | 0.90 | 0.044 | 2.39 |
| a table built afresh (dynamic slots, the map, the lists) | 0.40 | 0.020 | 1.07 |
| **the per-entry loop** | **11.40** | **0.566** | **30.32** |
| └ the record read and `make_listed` | 5.58 | 0.289 | 14.84 |
| &nbsp;&nbsp;&nbsp; └ **the driver's copy itself** | **0.36** | **0.018** | **0.96** |
| └ the reads declared (`readable`) | 1.99 | 0.097 | 5.29 |
| └ the descriptor made afresh (`Create*View`) | 0.69 | 0.038 | 1.84 |
| └ the title's slot mirrored (`mirror_after`) | 0.25 | 0.011 | 0.67 |
| └ (the rest of an entry) | 1.20 | 0.059 | 3.18 |
| the tail, and the call's own frames | 0.03 / 0.96 | 0.048 | 2.64 |
| **the whole call** | **20.41** | 1.000 | **54.26** |

Counts: 6.30 fresh-table entries a call (49,594 a frame), 11.34 direct entries a call
(92,900 a frame), 38,428 `CopyDescriptorsSimple(1)` a frame (78 % of the entries are listed,
the rest make a view), 11,102 `Create*View` a frame.

An entry of the per-entry loop, then, costs **1,811 ns** of which:

- **58 ns the driver's copy** (measured in place: the block reads 77.5 ns a call, less the
  40.6 ns of the clock pair that encloses it);
- 825 ns the record read, the list's own map, the slot written and the resource kept;
- 316 ns the reads the entry declares (`readable`);
- 110 ns a view made afresh; 40 ns the title's slot mirrored; 190 ns the epoch checks, the
  tabled marks and the list's note — and 272 ns the entries whose record is not the list's
  (their `record_at` found nothing) with the loop's own frames.

A direct entry costs **413 ns**: 136 ns mirroring the title's slot, 144 ns the reads it
declares, 11 ns marking it, 97 ns the rest.

**The copy, three ways.** In place, where the frame pays it, one `Simple(1)` is **37 ns**;
the same call into a heap no submission has bound is **19.8 ns**; `14cdd6d`'s idle-card
figure is 8.3 ns (2.5 an entry + 5.8 a call). So 38,428 copies a frame are **1.42 ms**
(place), 0.76 ms (fresh heap) or 0.32 ms (idle card): **0.9 %, 0.5 % or 0.2 % of the 167 ms
the item is** (summed over the recording threads, in a 250 to 340 ms frame). A CPU-only heap
takes the same copy at **0.14 ns** a call, which is `design.md`'s 0.4 ns an entry seen again:
the driver keeps it in CPU memory.

**The three buckets the question asked for** (µs a call, share): the table, its entries and
their views *made* — 3.96, 0.194; the driver's `CopyDescriptors` — 0.36, 0.018; the
bookkeeping around it (the listed table's own record, the slot written, the resource kept,
the tabled marks, the epoch checks) — 8.68, 0.425. Beside the three, 3.62 µs (0.177) is the
`readable` calls, which refresh what the views name and are the refresh stage's work seen
from the draw, and 3.79 µs (0.186) is the call's own frames and the entries no block names —
of which 1.43 µs a call is the probes themselves (`desc_probe_ns_pair` 40.6 ns, 35.2 pairs a
call): **the probes cost 11.7 ms of the 167 ms a frame, and every block above is inflated by
its share of that.**

### Inferred

- **The 12 to 13 ms was never a copy, and neither is today's figure.** The copy is 0.2 to
  0.9 % of what the draw spends on its descriptors, whichever price is used for it. Written
  as one entry against another, a descriptor copy is 58 ns beside 1,753 ns of our own work —
  **30 to 1**. Decision B's premise holds: what it removes is the per-draw rebuild, and the
  heap's dirtiness is the right bound, because the copy it does keep is not what costs.
- **The doc's "25 ns an entry" is not this code.** No block here is 25 ns an entry: the
  cheapest is the copy at 58 ns, and the entry as a whole is 1,811 ns. Either the November
  figure was a back-computation (12.5 ms ÷ 2,800 draws ÷ 200 entries) or it was measured on
  a path that no longer exists. The per-entry split above is what the entry costs now.
- **The in-place copy is 4 times the fresh-heap copy and 9 times the idle-card one.** The
  layer copies into a heap that is bound to a live submission, and this driver charges for
  touching it; `docs/victory2/bench-shapes.md` already recorded the same effect for a
  repeated write to a shader-visible range (12.5 ns a call at 8 repeats, 67 ns at 4,096).
  This is why `14cdd6d`'s 8.3 ns cannot be used as the in-game price of a copy, and it is
  the one place where the old number and today's can be reconciled without contradiction.
- **"Remove the rebuild" is not available inside the old layer, and the measurement says
  why.** The walk over n entries is the mechanism that makes the next draw's bindings
  trustworthy (`readable` declares what the views hold, and `make_listed`'s `once`/`ready`
  state decides whether the next reader may skip it). The two attempts the layer already
  made went the same way: `VICTORY_TABLE_MIRROR` skipped the entries and came out 13.3 %
  worse with an identical picture, and caching the construction across lists corrupted it.
  What is left after those is exactly the 825 + 316 ns an entry above, which is bookkeeping,
  not construction. A cheaper walk would need to know the entries the draw reads, which is
  the one thing the old layer cannot assume ("a shader may index past the entries its
  used-resource list names"). Decision B does not walk anything per draw: one heap, the
  title's own writes, and the write watch as the dirty source.
- **The direct path is not a second copy of the same work, and its share is 23 %.** It
  mirrors the title's slot for each used resource and declares the reads; that is the work
  `design.md`'s "only the entries that changed" replaces.

### t74: the same run on a quiet machine, the thread count, and the keep

Two of the three items above are now measured. The run: `E:\vt\t74\b-240.err`, diag binary
sha256 `44E16DE4…` (t72's build plus the `keep` hook), 240 s, `VICTORY_KEYS=22:Enter,34:Enter,
46:Enter,62:Enter,82:Enter`, the t72 settings (`VICTORY_DESC_WORK=1`, `VICTORY_RELAY=2`, …).
845 windows of 8,192 calls, heavy scene from 52 s to the log's end at 165 s: 2,909 to 3,048
draws a frame, **111.7 ms a frame (9 fps)** against t72's 250 to 340 ms (4 fps). **Load: 5.7
to 22 % of 28 logical processors, median about 10 %** (PDH `\Processor(_Total)` every 5 s,
with no `victory.exe` running, `E:\vt\t74\load-b.txt`) against the 37 % t72 recorded. The
load that is there is the agent runtime and this GUI's webview, which cannot be shut down from
inside the session; nothing else was running. One disclosure: another member's run on the same
machine was killed by a device removal in a one-minute overlap with this one, and the numbers
below are from the 240 s run that completed normally.

**The same fields** (medians, µs a call; t72's column beside):

| block | t74 | t72 |
|---|---|---|
| the snapshot decisions | 0.121 | 0.10 |
| the direct entries | 4.532 | 4.68 |
| a group's checks / the selected indices | 0.052 / 0.129 | 0.06 / 0.12 |
| the record key | 1.186 | 1.09 |
| a table this list built before | 0.745 | 0.90 |
| a table built afresh | 0.428 | 0.40 |
| **the per-entry loop** | **10.561** | **11.40** |
| └ the record read and `make_listed` | 6.669 | 5.58 |
| &nbsp;&nbsp;&nbsp; └ the driver's copy | 0.396 | 0.36 |
| &nbsp;&nbsp;&nbsp; └ **`keep`** | **1.308** | not split |
| └ the reads declared (`readable`) | 0.888 | 1.99 |
| └ the descriptor made afresh | 0.744 | 0.69 |
| the call's own frames and the tail | 0.990 / 0.030 | 0.96 / 0.03 |
| **the whole call** | **19.504** | **20.41** |
| µs a draw | **53.25** | 54.26 |
| ms a frame, **summed over 8 threads** | **137.2** | 167 |
| the copies a frame / the views made | 39,017 / 11,633 | 38,428 / 11,102 |
| the copy's share of the call | 0.53 % | 1.8 % |
| the probes a frame | 12.75 ms, 9.3 % | 11.7 ms, 7 % |
| an entry of the loop | 1,618 ns | 1,811 ns |

**Why 167 ms a frame there and 12 to 13 ms in the old record — the measurement's basis, then
a real 1.4 to 1.5 times.**

1. **It is a sum over eight threads, not a frame.** `desc_threads` is 8 in 836 of 845 windows
   and every name is `victory-list-0` … `-7`: the descriptor work is done on the threads
   `VICTORY_THIN` translates lists on, not on the submitting thread whose `preparing` the
   frame line prints. Per thread it is **17.16 ms a frame** and **6.66 µs a draw**; the sum
   runs at a concurrency of **1.17** over the frame's own 117.8 ms window, so the work is
   about one thread busy for a frame's length, in bursts that rarely overlap.
2. **The old figure was one thread's, and is already recorded as never measured** — the
   paragraph above says so, and `docs/performance-budget.md` describes it as about 200 entries
   a draw at about 25 ns, which is 12.5 ms ÷ 2,800 draws ÷ 200 entries read backwards. As a
   per-draw figure, 12.5 ms ÷ 2,800 draws = **4.46 µs a draw**, the same unit as 6.66. Taken
   at matched unit, the descriptor item is **1.5 times** the remembered figure — 1.37 times
   with the probes' 0.53 µs a draw taken out — not twelve.
3. **Neither the scene nor the load is that gap.** Per draw the two runs agree to 1.9 %
   (54.26 against 53.25 µs) with only 2.4 % more draws in t72's, at 37 % against 10 % load.
   The load shows in the **frame rate** (4 fps then, 9 now), and that is why the *frame*
   figure moved (167 → 137 ms) while the per-draw one did not.

What the old "25 ns an entry" describes — read the title's 32 bytes, look it up, copy it into
the batch, write the slot, keep the reference — **is this loop**, so the two numbers were
always the same work; they were just never in the same unit. At 1,618 ns an entry, 25 ns is
the floor of the cheapest block (the copy, 60 ns) and not the entry.

**The `keep`.** Timed in `make_listed` around `HostHeap::keep` (`desc_entry_keep_*`, only with
`VICTORY_DESC_WORK=1`; off, no clock is read): **1.308 µs a call = 200 ns an entry** — 12 % of
the entry's 1,618 ns, **21 % of the 961 ns** that is the record read, the list's map, the slot
written and the resource kept, 6.7 % of the call, and **9.18 ms a frame summed = 1.15 ms a
thread** (6.7 % of the descriptor work). So it is the biggest single item *measured so far*
inside that block, but the block's remaining 761 ns is bigger, and the entry's own floor
(`readable` 136 ns, the view 114 ns, the loop's frames 214 ns) is of the same order. A
per-slot lock is 200 ns under this contention; removing it would take at most 1.15 ms a thread
a frame, and only if the slot's resource never had to be retired.

## What S0 proved about the title

From a 60-second recording (no window):

```
present   2,740          ← two lines a present, so 1,370 presents
indirect  331,659      ← 13 times the draws
dispatch  188,506      ← 8 times the draws
draw       16,375
indexed     8,465
         400 work calls a present
```

Two consequences. The new layer's S4 must do `ExecuteIndirect` and dispatch before it does
draws. And the first layer's `draws/frame` (2,800+) is **not** a count of drawing calls — 400
work calls a present says so — so a clean-room layer must be judged by the trace, not by that
counter.

## The trace window, and the bug it had

`VICTORY2_TRACE_FRAMES=<first>-<last>` recorded **nothing at all**, while the same binary
without it recorded 547,746 calls. The parse was pure and tested, and the frame counter was
right too; the fault was the file. `Recording` writes through a buffer of a few kilobytes and
only `finish()` empties it, and a trace run is ended by *killing* it. A window of four frames
in a loading screen is 26 calls — the whole recording stayed in that buffer, so the file was
left empty. A whole-run recording is hundreds of megabytes, so it was flushed a few kilobytes
at a time and looked fine: that is why only the window seemed broken.

Two faults, both fixed:

- **The buffer was never closed.** The frame after the window's last now finishes the
  recording (`Hook::close` in `oracle_hook.rs`), so what the window caught is on the disk
  before the process is killed. Measured on the title: `300-303` writes 52 calls in 4,089
  bytes and the log says *the trace's window is closed and on the disk*; the same binary
  without a window writes 6,208 calls in 20 seconds.
- **A frame was counted twice.** `at_frame` was called at the top of `present_planes` *and*
  again just before `SwapChain::Present`, so the window numbered half-frames: `300-303`
  covered two presents, not four. One present is one frame now, numbered from one, and the
  trace's `present` lines carry the frame they end. The 2,740 lines / 1,370 presents above
  are one recording of that.

The rule is pinned by `a_window_is_on_the_disk_when_its_last_frame_has_gone_by` in
`oracle_hook.rs`, which fails if the close is removed, and a window that no call reaches
leaves no file at all (`a_window_that_is_never_reached_writes_no_file`). What is still lost is
the **last few kilobytes of an unwindowed run**, because nothing closes that file: a window is
the way to get a complete recording.

## Decision B's gate: the title's heap cannot be write-watched

Decision B takes a heap's changed slots from A's page-level write watch (design.md, B). That
had never been asked of the kernel, and the answer is no. `VICTORY2_DESC_WATCH=1`
(**diagnostics builds only, off by default**, `crates/victory-gpu/src/s1watch.rs`) finds the
biggest view heap the layer registered, reads its bytes with `VirtualQuery`, and asks
`GetWriteWatch` with flags 0 — the layer's own asks keep their bits — once over the whole
heap, once over the first page of every region, and again at every frame line.

One run: `E:\vt\t71-d.err`, 250 s, the heavy world from 70 s (1,413 to 5,916 draws a frame),
`VICTORY_KEYS=22:Enter,34:Enter,46:Enter,62:Enter,82:Enter`, the settings of the t67/t72 runs.

| what was asked | what came back |
|---|---|
| the heap | 1,245,184 slots × 32 B = **38.0 MiB**, at an address the title placed (0x39b80000 here) |
| `VirtualQuery` | **3 regions, every byte `MEM_MAPPED` / `MEM_COMMIT` / `PAGE_READONLY`** |
| `GetWriteWatch` over the whole heap | **refused, 87 `ERROR_INVALID_PARAMETER`** |
| the first page of each of the 3 regions | refused, 87 each |
| the same ask at every frame line | **231 asks, 231 refused, 0 pages named over the run** (12 µs a refused ask) |
| the layer's guards over the heap | **608 of its 608 64 KiB blocks held**; its own line reports 210 changed pages a frame |

Why: `XMemVirtualAlloc` reserves the title's 64 KiB page pools as `MEM_RESERVE_PLACEHOLDER`
and never sets `MEM_WRITE_WATCH` on one (`crates/victory-hle/src/modules/xmem.rs`,
"placeholders cannot be watched"); the title places its descriptor heap in such a pool, so the
kernel's page bitmap does not exist for it. S1's probe had refused the same shape (its §8
item 6); this is the same answer about the real heap.

What it means for B:

- **The dirty source must be a guard**, not the kernel bitmap: a page made read-only whose
  first write faults into our handler, which is what the first layer already keeps for this
  heap, or a whole-table copy a frame. The entry-level plan is untouched: on those pages 245k
  slots a frame were looked at and 9.3k records were actually new.
- **What a guard cannot see**: a DMA into the heap (a file read or a copy on the card — no
  CPU fault; the runtime is told of its own writes, `title_memory_written`, and B needs that
  or a whole copy), a write through a view the guards do not cover (the first layer's alias
  machinery, `views_mapped`/`cover`), and a heap the driver itself fills (none here — the
  title's heap is plain CPU memory — but a heap of our own must never be B's source).
- **The cost is the guard's, not the kernel's**: in the same run the first layer's sync line
  priced its asking block at 2.75 ms a frame line's window (2.54 ms reading and comparing,
  4.06 ms making), where the kernel ask it replaced costs 12 µs and answers nothing.

## The next step, in order

1. **The compute pipeline — done.** One object at a time, compiling between each: an empty
   root signature through `D3D12SerializeRootSignature` (the four words `[1, 0, 0, 0]` are
   refused), a `D3D12_COMPUTE_PIPELINE_STATE_DESC`, a `CBV_SRV_UAV` heap whose one table
   holds a raw SRV at `t0` and a raw UAV at `u0`, a dispatch, then a copy and a map to read
   back. `the_card_reads_the_bytes_the_cpu_wrote` checks all 64 lanes.
2. **The measurement it exists for — done, and it changed the rule rather than the number.**
   The card reads video memory 57 to 104 times faster than a mapped upload buffer, and a copy
   into video memory beats a mapped read in card time at every size measured (1 MiB: 30.8 µs
   against 43.9 µs; 256 MiB: 6,762 against 21,475). `home()` also takes the card's read shape
   (`CardReads`), so a small resource the card reads more than once a frame, or reads scattered,
   is not mapped at any size.
   The **CPU half** was then measured too, and it closed the line rather than moving it: the
   copy command is **0.80 to 1.60 µs** inside a list the frame already submits, against 12.4 µs
   of card time the same copy wins back at 1 MiB — so `MAPPED_UP_TO` is **0**, and no resource
   is mapped for being small and rewritten every frame. The one exception is a copy that cannot
   ride that submission: its own list and `ExecuteCommandLists` cost 10.0 to 20.5 µs, which at
   **64 KiB** is still an order above the ~0.8 µs of card time the copy wins back there, and
   that is where the line stops — at 1 MiB the two sides meet (16.2 against 12.4) and by 4 MiB
   the copy is ahead by 110 µs. `Submission` is that fact as an input to `home()`, so the rule
   says which of the two lines applies instead of guessing one. `docs/victory2/bandwidth.md` has
   the numbers and design A has the rule; what neither settles is where the crossover sits
   between 1 MiB and 4 MiB for a copy with its own submission.
3. **S1 v0 — done, and the upload path is real.** One resource in video memory, written
   through a page upload: one `CopyBufferRegion` a frame for one written page, zero for a
   frame that wrote nothing, the card's bytes equal to the title's byte for byte after each
   frame, and the four timers of design §6.4 printed. `crates/victory2-s1`, built from
   `docs/victory2/s1-design.md` §6. The **dirty source is still declared by the caller**: v0's
   page list comes from the test, and the two halves that make it a layer are next.
4. **The write watch, then v1.** First the source: one `GetWriteWatch` per watched
   reservation with `WRITE_WATCH_FLAG_RESET`, the pages bucketed per resident and merged into
   runs (§2.1) — `Pages` is already the seam it drops into. Then v1: the staging ring with two
   slots and fence-gated reuse, and the frame's read set from a hand-built frame description
   (§6.3). The page-rounding inflation (`SEND[0] / SEND[2]`) is still the one number that can
   change the shape of that step, and it is still unmeasured.
5. **S2 v0 — done, and it is a rule proven on a device rather than one wired into the game.**
   `victory2-lane` now has a D3D12 backend behind a non-default `device` feature: a copy
   queue, one command list and allocator per in-flight slot, one fence. `begin` records,
   closes, executes and signals and waits for nothing; `wait_one` blocks on the oldest frame
   only; `finished` reads the fence without blocking. The one device test reports the clock
   twice per frame size (hand-over against card time) and pins the ordering and the
   back-pressure with the backend's own record of what it waited for. **It is not on
   `victory.exe`'s path**: the crate has no dependents, the feature is off by default, and a
   `cargo test --workspace` run still makes no device.
6. **S2 v0.1 — done: two threads, and S1's prelude as the frame.** `prelude::Prelude` is the
   page upload as the lane's `Backend`, and `service::{pair, Title, Service}` is the window
   across two threads — the title hands over, our thread records. Measured: a hand-over with
   room costs 0.2–0.3 µs, recording the same frame on the title's thread costs 2.6–3.1 ms, and
   the card takes 2.1–2.3 ms a frame (`tests/end_to_end.rs`, `docs/victory2/bench-shapes.md`).
   One thing it printed and did not explain — the **off-CPU millisecond** of a full-window
   hand-over — is item 7. What S2 still owes is the arrangement in a real frame: the lane
   taking the frame's own lists (S1's prelude for the copies, plus whatever the draw path
   records) instead of one list built for the test. **Still not on `victory.exe`'s path.**
7. **S2 v0.2 — done, and the millisecond was ours.** `prelude::{Wait, WaitMode, PollPolicy}`
   is the wait as something the caller chooses: the event (`SetEventOnCompletion` +
   `WaitForSingleObject`), or `GetCompletedValue` in a loop shaped by its policy (spin 30 µs,
   then `SwitchToThread` between reads, then the event after 4 ms), or the poll with the event
   armed and only *observed*, which prices the wake without letting it decide the wait.
   `service::pair_with` carries it into the lane and `Title::trace` splits the call into its
   segments with `Instant` and `QueryThreadCycleTime`. Measured, four runs, 20 waited
   hand-overs a pass: the **1.0–1.4 ms "the thread not running" is our own retry loop** —
   7,100–8,200 rounds of `yield_now` at 82 ns a round, plus the locks of those rounds — on a
   thread that ran 47–53% of the call; with 900 µs of the title's own work before each
   hand-over the loop shrinks to 79–194 µs and the call to 1.3–1.7 ms. **The fence is not the
   cost**: the event is signalled 0.3–0.5 µs after the value is visible, an empty list's fence
   is visible before its 2.6 µs submit returns, and polling gives the same 1.1–1.3 ms wait for
   98–100% of a core. **Default stays the event.** N ≥ 3 (4 with a frame of slack) because a
   full window always waits for the oldest frame; the spinning is the title arriving faster
   than our 16 MiB `memcpy` and the door out of it, if it ever matters, is a wake on the
   service thread's first begin. **Still not on `victory.exe`'s path.**
8. **S2 v0.3 — measured in the game, and it is a loss: keep it off.** `carry::Carrier` is
   the window for raw ranges, the switch points `send::take` at it, and that list's
   execution moved to the end of `Host::card_before` — a deferral the **relay's default**
   (`VICTORY_RELAY=2`) never reaches, because there the list must go to the queue where it
   always did. So in a game the title simply hands the copy over and then waits for it, and
   what it waits for is the round trip, not the bytes: the stage goes **176.3 → 189.2 µs a
   submission, 5.29 → 5.68 ms a frame (+0.39 ms)**, with `taken` 91.7 → 9.1 and `the_list`
   56.5 → 150.8 of which 100.9 is the wait (`copies_wait_in_list_us`). Two A/B runs, one
   configuration at a time: `E:\vt\t67\b-ab4.err` (4 s phases, the one quoted) and
   `a-ab20.err` (20 s phases; the scene drifted 1,669 to 4,735 draws between neighbouring
   phases, which is why the shorter phase is the one used). **The switch stays off**; the
   code stays because the seam is the safe one (no device object crosses a thread) and
   because the next step — the submission itself leaving the title's thread (S3) — needs
   exactly this piece. But the round trip measured here (~480 µs a hand-over against the
   92 µs of memcpy a submission) says S3 must hide it behind the card's own work, or it will
   not pay either.
9. **What would make the list's recording worth moving, too** — the one thing left in this
   stage that the lane cannot take: the upload list's `CopyBufferRegion`s are 0.8 µs each in
   `victory2-dev`'s measurement and 90 a submission, so the recording is some 70 µs a
   submission of driver calls on the title's thread. It cannot be handed over *and* paid for
   once, because the title must have the closed list before the frame's own lists go to the
   queue. It could be **recorded by several threads into several lists** — one list a group of
   copies with its own barriers, submitted in order — if D3D12's recording cost is not one
   global lock; that is a device experiment (`victory2-lane --features device`: 4,096 copies in
   one list against the same across four lists on four threads), not a game run, and it is not
   done.

## Shapes that cost attempts, now written down

`docs/victory2/bench-shapes.md` holds the eleven arguments of `D3DCompile`, the four words of
an empty root signature, the six arguments of `CreateCommittedResource`, why
`SetComputeRootUnorderedAccessResourceView` does not exist in `windows` 0.62, the two HLSL
mistakes (`out` is reserved; an unguarded multi-thread write is `X3694`), and — since S3 —
the two-range table, the heap handles, the raw views' required flags, the transition barrier
a read-back needs, and the mapped read-back. Since S2 v0 it also holds the lane's shapes: one
allocator and one list per in-flight slot, a list from `CreateCommandList` that is already
recording, a copy list that needs no barrier, and the two things the first numbers hid (each
slot's first use pays the driver's set-up; a hand-over on a queue with work in it is hundreds
of microseconds, not tens), and since S2 v0.1 the two-thread traps: a window that does not count
the frame being recorded admits one frame too many, and a frame the title waited for is still in
the backend's completion list and must be skipped there. Since S2 v0.2 it holds the wait's own
shapes: `QueryThreadCycleTime` is in `Win32::System::WindowsProgramming` and not where
`GetProcessTimes` is, a cycle count needs the measured rate beside it (3.40 to a nanosecond
here), a poll that does not hand the processor over fights the thread it is waiting for, and
"value visible → event" can only be read without a timeout. Read it before writing device
code: the same shapes have cost this project four attempts.

## Device tests must not run in parallel

Adding a descriptor-heap test alongside the four existing device tests made **four of them
fail in the same run** while the new one passed (`3 passed; 4 failed`). Each test creates its
own device, its own heaps and its own resources, and cargo runs tests in parallel threads by
default. Whether the fault is the driver, the memory budget or the debug layer, the effect is
the same and it looks like a code regression: **a new test that passes reports four old ones
as broken.**

So: device-touching tests belong in **one** test function that does its steps in order, or the
crate needs `--test-threads=1` in its instructions. Everything that can be a pure rule stays a
pure rule (that is why six of the eight crates have no device in them at all), and the device
crate keeps one test per resource kind, run serially. Since S3 the guard is one
`static SERIAL: Mutex<()>` and one `serial()` at the crate root of `victory2-dev`, and every
test that makes a device holds it — the tests that only compile or compare CPU bytes do not
need it. `victory2-s1` carries its own `SERIAL` and `serial()` at its crate root for the same
reason: its one device test makes a device, a queue and three 4 MiB resources.

This is recorded because it cost a round: the descriptor code was right, the run was not.

## The protocol, measured (t88)

The four gates of `docs/victory2/measure-protocol.md`, run on this machine on 2026-12-03.
The switch under them is `VICTORY_READY_ONCE` (`0`: every table entry gone through again at
every draw — a CPU-side cache), chosen because it is the team's own domain and it is
A/B-able while the title runs. Settings: the `t72` set, `VICTORY_AB=4,VICTORY_READY_ONCE`,
`VICTORY_AB_GATE=4`, `VICTORY_AB_FINGERPRINT=60`, `VICTORY_LOG=warn,victory_gpu::ab=info,victory_gpu::host=info`.
Logs: `E:\vt\t88\`. Binaries: `CE400909…43F0E` (gated-1/2), `2BBA7B7C…904A72` (pairs-1/2),
`177D2929…F8C4BF` (pairs-3), `2FA78722…D0E516` (win-1/2), `D789C390…8A4CBF` (span-1/2, short-1/2).

### Measured facts

| run | start (local) | anchor reached | phases | kept / void | median ON−OFF | 95 % interval | ON slower |
|---|---|---|---|---|---|---|---|
| pairs-1 | 12:18:39 | 195.9 s | 40 | 12 / 9 | −1.00 ms | [−24.00, +13.90] | 5 of 11 |
| pairs-2 | 12:24:59 | 187.9 s | 42 | 12 / 9 | −1.55 ms | [−31.95, +5.90] | 5 of 12 |
| win-1 | 12:38:10 | 191.8 s | 42 | 12 / 9 | −0.10 ms | [−8.70, +7.00] | 6 of 12 |
| win-2 | 12:44:30 | 61.2 s | 40 | **void** | — | — | — |
| span-1 | 12:49:38 | 67.8 s | 40 | 12 / 8 | −1.10 ms | [−3.40, +0.40] | 4 of 12 |
| span-2 | 12:53:46 | 67.4 s | 44 | 12 / 10 | −0.30 ms | [−2.85, +1.10] | 5 of 12 |
| short-1 | 12:59:16 | 66.4 s | 20 | 2 / 8 | −3.35 ms | [−4.50, 0.00] | 0 of 2 |
| short-2 | 13:02:03 | 65.7 s | 20 | 2 / 8 | +3.25 ms | [0.00, +6.30] | 2 of 2 |
| short3-1 | 13:14:05 | 58.3 s | 24 | 3 / 9 | +1.80 ms | [−7.00, +2.60] | 2 of 3 |
| short3-2 | 13:16:59 | 56.4 s | 16 | 3 / 5 | +5.70 ms | [0.00, +16.50] | 3 of 3 |

1. **The anchor is the way in, and it is not a constant.** Start to first world frame came
   at 61.2, 65.7, 66.4, 67.4, 67.8, 187.9, 191.8 and 195.9 s. A 240 s run therefore holds
   anywhere from 44 s to 179 s of measured world; the anchor is what makes the runs
   comparable, not the length.
2. **The title writes saves while it runs**, and one of them landed inside a measured run:
   `saves\…\0` 244,064 B at 11:38:35 and 2,012 B at 12:45:31. The second is inside **win-2**
   (started 12:44:30, anchored 61.2 s — 12:45:31 is exactly its first world frame). win-2 is
   void under the save gate, and its 12 pairs are not used. No save was written during
   pairs-1/2/3, span-1/2 or short-1/2 (the watch file records none, and the saves directory's
   mtimes confirm it). **Every later run wrote one**: 2,012 B with 296 B and 58 B beside it,
   always the player profile, always 0.5 to 3 s before the world's first frame (13:15:04
   against an anchor at 58.3 s; 13:17:56 against 56.4 s). A save at the start of the world is
   therefore the normal case, and the gate is right not to void a phase that merely follows
   one — it voids a pair a write fell *inside*, and none of these did.
3. **The run ends itself when it has the pairs it wants** (`VICTORY_AB_PAIRS`): 146.4 s and
   145.8 s (2 pairs, short-1/2), 221.3 s (12 pairs, win-2), 300.2 s (3 pairs, pairs-3) — each
   before its ceiling, and each left no `victory.exe` behind.
4. **The 12-pair runs agree on the direction** (−1.00, −1.55, −0.10, −1.10, −0.30 ms: ON is
   very slightly faster in all of them) and **none of their intervals is clear of 0**.
5. **The short window (2 pairs) does not reproduce a direction**: short-1 said −3.35 ms,
   short-2 said +3.25 ms. Two pairs is not an answer; the tool says so itself ("the runs do
   NOT agree on the direction of the effect").
6. **Void pairs are counted and named**: 8 to 10 per run, nearly all
   `draws differ by ±5 to ±85 %, over the 5 % gate` — the walk moves fastest in the first
   minute after the anchor, and 4 s phases are not the same scene there. Voids from too few
   frames (a phase under 8 frames) and from the save gate appear too.
7. **The fingerprint's window shape matters more than its threshold.** The whole-run snapshot
   put two runs of one binary 5.7 % apart (p90) and called them incomparable; a 120-frame
   window put two others 7.7 % (median) and 11.2 % (p90) apart; the 30 s window put span-1 and
   span-2 at 3.7 % (first world frame), 1.4 % (median) and 3.0 % (p90) — comparable. But
   short-1 against short-2, same binary, anchors 0.7 s apart, still came out 12.3 % apart in
   the median and 33.7 % in the p90: **the p90 of the world's first 30 s is not stable at the
   start of the world**, where the walk is fastest and 10 % of the frames are the opening
   spike.
8. **Three pairs a run reproduce a direction, two do not.** short3-1 said +1.80 ms and
   short3-2 said +5.70 ms — the same sign, and the tool's verdict is "the runs agree on the
   direction of the effect" — while short-1 and short-2, with two pairs each, did not. The
   intervals are wide (3.0 to 4.7 ms a side) and both hold 0.
9. **The short runs were not the same scene by the fingerprint, and were not void for it.**
   short3-1's world's first 30 s had a median of 1,303 draws against short3-2's 2,530 (p90
   1,943 against 6,106) — 48 % apart, far over the gate — while their pairs agreed. Two runs
   of one binary can enter the world at visibly different places; the pairs that survive the
   draws gate come from the settled part and are still comparable, which is what the pairs
   gate is for. Anyone pooling short runs must check the fingerprints before doing it.

### Inferred

- **`VICTORY_READY_ONCE=0` costs the frame less than the protocol can see.** Every run's
  median lies between −3.4 and +3.3 ms and every interval holds 0; the 12-pair runs from a
  still stretch put the interval 3.8 to 4.0 ms wide, so an effect below about 4 ms a frame
  cannot be claimed from them. That is consistent with the frame being bound by the card
  (85.5 ms of the card's time in the heavy window, `t86`) while this switch is CPU-side.
- **Frame time is the wrong instrument for the copies stage.** The stage is 11.4 ms of CPU
  work behind a card that takes 3 to 5 times as long, so a 7.6 ms change in it would sit at
  the very edge of what pairing can resolve — and even if resolved, nothing in a frame
  median says *which* stage moved. The same four gates (anchor, alternation, draws gate,
  save gate) should be put on the stage's own `copies_*_us_frame` counters, which see the
  stage directly.
- **The 30 s fingerprint is the right shape, the p90 is not.** The first world frame's draws
  and the median of the world's first 30 s are stable across runs of one binary (1.7 to
  3.7 %); the p90 is not, because the opening spike sits on the 90th percentile. A gate on
  that p90 will refuse runs that are in fact the same scene.

### Still to verify

- **Whether 4 short windows beat one long one.** Two pairs a run is too few for a
  direction; four (as `short3-1`/`short3-2` each held) gives one, but 12 pairs from a still
  stretch is what gives an interval worth quoting. Whether pooling four short windows — each
  checked against the fingerprint first — gives the same interval as one 12-pair run has not
  been tried.
- **Whether a window placed away from the opening spike makes the p90 stable** (for example
  the world's second 30 s), or whether the gate should simply drop the p90 and keep the
  median and the first world frame.
- **Whether pairing a CPU-side metric behaves.** `copies_*_us_frame` per phase, paired OFF →
  ON, is the measurement the copies work actually needs; its interval on this title is
  unknown.
- **Whether the 244 KB checkpoint at 11:38:35 is why some runs reach the world at 60 s** and
  others at 190 s. The menu's Continue path was never driven by hand here: the fast runs are
  the ones started after that save was on disk, and that is all that is known.

## What the dropped work is (t93)

The handover of 2026-12-03 says 16 % of a frame's work is dropped and puts it down to
`emit`/`validate` failures. Reproduced on a clean build of the same crates, one run and one
control, the number is the same and the cause is not.

Run: `E:\vt\t93\drop-a.err`, 240 s from 07:46:32 local, binary sha256 `E2E156DE…B72E0899`
(`cargo build --release -p victory --features diagnostics`, worktree at `7a64c5a`, whose
`crates/` is `cfe9c57`), `VICTORY_DROP_REPORT=1`, `VICTORY_KEYS=22:Enter,34:Enter,46:Enter,
62:Enter,82:Enter`, the `screen.ps1` settings, `VICTORY_LOG=warn,victory_gpu::host=info,
victory_gpu::pipeline=info`. 1,318 frames printed a drop line (frames 1,889 to 3,198),
876,200 drops in all.

### Table A — what the report named

| what | drops | share of dropped | frames | drops a frame (median) |
|---|---|---|---|---|
| `being made` (no stage, no hash) | 874,686 | 99.83 % | 1,296 | 632 |
| `compute 02384a60fda6f2d0` | 1,310 | 0.15 % | 1,310 | 1 |
| `compute 5dc3b25986622949` | 102 | 0.01 % | 99 | 1 |
| `compute 6f225b641c5b0708` | 102 | 0.01 % | 99 | 1 |

### Table B — a frame's drops against the same frame's work

| | |
|---|---|
| dropped a frame | median **633**, p95 780, max 1,559, mean 664.8; 1,310 of 1,318 frames non-zero |
| share of executed dispatches | median **15.80 %**, p95 32.01 % (denominator: the report's own cumulative `dispatched=`, differenced over the frame) |
| dropped ÷ the host line's `draws/frame` | median **12.98 %** (the earlier "16 %" was read this way; the two are different counters, below) |
| the run | host line median 9.6 fps, 103.7 ms, 3,558 draws a frame; 31 world lines, median 4,876 draws, 8.3 fps |

The drops settle and stay put: 595 → 767 → 777 over the first half, then **exactly 633 every
frame** from frame ~2,536 to the end (min = max = 633). Nothing decays, which rules out a
backlog that is draining.

### The three counters, which do not count the same events

The frame line and the report disagree in the same run (`dropped 345.5` against `633`), and
the frame summary names the reasons a second time. All three are right about different things:

- **`being made` 632 a frame** — a `note_drop` from the indirect path
  (`draw.rs`, `execute_indirect`: `host_pipeline` returns `None`). That path notes the drop
  but increments neither `DRAWN` nor `DROPPED`, so the frame line never sees it. The frame
  line's own `indirect` counter, 631.0 a frame, is the same population: **631–632 *indirect
  executions* a frame, not draws.**
- **`a stage of the ray-tracing structure builder, which is off` 346.9 a frame** — the
  `VICTORY_BVH_BUILDER` skip, counted through `note_why` only. With the one dispatch below it
  is what the frame line's `dropped` (345.5) counts.
- **`compute 02384a60fda6f2d0` 1 a frame** — the one untranslatable program whose pipeline the
  title draws with every frame.

So "633 a frame" is 631 dropped `ExecuteIndirect` calls + 1 dispatch + 1, and the record
counts inside those dropped calls are measured nowhere. A share of *draws* (13.0 %) and a
share of *dispatch work* (15.8 %) can both be computed, and **neither is a share of the
picture's work**: the first divides calls by draws, the second assumes one call is one
dispatch.

### The three hashes

| hash | verdict |
|---|---|
| `02384a60fda6f2d0` | **on the hot path, every frame**: 1,310 drops in 1,310 frames, exactly one dispatch a frame, first frame to last. Translation fails the same way in every run: `no wave32 lowering for this wave64 program`. It is 0.15 % of the drops and one dispatch of ~3,558 draws + ~3,500 dispatches a frame. |
| `5dc3b25986622949` | **not continuous**: 102 drops in 99 frames, all inside one 28 s window (23:48:50Z to 23:49:18Z), one a frame, then never again — a pass the title ran for half a minute. |
| `6f225b641c5b0708` | the same, 102 drops in the same 28 s. |
| `6b82bc7d22016cb5` | fails to translate in this run and is **never drawn**: no drop row at all. |

Five shaders fail to translate in the whole 240 s (all compute, all the same wave64 error);
they are 0.17 % of the drops. `emit`/`validate` is therefore **not** what the 16 % is.

### The 71 validator failures

They are not in this run. The drop table has no `vertex`, `mesh` or `pixel` row, and the log
has no vertex or mesh translation failure — every failure is a compute program with the
wave64 error above. The 71 are the `MS_*_PedTransform*` mesh shaders of the 2026-11-28 census
(`E:\vt\gs-game.log`), and the title never builds those pipeline states in this scene, so
they are never dropped. They stay a **latent** hole, not a measured one: when a scene does
build them, their draws drop and no host pipeline is ever attached.

### The control: it is not the two deliberate skips

Second run, same binary, `VICTORY_RT_RESOLVE=1` and `VICTORY_ACTIVATE_RAYS=1` (the two
`left_out` classes in `make.rs`, which `missing()` also reports as "being made"),
`E:\vt\t93\drop-b.err`, 07:52:16 to 07:56:26. It changed neither the pipelines nor the drops:
3,088 first binds against 3,188 (compute 1,036/1,039, mesh 641/651, pixel 940/983, vertex
471/515) — the title never creates a `CS_RaytracingResolve` or `CS_ScreenProbes_ActivateRays`
pipeline in this scene, so those switches have nothing to switch — and `being made` stayed
99.93 % of the drops (391,203 of 391,476; median 1,125 a frame over 25 one-second windows).
That run was much slower (median 3.0 fps, 332 ms a frame), and the drops rose with the frame
time, which is what a queue that a frame's wait cannot cover looks like.

### What this means for the fps figures

- **The figure is not for a picture with 16 % missing because programs failed.** It is for a
  picture whose frame drops 631 `ExecuteIndirect` calls and 347 builder-stage dispatches, and
  the translation failures are one dispatch a frame.
- **The 631 are work the layer could not queue**, not work it refused: the pipeline is in the
  async creation queue (`make::ready` waits the rest of the frame's shared budget, then
  drops), and `missing()` labels that "being made", which is also the label it gives the two
  deliberate skips. The report's single biggest line therefore names no program at all.
- **Whether that work is recoverable is the next experiment, and it is one switch**: a run of
  the same binary with `VICTORY_PIPELINE_WAIT_SHARED=0` (each thread waits its own budget
  instead of taking the frame's). Drops that collapse mean the layer is throwing away work it
  could have waited for; drops that stay mean the pipelines never arrive, and the lever is
  pipeline creation, not the wait. Printing the pending pipeline's `key` and hashes in
  `make::missing` (diagnostics only) would name what the 632 are; today nothing does.
- **The 60 fps distance does not shrink.** Whatever the 631 turn out to be, making them run
  adds work to the frame, not removes it.

### Correction (t98): the two counters count disjoint things, and "being made" is not the queue

The section above was read off the drop report alone. The frame line beside it counts a
**different population**, and one run with the pipelines named (`E:\vt\t93\drop-c.err`, 240 s,
08:03:03 to 08:07:12, the binary carrying the `make::missing` naming of `7157208`) settles
which is which.

| world windows (`draws >= 1,000`, 34 of 45 frame lines) | value |
|---|---|
| frame line `dropped N without a host pipeline` | median **351**, max **2,031** |
| the reason line in the same block, `a stage of the ray-tracing structure builder, which is off` | **561 / 2,029 / 348** where the line read 563 / 2,031 / 350 — it *is* that counter |
| frame line `(M being made)` = `make::waiting()`, the **queue depth** | median **0**, max 1 (menu windows: max 483) |
| drop report, summed per frame id in those windows | ~**670** events a frame, from **323 distinct compute pipelines** (~229 pending in a frame) |

Three findings, and they correct both the captain's reading and this section's:

1. **The frame line's `dropped` is the builder-stage skip**, not the pipeline drops: in every
   window it matches that reason to within the one untranslatable dispatch. So 351 a frame —
   and the 2,031 spike — is work the layer turns off on purpose with `VICTORY_BVH_BUILDER`.
2. **`(M being made)` is the queue depth, not the report's "being made"**. The 323 pipelines
   behind the report's biggest line are **not queued at all** (the depth reads 0 through the
   whole game), so the label covers a state the queue counter says cannot exist. The report's
   "being made" is therefore *not* a menu-only phenomenon, and the queue's near-zero in game
   does not mean the drops stop.
3. **They are not translation failures.** All 323 are single compute shaders; none appears in
   the run's five `does not translate` lines; each is first set by the title at frame 1586
   (the world's first frame) and dropped in every frame after — 1,570 frames to the end.

`make::ready` is the only place that returns `None` without queueing anything when the
pipeline is not made: the deliberate `left_out` skip (the RT-resolve and activate-rays
families), which `missing()` reports as "being made" as well. 323 single-shader compute
pipelines fit the RT-resolve family. That is an inference, not a measurement; the test that
settles it is one run of the same binary with `VICTORY_RT_RESOLVE=1` — those keys stop being
dropped if `left_out` is the answer, stay if the creation path stalls elsewhere. Having
`make::missing` print the `left_out` reason string itself would answer it in one line.

**Shape question — why more draws lost more**: the frame-line drops are the builder stages,
and the builder stages scale with the frame's dispatch work (5,584 draws drew 2,029 builder
stages; ~4,830 draws drew ~345). That is a property of the frame's work, not of the pipeline
queue: the report's per-frame pipeline drops sit in the same band across those windows.

**What still stands above**: `emit`/`validate` is not what the drops are; the three named
hashes are one a frame or one 28 s window; the 71 validator programs are latent; events are
not work.

### t99: the label separated the two, and the game's drops are the ray-tracing resolve

`make::missing` now prints the deliberate skip's own reason (`left out: <reason>`) instead of
filing it under "being made", so one run tells the two apart. Same binary twice, 240 s each
with the keys, binary sha256 `39A5FC94…DFCA`:

| | `drop-e`, default | `drop-f`, `VICTORY_RT_RESOLVE=1` |
|---|---|---|
| world frame lines (`draws >= 1,000`) | 30 | 14 |
| fps / draws a frame, median (world) | 5.9 / 4,586 | **1.8** / 3,012 |
| report drops a frame in the world | **684** | 1,356 |
| of them `left out: shades ray-tracing hits without BVH, left out` | **592,167 = 99.7 %** | **0** |
| of them `left out: ray activation shader without BVH, left out` | 1 a frame | 1 a frame |
| of them `being made` (async creation) | 0 | **99.9 %** |
| frame line `(M being made)`, max in the world | 0 | **1,563** |

So the 332 pipelines of t98 are **the ray-tracing resolve family**, and the report's biggest
line was that family under the wrong label all along. With the switch that stops leaving it
out, the drops do not move to another family: they become the creation queue (1,563 deep) and
the frame falls 5.9 → 1.8 fps. **The fps every figure in this document was taken at is the fps
with the ray-tracing structure builder and the resolve chain switched off** — 563 / 2,031 /
350 a frame of builder stages and ~684 a frame of resolve work are what those frames did
*not* do.

That closes the question this task opened: the dropped work is deliberate, its size is ~684
events a frame in the world, and turning it on costs time rather than saving it (the same
direction the t93 section ended on). It does not close the separate question of what those
684 events are worth on the card: the report counts `ExecuteIndirect` calls, not the records
inside them.

## The card's memory, and what of it is ours (t21)

The question: the layer's footprint has been recorded as "19.1 GB on a 16 GB card", the
card runs 98 % busy with its memory bus 3 % busy, and two dispatches cost microseconds
that have nothing to do with their work (18 groups → 3,890 µs; 122 groups → 2,746 µs). Is
the card paging, and does that paging explain the card's unexplained milliseconds?

The instrument: `VICTORY_VRAM=1` (off by default; also `VICTORY_MEM_LEDGER=1`), a line a
second beside the per-pipeline line, `crates/victory-gpu/src/host/vram.rs`. It only reads:
`IDXGIAdapter3::QueryVideoMemoryInfo` for both segment groups (budget, use, what is still
free to reserve, what is reserved), the process's working set, committed bytes and page
faults, our own class totals from the counters the end-of-run memory line already prints,
and the `MakeResident` calls the layer makes anyway (count, bytes, microseconds). The
layer never calls `Evict`, so every eviction count here is zero by construction.

Runs: one instrumented run of this binary (sha256 `4BBF605B…`, 300 s asked, 98 s told —
another process killed it, see "still to verify"), and three 240 s runs of an earlier
binary (`4C4765E5…`) that differ only in `VICTORY_LIST_TAX` (0 / 16 / 64), each sampling
the same two memory groups every fifth second.

### Measured: the card's own segment is never over its budget

| run | the card's own budget | the most in use | share of budget | the most of the PC's memory in use |
|---|---|---|---|---|
| t21 instrumented, 98 s | 15,227 → 13,781 MB | 10,789 MB | **77 %** | 9,977 MB |
| `tax0`, 240 s | 15,227 → 14,029 MB | 11,298 MB | **80 %** | 9,841 MB |
| `tax16`, 240 s | 15,227 → 13,982 MB | 12,490 MB | **88 %** | 10,666 MB |
| `tax64`, 240 s | 15,227 → 13,763 MB | 12,335 MB | **89 %** | 10,556 MB |

**No second in any of the four runs had the local use over the local budget**, so the
"3 GB over a 16 GB card" does not exist in the system's own accounting. What does exist:
`AvailableForReservation` stays at **7,741–7,742 MB with 0 reserved** in every sample of
every run — the system says the process could still reserve 7.7 GB of the card's memory.
Two readings that matter: the budget itself is **not stable** — it drops from 15,227 MB to
13,760–14,030 MB as the world loads and moves by up to 1.4 GB **between neighbouring
seconds** late in a run (13,837 MB at 90 s, 15,227 MB at 91 s in the instrumented run) —
and the use follows it down.

The instrumented run, second by second (MB; `faults` is the process's page faults in that
second, `resident` the `MakeResident` calls the layer made in it):

| t (s) | local use / budget | % | shared in use | working set | committed | resident / MB | faults |
|---|---|---|---|---|---|---|---|
| 1 | 834 / 15,227 | 5 | 1,155 | 4,407 | 8,359 | 46 / 1,042 | 1,455,621 |
| 10 | 2,599 / 15,227 | 17 | 1,730 | 6,827 | 11,728 | 0 / 0 | 31,026 |
| 47 | 3,692 / 15,227 | 24 | 2,405 | 11,148 | 14,177 | 22 / 23 | 20,953 |
| **52** | 6,054 / 15,227 | 39 | 5,947 | 17,279 | 20,737 | **4,991 / 6,635** | **1,945,634** |
| 55 | 7,347 / 15,227 | 48 | 7,304 | 20,894 | 24,061 | 646 / 224 | 265,293 |
| 60 | 8,434 / 15,227 | 55 | 7,781 | 23,504 | 25,992 | 318 / 372 | 245,969 |
| 68 | 9,100 / 15,227 | 59 | 8,308 | 23,652 | 27,434 | 337 / 309 | 242,251 |
| 75 | 9,920 / 15,227 | 65 | 9,299 | 26,730 | 29,592 | 197 / 599 | 353,007 |
| 88 | 10,647 / 13,838 | 76 | 9,908 | 28,456 | 31,836 | 76 / 95 | 65,706 |
| 98 | 10,690 / 13,781 | 77 | 9,077 | 27,692 | 30,519 | 182 / 158 | 98,215 |

So the "19.1 GB" is real but it is **not on the card**: at its worst this process held
~10.7 GB of the card's own memory *and* ~10.0 GB of the PC's memory used by the card
(the shared segment, `DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL`). The card's budget is not
what that second number is measured against, and exceeding `Budget` is not what is
happening. What is tight is the PC: 27–32 GB committed of a 48 GB machine, and 4.4 GB
left to commit at the worst moment (the captain's reading at 10:03, same shape).

### Measured: residency work every frame, and no evictions

In the world (t = 52 s on) the layer makes **76 to 646 objects resident a second**, 23 MB
to 6,635 MB a second: at ~10 frames a second that is **8 to 60 `MakeResident` calls a
frame**, not a load-only event. The load itself is one second with **4,991 calls and
6.6 GB** (t = 52 s) and **1.95 million page faults** in that second; in the world the
process still faults **20,000–350,000 pages a second**. Every one of those calls is the
layer's own: memory is made with `D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT` and made resident
before anything names it (`VICTORY_WAIT_RESIDENT`, on by default), so the count is the
price of *creating* resources, not of the system evicting them. **No evictions**: the
layer calls `Evict` nowhere, and the four runs never see the local budget clamp down to
where the system would demote on its own.

### Measured: what of ours is in the PC's memory (the ledger)

`VRAM ledger` every half minute names the classes; it is the end-of-run memory line, told
as a timeline. The instrumented run:

| t (s) | title-memory copies | of them windows | host textures | of them title-filled | staging | shaders + translations | snapshots | **ours, in the PC's memory** | committed |
|---|---|---|---|---|---|---|---|---|---|
| 1 | 174 MB in 1 | 0 | 156 MB in 68 | 13 MB | 0 | 72 MB | 0 | **402 MB** | 8,359 MB |
| 32 | 178 MB in 2 | 4 MB | 978 MB in 2,111 | 539 MB | 53 MB | 261 MB | 0 | **1,471 MB** | 11,784 MB |
| 68 | 4,212 MB in 4,504 | 3,136 MB in 751 | 6,053 MB in 41,989 | 3,656 MB in 41,485 | 172 MB | 283 MB | 26 MB | **10,745 MB** | 27,434 MB |

The same classes at the end of an earlier run (`t63/a2-off`, 2026-12-01, 27,608 MB
committed): title-memory copies 3,909 MB in 4,138 (windows 2,844 MB in 673), host
textures 8,186 MB in 67,007 (2,641 MB in 676 that the host renders to or writes, 5,538 MB
in 66,133 that the title fills), staging 68 MB, snapshots 46 MB; on the card, blocks of
textures 5,696 MB (448 MB of staging beside them), and 21 GB of those three kinds *made*
over the run and let go again.

**Answer to "how much of the ~21 GB is ours": about 10.7–12.2 GB** — half of it, and the
two blocks that matter are **host copies of textures (6.1 GB, 41,989 of them, 3.66 GB of
them textures the title fills)** and **host copies of title memory (4.2 GB, 4,504 of them,
3.1 GB of them windows outside buffers)**. The other ~16 GB of committed bytes is the
title's own memory (its placeholders committed as it touches them), the driver's command
memory for 1,979 host lists, our books, and the descriptor heaps.

Are they copies or views? **Copies, every one, and D3D12 has no view to offer**: a buffer
or texture a shader reads must be a resource of ours, so the title's bytes are copied into
one (`shadow.rs` says exactly this: "Title buffers are title memory, which the host GPU
cannot read, so a buffer a draw uses gets a persistent host buffer of its size"). The one
class where a copy could become a placement is the title buffer itself: the title's
memory is ours to place (`xmem` hands it placeholders and maps physical pages in), so a
buffer the card reads could *be* the mapped upload buffer instead of a copy of it.

### Measured: the card's time against how full the card was

`tax64` (240 s of gameplay, 225 seconds with the card's numbers, 45 memory samples
interpolated):

| how full the card's own segment was | seconds | the card's runs, ms a frame (median) | p90 |
|---|---|---|---|
| under 85 % | 181 | 86.8 | 98.4 |
| 85–92 % | 40 | 93.6 | 101.6 |
| 92 % and over | 0 | — | — |

The four pipelines that run every second barely move between the two buckets: `5cf00d`
5.60 → 5.68 ms a frame, `142641` 3.10 → 3.25, `ffdb43` 1.68 → 1.80, `9ef9a9` 2.71 → 2.52
(−7 %). The frames as a whole were 7.8 % slower at 85–92 % full, but the scene had moved
on (the prologue's walk) and the same pipelines did not pay it. **No paging-shaped
slowdown in the data we have**: not one second of the four runs was over the budget, so
there is no "over-budget period" to compare against.

The two dispatches this task was sent to explain **do not run in these runs at all**:
`89d08e56` and `17af15` appear in neither `tax64` (240 s) nor the instrumented run. They
were one window in a 300 s run (`gpu-why.md` §12.2: 3.89 ms, once, at 80 s, the moment the
world loaded) and 0.3 % of the card in a 150 s run. The one second they coincide with is
t = 52 s here: the second with 4,991 `MakeResident` calls and 1.95 M faults — the load,
where the layer builds what the world needs.

### Inferred

1. **VRAM oversubscription is not what the card is waiting for.** The local budget is
   never exceeded and 7.7 GB of it could still be reserved, so the system is not demoting
   this process's resources; the card's busy 98 % with 3 % memory bandwidth is a compute
   occupancy/shape question (the resident compute pipelines' prices), not a page-fault one.
2. **The real pressure is the PC's memory, and half of it is ours.** With 27–32 GB
   committed on a 48 GB machine and ~10 GB of the card's memory living in that same RAM,
   a deep queue (the default late-wait shape, more frames in flight) raises the peak
   footprint and with it the chance that Windows trims pages the card then reads. That is
   the mechanism to test between the two shapes, not demotion on the card.
3. **What to cut first, in order of bytes per line of code**: (a) host copies of
   title-filled textures, 3.66 GB — the data is re-derivable from title memory, and the
   copy exists only to avoid a second detile; (b) the windows outside buffers, 3.14 GB —
   the same argument; (c) staging and snapshots, 0.2 GB — noise. The first two need a
   measurement of what re-reading costs before anything is changed.

### Still to verify

1. **The instrumented run was killed at 98 s** by another process on this machine (the
   machine is shared; `end=10:28:44, exited=True`), so its per-second timeline covers the
   load and the first ~46 s of the world, not a whole run. The 240 s runs cover a whole
   run but sample memory every fifth second and are an older binary.
2. **The shared segment's 9–10 GB is not split** into what is there by placement (upload
   and shared heaps, which are the PC's memory by definition) and what is a demoted
   texture. The ledger gives the classes; a run with the classes summed *by heap type*
   would close it.
3. **The 21 GB made-and-let-go** (upload buffers, shared buffers, card buffers over a run)
   is churn, not residency: its cost is creation time, not footprint. Not measured here.
4. **No A/B of the two shapes' peak footprint** yet: that is the experiment that would
   turn "the PC's memory is tight" into "the extra frames in flight cost 2 GB more and
   that is worth X ms".

## Windows outside buffers: live work, not slack (t23)

t21 left two blocks of our own copies worth cutting: host copies of title-filled textures
(6.05 GB) and windows of title memory outside buffers (3.14 GB in 751 copies). Only the
second is in `shadow.rs`; the first lives in `resource.rs`. This is what four 240 s runs of
one binary say about the second (only the switch differs; the prologue's walk, so the scenes
differ too and the peaks are ±1–2 GB — the window counters are exact):

| run | switch | peak committed | peak working set | peak local (of 15,227 MB) | windows resident | windows let go over the run |
|---|---|---|---|---|---|---|
| `winA` | none (control) | 29,463 MB | 24,967 MB | 9,881 MB | 2,968 MB / 717 | 275 (1,200 MB) |
| `winB` | `VICTORY_WINDOW_KEEP_MB=512` | 30,979 MB | 27,538 MB | 11,337 MB | 3,352 MB / 809 | **1,026 (4,528 MB)** |
| `winC` | `VICTORY_WINDOW_TAILS=1`, `VICTORY_WINDOW_KB=1024` | 30,543 MB | 27,161 MB | 10,858 MB | 2,697 MB / 1,964 | 3,049 (5,408 MB) |
| `winD` | `VICTORY_WINDOWS_BAR_MB=3072` | 30,469 MB | 25,754 MB | 12,628 MB | 3,500 MB / 848 | 579 (2,704 MB) |

1. **A bound on the windows buys churn, not footprint.** At 512 MB the run let go 3.7 times
   as many windows (1,026 / 4,528 MB against 275 / 1,200 MB) and what stayed resident was
   *more*, not less (3,352 MB against 2,968 MB): a window the streaming still wants is made
   again as soon as it goes. Committed did not fall. The bound is kept as an experiment
   (`VICTORY_WINDOW_KEEP_MB`, off) because that is how this was found.
2. **A finer grid and the tails give 9 %.** `VICTORY_WINDOW_KB=1024` with
   `VICTORY_WINDOW_TAILS=1`: 2,968 → 2,697 MB (−271 MB) at 2.7 times the windows
   (717 → 1,964), and no committed gain. Below any bar worth a default change.
3. **Putting them on the card is not a footprint saving.** With
   `VICTORY_WINDOWS_BAR_MB=3072` the windows did go to card memory the CPU maps — our
   copies of title memory *on the card* 926 → 3,406 MB, the card's local use 9,881 →
   12,628 MB — and the PC's committed did not fall (peak 30,469 against 29,463 MB; at the
   last ledger 11,249 MB of ours against 10,839). The CPU side is still allocated.
4. **So the 3.1 GB cannot be cut here.** Dropping a window whose buffer a descriptor slot
   still views is the documented device-loss path; a bound only churns what is live. The
   block big enough for the task's 2 GB bar is ① (the texture host copies, 6.05 GB, in
   `resource.rs` — a different file and a different task).

The two things this task was also asked:

- **`MakeResident` a frame**: 4–6 calls in the world (the 8–60 of t21 was the load phase),
  0.5–1.5 ms each, **15–69 ms a second, 3–10 ms a frame** — on the thread that makes the
  resource, so it is part of "preparing". It can be cut: `MakeResident` takes an array and
  the wait for the mapping (`resident::mapped`) is one queue signal per object; one call and
  one wait per submission would take both down. Not done here (`host.rs`, a task of its own).
- **The 10,000–120,000 page faults a second**: the copy machinery's own share, as its line
  counts it, is 200–330 per 120 submissions (≈2 a submission, ≈30 a frame). The rest is title
  memory touched through the write-watch and the guards — **130,000 pages a frame** are
  examined (≈530 MB) and 1.3–1.6 GB a frame are asked about. `MakeResident` touches no CPU
  pages at all: the residency path is not where the faults come from.

Still to verify: the four runs are different scenes, so the committed peaks are ±1–2 GB and
the switch effects rest on the window counters; a pair with the same scene needs the A/B
protocol of `measure-protocol.md`, which this task was not given.

## Making memory resident in one call: measured, then it takes the run down (t29)

t23's side question: what the residency calls cost a frame, and whether one array call for a
submission instead of one a resource is worth it.

**Measured, switch off (240 s, 168 world seconds, the memory line).** The world runs at
96 ms a frame (10.4 fps) here.

| | median | mean | per frame |
|---|---|---|---|
| `MakeResident` calls | 4.8 a frame | 6.9 | — |
| the calls | 26.7 ms a second | 36.7 | 2.6–3.6 ms |
| waits for the mapping (47 a second) | 12.4 ms a second | 15.4 | 1.2–1.5 ms |
| both | **39.4 ms a second** | 52.1 | **3.5–5 ms** |

One call is 0.5–1.5 ms (the longest 1.3–5.3 ms), and the wait for a resource's mapping is
another 0.26 ms; 4–5 a frame is what a submission brings.

**The attempt** (`VICTORY_RESIDENT_BATCH=1`): `resident()` puts the object on a pending list
instead of calling `MakeResident`; `Host::send_lists` makes the whole array resident with one
call and waits once for the mapping, then sends.

**It does not work yet, and the reason is the shape of the send path**: the run is taken down
in its first tenth of a second, twice, at the same place —

```
ERROR victory_gpu::host: host GPU device removed after 1 submissions sent ahead of 2 lists;
  page fault at 0x12802000; inside ["texture 3840x2160 f28 flags 0x5 (type 34)"]
```

— while the same binary with the switch off runs its 240 s and 222 frame lines. Lists are not
sent only from `host.rs`: `queue.rs` (the title's own `ExecuteCommandLists`), `descriptor.rs`,
`indirect.rs` and `inplace.rs` send on the same queue, and a texture made not resident is
named by one of those before any flush. Every send has to go through one place (or the flush
has to be taken into those four files) before this switch can be measured at all.

**Whether it is on the frame's critical path**: the submitting thread's `preparing per frame`
line, in the world, is write watch 4.1 ms + the title's bytes under flights' writes 4.3 + the
lists' steps 26.2 + snapshots 4.5 + copies in the card's memory 5.0 + sending the lists 2.5
+ waiting for flights 43.7 ms a frame — **there is no bucket for making resources resident**,
so the 3.5–5 ms is not in that account: it is spent on the threads that make the textures and
buffers (the refresh and recording threads). Those still bound the frame — a list cannot be
sent before it is recorded — so the cost is frame-critical, just not where `preparing` looks.

Still to verify: the saving itself (needs the send path closed first), and how much of the
0.5–1.5 ms a call is the system's mapping work that an array call cannot share.

## The residency batch in the team's settings: it runs, and buys less (t31)

t29 left the switch off because the run died in its first seconds with `VICTORY_SHOW_AFTER=1`.
Three paths were handing the card a name for memory that was still only pending:

- the 256 B upload buffer `descriptor::host::neutral()` copies from on a queue of its own — the
  CPU-visible buffers (`Host::upload_buffer`, `shared_buffer`, `mapped_card_buffer`) are made
  resident **here and now**, never batched (`resident_now`);
- the slot flips of `VICTORY_SHOW_AFTER` — a `flush_resident` now goes in before every
  descriptor the view heap writes (`descriptor::host::make_twinned`, the one place all of
  `make`, and so `mirror` and `texture_slots_flip`, go through);
- **heaps** — no longer batched at all: a placed texture is named while its block is handed
  out, and the page faults (3 runs of 5 before this) were inside a heap (DRED allocation type
  25) holding `texture 128x1 f65 (in a block)`.

**Measured, the team's standard set, 240 s a side, same binary `a03b7924…`, 4,828 and 4,822
draws a frame, no device lost either side, world 172 and 171 s.**

| world, medians | off | on |
|---|---|---|
| `MakeResident`, immediate | 80 a second, 7.85 a frame | 60 a second, 6.20 a frame |
| `MakeResident`, batched | — | 10 a second, 0.90 objects a frame (all buffers) |
| the calls | 36.7 ms a second (3,597 µs a frame) | 27.6 + 8.3 ms a second (2,847 + 744 µs a frame) |
| waits for the mapping | 49 a second, 11.6 ms (1,141 µs a frame) | 10 a second, 2.6 ms (231 µs a frame) |
| **both** | **4,738 µs a frame** | **3,460–3,920 µs a frame (−17 % to −27 %)** |
| frame | 93.4 ms, 10.7 fps, 44.5 preparing | 101.8 ms, 9.8 fps, 53.7 preparing |

The range on the "on" side is the frame count the per-second line leaves uncertain (its
per-frame figures are rounded to three digits). The **−48 % of t29 does not hold in the
standard settings**: what is left to batch there is 0.9 objects a frame, because the steady
state makes no textures, and the calls that remain immediate are the CPU-visible buffers,
which a queue of its own copies from before any flush could cover.

**The frame-time claim, strictly A/B** (`VICTORY_AB=4,VICTORY_RESIDENT_BATCH`,
`VICTORY_AB_GATE=4`, `VICTORY_AB_PAIRS=2`, run 82 s, anchor at 42.65 s, 10 phases): two pairs
kept of five, ON − OFF **median −8.15 ms**, 95 % interval **[−14.40, 0.00]** — the interval
holds 0, so the frame time is **not separable from no change** at this run's length. The
−11 % t29 saw was not confirmed.

**The cost of moving the calls to the submitting thread**: the pair runs show `preparing`
44.5 → 53.7 ms, but they are two different scenes; the A/B run, which holds the scene still,
shows no frame-time loss. The preparer's own account has no residency bucket, so this needs
the same A/B treatment before it is called a cost.

Still to verify: the −17…−27 % with the frame count read from the frame line instead of the
per-second line; whether batching the CPU-visible buffers (they need the flush taken to
`texture/ahead.rs`'s queue and the pool's staging) is worth the risk it carries.
