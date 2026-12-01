# The card's read bandwidth: video memory against mapped system memory

`victory2-mem::home()` puts a resource the title rewrites every frame into mapped memory
when it is **1 MB or smaller**. That 1 MB was a guess. This page is the measurement behind
it: the same kernel, over the same bytes, once from a `DEFAULT` heap (video memory) and
once from an `UPLOAD` heap (system memory, read by the card over the bus), plus the other
side of the same trade — a copy from mapped memory into video memory. The **CPU** half of
the trade, which is the half the line actually rests on, is measured in §The CPU side: a
mapping against a copy a frame; it does not support the line.

Measured on this machine: **NVIDIA GeForce RTX 5070 Ti**, 15,995 MiB dedicated video
memory, driver 32.0.16.2140, feature level 12.0, advertised by the adapter itself
(`adapter_name`, printed by the test). `D3D12CreateDevice(None, ..)` is the same call the
rest of the layer makes, so the numbers are the machine the title would run on here. The
link's negotiated speed was not measured; the bus figures below are the link as it is.

## What was measured, and how

`crates/victory2-dev`: `read_bandwidth`, `copy_to_video`, and the test
`the_card_reads_video_memory_and_mapped_memory_at_measured_speeds`. It reuses the shape
`computed_sums` established (S3): one descriptor table of two ranges (a raw SRV at `t0`,
a raw UAV at `u0`), one compute queue, one fence.

**The read side.** One kernel, `ByteAddressBuffer src` and `RWByteAddressBuffer sums`,
256 groups of 256 threads (65,536 threads, 2,048 warps). Every thread adds the words at
its own stride until it passes the end of the buffer, then stores its own sum. The source
bytes are a ramp, `word[i] = i`; after the timed passes one more pass runs and all 65,536
lane sums are compared against the closed form `n*lane + threads*n*(n-1)/2 (mod 2^32)`.
A kernel that skipped a word fails that comparison — checked by making it skip: with
`i += threads * 2` the test fails at `lane 0 summed 131072; a full read of the ramp gives
393216`. So the kernel provably reads the whole block, and the compiler cannot drop it.

**The two heaps.** The same bytes in a `D3D12_HEAP_TYPE_DEFAULT` buffer (filled by one
untimed copy from the upload buffer — what "uploaded once when the title writes" costs)
and in a `D3D12_HEAP_TYPE_UPLOAD` buffer the CPU writes directly. Same compiled kernel,
same pipeline, same dispatch count, same descriptor layout; only the heap differs.

**Sizes and passes.** 1, 4, 64 and 256 MiB (the task asked for 4, 64 and 256; 1 MiB is
added because that is the line in question). One timed pass reads 256 MiB at every size —
256, 64, 4 and 1 dispatches respectively (the kernel's word count is a compile-time
constant, so a size gets its own compiled kernel and both heaps at that size use it) — so
the fence round trip and the dispatch launch are a few per cent of a pass, not the
measurement.

**Timing.** The card's time, not the CPU's estimate: `Instant::now()` immediately before
`ExecuteCommandLists`, and the elapsed time read after `WaitForSingleObject` returns on a
fence signalled behind the last dispatch. Five timed passes a size and a side, after one
untimed warm-up pass; the table reports the median. Run on the compute queue; the copy
side on a `COPY` queue.

**The copy side.** `copy_to_video` copies the whole buffer from the upload heap into the
default heap `passes` times back to back on a copy queue, timed the same way, five passes,
median. This is the per-frame price of the opposite choice: a resource in video memory that
the title rewrites every frame must be copied there again every frame.

Reproduce (no game is started):

```
set TEMP=E:\destop\test\gt6\vt-tmp
set CARGO_TARGET_DIR=E:\vt-cfd
cargo test -p victory2-dev the_card_reads_video_memory -- --nocapture --test-threads=1
```

## The numbers

Five independent runs of the test. Each row is the median of five timed passes; the two
columns of numbers are the cross-run medians of those medians (`range` is the smallest to
largest run median seen).

**Reads** (`size | vram GB/s | upload GB/s | vram/upload`):

| size | vram GB/s | upload GB/s | vram/upload | range (vram) | range (upload) |
|---|---|---|---|---|---|
| 1 MiB | 1447.9 | 23.9 | 60.6x | 1359–1497 | 22.0–25.0 |
| 4 MiB | 1815.0 | 17.4 | 104.3x | 1765–1825 | 17.3–17.6 |
| 64 MiB | 1116.2 | 11.5 | 97.1x | 997–1181 | 11.0–11.8 |
| 256 MiB | 713.5 | 12.5 | 57.1x | 695–739 | 12.1–12.8 |

**Copies into video memory** (`size | copy GB/s | µs for one buffer-sized copy`):

| size | copy GB/s | µs a copy | range (GB/s) |
|---|---|---|---|
| 1 MiB | 34.1 | 30.8 | 27.0–38.1 |
| 4 MiB | 38.8 | 108.1 | 33.4–39.3 |
| 64 MiB | 39.7 | 1690 | 25.8–40.2 |
| 256 MiB | 39.7 | 6762 | 32.8–39.8 |

**The same work in microseconds**, for one buffer-sized operation (medians above;
`copy` is copy-engine time, `read from mapped` is shader time, `read from video` is what
the shader pays once the bytes are there):

| size | read from mapped | copy into video memory | read from video memory |
|---|---|---|---|
| 1 MiB | 43.9 | 30.8 | 0.72 |
| 4 MiB | 241 | 108 | 2.3 |
| 64 MiB | 5,836 | 1,690 | 60 |
| 256 MiB | 21,475 | 6,762 | 376 |

## What the numbers say

1. **The per-byte gap is real and large: 57x to 104x.** A shader reading system memory
   over the bus runs at 11.5–23.9 GB/s on this machine, against 713 GB/s to 1.8 TB/s from
   video memory. Any resource the card reads many times a frame belongs in video memory;
   there is no size at which a mapped read of a read-heavy resource is competitive.

2. **The 1 MiB and 4 MiB video-memory figures are L2, not DRAM.** 1.45 TB/s and 1.8 TB/s
   are far above what this board's memory can deliver — its nominal 896 GB/s (28 Gbps over
   256 bits; a specification, not measured here) — so those rows measure repeated reads
   out of cache, not streaming from memory. The DRAM row is the 256 MiB one: **713.5 GB/s**,
   about 80% of that nominal figure. The ratio is still 57x at 256 MiB, so the conclusion
   does not rest on the cache rows.

3. **The copy engine reads system memory about 3x faster than the shader units do.** Same
   bus, same bytes: 39.7 GB/s copied into video memory against 12.5 GB/s read by a shader,
   both at 256 MiB. A copy is one large pipelined transfer; shader loads over the bus are
   128-byte requests with a round trip each. This is why the per-frame comparison is not
   the per-byte ratio: one bus traversal by the copy engine is about three times cheaper
   than the same traversal by the shaders.

4. **A copy is cheaper than a host read at every size measured, even at 1 MiB.** Per frame
   for a resource the title rewrites every frame: mapped = one read of the whole buffer
   (43.9 µs at 1 MiB, 21.5 ms at 256 MiB); video memory = one copy (30.8 µs at 1 MiB,
   6.76 ms at 256 MiB) plus a read that costs 0.7 µs to 376 µs. The copy wins by 1.4x at
   1 MiB, 2.2x at 4 MiB, 3.5x at 64 MiB and 3.2x at 256 MiB. And the mapped read happens
   *inside* the draws that need the bytes, stalling the shader units, while the copy runs
   on its own engine and can overlap with them — so the real advantage of video memory is
   larger than the ratio, though that part is inference, not measured here.

5. **So the 1 MB line is not a bandwidth result.** In card time, a mapping is never the
   cheaper of the two for a resource the card reads once a frame. What the numbers do
   support is the weaker claim the line actually needs: below about 1 MB the *absolute*
   cost of one card read from host memory is under ~45 µs, so the two routes are within a
   small budget and the choice may be made on CPU time and bookkeeping — which is where a
   permanent mapping wins (no staging memcpy, no command list, no fence per frame). Above
   1 MB the host read costs milliseconds, and there the copy is not a close call.

## The CPU side: a mapping against a copy a frame

Everything above is card time. The 1 MB line does not rest on card time — in card time the
copy wins at every size — it rests on what a frame pays on the **CPU**: a mapping is written
where it lies, while bytes in video memory have to be written into a staging buffer and
copied. That half is measured here, on the same adapter, in wall-clock microseconds.

`crates/victory2-dev`: `frame_costs`, `host_write_costs`, and two tests —
`a_frame_of_a_mapping_and_a_frame_of_a_copy_cost_the_cpu_these_microseconds` (needs a
device) and `the_cpu_write_of_a_frame_is_measured_without_a_device` (does not).

**Route A, bytes in a mapping.** The resource was mapped when it was made; a frame writes
its bytes into it. Measured twice: the write alone, and `Map` + write + `Unmap` for a caller
that has no permanent mapping. No command list, no submission and no fence, because the
draws that read the bytes are submitted anyway.

**Route B, bytes in video memory.** The same write into an upload buffer; one
`CopyBufferRegion` recorded into a command list; one `ExecuteCommandLists`; and, if the frame
waits for the copy to land, one fence. Measured as separate steps, as whole totals with and
without the wait, and as `CopyBufferRegion` **alone** — the marginal cost when the copy rides
in a command list the frame already submits.

**The floor both stand on.** The same write into ordinary memory, with no device at all:
1.00 µs at 64 KiB, 27.00 µs at 1 MiB, 121.40 µs at 4 MiB (medians of five processes).

**How.** 40 timed reps a step a size, after one untimed rep of the whole chain; 64 KiB, 1 MiB
and 4 MiB; five separate processes, and the tables report the median of the five
per-process medians. The tail is real and the machine is not idle: the largest 4 MiB write
sample across the five device-free runs was 596 µs, and the p95 column carries that spread
rather than hiding it. Two `Instant::now()` calls back to back read 0.000 µs in the median
and 0.1 µs at p95, so a number below about 0.2 µs is one timer tick rather than a difference
between routes.

Reproduce — release, because these are CPU timings and a debug build measures the compiler
(no game is started):

```
set TEMP=E:\destop\test\gt6\vt-tmp
set CARGO_TARGET_DIR=E:\vt-cfd
cargo test --release -p victory2-dev a_frame_of_a_mapping -- --nocapture --test-threads=1
cargo test --release -p victory2-dev the_cpu_write_of_a_frame -- --nocapture --test-threads=1
```

### The totals, µs on the submit thread for one frame of one resource

Medians of the five per-process medians (`A kept` is the mapping written where it lies):

| size | A, kept mapped | A, Map+write+Unmap | B, write+record+submit | B, and wait for the copy | one fence with nothing to wait for |
|---|---|---|---|---|---|
| 64 KiB | 1.40 | 2.90 | 11.30 | 55.40 | 3.10 |
| 1 MiB | 30.10 | 32.60 | 43.50 | 115.20 | 3.40 |
| 4 MiB | 120.60 | 126.00 | 143.40 | 292.80 | 3.60 |

The 95th percentile, same columns (40 reps a process, so the p95 of each process, taken as a
median over the five):

| size | A, kept mapped | A, Map+write+Unmap | B, write+record+submit | B, and wait for the copy | fence alone |
|---|---|---|---|---|---|
| 64 KiB | 2.00 | 5.10 | 22.90 | 78.90 | 6.00 |
| 1 MiB | 39.80 | 44.50 | 72.60 | 165.90 | 8.40 |
| 4 MiB | 165.20 | 168.20 | 207.40 | 395.70 | 8.70 |

### The steps each total is made of, medians, µs

The `host write` column is from the device-free test; the others are from the device test.

| size | host write | write into the mapping (A) | write into staging (B) | `CopyBufferRegion` alone | reset+copy+close | `ExecuteCommandLists` | wait for the copy |
|---|---|---|---|---|---|---|---|
| 64 KiB | 1.00 | 1.40 | 1.40 | 0.80 | 3.90 | 6.10 | 43.40 |
| 1 MiB | 27.00 | 30.10 | 29.50 | 1.00 | 6.30 | 9.90 | 68.90 |
| 4 MiB | 121.40 | 120.60 | 128.60 | 1.60 | 8.40 | 12.10 | 148.40 |

p95 of the same steps:

| size | write into the mapping (A) | write into staging (B) | `CopyBufferRegion` alone | reset+copy+close | `ExecuteCommandLists` | wait for the copy |
|---|---|---|---|---|---|---|
| 64 KiB | 2.00 | 2.00 | 2.30 | 10.60 | 14.20 | 71.00 |
| 1 MiB | 39.80 | 39.90 | 2.50 | 12.80 | 18.90 | 99.50 |
| 4 MiB | 165.20 | 177.40 | 2.80 | 13.80 | 18.90 | 226.80 |

### What the CPU numbers say

1. **Both routes pay the same write, and the write is most of the bill.** 1.40 / 30.10 /
   120.60 µs into a mapped upload buffer against 1.00 / 27.00 / 121.40 µs into ordinary
   memory and 1.40 / 29.50 / 128.60 µs into the staging buffer: within about 10% at 1 MiB
   and 4 MiB, and at 64 KiB the upload-heap write is 0.4 µs slower than the ordinary one
   (1.40 against 1.00). The mapping is not the faster of the three anywhere. There is no CPU
   advantage in *where* the bytes are written; the only difference between the routes is what
   happens after the write.

2. **`CopyBufferRegion` alone is 0.8 to 1.6 µs.** That is the whole marginal cost of route B
   for a frame that already submits a command list: one more copy command in a list that was
   going to be recorded and submitted anyway. At 64 KiB it is 0.8 µs, at 1 MiB 1.0, at 4 MiB
   1.6 — barely above the 0.2 µs timer resolution, and the p95 is 2.3 to 2.8 µs.

3. **A list of its own costs 6 to 12 µs more.** `reset+copy+close` is 3.90/6.30/8.40 µs and
   `ExecuteCommandLists` is 6.10/9.90/12.10 µs, and route B's standalone total,
   11.30/43.50/143.40 µs, is the sum of its steps to within about 5% — against the mapping's
   1.40/30.10/120.60 µs. A frame that has to submit a list only for this copy pays 9.9 to
   22.8 µs more than the mapping; a frame that was submitting anyway pays 0.8 to 1.6 µs
   more. Which of the two a frame is decides this trade, and it is the one thing the numbers
   below cannot settle by themselves.

4. **`Map`/`Unmap` a frame is worth 1.5 to 5.4 µs over a permanent mapping** (2.90 against
   1.40 at 64 KiB, 32.60 against 30.10 at 1 MiB, 126.00 against 120.60 at 4 MiB). Both are
   small beside the write, and this is the one cost the mapped route pays that a resource in
   video memory does not — but it is a quarter or less of what route B pays for a list of its
   own (10.0 to 20.5 µs), and it only exists for a caller with no permanent mapping.

5. **The fence is not bookkeeping, and it is not per byte.** A frame that waits for one
   64 KiB copy loses 43.40 µs of wall clock, although those bytes take about 1.9 µs to move:
   the rest is the launch-and-signal round trip of a copy engine picked up from idle, which
   is why one fence with nothing to wait for still costs 3.10 µs and why the 1 MiB and 4 MiB
   waits (68.90 and 148.40) sit 38 to 42 µs above the bytes. A frame that does not wait for
   the copy pays none of it, and a frame that waits once a frame pays one wait, not one per
   resource.

6. **Set against the card time above, the CPU side is the smaller half.** At 1 MiB one
   buffer-sized operation is 43.9 µs read from a mapping against 30.8 µs for the copy plus
   0.7 µs read from video memory: 12.4 µs of card time in favour of the copy, against 1.0 µs
   of CPU in favour of the mapping. At 4 MiB it is 130.7 µs against 1.6 µs. At 64 KiB, where
   the card time was not measured, scaling the 1 MiB row gives about 0.8 µs in favour of the
   copy against 0.8 µs of CPU in favour of the mapping — a tie, and both under 3 µs a frame.

## What the CPU numbers mean for `MAPPED_UP_TO`

**Take it to 0.** No resource should be mapped *because it is small and rewritten every
frame*: the mapped route is not cheaper in card time at any size measured, and its CPU
advantage is 0.8 to 1.6 µs a frame per resource when the copy rides in the frame's own
submission — 12x below the card-time gap at 1 MiB and 80x below it at 4 MiB. Every number
here is per resource, and both sides of the trade scale with the count of resources a frame
rewrites, so the comparison holds per resource whatever that count is.

- **The card side already decided 1 MiB and above.** 43.9 against 31.5 µs at 1 MiB, 241
  against 110 µs at 4 MiB. The CPU measurement does not overturn that; it removes the reason
  the line existed.
- **At 64 KiB the two routes tie on both axes** (0.8 µs of CPU for the mapping, about the
  same of card time for the copy, scaled from the 1 MiB row because 64 KiB was not measured
  there; both under 3 µs a frame). A tie under a microsecond a resource is not a reason to
  keep a branch that has to be right about `CardReads` and about mapping lifetimes.
- **The one number that would favour the mapping is 6 to 12 µs** — its own
  `ExecuteCommandLists` — and that is a cost a frame in this layer already pays once, because
  it already copies about 42 MB a frame on its own copy queue (see the note below). If that
  ever stopped being true, 0 would stop being right.
- **If a per-resource copy cannot ride in an existing submission or wait**, the line belongs
  at 64 KiB rather than 1 MiB: below it the CPU difference is under a microsecond and the
  card difference under two, and above it the copy wins on both axes. There is no measurement
  that puts the line at 1 MiB.

Two things this trade gains on the copy side that are **not** in these numbers: a resource
rewritten every frame in video memory needs a staging buffer of the same size that must not
be overwritten until the copy has landed (double buffering), and one copy command per dirty
range rather than per resource. Both are memory and bookkeeping, and both cost the copy
route — which makes the case for 0 stronger, not weaker, but they are unpriced here.

### Measured

- The write, the `Map`/`Unmap` around it, the copy command, the list machinery, the
  submission and the fence, at 64 KiB, 1 MiB and 4 MiB, wall clock, 40 reps a point, five
  processes: the tables above.
- The device-free write into ordinary memory at the same three sizes.
- Adapter: the same RTX 5070 Ti as the rest of this page, `adapter_name` printed by the test.

### Inferred

- **That the frame already submits a list and already waits once.** The marginal reading of
  route B (0.8 to 1.6 µs) rests on it; the standalone reading (9.9 to 22.8 µs) is what a
  frame with no submission of its own would pay. The 42 MB a frame already copies is from
  the layer's own frame accounting, not from this test.
- **The 64 KiB card time** (~2.7 µs mapped read against ~1.9 µs copy): scaled from the 1 MiB
  row, not measured at 64 KiB.
- **That a copy component can merge with the frame's existing fence wait.** The 43 to 148 µs
  wait measured here is one copy waited for on an otherwise idle queue; a frame with other
  copies in flight waits once for all of them.

### Still to verify

- **A copy recorded into a graphics list** rather than a copy list, and one per dirty range
  instead of one per resource. Both change the per-command cost measured here, and the
  dirty-range shape is the one a frame's own copy work actually has.
- **The copy engine under the frame's real load**: the wait here was measured on an idle
  queue, so the bytes' share of it (30.8 µs at 1 MiB, 108 at 4 MiB) is what a loaded engine
  would stretch.
- **The staging buffer's memory bill** for a 1 MiB resource rewritten every frame: one extra
  megabyte of system memory, and whether double buffering is needed depends on how far the
  copy lags the write, which no measurement here fixes.
- **`victory2-mem` itself**: `MAPPED_UP_TO = 0` is a change to `home()` and to the test that
  pins it, and neither was touched here.

## Recommendation for `victory2-mem::home()`'s 1 MB line

**Superseded in part by the section above**, which measures the CPU half this one called
unmeasured: on those numbers the line goes to 0 rather than staying at 1 MB. The card-time
reasoning below still holds and is why `read_heavily` stays absolute.

- `read_heavily` stays absolute: any resource the card reads more than about once a frame
  goes to video memory regardless of size. The 57x–104x per-read ratio makes that
  non-negotiable, and it is the branch that actually protects the frame.
- The size test only governs resources the card reads *little*. It was left at 1 MB because
  the CPU half was unmeasured, and the guess was that a per-frame copy costs a command list
  and a submission that a mapping does not. Recording and submitting that list does cost
  10.0 to 20.5 µs — but only for a frame that has no list of its own; inside a frame that
  submits anyway the copy command is 0.8 to 1.6 µs, against 12.4 µs of card time won back at
  1 MiB and 130.7 at 4 MiB.
- **The comment in `home()` should change.** "A mapping is cheaper even if it is rewritten
  every frame" is not what the machine says: a mapping is cheaper in *CPU* time by under two
  microseconds, and in card time it loses at every size measured. The comment should say
  that the branch above it (`read_heavily`) is the one that carries the measurement, and
  that the size test no longer has a measurement under it.
- A second guard is worth adding when the write watch lands: a resource the card reads
  more than once a frame belongs in video memory even if it is 64 KB, and a resource read
  in a scattered pattern should not be mapped at any size either. This measurement
  is a sequential read, which is the best case for the mapped route; a scattered read from
  host memory is worse and has not been measured.

## What is still not measured

- **How many times a frame the card reads a given resource.** This is the quantity that
  decides every case in the table, and no trace of it exists yet. A per-resource read
  count from the S0 call trace, or from a frame with per-resource counters, would settle
  the split better than any bandwidth number.
- **The copy engine under real load.** The copy side was measured on an idle queue. A
  frame already copies about 42 MB of the title's bytes; a per-frame resource copy competes
  with that.
- **The CPU side of both routes** — measured later on this page, §The CPU side: a mapping
  against a copy a frame. It turned out to be 0.8 to 1.6 µs a frame per resource, which is
  why the 1 MB line no longer has a measurement under it.
- **Scattered reads from mapped memory** (textures, index buffers, anything not read
  sequentially). The kernel here reads perfectly sequentially, so 23.9 GB/s at 1 MiB is a
  best case for the mapped side.

## The shapes this added, for the next reader

- A command list from `CreateCommandList` is already **recording**, and `Reset` refuses a
  list in that state (`E_FAIL`). Close it once right after creation if every later use
  starts with `Reset`. Recording into a list that is already closed shows up as `Close`
  returning `E_FAIL`, not at the offending call.
- A buffer the shader reads through a raw SRV needs no resource flags, whether it lives in
  an upload or a default heap; the `ALLOW_UNORDERED_ACCESS` flag is only for the buffer the
  shader writes.
- "Read the whole thing" needs a check that survives the compiler and the driver: a ramp
  and the closed-form sums of its per-lane partitions cost nothing and fail loudly. The
  falsified run is the evidence that the check is live, not decoration.
