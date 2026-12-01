# The card's read bandwidth: video memory against mapped system memory

`victory2-mem::home()` puts a resource the title rewrites every frame into mapped memory
when it is **1 MB or smaller**. That 1 MB was a guess. This page is the measurement behind
it: the same kernel, over the same bytes, once from a `DEFAULT` heap (video memory) and
once from an `UPLOAD` heap (system memory, read by the card over the bus), plus the other
side of the same trade — a copy from mapped memory into video memory.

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

## Recommendation for `victory2-mem::home()`'s 1 MB line

**Keep the number (1 << 20). Change what it claims, and keep `read_heavily` as the real
switch.**

- `read_heavily` stays absolute: any resource the card reads more than about once a frame
  goes to video memory regardless of size. The 57x–104x per-read ratio makes that
  non-negotiable, and it is the branch that actually protects the frame.
- The size test only governs resources the card reads *little*. It stays at 1 MB because
  the measurement does not justify moving it either way: at 1 MB both routes cost under
  50 µs of card time a frame, so the line is inside the noise of a frame budget, and the
  CPU-side saving of a permanent mapping is what decides it. Do not lower it on the
  strength of the 1.4x card-time difference — a per-frame copy costs a command list and a
  submission that a mapping does not.
- **The comment in `home()` should change.** "A mapping is cheaper even if it is rewritten
  every frame" is not what the machine says: a mapping is cheaper in *CPU* time, and in
  card time it is a wash below 1 MB and a loss above it. The comment should say that the
  line is where the absolute cost of a host read stops being negligible, and that the
  branch above it (`read_heavily`) is the one that carries the measurement.
- A second guard is worth adding when the write watch lands: a resource the card reads
  more than once a frame belongs in video memory even if it is 64 KB, and a resource read
  in a scattered pattern should not be mapped at any size below the line. This measurement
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
- **The CPU side of both routes** — recording and submitting a copy against the memcpy a
  mapping saves. This is where the mapping route earns its place, and it is bookkeeping,
  not bandwidth, so it belongs with the frame's per-frame accounting work, not here.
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
