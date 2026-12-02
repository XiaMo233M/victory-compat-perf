# victory2 — a compatibility layer written again, on purpose

The layer in `crates/victory-gpu` works and its costs are known. This is a second
one, written from the beginning against those costs rather than around them.
Nothing here is copied from the first: the first is read as a description of what
the title does, and every module here carries its own argument for its design.

## What the first layer costs, measured

| | a frame |
|---|---|
| refresh of the host copies (the title's memory copied to ours) | 22 ms, 99 % of it walking pages |
| descriptor mirroring (a table of ~200 entries copied for each draw) | 12–13 ms |
| copies stage (326 MB moved at 12.8 GB/s) | 8–10 ms |
| all of the above on the title's own thread, before it may present | 40–60 ms |
| the card's own time (per pipeline, not the frame line) | 33–54.6 ms |

The card is about 3.5 times the console's, so the last line says the translated work
is about five times what it should be. A layer that only trims milliseconds cannot
reach 60 a second. Three structural choices have to be different, not faster.

## The three choices, and why

### A. Memory: video memory first, and the title's bytes copied there when it writes

The first layer keeps a copy of everything the card might read and brings it up to
date each frame, because it decides per resource that the title may write it.

Here a resource the title writes and the card reads lives where the card reads it
best — video memory — and the title's bytes reach it through a heap both can see
(`D3D12_HEAP_TYPE_UPLOAD`, or a custom heap with the same property): one copy of the
ranges the title changed, when it changes them, not a copy of everything every frame.
A resource the card writes alone goes to a default heap; one the card writes and the
title reads back, to a readback heap. A permanent mapping is kept for one case only:
a small resource the title rewrites every frame, that the card reads once front to
back, and whose copy cannot ride a command list the frame already submits — and then
only below 64 KiB. Everything else is copied, because the copy is cheaper on the
card's time at every size measured and on the CPU's time as well once it rides the
frame's own list.

What this gives up: write-combined reads by the CPU are slow, and a resource must be
told apart as "written by the CPU" or "written by the card" when it is created, not
per frame. Both are acceptable: the first is only paid on paths the card also reads,
the second is decided once and cached with the resource.

### B. Descriptors: one persistent heap, and only the entries that changed

The first layer builds a fresh table of descriptors for each draw — about 200 entries
at 25 ns — because the title's descriptors are in a layout only the console driver
knows.

Here each title heap has one host heap that lives as long as it does, and a binding
copies only the entries whose bytes the title changed since last time. The question
"which bytes changed" is answered by the same page-level bookkeeping the memory path
already keeps for A, so it is not a second mechanism.

What this gives up: an entry changed without a visible page change would be missed.
That is what the equality test below exists to catch.

#### B, planned: the heap as five answers and one call

`crates/victory2-desc` holds that rule without a device. Its module `heap` takes a heap's
shape (slots, whether the card reads it, which build it is), the entries the title changed
this frame, and what our copy already holds; it answers the runs to copy, the call to make
for them, and what our copy holds afterwards.

| the frame | the copy |
|---|---|
| nothing changed, our copy mirrors the title | none |
| nothing changed, our copy was never filled | one run, the whole table |
| the title built its heap again | one run, the whole table |
| a few entries changed | the runs they fall in, joined across gaps of at most 8 entries |
| more than three quarters of the table changed | one run, the whole table |

The call is at most one: `CopyDescriptorsSimple` when one run is enough, `CopyDescriptors`
when the runs are apart. The identity mapping makes the source and the destination offsets
the same number, so one list of runs serves both sides of `CopyDescriptors`.

**The dirty set cannot come from the bytes.** A D3D12 descriptor heap is not memory the CPU
may read: `GetCPUDescriptorHandleForHeapStart` returns a handle for `CopyDescriptors`, not an
address, and reading through one is undefined. So "which entries changed" is answered by the
same page-level write watch decision A keeps for the title's memory — the title fills its
heap by writing addresses we placed, and the watch reports the pages those writes landed in.
One mechanism for both, which is what this section claimed. For the same reason the planner
carries a record of what our copy holds (`Written`): ours cannot be read back either.

**Measured on the machine: the title's heap cannot be write-watched.** The gate was asked of
the kernel, not argued from the code (`VICTORY2_DESC_WATCH=1`, `crates/victory-gpu/src/s1watch.rs`;
`E:\vt\t71-d.err`, a 250 s run whose heavy world is the last 180 s, 1,413–5,916 draws a frame).
The title places its view heap at an address of its own: 1,245,184 slots of 32 bytes =
**38.0 MiB**, and `VirtualQuery` reports it as **3 regions, every byte `MEM_MAPPED` /
`MEM_COMMIT` / `PAGE_READONLY`** — views of a section, not a private reservation.
`GetWriteWatch` refused the whole heap and the first page of each region with **87
`ERROR_INVALID_PARAMETER`**, 231 times in 231 frame lines, **0 pages named over the run** (a
refused ask still costs 12 µs at this size). The reason is in the allocator: `XMemVirtualAlloc`
reserves the title's 64 KiB page pools as placeholders and never sets `MEM_WRITE_WATCH` on one
(`crates/victory-hle/src/modules/xmem.rs`, "placeholders cannot be watched") — the same shape
S1's own probe refused. **So B's dirty set cannot come from the kernel's page bitmap.** What
does feed the heap today is the first layer's guards path: its line reports 210 changed heap
pages a frame (64 KiB each, 74% of them guarded at the moment they are read), the layer's
guards hold all 608 of the heap's blocks, and 245k slots a frame are looked at on those pages
while 9.3k records are new.

What this changes for B, and what it does not:

- The dirty source is a **guard over the title's heap** — a page made read-only, the first
  write to it faulting into our handler — as the first layer keeps one today, or a whole-table
  copy a frame. It is not the kernel bitmap, and "the same mechanism A uses" is true only for
  A's memory path that is also guarded; for this heap A's kernel ask is refused too.
- The entries stay the planner's unit: 245k slots looked at against 9.3k records actually new
  is the case for copying changed entries rather than the pages they lie in.
- Three writes a guard cannot see, and what each needs: a **DMA into the heap** (a file read or
  a copy on the card) raises no CPU fault and needs the runtime to tell us it happened
  (`title_memory_written`) or a whole-table copy; a write through **a view the guards do not
  cover** needs the alias machinery the first layer keeps (`views_mapped`, `cover`); and a
  heap the driver itself fills — none here, the title's heap is plain CPU memory — would be
  invisible to both sources, which is why a heap of our own must never be B's source.

**A heap the card reads is one heap a frame in flight.** An entry the card may still be
reading from an older frame cannot be rewritten under it. The identity mapping survives the
copy by adding a flight's worth of slots — `base(shape, flight) = flight × slots` — so a
binding still allocates nothing, and a CPU-side heap (which the card never reads) keeps one.

#### What this is worth against the first layer's 12–13 ms

The first layer's item is draws × entries: 2,800 draws a frame × about 200 entries × 25 ns
is 14.0 ms, against 12–13 ms measured — the same shape, with 172–186 entries a draw or a
little under 25 ns an entry. Here the multiplier is not the draw count: an entry is copied
when the title wrote it, so a frame pays for the entries that changed and nothing for the
draws that bind a table they did not change. The bound is the heap's own size rather than
the frame's draw count: every entry of a 4,096-entry heap changed is 4,096 × 2.6 ns =
10.6 µs in one call, and one entry in twenty changed is 205 entries, 0.5 µs, both measured
below. Both are what the module's own test asserts.

What that does not include, and is therefore not claimed: the write watch's ask per frame,
the plan's own allocation, and the arrays the call reads are unmeasured in this layer; so are
`GAP` = 8 and the three-quarter threshold, which are chosen numbers. (`GAP` has since been
measured — see the next part — and it is within a few nanoseconds of the value it should be.)
And the two attempts that failed earlier both copied a whole table **per binding** (t28 cached
the construction and never reached the per-entry work; t33 kept three vectors and a
`CopyDescriptors` for each of 3.2 million tables). Nothing here is per binding: there is one
heap per title heap, and its work is the entries the title wrote.

#### B, measured: what one descriptor copy costs, and what that makes `GAP`

`crates/victory2-desc/tests/device.rs` puts the three shapes on a real card, twenty-five timed
reps a cell, with the card made idle and waited for on both sides of every rep — the card's
time, not the CPU's estimate. `cargo test -p victory2-desc --features device --release --
--nocapture`, NVIDIA GeForce RTX 5070 Ti, three runs; the numbers below are the span of the
three. Time is printed, never asserted.

Two things decide how the table reads. A descriptor's handle increment is **32 bytes** (asked of
the device, not assumed), and `Instant` reads in **100 ns** steps here, so any cell under about
0.2 µs is under one tick and only the big ones carry a conclusion. And the **destination's kind
is the price**: a heap the card never reads takes a copy at 0.4 ns an entry, the shader-visible
mirror decision B writes takes it at 2.6 ns an entry — six times more. Ours is the second, so
both columns are given.

| shape | CPU-only destination | shader-visible destination |
|---|---|---|
| one `CopyDescriptorsSimple`, 8,192 entries | **3.8–5.6 µs** (0.4–0.6 ns an entry) | **23.7–24.3 µs** (2.5–2.6 ns an entry) |
| one call's own fixed cost | ~2–5 ns | under the clock (< 20 ns) |
| one run inside `CopyDescriptors` | 7.4–8.2 ns | 25–27 ns |
| 2,800 × `Simple(200)` — the first layer's frame | 258–397 µs | **1.65 ms** |
| 256 KiB through `copy_nonoverlapping`, for scale | 3.4–4.4 µs (60–77 GB/s) | — |

The whole table in one call and a memcpy of the same 256 KiB are the same number on a CPU-only
heap: a descriptor copy there **is** byte work, and the call is nothing beside it. On the mirror
it is six times the byte work, and still microseconds for a whole table.

What each answer costs, measured directly — one decision repeated over 32 different regions,
512 a rep, so that a ten-nanosecond answer sits above the clock:

| the answer | CPU-only destination | shader-visible destination |
|---|---|---|
| `k` × `CopyDescriptorsSimple` | 4.6–4.8 ns a call + 0.4 ns an entry | 5.8–6.0 ns a call + 2.5 ns an entry |
| one `CopyDescriptors` of `k` runs | 7.4–8.2 ns a run + the entries | 25–27 ns a run + the entries |
| `Simple` vs `Ranges`, 8 runs of 8 entries | 45 vs 46 ns a plan | 207 vs 211 ns a plan |
| … 32 runs | **145** vs 176 ns | 862 vs 864 ns |
| … 128 runs | 917 vs **810** ns | 3,442 vs 3,445 ns |
| … 256 runs | 1,876 vs **1,663** ns | 6,846 vs 6,900 ns |
| joining a gap of `g` entries instead of keeping a run | cheaper up to `g` ≈ 24–32 | cheaper up to `g` ≈ 5–6 |

**`GAP` = 8, on this evidence: keep it, and do not raise it.** The mirror is the shader-visible
heap, and there the two answers cross at a gap of about six entries — joining is cheaper at 1–4
and dearer from 6 up — so 8 is two or three entries more generous than the measurement wants,
and the whole price of that is (8 − 6) × 2.5 ns ≈ **5 ns a gap decision**. That is not worth
changing a constant for; if it ever is, the number to move to is 5, downward. A CPU-only
destination crosses at 24–32, so the same constant is comfortably conservative there: the two
regimes bracket 8, which is why it survives.

**`Call::{Simple, Ranges}`, on this evidence: the choice is free in the case it is built for.**
On the mirror the two are within 1% of each other at every run count from 2 to 256, because an
entry is twenty to a hundred times the price of a call. On a CPU-only heap `Ranges` wins in the
middle (32 runs: 145 against 176 ns) and `k` separate calls win at the edges (2 runs; 128 and 256
runs). So the "one call" half of the planner's rule costs nothing either way here — what must not
be got wrong is how many entries the plan carries.

**The first layer's 12–13 ms was not a copy.** Its shape — 2,800 draws × 200 entries, one call a
draw — costs **1.65 ms** into a shader-visible heap and 0.26–0.40 ms into a CPU-only one. Two
inferences follow, and they are inferences: 25 ns an entry cannot have been the copy, which
measures 10 to 50 times cheaper; and 2,800 × 200 × 25 ns = 14 ms matching 12–13 ms says the old
number was the shape of *rebuilding* a descriptor a draw, not of moving one. Decision B removes
that rebuild rather than speeding it up, which is why its bound can be the heap's dirtiness.

**Still unmeasured, and therefore not claimed.** What the first layer actually did per entry
(its path is `victory-gpu`'s, outside this crate — one experiment settles it: time its table
construction against its `CopyDescriptors`). The price of building the three arrays the call
reads: it belongs to the caller's frame, it was deliberately kept outside every timed body, and
when it was inside it added about 0.15 µs a decision and read `GAP` backwards. And why a
*repeated* write to the same shader-visible range costs three to five times a fresh one on this
driver (12.5 ns a call at 8 repeats against 67 ns at 4,096) — a frame never does it, which is why
the sweep cycles regions, and it is the one place where a plausible way to write this test
inverts its own answer.

#### B's dirty source, measured: what guards on the title's heap cost, and what they cannot share

B's dirty set can only come from a guard. The title's descriptor heap is a view of a section,
and the kernel's page watch refuses it — the whole heap and the first page of every one of its
regions answer `87 ERROR_INVALID_PARAMETER`, 231 asks a frame and not one page (`dcd8f1a`). So
the question this part answers is what a guard on that heap costs when *this* layer owns it: the
count of stores a frame trips it, the spread of those, what one fault costs us, and what putting
the guards back costs. Measured in the product binary
(`crates/victory-gpu/src/host/copies_work/descguard.rs`, `VICTORY2_DESC_GUARD=1`, diagnostics
builds, **off by default**), on the title, 240 s with the keys, `E:\vt\t75\v-240.err`, binary
`6F66A809…`. Time is printed, never asserted.

**The guards on that heap are the first layer's, and a second watcher cannot share them.** This
part was paid for three times, and all three are structural, not tuning:

| what was tried | what happened |
|---|---|
| take the store's fault ourselves, open the 4 KiB page, arm it again a frame | the first layer's descriptor sync never learns the store; its mirror of the title's raw-written tables goes stale; the title dies **at the first heavy frame** (`victory-20261203-004724-19016.crash.log`, frame 1,238, 66 s in) |
| the same, and feed the first layer's own bookkeeping (`watch::opened_for_writing`) | its `open` drops the block from its protected set while our re-arm makes it read-only again, so the store's **second** fault has no owner: `0xc0000005` write to `0xcdde4e0` — inside the heap — reported the second time with the page *read-write*, at `victory.exe+0x5bf01e`, 114 s in (`E:\vt\t75\g3-240.err`) |
| take the faults and switch its sync off (`VICTORY_HEAP_SYNC=0`) | the world never loads: 240 s of the menu at 30 fps, 2 blocks a frame (`E:\vt\t75\o-240.err`) — the sync is load-bearing, not an optimisation |

A control run of the same binary with the probe off reaches the world and holds 3,300–5,300
draws a frame for 150 s (`E:\vt\t75\c-150.err`), so the three failures above are the probe's and
not the tree's. **What follows for B is a constraint, not a number:** a guard source on the
title's heap can only be measured beside the first layer by *counting* what that layer's guards
see; to *own* it, B must also own the mirror the faults feed — which is what this layer is for,
and what this measurement has to price in pieces.

So the probe registers ahead of the first layer's handler, takes the fault's block and its span,
and passes the fault on. That measures the count and the read; the protection changes are priced
at their measured unit cost, **2,815 ns a 64 KiB block** (median of 71 windows in the own-arm
run, 5,593 the most): a layer that owned the heap pays it once a fault and once a re-arm.

**Heavy windows only** (72 windows, 1,440 frames, 52–165 s in, 2,900–5,300 draws a frame;
median unless said):

| per frame | B's guard, measured | the first layer's own guards path (`t71`) |
|---|---|---|
| stores the guard trips | **154.6** blocks (mean 152.7, max 200.0) | 210.1 64 KiB pages |
| how they are spread | 53 blocks with **one page only**, 102 with 2–16, most 16: clustered, not scattered | not recorded |
| bytes read | **9.66 MiB** (max 12.93) | 13.1 MB |
| read and compare | **3,794 µs** (a word-wise pass at 2.5 GB/s) | 2.54 ms (read + compare) |
| entries whose bytes changed | **85,422** (7.0% of the 1,245,184 slots) | 9,300 (a lower bound; 244,672 slots looked) |
| runs at `GAP` = 8 = driver calls | **394** | — |
| our handling of the faults | 14.07 µs (counting: 90 ns a fault) + **870 µs** of protection work, priced | inside its asking: 2.75 ms |
| the make | **224 µs**, priced at the measured 2.5 ns an entry + 25 ns a run | 4.06 ms |
| **total** | **≈ 4.9 ms** = 28.5% of the 17,160 µs a list thread spends rebuilding its tables | **9.35 ms** (2.75 + 2.54 + 4.06) |

**The verdict on decision B's dirty source: it holds, with the compare as the piece to fix.**
B's whole dirty-source account — the guard's faults, the reading and comparing, the guards put
back, and the writes themselves — is **4.9 ms a frame**, against the 17,160 µs *one* list thread
spends rebuilding its tables (and 137,200 µs for the eight), and against the 9.35 ms the first
layer's own guards path costs for the same heap. Two thirds of B's figure is the read and
compare (3.8 ms for 9.7 MiB, 2.5 GB/s); the rest is the protection work (0.87 ms) and the make
(0.22 ms). The old path's "making" — 4.06 ms, which is *building* entries — becomes 0.22 ms
copied from a heap that already holds them, and that 3.8 ms of difference is the whole of B's
argument.

**What that leaves unverified, and what would settle it.** The read and compare has not been
made fast: 2.5 GB/s is the word compare plus a store a word, and a pass that only compared (a
`memcmp`-shaped loop, the shadow written only where a word did change) was predicted to be one to
two milliseconds cheaper — *an inference, not a measurement*. **It is now measured and it is
wrong: see the next part.** The kernel's delivery of the exception is not in any span above (ours
starts at the handler's entry), so the per-fault price is a floor by that much. And the count is
the first layer's cadence, not B's: a layer that owns the heap and its mirror can choose a 4 KiB
unit, which on this heap splits the same 9.7 MiB into 2,400 faults and 16 times the protection
calls — at 2,815 ns a call the block unit is the one to keep, but that arithmetic is inference
from measured unit prices, not a run.

#### The compare's shape, measured: the prediction was wrong, and the memory is the floor

The paragraph above promised 1–2 ms from a `memcmp`-shaped compare. Both shapes are now in the
probe (`VICTORY2_DESC_GUARD_SHAPE=word|memcmp`), so the comparison is of the shape and not of two
binaries: the same build, the same scene, two adjacent 240 s runs with the keys, one shape a run,
heavy windows only (2,900–5,300 draws a frame). `E:\vt\t75\word-240.err` and `…\m2-240.err`,
the **same binary** `200FC4A6…`; times printed, never asserted.

| per frame, heavy windows (median) | word loop (before) | memcmp 64-byte chunks (after) |
|---|---|---|
| read and compare | 2,328 µs | **2,200 µs** |
| the sort and dedupe it needed | 288 µs | **none** (the list comes out ascending, named once) |
| entries that changed | 90,909 | 86,789 (a different set of windows: the scene moves) |
| runs at `GAP` = 8 | 384.4 | 371.2 |
| MiB read | 9.78 | 9.65 |
| faults (64 KiB blocks) | 156.4 | 155.2 |
| **read and compare + list handling** | **2,616 µs** | **2,200 µs** |

**0.42 ms a frame, not 1–2 ms, and asked for honestly it splits two ways:** the chunk compare is
**128 µs** of it (5.5% of the compare) and the inline dedupe — naming an entry once rather than
once a word, which the word loop could have done too — is **288 µs**. The chunk compare is not
the win the earlier note guessed, and the reason is in the numbers: 2 × 9.7 MiB in 2.2 ms is
**8.8 GB/s**, against this machine's **11.5 GB/s** `memcpy` floor. The compare is a memory
stream, and the instruction shape only decides how much of the floor is lost (73% of it before,
77% after). What is left in the whole item is about 0.5 ms, and the only way to have it is to
**read fewer bytes** — a finer dirty unit — not to compare the same bytes differently.

**Correctness, because a compare that is cheap and blind is worthless.** Three things, none of
them an assertion on time:

- the rule is a tested pure function in the new layer (`victory2_desc::guard::changes`, with the
  memcmp shape and a test that compares it against a byte-by-byte reference over 512 entries of
  sparse and dense changes — equal lists, equal shadow);
- with `VICTORY2_DESC_GUARD_CROSSCHECK=1` both shapes run in the same frames on a **snapshot of
  each block**, so both see the same bytes. `E:\vt\t75\x3-240.err` (240 s, 161 windows, binary
  `D8C14914…`): **0 pages of 0 differed** — every page of every frame, the two shapes named the
  same entries. (Without the snapshot, and then with only one of them reading it, 1 to 8 pages a
  window differed: the title's next store handed the second shape newer bytes. That is what a
  live read beside a snapshot does, and it is why a cross-check reads one copy twice.)
- one block a frame is read again byte for byte and compared with the shadow: 3,220 checks over
  the same run, **17** differed with a store the guard had taken since the compare (the title
  writing after we looked — not a miss) and **115** differed with no store taken. Those 115 are
  the probe's blind spot, not the compare's: the first layer's guards stop reporting a block once
  their `open` has made it writable, so a store into an open block is invisible to a probe riding
  beside them — the same structural constraint the previous part measured. A B that owns the
  guards sees every store (its own arm and re-arm), which is what the sampled check is for.

**What that leaves unverified.** Whether reading only the changed 4 KiB pages *inside* a dirty
block (the first layer's own `parts` idea) would cut the 9.7 MiB enough to pay for the extra
protection calls: arithmetic from measured unit prices says no at 2,815 ns a page, but it is not
measured. And the 0.42 ms is one scene: a title that rewrote its whole heap every frame would
spend it all in the chunk compare, where the two shapes differ least.


### C. Threads: the title enqueues and returns

The first layer prepares and submits on the title's thread, so the title waits for
all of it before its next frame begins.

Here the title's present hands a description of the frame to a lane and returns. One
thread of ours prepares and submits, in the title's order, and the card may be up to
N frames behind. What the title observes — fence values, writes below the pipe — is
still told when the card has done the work, never earlier.

## S0: an oracle, so that "it runs" is not the test

A second implementation is only worth having if its outputs can be compared with the
first's. The oracle is a thin recording layer: it exports what the title asks for,
records each call (name, arguments, result), and hands the call to the first layer,
which does the work. The new layer is then driven by the same recorded calls, and the
two traces are compared call by call.

The oracle does not render, does not own memory, and is not shipped. It exists so that
a difference in behaviour is found by comparison rather than by looking at the screen.

## Four things this layer is built to have, not to add later

### D. Asynchronous rendering: the present returns at once

The title's present hands the frame over and comes back. Prepare, submit and present
happen on lanes of ours, in the title's order, with up to N frames in flight. What the
title is told stays later than its call and never earlier.

### E. Logic and rendering apart: where it is possible, and where it is not

The title's own loop decides what a frame is; no layer can give it a second clock. What
a layer *can* do is stop being part of that loop: with D, the title's loop advances while
the card is still on an older frame. That is the whole of the separation that exists here,
and it is worth naming honestly: the title's logic rate becomes free of our preparation
time, while the display rate stays bounded by the card's own time.

Where it does *not* exist: a title that waits for its own fence before the next iteration
still runs at the card's speed. No layer can insert a frame that the title did not ask
for without generating it — that is a picture change, and a separate decision.

### F. Ray tracing: a switch, and honesty about what it costs

The first layer leaves the ray-tracing path off: the acceleration structure builder is
not translated, so about 237 ray-tracing stages a frame are dropped, and turning the path
on before it was right took the frame to 2.5 fps.

Here ray tracing is a switch of the layer (`victory2_rt`), with three states: off (the
stages are dropped, as now, and the drop is counted), on (structures are built and
dispatched), and off-but-counted (off, with the cost of each dropped stage estimated into
the frame report so that the price of turning it on is known before turning it on). The
switch is in the layer, so a title that chooses ray tracing on the console is followed by
the layer's decision rather than by a translated guess.

### G. Performance detection: per-frame, per-stage, always on, nearly free

The first layer's numbers come from a diagnostics build, which changes what it measures,
and from runs compared across scenes, which is why several of its conclusions had to be
retracted.

Here the frame report is part of the normal build and is cheap: a timestamp pair around
each stage (prepare, submit, present, the card's own), kept as a fixed histogram per frame
and printed as p25 / median / p75 / p95 with the frame's draw count, so that a change is
judged within one scene instead of across runs. A switch that changes behaviour alternates
with its own absence inside one run (every N seconds, at a present), so both sides see the
same scene; a difference is then a difference and not a different scene.

## Order of work

Each stage is verifiable on its own; none waits for the whole.

| | what it delivers alone |
|---|---|
| S0 | a recorded call trace, and a comparison of two traces |
| S1 | device, memory and resources created; a complete trace, no picture |
| S2 | lists, submission and present; a first frame, content not yet right |
| S3 | our own GFX10 to DXIL translation, with less work on the card measured |
| S4 | draws and state; the picture matches the first layer's |
| S5 | at 2,800 draws a frame: preparing ≤ 10 ms, the card's own time ≤ 16.7 ms |

### A, measured: the card reads video memory 57 to 104 times faster than a mapping

The open question in A was how much an upload heap costs the card. It is now answered
(`docs/victory2/bandwidth.md`, `crates/victory2-dev`: one kernel over the same bytes, only
the heap changed, five processes, medians of five passes):

| bytes | read from video memory | read from a mapping | ratio |
|---|---|---|---|
| 1 MiB | 1,447.9 GB/s | 23.9 GB/s | 60.6x |
| 4 MiB | 1,815.0 | 17.4 | 104.3x |
| 64 MiB | 1,116.2 | 11.5 | 97.1x |
| 256 MiB (DRAM; the smaller rows are L2) | 713.5 | 12.5 | 57.1x |

And the other side of the same trade — a copy from the upload heap into video memory, on the
copy engine: 34.1 GB/s (30.8 µs) at 1 MiB, 38.8 (108 µs) at 4 MiB, 39.7 (1,690 µs) at 64 MiB
and 39.7 (6,762 µs) at 256 MiB.

So, per frame, for a resource the title rewrites every frame and the card reads once:

| bytes | mapped: one host read | video memory: one copy, then the read |
|---|---|---|
| 1 MiB | 43.9 µs | 30.8 + 0.7 µs |
| 4 MiB | 241 | 108 + 2.3 |
| 64 MiB | 5,836 | 1,690 + 60 |
| 256 MiB | 21,475 | 6,762 + 376 |

#### The CPU side of the same trade, measured

The 1 MB line that used to sit below this table rested on one number nobody had measured: the
CPU a copy costs that a mapping does not. It is measured now (`docs/victory2/bandwidth.md`,
`crates/victory2-dev`: wall clock on the submit thread, 40 reps a step a size, medians of five
processes), split into the steps a frame pays:

| bytes | `CopyBufferRegion` alone | reset + copy + close | `ExecuteCommandLists` | the write both routes pay |
|---|---|---|---|---|
| 64 KiB | **0.80 µs** | 3.90 | 6.10 | 1.40 |
| 1 MiB | **1.00** | 6.30 | 9.90 | 30.10 |
| 4 MiB | **1.60** | 8.40 | 12.10 | 120.60 |

So the only thing a mapping wins is a **command**: 0.80 to 1.60 µs when the copy rides a list
the frame already submits, or — when it cannot — a whole list and submission of its own, 10.0
to 20.5 µs. Set against the card's side, the copy is ahead at every size measured, by 12.4 µs
at 1 MiB and 130.7 µs at 4 MiB: an order bigger than the command at the first and 80 times
bigger at the second.

Four consequences, and they are what the rule says now.

1. **A resource the card reads heavily belongs in video memory at every size.** 57x to 104x
   per byte is not a threshold to weigh: 1.45 TB/s against 23.9 GB/s is the difference
   between a frame and a slideshow. This is the branch that protects the frame.
2. **No resource is mapped for being small and rewritten every frame.** The line is zero. It
   stood at 1 MiB on the guess that a frame's copy costs the CPU a list and a submission; the
   command is 0.80 to 1.60 µs, and it wins back 12.4 to 130.7 µs of the card's time, so the
   copy route is ahead on both sides. `victory2-mem` therefore takes the frame's shape as an
   input — `Submission` — instead of pretending there is one.
3. **The one exception is a copy that cannot ride the frame's own list, and its line is
   64 KiB.** Its own list and submission cost 10.0 to 20.5 µs, which at 64 KiB is an order
   above the ~0.8 µs of card time the copy wins back there, is down to a few microseconds at
   1 MiB (16.2 against 12.4), and is reversed by 4 MiB (20.5 against 130.7). 64 KiB is the
   last size at which the mapping is plainly ahead. If a per-resource copy ever has to bring
   its own submission, that is the line it gets; nothing else is mapped.
4. **A small resource is mapped only in the shape the measurement used.** The kernel read
   front to back, once — the best case a mapping will ever have, since a mapped read stalls
   the draws waiting on it while a copy runs on its own engine. So a resource the card reads
   more than once a frame, or reads scattered (a texture through its own coordinates, a mesh
   through its indices), is not mapped at any size, the 64 KiB exception included. `CardReads`
   in `victory2-mem` is that guard; it is a rule drawn *from* the measurement of one shape,
   not a measurement of the other two.

What is not measured, and is therefore not claimed: how many times a frame the card reads a
given resource, scattered reads from a mapping, the copy engine under a loaded frame (a frame
already copies about 42 MB of the title's bytes), and where exactly the crossover sits between
1 MiB and 4 MiB for a copy that must bring a list of its own.

The point that survives either way: the decision belongs to the resource, not to the frame,
and the per-frame walk of every page is what has to go.
