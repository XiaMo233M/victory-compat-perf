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
the frame's draw count: every entry of a 4,096-entry heap changed is 4,096 × 25 ns = 102 µs
in one call, and one entry in twenty changed is 205 entries, 5.1 µs. Both are what the
module's own test asserts.

What that does not include, and is therefore not claimed: the write watch's ask per frame,
the plan's own allocation, and the one call are unmeasured in this layer; so are `GAP` = 8
and the three-quarter threshold, which are chosen numbers, not measured ones. And the two
attempts that failed earlier both copied a whole table **per binding** (t28 cached the
construction and never reached the per-entry work; t33 kept three vectors and a
`CopyDescriptors` for each of 3.2 million tables). Nothing here is per binding: there is one
heap per title heap, and its work is the entries the title wrote.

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
