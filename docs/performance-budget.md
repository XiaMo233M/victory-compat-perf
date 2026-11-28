# What a frame of preparing costs, and five things that did not help

One PC: i7 (24 threads), 32 GB, GeForce RTX 5070 Ti 16 GB, Windows 11, 2560x1440,
Series X profile, 2026-11-25 to 2026-11-28. Figures are of diagnostics builds.

Two rules learned the hard way, both of which were broken before they were written down:

- **Scenes are not the same from run to run** (the prologue advances with time, not with
  frames). A comparison of milliseconds between two runs is worthless unless the draws a
  frame are within about 5 %. Either wait for that, or compare **µs a draw**.
- **µs a draw** = milliseconds a frame x 1000 / draws a frame, median over runs, frames with
  200 draws or more. It carries the scene's size and compares across runs that saw
  different parts of it. Every figure below is that, unless it says otherwise.

## Where the time goes

Medians of three runs each: **27.55 µs a draw** for a frame, **17.28 µs a draw** for
preparing it. The probes cost **1.2 µs a draw (5.2 %)**: the same source built without
`--features diagnostics` measures 23.2 µs a draw, so the diagnostics figures are usable.

At about 2,800 draws a frame, preparing is made of:

- **15-22 ms refreshing host copies.** 19,700 refreshes a frame. Their cost is *checking
  7.4 GB of address space a frame*, of which 98.9 % is unchanged; the bytes actually copied
  are 86-100 MB.
- **8-10 ms of copies in the card's memory.** Inside it, `send::take` alone is 4.9 ms and
  moves 326 MB at **12.8 GB/s** - the memcpy floor on this machine is 14-16 GB/s.
- **12-13 ms mirroring descriptors.** About 200 entries a draw, about 25 ns each: read the
  title's 32 bytes, look it up, copy it into the batch, write the slot, keep the reference.
- **2 ms of textures.**

Two figures the layer prints are traps, and both were read wrongly before they were
checked:

- **`N on the GPU` is not time on the card.** It is taken before the submission is sent and
  read after the fence, so it carries the queue's backlog, and the same wait is counted by
  every submission behind it. Summed per pipeline (`the card's time by what ran`, with
  `VICTORY_GPU_TIMING=1`) the card takes **54.6 ms** where the frame line says 116.5.
- **The frame line's `copies` is not the copies stage.** It is `PREPARING[0]`: the refresh
  of host copies. The copies stage is a different figure entirely.

## Five things that did not help

Each was built, measured on the machine, and rejected. The switches are still there and
still off.

1. **Copying a draw's descriptors in one `CopyDescriptors`** (`VICTORY_BIND_BATCH`).
   Driver calls fell from 14.9 to 2.2 a frame and the frame time did not move: the cost was
   never in the calls.
2. **Caching the descriptors a list builds across lists.** 81.4 % of them were found again
   and the time did not move. It also corrupted the picture - wrong textures, missing
   geometry, flicker - and was reverted: whatever the remaining per-entry work is, caching
   the construction does not reach it.
3. **Caching whole tables and copying one range** (`VICTORY_TABLE_MIRROR`). 52.8 % of fresh
   tables repeat a table already built, so this looked like the big one. On the machine the
   picture was **identical to the pixel** at frames 128, 192 and 256, and preparing was
   **13.3 % worse**. Skipping the entries is not possible: the per-list bookkeeping they do
   decides whether the next draw's bindings can be trusted.
4. **Skipping a refresh that can be proven empty** (`VICTORY_REFRESH_SKIP`). The check
   exists and costs nothing, but only **5 %** of refreshes can be proven empty: of those that
   cannot, 62.4 % have a page written since it was taken (real work), 26.2 % overlap a range
   shaders write, 11.3 % are ranges the write journal does not cover yet.
5. **Walking the write journal instead of the range's pages** (`VICTORY_REFRESH_FAST`).
   Fewer steps, but it allocates two vectors per call, and a call happens 19,700 times a
   frame: **11.1 % worse** on the frame, 26.6 % on preparing.

## Two rules that came out of it

- **A cheaper algorithm that allocates once per call loses** when the call happens twenty
  thousand times a frame. Count the allocations a frame before counting the steps.
- **A repeat rate is not a waste rate.** 88 % of refreshes ask for a range the same frame
  already asked for; the reasons above show that almost all of them are asking again because
  something changed, not because the answer was ignored.

## What would have to change

Every block above is at its floor: the copies run at 12.8 GB/s, the descriptor loop is
25 ns of unavoidable small work per entry, and the refresh checks pages the title really
writes. 60 fps needs preparing under 7.1 µs a draw, and 30 fps under 14.2; both need a
mechanism, not a faster loop:

- **fewer entries a draw.** The title builds tables of about 200 entries and the layer
  mirrors every one of them, because a shader may index past the entries its used-resource
  list names. Knowing which programs never index dynamically would cut this.
- **fewer bytes checked.** The 7.4 GB a frame is checked page by page; a write watch that
  answers for a range in one step, rather than a page at a time, is the other half.
- **fewer bytes moved.** 326 MB a frame go up in `send::take` at the floor of the memory's
  bandwidth; only sending less would be faster.
