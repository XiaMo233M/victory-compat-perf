# S1: one resource in video memory, written by the title — the dirty upload

S1 is the first thing in this layer that **replaces** a per-frame walk instead of making one
faster (`state.md:130-132`). A resource it covers is created **once**, in video memory. The
title keeps writing its own memory. Once a frame we ask the write watch which 4 KiB pages the
title wrote since the last ask, copy only those pages into that one resource, and let the card
read it. There is no CPU-side copy of the title's bytes, so there is nothing to refresh, and
nothing walks the working set to find out what changed.

This page is written to be built from: the lifecycle, the source of the dirty ranges, the shape
of one upload, the seam with S2's lane, the failure paths, the smallest version that runs, and
why the numbers in `bandwidth.md` say this route and not a permanent mapping.

## 0. What this replaces, in the first layer

The stage this replaces is "copies in the card's memory" (`Host::card_before`,
`host.rs:5583-5908`). It exists because the first layer keeps a CPU-side copy of every title
buffer, so it must answer two questions every submission:

1. **Which bytes of our copy did the title change?** It answers by refreshing the copy from
   title memory in 64 KiB pages and diffing each page dword by dword
   (`Shadow::take`, `shadow.rs:4834-4881`; `SEND[0]` counts bytes read, `SEND[2]` bytes
   changed, `shadow.rs:4870-4875`), then queueing the changed offsets (`Card::dirty`,
   `shadow.rs:115-146`). Only the copies something was put into are looked at
   (`card_dirty`, `shadow.rs:662-723`).
2. **What may the card's shaders write?** It walks every step of every list of the submission
   (`declared_writes`, 34,500 steps a frame of which 637 declare a range,
   `host.rs:14115-14117`), and `picked::declare` over the picked ranges, then builds a compare
   per declared range in the loop at `host.rs:5808-5836`, calling `Shadow::writing` per range
   — a lock of the copy's `pending`, a second lock with the relay, and a **linear `contains`**
   (`host.rs:13804-13808`, `shadow.rs:3477-3497`; the comment at `host.rs:13804-13808` still
   names older line numbers for these, not today's). This half exists for the *copy-back* path
   (what the card wrote goes back to title memory), which S1 does not have.

A note on the sizes, because the team measured them and one figure was retracted: the
97,853-range shape is the `VICTORY_SEND_GAP=0` case (`shadow.rs:662-668`). At the default
32-byte gap, t1 measured 189–995 ranges in the frames it logged, and 7,346 is the bench's
worst case (`host.rs:14041`). The 42 MB is the same in both. Which of the traversals above the
stage's 7.6 non-byte milliseconds actually is belongs to the stage's own blocks
(`copies_work`), not to this page; what this page claims is only that all of it exists because
of a CPU-side copy that S1 does not keep.

S1 keeps neither question, and the reason is a decision made at creation, not a faster loop:

- the resource **is** the copy, so there is no CPU side to refresh and no dword diff;
- the title is the only writer, so no range is declared written by shaders, and the whole
  copy-back/compare machinery has nothing to do.

What remains is: one ask of the write watch per frame, one CPU memcpy of the pages the title
wrote, and one `CopyBufferRegion` per merged run. Everything the first layer pays for *finding
out* what changed is gone, because the kernel already knows.

## 1. Lifecycle: created once, written every frame, read on the card

| step | thread | when | what happens | what it costs a frame |
|---|---|---|---|---|
| 1. created | title (on its create call) | once | a `DEFAULT`-heap buffer of `len`, every page marked dirty, the title range registered with the watch | nothing |
| 2. title writes | title | any time | plain stores into its own memory; it calls nothing of ours | nothing |
| 3. noticed | our prepare thread | at the frame boundary, before recording | one `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` per watched reservation; pages bucketed per resident; adjacent pages merged into runs; `plan()` | one kernel call per reservation + a walk of the pages written |
| 4. uploaded | our prepare thread | same frame | memcpy the runs into the frame's staging slot; record one prelude list: barrier, one `CopyBufferRegion` per run, barrier | the changed bytes, not the resource |
| 5. read on the card | the card | in the frame's own lists | shaders read video memory; the queue orders the prelude before them | the bytes the draws read, at video-memory speed |
| 6. done | the card's fence | behind the frame's last list | `F_N` signalled; the staging slot is reusable | nothing |

Drawn as time, for frame `N` with frames `N-1`, `N-2` still on the card:

```
title thread        our prepare thread                 queue (one, in order)            fence
     |                                                       |
  builds frame N-1, hands it over, returns                  frame N-2 lists running
     |              take pages for N-1 ──┐                  frame N-1 lists queued
     |              memcpy to slot N-1   │ record prelude
     |              submit prelude N-1 + lists N-1 ────────► (after N-2) copy runs
     |                                                       (after that) N-1 draws read
  builds frame N, hands it over                             ...
     |              take pages for N ────┐                  frame N-1 still running
     |              memcpy to slot N     │            ◄──── slot N-2 free when F_(N-2)
     |              submit prelude N + lists N ────────────► copy N (after N-1), then N draws
     |                                                       signal F_N
```

Three points the drawing is there to fix:

- **The take and the memcpy are ours, on our thread.** The title's hand-over records only its
  own calls; nothing of step 3 or 4 is on the title's thread (decision C, `design.md:57-65`).
- **The memcpy is what the copy engine reads, and it is the snapshot.** A `CopyBufferRegion`
  source must be a resource, so title memory cannot be one: the bytes go title memory → staging
  (CPU memcpy) → video memory (copy engine). (The first layer can place a heap on title memory
  itself, `Shadow::place`, `shadow.rs:107-113` — but that memory is a section opened as a heap
  and cannot be write-watched, so it is not this path.) That is also why a later title write
  cannot tear what the copy engine is reading — it can only tear the memcpy (see 5.1).
- **The prelude and the frame's lists are on one queue, in that order.** That single fact is
  the whole of the synchronisation with the card (see 4.2).

### 1.1 Creation

A resource the title writes and the card reads is `home()`'s question in `victory2-mem`, and S1
is the `Home::VideoMemory` answer. That answer is forced whenever `read_heavily` holds (the
read-bandwidth veto), whenever the card's reads are not one sequential pass (`CardReads`), and
whenever the title does not rewrite it every frame; the mapped branch that is left is only the
small, rewritten-every-frame, read-once case, which is not this path. At the title's create
call:

- a `DEFAULT`-heap buffer of `len` rounded up to 64 KiB, in
  `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE` (the state the draws want);
- `dirty = Whole`, so **the first frame's prelude uploads the whole resource once** — one path,
  not a special case at creation. The buffer's contents before that first upload are never read
  by the card, so they need not be initialised;
- the title range `[start, start + len)` is registered with the watch (2.1), and the memory it
  came from must be write-watchable.

What is deliberately *not* here: a CPU-side copy, a "before" twin, a snapshot, a hash buffer.
Each of those is a thing that has to be maintained per frame, and S1's claim is that this
resource needs none of them. Two cases leave this path and are decided at creation:

- `Writer::Both` (the title and shaders write it): out of S1. The caller must not choose
  `Home::VideoMemory` for it, because S1 cannot see what the shaders write; it takes
  `Home::Mapped` until the copy-back path exists, and a counter says how many resources took
  that branch, so the cost of not having it is visible rather than assumed away.
- `Writer::Card`: not this path at all — the card writes it in video memory and no upload
  happens (`Usage::heap()` already says `Default`/`Readback`).

`victory2-mem`'s existing promise that **no usage needs a copy a frame** (`copied_a_frame`,
pinned by `no_usage_needs_a_copy_a_frame`) is narrowed by this: a title-written resource in
video memory now has **a copy of the bytes the title wrote, and no others**. The test must be
changed to say that — it is the one place where S1 changes a rule the layer already stated, and
it must be a conscious edit, not a surprise later.

## 2. Where the dirty ranges come from

### 2.1 The source: the kernel's write watch

The title's stores are plain stores; no call of ours runs when they happen, so a "per-resource
dirty bit" cannot be *set* by the title. The only cheap, exact source is the page-bit array the
kernel keeps for memory allocated with `MEM_WRITE_WATCH`: `GetWriteWatch` returns the pages
written since the last ask and — with `WRITE_WATCH_FLAG_RESET` — clears their bits. The first
layer's wrapper is `kernel_written` (`watch.rs:261-319`); it is one call and it answers in 4 KiB
pages, whatever unit we fold them into.

The new layer's shape, in `victory2-dev` beside the device (it must allocate the memory, so it
cannot be a pure rule):

```rust
/// A title range we can ask about. `None` from `take`: not write-watchable.
pub struct Watch { base: *mut u8, len: usize }
impl Watch {
    pub fn take(&self) -> Option<Vec<u64>>;   // reservation-relative 4 KiB page numbers, ascending
}
```

and in `victory2-mem`, with no device and its own tests (the pattern of the other six crates):

```rust
/// The pages of one resident, as this frame's ask reported them.
pub struct Pages { base_page: u64, pages: Vec<u64> }
impl Pages {
    pub fn runs(&self) -> impl Iterator<Item = (u64, u64)>;   // (offset, len) in bytes, ascending, merged
    pub fn any(&self) -> bool;
}
/// What to send for one resident this frame.
pub enum Upload { Nothing, Runs(Vec<(u64, u64)>), Whole }
pub fn plan(len: u64, dirty: &Pages) -> Upload;   // Whole at or above WHOLE_ABOVE of the resource
```

**One ask a frame, not one a range.** The old layer asks per refresh range — 19,623 refreshes a
frame, and its write-watch asks alone are 4.5 ms of a 57.6 ms frame (frame line, team brief).
Asking per resource would be 3,500 kernel calls a frame (`host.rs:13772`); asking per
reservation is a handful. So: one ask per watched reservation covering the frame's read set,
then a merge walk of two sorted lists — the pages the kernel returned, and the residents sorted
by start page — to put each page in its resident. O(pages + residents), no lookup table, no lock.

Pages are clipped to each resident (`[start, len)`) and the run is rounded **out** to 4-byte
offsets, because `CopyBufferRegion` needs both offsets dword-aligned — the shape to verify on
the device, not to assume (see §8).

**Measured: what one ask costs, and what prices it.** The probe is device-free, so it is a
`cargo test -p victory2-s1 --lib watch::probe -- --nocapture` away: 40 samples each, one ask
through `Watch::take_result` over a 2 GiB reservation (524,288 pages of 4 KiB, committed with
`MEM_RESERVE|MEM_COMMIT|MEM_WRITE_WATCH`), `watch.rs::probe::one_ask_a_reservation_costs_this_much`:

| what was written before the ask | median | p95 |
|---|---|---|
| nothing (the range's own walk) | **1,048 µs** | 1,175 µs |
| one page | 1,084 µs | 1,199 µs |
| 1,000 pages scattered | 1,899 µs | 2,016 µs |
| 9,000 pages scattered (a heavy frame: 7,123 measured below) | **2,881 µs** | 3,070 µs |
| 9,000 pages adjacent | 2,207 µs | 2,342 µs |
| 32,000 pages adjacent | 3,566 µs | 4,143 µs |

(`E:\vt\t59-cost.log`, 18 tests green; a second run read within 6%: 989 / 1,811 / 2,787 µs.) And
with the pages held at 1,000 and the range grown, the ask is a straight line in the **range**:
0.30 µs at 64 KiB, 3.4 µs at 4 MiB, 42 µs at 64 MiB, 168 µs at 256 MiB, 867 µs at 1 GiB,
1,728 µs at 2 GiB, 3,213 µs at 4 GiB — **0.6–0.8 ns a KiB watched**, about 2–3 ns a 4 KiB page
(`watch.rs::probe::the_ask_scales_with_the_range_and_the_pages`). So the ask is priced by **how
much is watched, not by how much was written**: a 2 GiB reservation is 1.73 ms with 1,000 pages
written (and 1.05 ms in the table's "nothing" case, where the reservation was never written at
all — not the state the title keeps its memory in), and each page it names adds about 115–220 ns.
A refused asking (a physical-page view) costs 0.50 µs median, so the layer's ~248 refused askings
a frame are 0.12 ms, not its 3.7 ms.

At the layer's own asking line — 1,772 MB a frame over 315 askings, 7,123 pages named, measured
in the 200 s run below — S1's **one** ask over that memory is therefore ≈1.4 ms (the walk) plus
≈0.8–1.5 ms (the 7,123 pages, at 115–220 ns each) ≈ **2.3–2.9 ms a frame** (the table's 2 GiB
9,000-page case, the closest shape measured, is 2,881 µs), against the 3.70 ms the first layer
paid for its 315 asks over the same memory. That is 20–25% of the 11.4 ms stage S1 removes
(§7.2), and it does not grow with the bytes written. The corollary is a bound this design must
keep: watching the whole 24 GB working set in one reservation would be ≈19 ms a frame, so the
watched range is the frame's read set — the residents S1 covers — never the working set. And the
saving from joining 315 asks into one is ≈0.8–1.4 ms, not the order of magnitude the call count
suggests: what the ask costs is the pages the kernel walks, and both shapes walk the same ones.

**Measured in the game, beside the layer's own ask.** Until t58 the source was proven by the
device-free probe only: `victory.exe` did not link `victory2-s1` at all, so `VICTORY2_S1_WATCH`
had no consumer and t59 had to use the layer's `kernel_written` as a proxy. It is now linked
(`victory-gpu`'s `diagnostics` feature, `crates/victory-gpu/src/s1watch.rs`): before every ask the
first layer is about to make, S1's `Watch` peeks the same range — flags 0, so the bits are left
for the layer's own resetting ask — and one line a frame prints the two answers side by side
(the switch is v0's own, `VICTORY2_S1_WATCH=1`; off unless given, and then no peek is made and no
line is printed) (`E:\vt\t58-s1-heavy.err`, a 250 s run whose heavy window is the last 194 s,
1,400–5,100 draws a frame, 4–17 fps):

| per frame, all threads | median | note |
|---|---|---|
| peeks / of them refused | 584 / 262 | the same 262 the layer's own ask is refused for (`ERROR_INVALID_PARAMETER`: section views, §8 item 6) |
| successful asks (S1 / layer) | 322 / 322 | the same call sites, so the same count |
| 4 KiB pages named (S1) | 7,153 = 27.9 MiB | |
| the same pages in 64 KiB copies (the layer's unit) | 772 pages = 48.2 MiB | what the layer's 64 KiB rounding costs against S1's 4 KiB |
| 4 KiB pages the layer named | 7,408 | 3.4% more: writes that land between the peek and the ask |
| peeks that disagreed | 0 (75 of 101,683 over the run = 0.07%) | always missing pages on S1's side (30,494 = 2.5%), **never** a page S1 named and the layer did not |
| peek cost | 2.97 ms (5.3 µs a peek) | against 2.70 ms for the layer's 322 askings over 1,795 MB |

So the design's source is the layer's source on the title's real memory: same pages, same refusals,
and a refused peek or ask costs nothing either way. The saving is the joins the layer cannot make
(one ask a reservation), not a cheaper call: S1's peek prices like the layer's ask, 5.3 µs against
5.0–11 µs at these ranges, and 2.97 ms against 2.70 ms a frame. But that also puts a ceiling on
the join: the layer's 1,795 MB is asked in 322 calls a frame for 2.70 ms, where the design's one
ask over the same memory is the 2 GiB row above, ≈2.3–2.9 ms (1.7 ms of walk and 0.6–1.2 ms of
pages). So on this run the join is worth **at most ≈0.4 ms a frame, not the 0.8–1.4 ms §2.1
estimated**: the per-range asks are already close to the one-ask price at these ranges, which are
5.6 MB each, not the 8 MiB `AHEAD_GAP` cap. §8 item 2 carries the correction.

**Measured: the join, one binary, three runs.** `VICTORY2_S1_JOIN=1` was built to answer one
question — whether asking once a reservation beats asking once a range — and t62 answered it on the
title. One binary throughout (`E:\vt\t62\victory.exe`, sha256 `fa96b92e6fda59a6…c1b8aed`, built
`cargo build --profile diag -p victory --features diagnostics` from `da4c6a6` plus this
section's two reporting fixes), one 220 s scene window with the same key script
(`VICTORY2_S1_WATCH=1`, `VICTORY2_S1_CPU=1`, `VICTORY2_S1_SLOW_US=1000`,
`VICTORY_KEYS=22:Enter,34:Enter,46:Enter,62:Enter,82:Enter`), three runs: the join off, the join on
at its 64 MiB cap, and the join on with the cap raised to 4,096 MiB so that the big reservations
are joined at all. The heavy stretch is the windows whose ranges cover 1,000 MB a frame or more
(153, 151 and 153 windows of 201, 199 and 201); the layer's own asking line is the same in all
three (323, 316 and 309 askings over 1,791, 1,760 and 1,735 MB), so the scene window matches.

| per frame, all threads | join off | join on, 64 MiB cap | join on, 4,096 MiB cap |
|---|---|---|---|
| kernel asks | **597** (p95 664) | 474 (510) | **159** (206) |
| ranges answered from a joined ask | — | 8 | 311 |
| ranges asked apart (no reservation, two, or above the cap) | — | 459 (97%) | 150 |
| MB the ranges cover | 2,323 | 2,296 | 2,291 |
| MB a joined ask walked | — | 8 | 314 |
| peek cost, the kernel's time | **2.90 ms** (p95 3.50) | 2.70 ms (3.40) | 1.40 ms (3.00) |
| µs a peek | 5.00 (p95 5.70) | 5.70 (6.80) | 8.70 (17.90) |
| the layer's own ask, same windows | 323 askings, 2.60 ms | 316, 2.70 ms | 309, 3.20 ms |
| pages S1 named / the layer named (4 KiB) | 7,757 / 7,877 | 7,545 / 7,773 | **16,680 / 7,872** |
| peeks that disagreed (DISAGREED) | 9 windows of 153, ≤1 a frame | 13 of 151, ≤1 a frame | **124 a frame** |
| pages only S1 named (ONLY_S1) | **0** | **6, in 1 window of 151** | **12,190 a frame, every window** |
| pages only the layer named (ONLY_LAYER) | 49 | 62 | **3,096 a frame** |
| age of a joined answer when a range is served from it | — | 467 ms | 499 ms |
| peeks over 1 ms | 14 | 34 | 374 |

Three readings decide it, in this order.

**At its own cap the join barely engages.** 97% of the ranges fall in reservations above 64 MiB, so
459 of 474 asks a frame are still asked a range and the join answers 8 of them, walking 8 MB of the
2,296 MB the ranges cover. The 0.2 ms between 2.90 and 2.70 ms is not the join: two runs of the
same shape differ by more than that, because the scene varies frame to frame (the 17-64 KiB bucket
alone moved from 233 to 133 asks a frame between these runs). What the join can save here is
bounded by the 8 ranges it answers instead of asking: at the 1.3-1.6 µs an ask those sub-MiB ranges
cost, that is ≈12 µs a frame — 0.4% of the 2.9 ms — and the 5 joined asks that replace them are not
free either.

**Widening the cap so the join engages breaks the page set.** At 4,096 MiB the same binary walks
314 MB a frame instead of 2,291 and the kernel's time falls to 1.40 ms — but it names 12,190 pages
of 4 KiB a frame that the layer did not, and **misses 3,096 a frame that the layer did**. The first
is wasted copying; the second is a byte the title wrote that S1 would not send, which is the one
failure §5 forbids. The cause is the answer's age: the joined answer is kept until the frame line,
so a range served from it is answered from an ask 499 ms old, and the layer has reset those pages
several times since. The default-cap run is not clean either — 6 pages only S1 named, in one window
of 151 — which is the same defect at a smaller scale, and it is why the bottom line "ONLY_S1 must
be 0" **is not met by this implementation**.

**A join cannot walk less than the ranges it replaces, and here it walks more.** A range is part of
the reservation it is asked in, so an ask a reservation over one frame's ranges walks at least the
bytes those ranges cover and at most the bytes of every reservation they fall in. The census prints
both figures: 2,275 MB and 3,458 MB a frame, over 118 reservations and 10 frames a window
(`E:\vt\t62\a-off.err`). A per-frame join therefore walks **between +0% and +52%** of what the
per-range asks walk now — not a saving, only the same walk redistributed. What makes the middle
column's 8 MB and the third column's 314 MB small is not the join: it is that the implementation
keeps the answer for a whole window and so asks once a second instead of once a frame, and that is
exactly where the 467 ms age comes from. It is not a shape the design allows (this section's "one
ask a frame", §4.3's ordering).

**So: not worth it.** At the cap where it keeps the page set the join answers 8 ranges a frame, ≈12 µs
of a 11.4 ms stage, and the version that would save real time stops being the layer's page set. It
cannot do better than 0 in principle either: a join a frame walks at least the bytes its ranges
cover, so there is no saving to find there, only a redistribution of the same walk. The direction
that pays is the other one: **ask less, not ask merged.** 142 of the ≈520 asks a frame the price
line accounts for are ranges of 1 MiB and over, and they carry 2,225 µs of the 2,728 µs — **82% of
the peek time** — while the 376 asks under 1 MiB carry 503 µs, 18% (`E:\vt\t62\a-off.err`: 88.1
asks × 7.21 µs at 1-8 MiB, 44.0 × 22.36 at 8-64 MiB, 9.4 × 64.44 above 64 MiB against 233.3 × 1.25,
65.5 × 1.31 and 77.7 × 1.62 below; the line's median window is 597 asks and 2.90 ms, the buckets
are means over windows). Cutting the big asks — asking only the ranges this frame reads, and
leaving a range alone when the title has not written to it — removes time in proportion to the
bytes it stops walking. Merging them cannot, because the merged walk is a superset of the split one.

Two reporting bugs these runs found in `s1watch`, both fixed with them: the line priced a peek as
`per_frame_ns / window_total_asks`, the true price divided by the window's frame count (it read
0.60 µs where a peek cost 5.00 µs), and the census divided a window's *set* of reservations by the
frame count, which made a join read 82% cheaper where the honest bound is up to 52% dearer.

**Measured: asking less — the read set, and what it is worth.** t62 left the direction "ask fewer
ranges, not merged ones" as the one that pays (the paragraph above). So it was built and priced on
the title: `VICTORY2_S1_ASK=read-set` asks only the parts of the layer's span that the frame reads,
`=chunk` rounds those parts out to the 1 MiB chunks the first layer already counts dirt in
(`watch.rs::CHUNK_PAGES`), and unset asks the layer's span, as t62 did. **The read set is the
copies' refresh ranges**, and it does not need to be guessed: the asking line tells it to
`s1watch` before each ask (`crate::s1watch::note_reads`, called from `watch.rs`'s `ask_ahead` with
its page ranges and from `writes` with the range it is about to ask about). That is where a frame's
read set *is* in this layer: the ranges the first layer is about to read from title memory are the
ranges its copies' refreshes cover, and the layer holds no per-range descriptor binding to narrow
them further (§8). One binary (`sha256 f20b188b…6221f3`, `E:\vt\t63\victory.exe`), the settings of
t62's runs, one 220 s window with the same key script, four runs: the span twice (A, A2 — the
run-to-run spread), the read set (B), the chunks (C). The layer's own asking line is the scene
control, since no shape of S1's peek changes it: 327-331 askings over 1,839-1,856 MB, 2.80-3.20 ms
in all four.

| per frame, all threads | A spans | A2 spans | B read-set | C chunk |
|---|---|---|---|---|
| S1's kernel asks | 567 | 573 | 712 | 611 |
| MB S1 asked | 2,312 | 2,344 | 2,175 | 2,215 |
| S1's peek cost, median (p95) | 3.30 ms (4.50) | 2.90 ms (3.70) | 2.80 ms (3.70) | 2.80 ms (3.60) |
| µs an ask | 5.80 | 5.10 | 3.90 | 4.60 |
| S1's cost / the layer's cost, same window | 1.06 | 1.04 | 0.94 | 1.00 |
| ONLY_S1 (pages) | **0** | **0** | **0** | **0** |
| ONLY_LAYER (pages, median) | 128 | 72 | 77 | 67 |
| windows that disagreed | 14 of 87 | 1 of 52 | 7 of 123 | 14 of 109 |
| the layer's pages outside the read set (not compared) | — | — | 348 | 199 |
| the layer's spans S1 was asked about | — | — | 610 of 2,347 MB | 576 of 2,323 MB |
| of it asked / not asked | — | — | 2,181 MB (−7%) / 166 MB | 2,213 MB (−5%) / 110 MB |

and the two buckets the task set, which is where the money was said to be:

| per frame, mean of the heavy windows | A | A2 | B | C |
|---|---|---|---|---|
| under 1 MiB: asks / MB / ms | 402 / 74 / 0.63 | 411 / 77 / 0.48 | 521 / 100 / 0.62 | 444 / 102 / 0.56 |
| 1 MiB and over: asks / MB / ms | 170 / 2,249 / 2.82 | 170 / 2,271 / 2.56 | 196 / 2,081 / 2.27 | 171 / 2,112 / 2.37 |
| the big ones' share of the peek time | 82% | 84% | 79% | 81% |

Three readings, and they decide the direction.

**The read set is the spans: the merge wastes 5-7%, not 20 or 50.** Asking only the read parts
walked 2,181 MB where the spans walked 2,347 (read-set), and 2,213 of 2,323 (chunk) — so the whole
of what "ask only what the frame reads" can save at this seam is those 5-7%. The reason is that
`ask_ahead`'s pieces are the copies' refresh ranges, which are already megabytes each: 5,282 of
them merge into 610 spans, and the 8 MiB `AHEAD_GAP` between them adds only the little that is
left. The saving is where the task expected it — entirely in the 1 MiB-and-over bucket (2,249-2,271
MB down to 2,081-2,112, so −7% of its bytes, while the under-1 MiB bucket's bytes do not move) —
but it is 7%, not 82%: the big asks are big because the read set is big, not because they are
wasteful.

**Splitting a span costs asks, and an ask has a fixed price.** The read-set shape asks 712 times
where the span asks 567 (+25%: 610 spans cut into 716 parts), the chunk shape 611 (+8%). An ask's
fixed cost is what decides whether that is worth it, and it is measurable without the game: one
`Watch::allocate` of 32 MiB, ten 64 KiB pages written 3 MiB apart, the same binary
(`s1watch::tests::a_read_set_peek_is_priced_by_the_bytes_it_asks`, printed not asserted) — 20.2 µs
for one ask over the span (0.62 ns a KiB) against 14.4 µs for ten asks over 640 KiB (22.5 ns a
KiB). So an ask costs ≈1.3 µs whatever its size, and cutting a span into parts pays only where the
gap it removes is worth more than 1.3 µs of walk — about 2 MB. The layer's 8 MiB `AHEAD_GAP` is
where it is because of that trade, and the shapes move along it: fewer bytes, more calls, and the
two nearly cancel.

**So it is not worth it either — the ceiling is 7% of the peek line.** The absolute peek cost fell
from 3.30 / 2.90 ms (the two span runs) to 2.80 ms (read-set) and 2.80 ms (chunk), and the ratio to
the layer's own ask from 1.06 / 1.04 to 0.94 / 1.00. The two identical baseline runs are 0.4 ms
apart, so the absolute difference sits inside one run's spread; the ratio removes the scene and its
two baseline runs agree to 2%, which is why 0.94 is the number to quote — and one run a shape
cannot separate a 10% ratio from a 2%-a-run wobble, so a second run of each shape is what would
settle it (§8). Even if the whole 10% is real, it is 0.3-0.4 ms of the 57.6 ms frame — 0.6% — and
the accounting says why: 7% fewer bytes is ≈0.1 ms of walk and ≈0.05 ms of pages, and 145 more asks
at 1.3 µs is ≈0.19 ms, which is a wash before any noise. **Neither shape is the money**, and no
shape of this seam can be: the walk is the read set, the read set is the copies' ranges, and the
1 MiB-and-over asks are those ranges. To walk less, the read set would have to be *narrower than
the copies' ranges* — what the card actually reads of each of them (a vertex buffer's view, a
texture's mip) — which this layer does not carry per range (§8, "still to verify" 2). The other way
to walk less memory for the same answer is a dirty set finer than the range that can be carried
from ask to ask (the first layer's `chunk_dirt` measures that shape and nothing builds it), which
is the chunk hint the task names: it can only be sound if the bit it carries is *known clean*, and
the only such bit the kernel gives is the one its own resetting ask clears.

The correctness line held in every window of all four runs: **no page only S1 named (ONLY_S1 = 0 in
371 heavy windows)**, and the layer's pages outside the read set (348 and 199 a frame) are counted
apart in the line, never as pages S1 missed — a page the frame does not read is not a page an
upload may miss. The per-ask comparison inside the read set stayed clean too: ONLY_LAYER 67-128
pages a frame, the same band as the span runs, and its disagreements are the writes that land
between the two calls (7-14 windows of the run, as before). The switches stay off
(`VICTORY2_S1_ASK` unset = the layer's span), and the shape is measured, not recommended.

### 2.2 Granularity: 4 KiB copies, 64 KiB accounting, 1 MiB as a hint only

The kernel answers in 4 KiB. The question is the unit we **copy** and the unit we **count**.

| unit | commands for 42 MB written | bytes actually sent | where it fails |
|---|---|---|---|
| **4 KiB** (copy unit — chosen) | ≤ number of pages touched, after merging adjacent pages | the written bytes plus up to 4 KiB per run boundary | rounding: a run that covers 8 bytes of a page sends 4 KiB; measured cost of this is the first number to take (2.4) |
| 64 KiB (the first layer's page, `watch.rs:33-36`) | 16× fewer | up to 16× the written bytes for scattered writes | measured: "29 MB a frame written so were most of 114 MB copied" (`watch.rs:54-59`) — a 3.9× inflation |
| 1 MiB (`CHUNK_PAGES = 16`, `watch.rs:38-39`) | 256× fewer | up to 256× | only usable as a hint ("does this 1 MiB have anything at all"), never as a copy unit |

The first layer folds the kernel's 4 KiB into 64 KiB because *its checks* walk pages and finer
units "made the checks of the world's big buffers cost more than the copies they saved"
(`watch.rs:33-36`). S1's check is one ask plus a merge walk, so the reason to fold is gone, and
the reason **not** to fold is measured: 64 KiB cost 3.9× the bytes. Copy 4 KiB runs; report
64 KiB if a coarse number is wanted; use 1 MiB only as the chunk hint the first layer already
has (`chunk_last`, `watch.rs:41-44`).

**The accounting unit is free, the ask unit is not.** Folding the kernel's 4 KiB answer into
64 KiB for a report is a merge over the page list the frame already holds — no second ask, no
second walk (the first layer's fold costs it nothing either; its expense was the checks, not the
fold). What must *not* be folded is the ask: one ask per 64 KiB page is the old layer's shape
(315 asks over 1,772 MB still cost it 3.70 ms a frame, and one ask over the same memory is
≈2.3–2.9 ms; §2.1), while 4 KiB copies are what the ask already gives. So: 4 KiB copies,
64 KiB accounting, one ask a reservation.

The fresh run (§2.4, `E:\vt\t59-watch.err`) measures the inflation the copy unit pays, on the
same counters t55 used: the kernel named 7,123 pages a frame = **29.2 MB** against **13.3 MB** of
changed dwords — **2.2× at the ratio of medians, 1.87× summed over 181 per-frame ask lines**
(2.05× the median of the per-line ratios) — while the first layer's own 64 KiB-page rounding sent
4.14× (summed `SEND[0]/SEND[2]`) of the changed bytes. That is the 4 KiB unit's price, and it is
the number §2.4 tells v0 to print for itself.

**Verdict on §2.2's granularity.** The monitor supports it: the kernel answers in 4 KiB, so a
4 KiB copy unit costs nothing extra, and the 64 KiB accounting unit is a fold over the list that
is already in hand. Two conditions come out of the measurements: the ask stays one per reservation
and the watched range stays bounded (≈2 GiB is 2.3–2.9 ms a frame, 24 GB would be ≈19 ms), and the
4 KiB unit's price is the ~2× page rounding above, not the first layer's 4.4× (which is its 64 KiB
fallback, not its granularity).

### 2.3 The per-resource structure is a consumer, not a source

There is no `resident.dirty: bool` that a write sets, for the reason in 2.1. What exists per
resident is only what the gather produces for the current frame:

- `base_page` (the resident's first page), and the pages this frame's ask returned inside it,
  in ascending order as the kernel returned them — one `Vec<u64>` per frame in an arena, with
  per-resident spans into it. No bitset over the whole resource, because a sparse write to a
  1 GiB resident must not cost a 32 KiB scan.
- `whole: bool` set at creation, and again when `plan()` says `Whole`.

There is no lock on this path: the gather and the upload run on one thread (ours), and the
title's thread never touches it. The first layer needs two locks and a linear `contains` per
range (`host.rs:13804-13808`) because several submission threads ask and note into one journal
and a page can be shown at several addresses. S1 has one asker, one writer and one consumer,
and the kernel's own answer is already deduplicated and ordered.

### 2.4 The sources that exist, and what each costs and breaks

| source | cost | failure mode | used by |
|---|---|---|---|
| `GetWriteWatch` over `MEM_WRITE_WATCH` memory | one kernel call per reservation + a walk of the pages written; no per-byte work | memory not watchable → the call fails, and the fallback must be `Whole`; a write between the ask and the memcpy is caught next frame (never lost) | **S1, primary** |
| read-only guards + a vectored handler (one fault per first write per page) | a protection change and a fault per page per frame; the first layer measured "94 ms a frame of all threads' time … most of it waiting" for ~1,500 asks (`watch.rs:896-900`) | a fault outside the handler, or a page shown at several addresses (aliases) — the first layer's whole `cover`/`open` machinery (`watch.rs:1900-2082`) | not in S1; it is the path for physical-page views |
| none: upload the whole resident | one memcpy of `len` + one copy | correct, but pays the whole resource for one changed byte | the `Writer::Both`/unwatchable fallback, and `VICTORY2_UPLOAD=whole` |

The one that must be measured before it is built is the *inflation* of the page source: with
42.1 MB of changed bytes arriving as 97,853 runs of 451 bytes (`shadow.rs:662-668`,
`host/send.rs:44-53`, `VICTORY_SEND_GAP=0`), page rounding sends every page a run touches. The
first layer already counts both halves — `SEND[0]` bytes sent against `SEND[2]` bytes changed
(`shadow.rs:4870-4875`) — so the number exists today for the cost of reading a counter. What those
two are, exactly: `SEND[0]` is the ranges a refresh takes, which `by_parts` has already cut to the
4 KiB parts the write watch named (`shadow.rs:2987`) and which keep whole 64 KiB pages where the
journal has no part for the page at all (`watch.rs:85-90` answers `u16::MAX`); `SEND[2]` is the
dwords that differ, the same comparison `VICTORY_SEND_CHANGED=1` sends up.

**Measured**, with the diff on and thrown away (`VICTORY_SEND_MEASURE=1`, `shadow.rs:2402-2449`;
one 200 s run, Series X console, the launcher's variables, heavy scene 2,600–3,700 draws a frame at
3–17 fps; `E:\vt\t55-split.err`): `SEND[0] / SEND[2]` on the heavy window is **5.03×**
(3,742 MB sent against 744 MB changed, summed over 59 frame lines; 3.26× the lowest frame, 6.75×
the highest). Where the 5× comes from matters more than the number:

| part of `SEND[0]` | of 56.0 GB sent | what it is |
|---|---|---|
| whole 64 KiB pages the journal has no part for | 51.2 GB (91%) | the first layer's fallback; S1 asks the watch per reservation and has no such history |
| 4 KiB parts the journal names | 4.4 GB (8%) | what a watch-granular upload would send, and it is 0.4× of the changed bytes |
| pages the copy never held | 0 | — |

So at the watch's own page the inflation is not 5×: the changed bytes fill 4 KiB pages at **1.38×**
(`SEND[2]` rounded to the pages that hold it), and the kernel's own count of pages written was
7,300–9,800 a frame (28–38 MB) against 9–19 MB changed, i.e. **1.5–4×** — an upper side, because
that count is over the whole 1.8 GB asked and not only over the copies on the card.

**Re-measured** on a second heavy run (§8 item 1's log, `E:\vt\t59-watch.err`: 204 s of heavy
scene, draws/frame median 2,109, 10.2 fps, `VICTORY_SEND_MEASURE=1` on, 181 per-frame ask
lines): the kernel named 7,123 pages a frame (**29.2 MB** at 4 KiB) against **13.3 MB** of changed
dwords — **2.2× at the median, 1.87× summed** — and the first layer's own counter was 4.14×
(`SEND[0]/SEND[2]`, 11,779 MB against 2,842 MB) while its measure lines were 4.40×
(140,439 MB sent against 31,934 MB changed), of which **90.2%** (126,701 MB) was the whole-64 KiB
fallback and the 4 KiB parts the journal names were 0.39× of the changed bytes. Same shape as
t55's 5.03×, a second time, with the same warning: 91% of the counter is the fallback, and at the
watch's own page the inflation is ~2×, not 5×.

That answers the question the design set itself:

- if `SEND[0] / SEND[2]` is near 1, the writes are dense and 4 KiB is right;
- if it is 3–4×, the writes are scattered and S1 needs the hybrid in 5.4 (watch for *which*
  pages, a 4 KiB diff inside each dirty page) before it can claim a win.

By the counter it is 5.03×, above the band. But 91% of that counter is the fallback, and on the
watch's own answer the ratio is 1.4–4× with 2× typical. So the hybrid is worth about a factor of
two on the bytes uploaded, not four, and 4 KiB as designed is the version to build first: v0 must
print *its own* counter — the pages its asks name against the bytes that changed — because
`SEND[0] / SEND[2]` measures how the first layer takes its pages, not how scattered the writes
are. The hybrid is a change inside `plan()` (the page list it already has, then a diff per page)
and stays the next step if v0's counter comes back above 3×.

### 2.5 What this deletes from the stage

| the first layer's work | why S1 has none of it |
|---|---|
| `declared_writes`: walk 34,500 steps a submission to find 637 declared ranges (`host.rs:14115-14117`) | no shader writes on this resource; no declared ranges to find, no compare to build |
| `picked::declare` over the picked ranges | same |
| the `CardRange` loop, 1 `card_span` per declared range (`host.rs:5808-5836`) | the plan is the dirty runs, already in order from the kernel |
| `Shadow::writing` per range: 1–2 locks + a linear `contains` (`host.rs:13804-13808`, `shadow.rs:3477-3497`) | one asker, one consumer, ordered pages |
| the dword diff over refreshed pages (`shadow.rs:4834-4881`) | the kernel says which pages, not which dwords — and page rounding is the price (2.4) |
| `nothing_new` / `chunk_dirt` pre-checks per range (`watch.rs:760-834`) | the gather only visits pages that are dirty; there is nothing to pre-check |

## 3. The shape of one upload

### 3.1 Chosen: one prelude list a frame, one `CopyBufferRegion` per run

Per frame, per resident with something to send:

1. take the frame's staging slot (see 4.3) and memcpy the runs into it, title memory → `Map`ped
   slot, one `copy_from_slice`-shaped memcpy per run (or one per resident when the runs are
   contiguous in the slot — the slot packs them);
2. record into the frame's **prelude** list: `ResourceBarrier` `[NON_PIXEL_SHADER_RESOURCE →
   COPY_DEST]` for each resident first touched this frame (one array call), then
   `CopyBufferRegion(resident, dst, staging, src, len)` **per run**, then
   `ResourceBarrier` `[COPY_DEST → NON_PIXEL_SHADER_RESOURCE]` for those residents (one array
   call);
3. `Close`, and submit `prelude` then the frame's own lists in one `ExecuteCommandLists`, then
   `Signal(fence, F_N)`.

Why this shape:

- **One list a frame, not one a resource or one a range.** The submission is the expensive unit
  (a submission and its fence); recording is the cheap one. One `Reset`/`Close`/`Execute` pair a
  frame is the floor.
- **One `CopyBufferRegion` per merged run, not per page.** Adjacent dirty pages are one run and
  one command; a 42 MB contiguous rewrite is one command.
- **No gap-joining in v0.** The first layer joins runs within 32 bytes (`VICTORY_SEND_GAP`,
  `host/send.rs:44-54`) because its runs are 451 bytes and the join trades ≤32 bytes for one
  fewer piece of work. A run from a page source is ≥4 KiB, so a 32-byte join would add bytes
  for a command saved once per 4 KiB — keep the switch, default 0
  (`VICTORY2_UPLOAD_GAP=0`), and let the run count say whether it pays.

### 3.2 The shapes rejected, and why

| shape | why not |
|---|---|
| one `CopyBufferRegion` per 64 KiB page | 16× the commands for the same bytes; nothing to gain over merging (`watch.rs:33-36`'s folding exists for checks, which S1 does not do) |
| one region spanning the whole resource | the staging buffer would have to hold the whole resource with the unchanged holes current = a full second copy of it, which is exactly the duplication `state.md:55-57` blames for the 24 GB working set; and the holes would be copied as stale bytes |
| one `ExecuteCommandLists` per range (or per resident) | submission and fence per call dwarf recording; the first layer's prelude is one list per submission for the same reason (`host.rs:5672-5780`) |
| runs ≤256 bytes as offset/value pairs, as `send::take` does (`host/send.rs:239-298`) | that shape exists because the dword diff makes thousands of tiny runs; from pages there are none |

### 3.3 Expected command counts

The page source puts a ceiling on the range count that the dword source cannot: **runs ≤ pages
touched**, and for a 42 MB rewrite of a 42 MB span that is at most 10,752 pages before merging.
The old layer's 97,853 ranges are dword runs of 451 bytes and cannot occur here; the range count
is decided by how the title's writes are laid out, not by the diff.

| frame | runs | `CopyBufferRegion` | barrier calls | `Execute` |
|---|---|---|---|---|
| v0: 4 MiB resident, one 4 KiB page written | 1 | 1 | 1 array (2 barriers) | 1 |
| a page written every frame in a 4 MiB resident | 1 | 1 | 1 array | 1 |
| heavy frame, 42 MB written densely in ~3,500 buffers | ≈ number of written buffers (≤ 3,500) | same | ≤ 2 arrays | 1 |
| heavy frame, 42 MB written in 7,346 dword runs (old default gap) | ≤ pages touched (≤ 10,752, typically fewer) | same | ≤ 2 arrays | 1 |
| heavy frame, 97,853 dword runs (gap=0) | cannot exceed pages touched; realistically the same pages, coarser | same | ≤ 2 arrays | 1 |
| creation, or ≥3/4 of a resident dirty | 1 | 1 | 1 array | 1 |

Recording N `CopyBufferRegion`s is the one cost that grows with the range count; the first layer
pays two locks and a linear search per *declared* range **on top of** recording, which is why
its count hurt. S1's count is the pages the title wrote, and nothing else. (Recording cost per
call is not separately measured; it belongs in the first frame's four timers, §6.4.)

### 3.4 The whole-resource threshold

`plan()` returns `Whole` when the dirty pages cover at least `WHOLE_ABOVE` of the resource —
the same 3/4 threshold `victory2-desc` uses for descriptor tables
(`victory2-desc/src/lib.rs:26-55`), for the same reason: above it, one range copy is cheaper
than many single copies, and the rule is a threshold rather than a guess. `Whole` also caps the
page-rounding inflation at the resource's size: a resource that is written all over costs one
command and one resource-sized memcpy, never `pages × 4 KiB` more than itself.

## 4. Joining S2's lane

### 4.1 Who does what

`victory2-lane`'s `Backend` has two calls on our side: `begin(&frame)` — called on our thread,
never the title's — and `wait_one()`, called only when the lane is full
(`victory2-lane/src/lib.rs:28-36`, `69-85`). S1 lives entirely in `begin`:

- **prepare side (ours, in `begin`)**: take the pages, plan, memcpy, record the prelude, record
  the frame's own lists, submit prelude+lists, signal the frame's fence;
- **submit side**: no S1 work. The queue is the ordering; nothing waits on the submit thread.

The frame description S2 hands to `begin` carries the **read set**: each resident and byte range
the frame's commands bind. S2 records commands anyway, so appending `(resident, range)` to a
per-frame vector while doing so is one push per command — the same order of cost as the first
layer's `Batch::add` (20–30 ns a call, `add_bench`, `host.rs:14138-14291`). S1 v0
does not need the read set (it uploads whatever is dirty); v1 uses it to skip residents the
frame does not read. Correctness never depends on it: uploading a superset is still correct.

### 4.2 What the submit thread waits for: nothing new

D3D12 executes command lists on a queue in submission order, so frame N's prelude — and its
copies — run **after frame N-1's lists**, which are the last thing that may still be reading
the same video memory. The copy-into-a-resident hazard (overwriting bytes a previous frame's
draws are still reading) is therefore closed by the queue's order, with no fence and no wait.
The frame's lists run after the prelude by the same rule, so the draws read the bytes the
prelude put there.

The only wait is the **staging ring**: the slot for frame N must not be reused until the fence
value behind frame N's copy has been observed. That is the lane's own completion fence, at the
value it already signals (`F_N`); the prepare thread waits for `F_(N-capacity)` only when it
needs the oldest slot, which is the same event as `wait_one()` and is already the wait the lane
reports (`Took::Waited`, `victory2-lane/src/lib.rs:38-45`). No additional fence, no additional wait, and no wait
on the title's thread.

### 4.3 N frames in flight: one take a frame, upload in that frame

The dirty set is taken once per frame and uploaded in that frame's prelude. It is **not**
deferred to a later frame: deferring would let this frame's draws read the previous bytes when
the title has already written the new ones, and it would need the set held across frames for no
gain. The staging ring has `capacity + 1` slots, each `slot_bytes` large, and the total is
counted in the frame's memory report (worst case `capacity + 1` × the frame's dirty bytes;
`capacity = 2` at 42 MB a frame is ~126 MB of upload memory — a number to keep in the working
set's accounting, `state.md:55-57`).

The ordering contract this gives the title — and it is a real change from the mapped route, so
it must be written down: **bytes written before the hand-over are in video memory when that
frame's draws run; bytes written after it are for a later frame.** A title that writes a byte
its own already-submitted frame reads is relying on execution timing; the console gives it the
new byte, S1 gives it the old one, deterministically. Titles that follow the console's own rule
(values are written before the submission that reads them) cannot tell the difference. If one
does, `VICTORY2_UPLOAD_AT_HANDOVER=1` moves the take and the memcpy to the title's thread at the
hand-over, which is the mapped route's semantics — and costs the title 3.825 ms per 42 MB
(`host.rs:14125`), which is why it is not the default.

### 4.4 A second copy queue is a separate decision

If the ~1.08 ms of copy-engine time a frame (42 MB at 38.8–39.7 GB/s, `bandwidth.md:79-84`)
ever matters, the upload could move to its own copy queue and overlap frame N-1's draws. That
needs two synchronisations that do not exist today: the copy queue must wait on frame N-1's
fence, and frame N's lists must wait on the copy's fence. It is not in S1, and it is not free —
`bandwidth.md:166-168` already flags that the copy engine under real load has not been measured.

## 5. When it is wrong

### 5.1 What a wrong answer looks like

| fault | what the card shows | how it is found |
|---|---|---|
| a dirty page not uploaded | the previous contents: a vertex at the origin or a degenerate triangle in a vertex buffer; a whole object with a stale transform or light from a constant buffer; a stale band in a texture, once textures take this path | not by eye — `VICTORY2_VERIFY_UPLOAD`, 5.3 |
| a run uploaded twice | nothing (idempotent); bytes and commands only | the counters `bytes_uploaded / bytes_reported` |
| a torn run (the title writes while the memcpy reads) | one frame with a mixed value | the console has the same exposure; the verify path catches it in a dev build |
| the staging slot reused too early | the card copies a later frame's bytes, or garbage: a wrong frame, intermittently | the ring's fence is the guard; the verify path catches it |
| the copy before the destination's last reader | impossible on one queue; possible only with the second queue of 4.4 without its fence | design rule, not a check |

### 5.2 Always counted

The frame line (decision G, `design.md:111-122`) carries, per frame: `pages_reported`,
`bytes_reported`, `runs_recorded`, `bytes_memcpy`, `bytes_copied`, `residents_whole`,
`residents_mapped_because_both`. The invariants are checkable in the report and cost nothing:
`bytes_memcpy == bytes_reported` (within the page clipping), `runs_recorded ≤ pages_reported`,
`bytes_copied == bytes_memcpy`, `residents_whole == 0` unless creation or the threshold fired.
A break in any of them is a bug in the gather, found before the picture.

### 5.3 `VICTORY2_VERIFY_UPLOAD=1`: compare the card's bytes with the title's

After the frame's lists, for each resident uploaded this frame: one compute pass hashes every
uploaded 4 KiB page on the card (a 64-bit hash per page into a readback buffer — the shape the
first layer uses for its "before" twin, `shadow.rs:115-146` and `card_hash_bytes`), and the CPU
hashes the same pages of title memory. A mismatch names the resident, the page, both hashes and
the run, and **fails loudly** — the first layer's `upcheck` is the precedent (`host.rs:5687-5689`).
The cost is one pass over the uploaded bytes only, not the working set, so it can stay on in a
dev build.

The check must be shown to be live before it is trusted: `VICTORY2_VERIFY_DROP=<n>` drops the
`n`-th run from the plan, and the verify pass must then fail at that page with the two hashes.
This is the same discipline as `bandwidth.md:26-29`'s kernel that provably reads every word and
`state.md:45-46`'s `+ 1` that made the shader check fail — a check that has never failed is not
evidence.

### 5.4 The fallbacks

| switch | meaning | when |
|---|---|---|
| `VICTORY2_UPLOAD=watch` (default) | the design above | — |
| `VICTORY2_UPLOAD=whole` | every dirty resident is uploaded whole (one run), no page list needed | a title whose writes turn out to be scattered (2.4), or an unwatchable range; correctness first |
| `VICTORY2_UPLOAD=mapped` | `home()` returns `Home::Mapped`: an upload heap, the card reads the title's bytes where they are, no upload at all | the safety net for a resource whose reads are few (design.md's rule, `design.md:163-181`); the per-read loss is 57–104×, `bandwidth.md:72-75` |
| hybrid (not built) | watch for *which* pages, a 4 KiB dword diff inside each dirty page | if `SEND[0] / SEND[2]` on a heavy frame is 3–4× (2.4): the page says where to look, the diff keeps the bytes at the changed dwords |

## 6. The smallest version that runs

### 6.1 What v0 does — one test, no lane, no S2

`the_page_the_title_writes_reaches_video_memory_in_one_copy`, in `victory2-dev` (device tests
hold the crate's `SERIAL` lock, `state.md:144-160`):

1. `VirtualAlloc(4 MiB, MEM_COMMIT | MEM_RESERVE | MEM_WRITE_WATCH)`: the title's range. Fill it
   with a ramp; wrap it in `Watch`.
2. Create a 4 MiB `DEFAULT` buffer (`buffer()`, `victory2-dev/src/lib.rs:49-91`) and run the
   creation step of 1.1 as "frame 0": `dirty = Whole` → `plan()` is `Whole` → one run over the
   whole buffer from an upload buffer, one `CopyBufferRegion`, fence, wait. That clears the
   whole-resource mark, so frame 1 below has exactly one copy and not two.
3. **Frame 1**: write one 4 KiB page at a known offset; `watch.take()` must return exactly that
   page; `plan()` must return one run; count the `CopyBufferRegion` calls recorded; record the
   prelude, execute, wait on a fence.
4. **Check**: exactly **one** `CopyBufferRegion`, its destination offset and length exactly the
   page; then copy the whole 4 MiB into a readback buffer, map it, and compare **byte for byte**
   with the title's 4 MiB — equal.
5. **Frame 2**: write nothing; `take()` returns no page; `plan()` is `Nothing`; **zero**
   `CopyBufferRegion`; the readback still equals the title's bytes.
6. **The falsified run**: with `VICTORY2_VERIFY_DROP=1` (the one run dropped), the same byte
   comparison must fail at exactly that page. Without this, the check is decoration.

### 6.2 v0's acceptance

- `copies_recorded == 1` on frame 1, `== 0` on frame 2;
- the uploaded range `== (page * 4096 - resident.start)` and its length `== 4096`;
- the card's 4 MiB equals the title's 4 MiB byte for byte after each frame;
- with the run dropped, the comparison fails at the named page;
- `cargo test --workspace` exit 0, and the four timers of 6.4 printed by the test.

### 6.3 What v0 deliberately does not do

No lane, no frame read set (the test asks about the whole resident), no gap joining, no whole
threshold beyond creation, no textures (buffers only: a texture needs `CopyTextureRegion`, row
pitch and 512-byte alignment — a different shape, a later step), no multiple frames in flight,
no staging ring, no fallback switches beyond `whole`.

Then, in order: **v1** — the staging ring with two slots and fence-gated reuse, and the frame
read set from a hand-built frame description; **v2** — the same through `victory2-lane`'s
`Backend::begin`, so the take and the upload are on the lane's prepare thread and the hand-over
returns at once; **v3** — the real title memory reservation and its watch, replacing the test's
own `VirtualAlloc`.

### 6.4 The four timers v0 must print

The discipline is measure first, and S1's own four blocks are where a frame's cost lands:
`watch_us` (the ask + bucket + merge), `memcpy_us`, `record_us` (the prelude), `execute_us`.
With `VICTORY2_S1_WATCH=1` the first block is printed as two: `ask_us` is the `GetWriteWatch`
itself (`Frame::ask_us`) and `watch_us` is the rest of the first block (the merge and
`plan()`), so §8 item 2's number comes out of the frame line rather than beside it. They line up
with the first layer's existing decomposition, so the win is a comparison and not a claim: the
stage's own blocks (`crates/victory-gpu/src/host/copies_work.rs`: `PRE`, `WHAT_CHANGED`,
`WHOLE_BUFFERS`, `TAKEN`, `THE_LIST`, `PICKED`, `DECLARED`, `PLACED`, `COMPARE`, `TOTAL`, at the
call sites `host.rs:5618-5906` and `host.rs:7209-7224`) and `send_us` (`host/send.rs:218-220`,
reported at `send.rs:304-309`).

## 7. Against the measured numbers

### 7.1 Why this is not the mapped route

A resource the card reads must be in video memory, and the measurement is not a close call:

- **read bandwidth**: at 4 MiB, 1,815.0 GB/s from video memory against 17.4 GB/s from an upload
  heap — **104.3×** (`bandwidth.md:73`); at 256 MiB, 713.5 against 12.5 — **57.1×**
  (`bandwidth.md:75`). The per-read gap is 57–104× at every size measured (`bandwidth.md:99-102`).
- **the whole-buffer comparison**: reading the buffer whole from mapped memory costs 241 µs at
  4 MiB and 21,475 µs at 256 MiB, against a copy into video memory of 108 µs and 6,762 µs plus a
  video-memory read of 2.3 µs and 376 µs (`bandwidth.md:90-95`, `118-125`). The copy wins at
  every size measured, even at 1 MiB (1.4×, `bandwidth.md:121-122`).
- **the copy engine reads system memory about 3× faster than the shaders do** — 39.7 GB/s
  copied in against 12.5 GB/s read by a kernel at 256 MiB (`bandwidth.md:111-116`) — so a copy
  is the cheapest way across the bus, and a mapped read is the most expensive.

S1 does exactly what that table says: the bytes live in video memory, and they cross the bus
through the copy engine, only when the title writes.

What `bandwidth.md`'s copy side does **not** include is the CPU memcpy that fills the staging
buffer (`bandwidth.md:49-52` measures upload→default on the copy engine only). S1 pays it,
because `CopyBufferRegion` needs a resource as its source: 3.825 ms for 42 MB is this machine's
floor for any byte movement (`host.rs:14125`, `memcpy_floor_bench` at `host.rs:13735-13758`). So
the per-frame cost of the video-memory route is memcpy + copy (3.825 + ~1.08 ms for 42 MB at
38.8–39.7 GB/s, `bandwidth.md:79-84`), against a mapped read of the same 42 MB at 17.4 or
11.5 GB/s (~2.4–3.7 ms). The copy still wins, and for a reason this page must state rather than
assume: the memcpy and the copy are ours, on the lane's prepare thread and the copy engine, and
they overlap the card's work when frames are in flight, while the mapped read happens *inside*
the draws and stalls the shader units — which is `bandwidth.md:122-125`'s inference, and it is
the one that decides this case.

### 7.2 What happens to the 11.4 ms

The first layer puts the stage at 11.4 ms a frame for some 42 MB (`host.rs:13730-13732`), and
the stage includes the memcpy of the changed bytes into the submission's own memory
(`send::take`, `host/send.rs:239-298`) — which is where this machine's 3.825 ms floor for
42 MB sits (`host.rs:14125`). The brief reads the 11.4 ms as that floor plus about 7.6 ms that
is not byte movement — the traversal, the two locks per range, the linear `contains`, the plan.
That 7.6 ms is what S1 removes, and the shape of the removal is §2.5: not a faster walk, no
walk. How it divides among those things is the stage's own blocks' question, and t1 already
showed that the 97,853-range shape is the `VICTORY_SEND_GAP=0` case — this page does not rest on
the range count being that large.

What is left, split by whose time it is:

| | a frame, 42 MB written |
|---|---|
| prepare thread: memcpy, title → staging | 3.825 ms (`host.rs:14125`) |
| prepare thread: the ask | **2.3–2.9 ms** at the layer's 1,772 MB asking line (§2.1, 7,123 pages named; one ask, not 315) |
| prepare thread: the merge and the recording | not yet measured; bounded by the run count (3.3) |
| the card: copy, staging → video memory (copy engine) | ~1.08 ms (`bandwidth.md:79-84`) — the old layer pays this copy too; it is not new work |

So the 7.6 ms this design removes is not all removed: the ask costs 2.3–2.9 ms of it, and what is
left — the traversal, the locks, the linear `contains`, the dword diff — is what S1 deletes. The
win is therefore ≈5 ms of the 11.4 ms stage, before the memcpy and the copy, and it is the reason
the ask must stay one a reservation and bounded (§2.1).

The stage does not go to zero and the design should not claim it does: **it goes to
byte-movement plus recording**. Only bytes the title did not write cost nothing, which is the
point of the page source.

For the resources S1 covers, the first layer's refresh path also disappears (no CPU-side copy
to refresh, no write-watch asks for it): the frame line's 12.3 ms of refreshes and 4.5 ms of
write-watch asks are for its whole working set, and S1's share of them is not apportioned in
any measurement yet (see §8).

### 7.3 One number not to mix up

`state.md:29-31`'s copy-engine figures (12.7 GB/s at 4 MB, 16.2 at 64 MB, 18.7 at 256 MB) were
measured **upload → readback** (`copy_gb_s`, `victory2-dev/src/lib.rs:146-187`), a destination
in system memory. The figure for a copy **into video memory** is `bandwidth.md:79-84`:
34.1–39.7 GB/s. The two differ by 2–3× because of the destination heap, and using the readback
number for this design would overstate the card-side copy of 42 MB by about 3× (3.3 ms instead
of ~1.08 ms). Both are right; they are different copies.

## 8. What is inferred, what is measured, what is not yet known

**Design inference (this page's argument, not a measurement)**

- Runs from 4 KiB pages keep the range count at the pages the title wrote, and that count is
  what the stage's accounting should scale with (§2.5, §3.3).
- The memcpy and the copy overlap the card's work when frames are in flight, so the
  video-memory route's higher byte cost than a mapped read is paid on our thread and the copy
  engine, not inside the draws (§7.1; `bandwidth.md:122-125` says the same and marks it
  inference).
- `3/4` as the whole-resource threshold (§3.4) — reasoned from `victory2-desc`'s threshold, not
  measured for buffers.
- The ordering contract of §4.3 (write before hand-over is guaranteed; after it is for a later
  frame) is a design decision, and a deviation from the mapped route for one class of title
  behaviour.

**Measured numbers this rests on**

| number | where |
|---|---|
| the stage is 11.4 ms a frame for ~42 MB | `host.rs:13730-13732` |
| 42 MB of memcpy floor is 3.825 ms | `host.rs:14125`, `host.rs:13735-13758` |
| video memory reads 57.1–104.3× faster than mapped memory | `bandwidth.md:72-75` |
| one copy into video memory is cheaper than one host read of the whole buffer, 1.4–3.5× | `bandwidth.md:118-125` |
| the copy engine reads system memory ~3× faster than shaders | `bandwidth.md:111-116` |
| 42.1 MB arrived as 97,853 runs of 451 bytes at `VICTORY_SEND_GAP=0` | `shadow.rs:662-668`, `host/send.rs:44-53` |
| the same at the default 32-byte gap is 7,346 runs | `host.rs:14041` |
| 3,500 copies in the card's memory a frame | `host.rs:13772` |
| a frame has 34,500 list steps, 637 declaring a range | `host.rs:14115-14117` |
| 64 KiB pages copied most of 114 MB for 29 MB written | `watch.rs:54-59` |
| the guards path cost 94 ms a frame of all threads' time | `watch.rs:896-900` |
| the frame's refresh asks (19,623) and the write-watch asks (4.5 ms) | frame line, team brief (`E:\vt\` logs); `host.rs:3934-3936` for the 20,383-refresh figure |
| one ask over a watched 2 GiB reservation is 1,728 µs empty and 1,945 µs with 1,000 pages written (median, 24 samples), 2,881 µs with 9,000 pages (40 samples, p95 3,070), 1,048 µs when nothing was ever written; 0.6–0.8 ns a KiB watched | `watch.rs::probe::one_ask_a_reservation_costs_this_much` (40 samples, median/p95), `the_ask_scales_with_the_range_and_the_pages` (24 samples) (§2.1) |
| a heavy run's ask line: 315 askings over 1,704 MB, 3.70 ms a frame, 7,123 pages named, 248 refused (0.50 µs each) | `E:\vt\t59-watch.err`, §2.1, §8 item 2 |
| S1's own watch asked over the layer's same ranges in the game: 7,153 pages of 4 KiB a frame (27.9 MiB) against the layer's 7,408, 262 of 584 peeks refused with `ERROR_INVALID_PARAMETER` (the layer's own 262 too), 0.07% of peeks disagreeing | `E:\vt\t58-s1-heavy.err`, `crates/victory-gpu/src/s1watch.rs` (§2.1) |
| the peek costs 2.97 ms a frame (584 peeks, 5.3 µs each) against the layer's 2.70 ms for its 322 askings over 1,795 MB | `E:\vt\t58-s1-heavy.err`, §2.1, §8 item 2 |
| the join, one binary, three runs: 597 asks / 2.90 ms a frame with it off, 474 / 2.70 at the 64 MiB cap, 159 / 1.40 at 4,096 MiB; 97% of the ranges fall in reservations above 64 MiB; ONLY_S1 0 pages / 6 pages / 12,190 a frame | `E:\vt\t62\a-off.err`, `b-on.err`, `c-wide.err`, §2.1 |
| a join a frame walks between the 2,275 MB the ranges cover and the 3,458 MB of the 118 reservations they fall in — +0% to +52%, never less | `E:\vt\t62\a-off.err`, §2.1 |
| 142 asks of 1 MiB and over carry 2,225 µs of the 2,728 µs a frame the price line accounts for (82%); the 376 under 1 MiB carry 503 µs (18%) | `E:\vt\t62\a-off.err`, §2.1 |
| asking only the read parts of the layer's spans: 2,312 / 2,344 MB a frame in 567 / 573 asks (the span, twice), 2,175 in 712 (read-set), 2,215 in 611 (chunk); the peek 3.30 / 2.90 ms, 2.80 ms, 2.80 ms, and its ratio to the layer's own ask 1.06 / 1.04, 0.94, 1.00; ONLY_S1 0 pages in all four runs, in every heavy window | `E:\vt\t63\a-off.err`, `a2-off.err`, `b-readset.err`, `c-chunk.err`, §2.1 |
| the read set is 93-95% of those spans: asking only it walks 2,181 MB of the 2,347 the spans walk (7% less), 2,213 of 2,323 for the chunk shape (5% less), and the less is entirely in the 1 MiB-and-over bucket | `E:\vt\t63\b-readset.err`, `c-chunk.err`, §2.1 |
| an ask costs ≈1.3 µs whatever its size: a 32 MiB watched span written in ten pages is 20.2 µs as one ask (0.62 ns a KiB) and 14.4 µs as ten asks over 640 KiB (22.5 ns a KiB) | `s1watch::tests::a_read_set_peek_is_priced_by_the_bytes_it_asks` (device-free, printed not asserted), §2.1 |
| the tail over 1 ms: 14 peeks in 222 s, none a reservation's first ask, in every range-size bucket, and in all 14 the thread's own CPU read exactly 0.0 µs against 1.1-13.0 ms of wall | `E:\vt\t62\a-off.err` (`VICTORY2_S1_CPU=1`, `SLOW_US=1000`), §8 item 2 |
| a heavy frame's kernel pages are 29.2 MB against 13.3 MB changed: 2.2× median, 1.87× summed; the layer's own counter 4.14–4.40×, 90.2% of it the 64 KiB fallback | `E:\vt\t59-watch.err`, §2.4 |
| the working set is 24 GB because of duplication | `state.md:55-64` |

**Still to verify — in this order, before more than v0 is built**

1. **The page-rounding inflation on a heavy frame**: `SEND[0] / SEND[2]`
   (`shadow.rs:4870-4875`) — bytes sent against bytes changed. **Measured: 5.03×** on the heavy
   window, 3.26–6.75× frame by frame (`E:\vt\t55-split.err`; §2.4 has the measurement and the
   split), and **re-measured 4.14–4.40×** on a second run (`E:\vt\t59-watch.err`). But 91%
   (re-run: 90.2%) of `SEND[0]` is the first layer's whole-64 KiB-page fallback, which S1 does not
   have: on the watch's own answer the ratio is 1.4× (the changed bytes rounded to 4 KiB pages) to
   4× (the kernel's pages written, over all of title memory), **2.2× at the median / 1.87× summed**
   in the re-run, 2× typical. So: **build the design as written first**, and have v0 print its own
   counter — the 4 KiB pages its asks name against the bytes that changed — before the hybrid of
   §5.4 is built. The hybrid is worth about a factor of two on the bytes uploaded, and it is a
   change inside `plan()`.
2. **The take's cost — measured, not estimated**: one `GetWriteWatch` through
   `Watch::take_result`. The 2 GiB, 40-sample case is **989 µs median / 1,118 µs p95** with
   nothing ever written, 1,026 / 1,130 µs with one page, 1,811 / 1,900 µs with 1,000 pages,
   **2,787 / 2,958 µs with 9,000 pages scattered** (a heavy frame writes 7,123); the series with
   1,000 pages written and the range grown is 0.30 µs (64 KiB), 3.4 µs (4 MiB), 42 µs (64 MiB),
   166 µs (256 MiB), 827 µs (1 GiB), 1,670 µs (2 GiB), 3,175 µs (4 GiB) — 0.6–0.8 ns per KiB of
   watched range plus ~115–200 ns for each page named (§2.1). So "a handful of calls" is only
   cheap for a bounded range: at the layer's 1,772 MB asking line S1's one ask is ≈2.3–2.9 ms a
   frame, and the 24 GB working set in one watch would be ≈19 ms. **Measured in the game**
   (`E:\vt\t58-s1-heavy.err`, §2.1): S1's peek over the layer's own ranges cost 2.97 ms a frame
   for 584 peeks (5.3 µs each) against 2.70 ms for the layer's 322 askings over the same 1,795 MB,
   and the two asked about the same pages. That also corrects the join's worth: **at most ≈0.4 ms
   a frame here, not the 0.8–1.4 ms §2.1 first estimated**, because the measured per-range sum
   (2.70 ms) is already at the low end of the one-ask estimate (2.3–2.9 ms) — the ranges are
   5.6 MB each, not the 8 MiB `AHEAD_GAP` cap, so each ask's walk is small already. **And measured
   against itself** (`E:\vt\t62\`, §2.1): the join saves 0.2 ms of 2.90 (indistinguishable from
   run-to-run noise) at the cap where it keeps the page set, and costs the page set where it does
   not — so the estimate above is itself too generous. A per-frame join walks at least the bytes its
   ranges cover (2,275 MB against the 3,458 MB of the reservations they fall in, §2.1), so its
   saving is at most zero; at the cap where it keeps the page set it measured ≈12 µs a frame. The
   join is not the shape to build; asking fewer ranges is (§2.1). **And asking fewer was then
   measured against itself** (`E:\vt\t63\`, §2.1, four 220 s runs of one binary): the read set is
   93-95% of the spans the layer asks about, so asking only its parts removes 5-7% of the walk and
   costs 8-25% more asks, and its peek line moved from 3.30 / 2.90 ms to 2.80 ms — 0.3-0.4 ms of a
   57.6 ms frame at best, one run's spread of the baseline being 0.4 ms. **Both "less" directions
   are therefore spent at this seam.** What is left is the shape of the read set itself: the layer
   asks over the copies' refresh ranges (megabytes each, 2,300 MB a frame), and the walk is priced
   by those bytes, so the next step needs the read set to be what the card reads of each range —
   per-range bindings (a vertex or index buffer's view, a texture's mip) — which no structure in
   the layer carries today, or a dirty bit finer than the range that can be carried from ask to ask
   (`watch.rs::chunk_dirt` measures that shape and nothing builds it).

   **The tail, explained.** The 13.7 ms outlier is not the kernel walking a range. Run A logged 14
   peeks over `VICTORY2_S1_SLOW_US=1000` in 222 s — about 1 in 65,000, since the heavy windows hold
   ≈900,000 (597 a frame, 10 frames a window, 153 windows). None is a reservation's first ask (13
   of the 14 are a later ask about one already asked this window), and they fall in **every**
   range-size bucket — 3 at 64 KiB or less, 2 at 65 KiB-1 MiB, 4 at 1-8 MiB, 2 at 8-64 MiB, 3 above
   64 MiB — so neither the range's size nor a first-touch setup predicts them. What they share is
   that the thread was not running: with `VICTORY2_S1_CPU=1` reading `GetThreadTimes` around each
   ask, **all 14 spent under a tenth of their wall time on the thread's own CPU, and all 14 read
   exactly 0.0 µs of CPU against 1.1-13.0 ms of wall**. The largest is 13,005 µs of wall and 0.0 µs
   of CPU; the earlier run of the same shape hit 21,834 µs, and the second and third runs 9,770 and
   18,264 µs, so the shape repeats run to run and is not a one-off. So the sample is a stall — a
   descheduled or blocked thread — and not the kernel charging 13 ms for a walk; that is also why
   the per-peek p95 (5.7 µs) and the per-frame p95 (3.5 ms) look nothing like it. The one tail that
   *is* work is the wide join's own ask: 374 peeks over 1 ms there, 1,671 µs of the 4,020 µs a peek
   on the thread's own CPU, walked over whole reservations of 1-2 GB. **Still open**: whether the
   stall is the scheduler or a wait inside the kernel cannot be told from `GetThreadTimes` alone —
   the next step is a thread-priority and `WaitReason` sample (or an ETW context-switch trace) taken
   over the same window, which is a device-side question, not an S1 one.
3. **The recording cost per `CopyBufferRegion`** and per barrier array: not separately
   measured; the four timers of §6.4 are built for it.
4. **The copy into video memory under load**: `bandwidth.md:79-84` is an idle queue;
   `bandwidth.md:166-168` says so. A frame already copies 42 MB, and S1's copy competes with it.
5. **The `CopyBufferRegion` alignment rule on this device** (both offsets 4-byte aligned): the
   run clipping in §2.1 assumes it; verify it in v0 rather than assume it in the plan.
6. **The title memory's watchability in the real layer**: `MEM_WRITE_WATCH` must be set when the
   title's GPU memory is reserved, and physical-page views cannot be watched at all (the first
   layer's guards path exists for that, `watch.rs:9-27`). **Measured** (`watch.rs::probe`, the
   kernel's own codes): a private `VirtualAlloc2` reservation with the watch, at the title's
   address requirements, is watchable and answers exactly; a reservation made with the watch and
   **committed in parts later** is still watched (the shape most title memory has); a range
   reserved without the watch cannot be given one afterwards (both attempts refused,
   `ERROR_INVALID_PARAMETER` / `ERROR_INVALID_ADDRESS`), and neither a section view nor a
   placeholder showing one can be watched (`ERROR_INVALID_PARAMETER`). S1 v0 allocates its own
   range; v3 needs the real allocator, and a resource that turns out unwatchable takes
   `VICTORY2_UPLOAD=whole`. **And in the game** (`s1watch`, §2.1): of the layer's 584 askings a
   frame, the 262 it is refused with `ERROR_INVALID_PARAMETER` are refused to S1's peek too, and
   the other 322 answer both ways with the same pages (0.07% of peeks disagree, always a page
   written between the two calls). So the watchable part of the title's memory is exactly the part
   the layer's own `kernel_written` answers for; the section views are the rest, and they take
   the guards path as before.
7. **Whether a texture can use the same shape** (row pitch, 512-byte alignment, footprint math
   from `D3D12_PLACED_SUBRESOURCE_FOOTPRINT`): not designed here; buffers first.
8. **The staging ring's size** against the working set: `capacity + 1` × the frame's dirty bytes,
   counted in the 24 GB budget (`state.md:55-57`), not yet added to it.
9. **The read-set shape's 10%, and the interface that would go below it** (§2.1): the ratio of S1's
   peek to the layer's own ask fell from 1.06 / 1.04 (two runs of the span) to 0.94 (read-set) and
   1.00 (chunk), and one run a shape cannot separate that from the 2%-a-run wobble the two baseline
   runs showed. A second run of each shape, and one at `VICTORY2_S1_ASK_GAP=1024` (read ranges
   within 1 MiB asked together, between the two shapes), is what would settle it — but the ceiling
   is already measured at 5-7% of the walk, so the interface matters more than the shape: a read
   set *narrower than the copies' ranges*. What the layer would have to hand over is, per refreshed
   copy, the byte ranges this frame's command lists read of it (its descriptor bindings, its views
   and its copy sources), instead of the range its refresh covers. Nothing in `host.rs` records
   that per range today — `Step::Refresh(shadow, at, len)` carries only the range — so it is a
   change to the recording of the read side, not to `s1watch`.
