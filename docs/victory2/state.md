# victory2: where it stands

A second compatibility layer, written against the first one's measured costs rather than
around them. This page is the state of it: what is built, what is proven on the machine,
what is deliberately not started, and what the next step is. It is meant to be read first
by whoever continues.

## What is built, and tested

Six crates of rules and machinery, and one that touches the device. **54 tests, all green**,
`cargo test --workspace` exit 0.

| crate | what it decides | tests |
|---|---|---|
| `victory2-oracle` | records what the title asks of the layer; compares two recordings call by call | 6 |
| `victory2-mem` | where a resource lives: video memory first, mapped only for a small thing rewritten every frame and read once, front to back | 10 |
| `victory2-desc` | identity slots, and only the entries that changed, with a threshold for a whole copy | 6 |
| `victory2-measure` | a frame's distribution (p25/median/p75/p95) and two configurations inside one run | 10 |
| `victory2-lane` | the title hands a frame over and has control back; any wait is reported | 7 |
| `victory2-rt` | ray tracing in three states, the third so the price is known before it is paid | 6 |
| `victory2-dev` | a device, a mapped round trip, the copy engine's bandwidth, a compiling shader, a compute dispatch read back, and the card's read of video memory against a mapping | 9 |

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
- **A compute shader compiles** (`cs_5_1`), and its reads are shaped to be a bandwidth kernel:
  64 threads, each reading 4096 words, writing its own slot.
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
| of that, descriptor mirroring | 12 to 13 ms: about 200 entries a draw at 25 ns |
| the whole working set on the card | 24 GB (15.9 dedicated + 7.8 shared) |
| of which the title's own textures | about 11 GB |
| of which the layer's own allocations and heaps | about 4.4 GB |
| the card's own time, per pipeline | 33 to 54.6 ms |
| the card's copy bandwidth here | 12.7 to 18.7 GB/s |
| the card's read of video memory against a mapped upload buffer | 57 to 104 times |

The working set exceeding 16 GB is **duplication**, not assets that do not fit: the title's
11 GB alone would fit. That is why decision A is "video memory first", and why the thing to
build is not a smaller copy but a cheaper answer to *which bytes changed*.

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

## The next step, in order

1. **The compute pipeline — done.** One object at a time, compiling between each: an empty
   root signature through `D3D12SerializeRootSignature` (the four words `[1, 0, 0, 0]` are
   refused), a `D3D12_COMPUTE_PIPELINE_STATE_DESC`, a `CBV_SRV_UAV` heap whose one table
   holds a raw SRV at `t0` and a raw UAV at `u0`, a dispatch, then a copy and a map to read
   back. `the_card_reads_the_bytes_the_cpu_wrote` checks all 64 lanes.
2. **The measurement it exists for — done, and it changed the rule rather than the number.**
   The card reads video memory 57 to 104 times faster than a mapped upload buffer, and a copy
   into video memory beats a mapped read in card time at every size measured (1 MiB: 30.8 µs
   against 43.9 µs; 256 MiB: 6,762 against 21,475). So `home()`'s 1 MB line is **not** a
   bandwidth result: it is where one host read stops being negligible, under ~45 µs, and both
   routes sit inside a small part of a frame — the choice there falls to CPU bookkeeping, which
   is **still unmeasured**. `home()` now takes the card's read shape (`CardReads`) as well, so a
   small resource the card reads more than once a frame, or reads scattered, is not mapped at
   any size. `docs/victory2/bandwidth.md` has the numbers, design A has the rule, and both
   name what is still missing.
3. **S1 proper**: a resource created once, in video memory, written through a dirty-range
   upload driven by the write watch — the first thing in the new layer that replaces a
   per-frame walk rather than optimising one.

## Shapes that cost attempts, now written down

`docs/victory2/bench-shapes.md` holds the eleven arguments of `D3DCompile`, the four words of
an empty root signature, the six arguments of `CreateCommittedResource`, why
`SetComputeRootUnorderedAccessResourceView` does not exist in `windows` 0.62, the two HLSL
mistakes (`out` is reserved; an unguarded multi-thread write is `X3694`), and — since S3 —
the two-range table, the heap handles, the raw views' required flags, the transition barrier
a read-back needs, and the mapped read-back. Read it before writing device code: the same
shapes have cost this project four attempts.

## Device tests must not run in parallel

Adding a descriptor-heap test alongside the four existing device tests made **four of them
fail in the same run** while the new one passed (`3 passed; 4 failed`). Each test creates its
own device, its own heaps and its own resources, and cargo runs tests in parallel threads by
default. Whether the fault is the driver, the memory budget or the debug layer, the effect is
the same and it looks like a code regression: **a new test that passes reports four old ones
as broken.**

So: device-touching tests belong in **one** test function that does its steps in order, or the
crate needs `--test-threads=1` in its instructions. Everything that can be a pure rule stays a
pure rule (that is why six of the seven crates have no device in them at all), and the device
crate keeps one test per resource kind, run serially. Since S3 the guard is one
`static SERIAL: Mutex<()>` and one `serial()` at the crate root of `victory2-dev`, and every
test that makes a device holds it — eight of the nine do; `a_compute_shader_compiles` only
compiles, so it need not.

This is recorded because it cost a round: the descriptor code was right, the run was not.
