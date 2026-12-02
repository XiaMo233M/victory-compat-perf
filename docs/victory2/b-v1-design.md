# B v1: the new layer owns the title's descriptor heap, and its mirror

Decision B keeps one heap and rewrites only the entries the title changed. Two things were
settled before this page: the dirty source cannot be the kernel's page watch on the heap as it
is allocated today (`dcd8f1a`), and a guard on that heap, owned by this layer, costs about
**4.9 ms a frame** (`fe7eec4`) against the **17,160 µs** one list thread spends rebuilding its
tables (`f073192`). What was missing is the shape a person can write code from — and one
constraint that changes the contract with the first layer's `shadow`.

That constraint is worth stating in the same breath as the numbers, because it decides the
shape: **while the first layer still watches the same heap, no second party can own the
guards.** Three ways of owning them beside it were tried on the machine and all three died
structurally, not for tuning (`fe7eec4`, `docs/victory2/design.md`, "B's dirty source"):

| what was tried | what happened |
|---|---|
| take the store's fault, open the page, arm it again a frame | the first layer's descriptor sync never learns the store; the title dies at the first heavy frame |
| the same, and feed its bookkeeping (`watch::opened_for_writing`) | the block leaves its protected set while our re-arm makes it read-only again, so the second fault has no owner: `0xc0000005`, write to heap memory, 114 s in |
| take the faults and switch its sync off (`VICTORY_HEAP_SYNC=0`) | the world never loads: 240 s of the menu, 2 blocks a frame — the sync is load-bearing, not an optimisation |

So v1 is not an addition to the descriptor path. It **is** the descriptor path: the layer that
allocates the heap, watches it, keeps the mirror, and is the only owner of every one of those.
This page answers the questions that shape leaves open, in the order a build takes them.

Three premises are taken as given and not argued again: the guard's price (`fe7eec4`), the
refusal of the page watch (`dcd8f1a`), and the per-thread cost of rebuilding tables
(`f073192`).

## 0. What this page answers

| | question | section |
|---|---|---|
| 1 | who holds the 38.0 MiB, and what happens to the first layer's `shadow` sync line | §1 |
| 2 | how the guards are put on, who handles a fault, how they go back | §2 |
| 3 | the persistent heap's shape: slots, a flight's worth, the base arithmetic | §3 |
| 4 | how a dirty page becomes a run of slots, and what page rounding costs | §4 |
| 5 | where this meets S1's upload, the recorder, and the submission | §5 |
| 6 | the smallest version that runs, and its acceptance | §6 |
| 7 | how a lost write shows, how to catch it, and the way back | §7 |
| 8 | the bill, against the numbers already measured | §8 |
| 9 | inferred, measured, still to verify | §9 |

## 1. Who holds the 38.0 MiB

### 1.1 What holds it today

The title's view heap is 1,245,184 slots of 32 bytes — **38.0 MiB** — and every byte of it
answers `VirtualQuery` as `MEM_MAPPED / MEM_COMMIT / PAGE_READONLY` in three regions
(`dcd8f1a`). It is a view of a pagefile-backed section, and that is not the title's choice: it
is where `victory-hle`'s allocator puts it. `XMemVirtualAlloc` turns a 64 KiB page-pool
reservation into a **placeholder** (`xmem.rs:114-125`), and the pages a placeholder shows are
mapped later as views of consecutive slices of one section ("its pages are 64 KiB slices of it,
and a mapping is a view of consecutive slices in place of a host placeholder", `xmem.rs:382-390`).
Placeholders are the one case the allocator does not give the write watch to (`xmem.rs:134-138`:
"placeholders cannot be watched"), and neither a section nor a view of one can be watched
afterwards (`s1-design.md` §8 item 6, measured).

So today's answer to "who holds the memory" is: **our allocator does, and it holds it in the one
way that makes the pages unwatchable.** The measurement and the allocator's shape agree, and
that is the whole of why B's gate came out negative.

### 1.2 What v1 holds it with

The new layer allocates the heap itself, because in this layer `CreateDescriptorHeap` is a title
call we implement and the memory behind the returned handle is ours to place. There is no
mapping to take over: the title never has a pointer of its own, it has the two handles we give
it. That dissolves the question in the title of this section rather than answering it.

The placement v1 uses:

- **a private committed reservation with `MEM_WRITE_WATCH`**, at the title's address
  requirements — the shape `s1-design.md` §8 item 6 measured and `watch.rs::probe` reports as
  watchable and exactly answering; a private `VirtualAlloc2` reservation with the watch, made
  with the address-requirement parameter, is watchable, and a reservation committed in parts
  later is still watched.
- **no placeholder, no section, no second view.** The heap is CPU memory nothing on the card
  points at: the card reads *our* mirror, not the title's heap (`design.md:116-117`: the title's
  heap is plain CPU memory). A private reservation is also not shown at two addresses, so the
  alias machinery the first layer needs — `cover`, `open`, `views_mapped`, `MANY_VIEWS`
  (`watch.rs:9-27`) — has nothing to do here. That is the second thing v1 deletes, and it is not
  a small one: those hooks are what serve the three deaths in the table above.
- **the CPU descriptor handle is an address in that reservation.** The title adds an increment to
  the handle it was given and copies 32-byte records with plain stores; it must keep working.
  Handing it an address inside our array keeps every one of those stores observable, and keeps
  `CopyDescriptors`' source argument a real descriptor array.
- **the GPU descriptor handle is our mirror's base plus `slot × 32`** (§3). Both handles are
  affine in the slot number, which is what keeps the title's own arithmetic on handles correct,
  and is the same reason `victory2-desc` chose the identity mapping (`lib.rs:70-72`).

The two arrays v1 owns, then:

| | bytes | why |
|---|---|---|
| the title's heap, as we place it | 38.0 MiB | 1,245,184 × 32; watchable, CPU-written |
| our mirror | `M × 32` (22.5 MiB at `M` = 737,855) | shader-visible, one per heap (§3) |
| what our copy holds, as a bitmap | `M / 8` (90 KiB) | one bit a slot: `Written` cannot stay a `Vec<u32>` (§3.3) |

Against the first layer, which keeps a last-seen shadow of the same 38.0 MiB *and* the host
heap, this is one array less — and `state.md:55-64` names duplication like that as the reason the
working set reached 24 GB.

### 1.3 The sync line: what changes, job by job

`sync_heaps` (`descriptor.rs:405-584`) is the first layer's mirror of the title's raw-written
records. It is the thing the three deaths were about, and it is where v1's ownership change is
visible. Its five jobs, and where each goes:

| `sync_heaps`'s job | line | under B v1 |
|---|---|---|
| ask what changed (`written.take(start, end)`) | `:451` | the watch's page set — one `take` a frame (§2) |
| read the pages and compare them with the last-seen bytes (`copied.changes`) | `:465-497` | **deleted.** Copying an unchanged entry rewrites the bytes it already holds, so there is nothing to compare (`heap.rs:46-52`). This is the `3,794 µs` row of `fe7eec4` gone from the bill, not made faster |
| translate the record and make, null or twin the host descriptor (`host.mirror`) | `:562-566` | moved to the moment the view is made: the record we put in the title's slot **is** the D3D12 descriptor, so the copy has nothing left to translate. That is a twin for every slot, not only for buffer views (`VICTORY_RAW_VIEWS`) |
| defer a record to the draw that reads it through a table (`copied_wait`) | `:568-570` | **deleted.** A byte copy has nothing to defer |
| print the frame line (`sync_line`, "descriptor records the title copied into its heap as bytes") | `:632-672` | B's own line, under the same names where they mean the same thing, so two runs compare instead of two vocabularies |

Two contract changes follow, and they must be written down because they are the reason the three
attempts died:

1. **The heap must not be registered in `SHADER_HEAPS`** (`descriptor.rs:132`). A heap there is
   one `sync_heaps` walks and mirrors; a heap that is also in the new layer's care would be
   taken twice, and the page set would be split between two askers — each ask resets the
   kernel's bitmap, so the second asker steals the first one's pages. One owner per reservation
   is not a style rule here, it is what makes the page set correct.
2. **`VICTORY_HEAP_SYNC=0` is a transition that requires v1 to already be writing the mirror.**
   The third measured death ran with the sync off and *nothing in its place*, which is why the
   world never loaded. v1 *is* the replacement, so the same switch with v1 on is the one
   experiment that has never run (§9, item 1).

What the title loses, stated plainly: the old path's per-record translation made a distinction
the byte copy cannot — a record that names a view of a texture, a record that names nothing, and
a record a draw table would build later. v1 makes that distinction when the descriptor is made
instead, which is where it belongs; the copy that follows is a copy.

### 1.4 Why the three deaths cannot happen here

| the death | its mechanism | why v1 cannot repeat it |
|---|---|---|
| the first layer's sync never learns the store → its mirror goes stale | two watchers, one of them not ours, over one page set | there is no second watcher: the heap is not in `SHADER_HEAPS` and not in `Shadow::written` |
| the second fault has no owner (`0xc0000005`) | its `open` drops the block from its protected set, our re-arm makes it read-only again, so the retry faults into a page nobody is watching | with the kernel's watch there is no protection to own and no retry to lose (§2.1) |
| the world never loads with the sync off | the sync was doing the mirroring, and nothing replaced it | the mirror *is* the replacement, written every frame from the page set |

The first two are also why the guard remains a fallback only: a guard is only safe when the layer
that sets it is the only party that will ever take it, and v1's chosen mechanism removes the
question instead of winning it.

## 2. The dirty source: the mechanism, chosen

### 2.1 Three mechanisms, and the two that cost more than they save

| mechanism | faults on | needs from us | price on this heap | verdict |
|---|---|---|---|---|
| `MEM_WRITE_WATCH` + `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` | nothing: the kernel keeps a bit a 4 KiB page | that we allocate the memory, private and not a section or a placeholder | the ask: **≈0.30–0.52 ms a frame**, derived (§8) | **v1's mechanism** |
| a read-only page and a vectored handler on the store | stores only | owning the whole guard: arming, the fault, the alias cover, the kernel-write hooks (`writing`, `kernel_writing`, `views_mapped`) | 14.07 µs of handling + 870 µs of protection a frame, and the kernel's delivery is not in either (`fe7eec4`) | the fallback, for a heap we must inherit as a section view |
| `PAGE_GUARD` and a vectored handler | **reads and stores** | the same, plus every CPU read of the title's records becomes an exception | our own layer reads those records — a draw's table key, the recorder — so the guard bit would fire on the read path, thousands of times a frame | rejected |

`PAGE_GUARD` is rejected on a fact of this layer rather than a preference: the records are read
by us, not only written by the title, and the first layer's own `readable` loop is 17.7 % of a
draw's descriptor work (`state.md`, `9d1f5fa`). A mechanism that turns each of those reads into
an exception has priced itself out before any measurement.

The guard stays in the design for one case, and the case is honest: **a heap the new layer did
not place.** A section view we inherit (the transition of §1.3; a title that maps a descriptor
heap itself) cannot be watched, and then the choice is a guard or a whole-table copy a frame
(§7's switches). The guard's shape is already written and tested as arithmetic
(`crates/victory2-desc/src/guard.rs`: `Pages`, `runs`, `rearm`, `spread`), so a build does not
start from nothing.

### 2.2 Arming and re-arming

With the kernel's watch there is no arming: `MEM_WRITE_WATCH` is given at reservation time
(`xmem.rs:136-138` is where the first layer gives it, to the reservations that are not
placeholders), and the kernel sets a bit on every store to a watched page. The whole lifecycle
is one call a frame:

1. `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` over the reservation, once, at the frame boundary —
   it returns the pages written since the last ask *and clears them*, which is the frame's dirty
   set in one call.
2. Clip each page to the heap's own page range (a reservation may be larger than the heap it
   holds) and turn the pages into runs (`guard.rs:138`).
3. That is the whole take. There is no handler, no protection change, no thread, and no
   recovery step — the third thing v1 deletes.

The guard path, if it is used, has the lifecycle `fe7eec4` measured and priced: a page armed
read-only, a store faulting, the handler noting the page and giving the write back, and the pages
of the frame's take armed again in runs, one `VirtualProtect` a run. Arming **whole 64 KiB
blocks** rather than pages is what keeps that at 154.6 calls a block (2,815 ns each) instead of
2,472 calls a page; `design.md:279-282` reached the same conclusion from the same unit prices.

### 2.3 A fault on another thread

With the kernel's watch the question does not arise, and that is most of why it was chosen: no
handler runs, so there is no thread to attribute a store to.

With a guard it is the sharp edge that killed the second attempt. Three rules, and they are the
ones `guard.rs:33-43` is built for:

- the handler is process-wide (`AddVectoredExceptionHandler`) and runs **on the faulting thread**,
  whichever thread the title happened to store from — a title thread, a list thread, a worker;
- so the handler may only take a bit, with one atomic operation, and change one page's
  protection. It may not allocate, lock, or call anything that could fault while holding what
  another thread wants (`Pages` holds no lock for exactly this reason);
- a page one thread has already opened can fault a second time on another thread. That second
  fault must find an owner. The first layer solves it by opening every view of the page at once
  (`cover`, `open`); v1's guard fallback must either do the same or hold a per-page "in the
  handler" mark. If it does not, the retry faults into a read-only page with nobody watching, and
  the title dies exactly as `fe7eec4` records.

## 3. The heap's shape

### 3.1 Slots, and the ceiling the driver sets

The mirror is a `D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV` heap with
`D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE`: the card reads it through a table, so it must be
shader-visible (`heap.rs:70-71`).

The ceiling is the driver's, and this tree already measures it: `probe_view_limit` tries
`UNCAPPED_VIEWS` (2^21) and falls back to `PORTABLE_VIEWS` (**1,000,000**) — one host hung on a
view index past the end of a capped heap, another removed the device on a fault past it
(`host.rs:1447-1517`). On this machine the answer is 1,000,000, which is less than the title's
1,245,184 slots, so the first-layer arithmetic that lives with the same limit applies unchanged:
the mirror keeps `M` = the heap's null slot less the dynamic slots that a list's own tables take
(`host.rs:1522-1533, 1596-1605`) = **737,855** title slots, and every slot at or past `M` reads
the heap's null slot.

That is not a workaround, it is the contract the title already runs under: the highest title slot
seen in the retail world is **about 720,000** (`host.rs:1527`), under 737,855. So the cap costs
nothing today and is a number v1 inherits rather than invents — with one consequence that must be
counted: **a slot past `M` can never be mirrored**, so if the title ever reaches 737,855 the
answer is a different heap shape (a second mirror heap with its own null slot), not a bigger
`NumDescriptors`.

### 3.2 A flight's worth: the arithmetic that decides

`heap.rs` states the rule: a heap the card reads needs one copy a flight, because an entry a
frame still executing may be reading cannot be rewritten under it (`heap.rs:282-298`). The rule
is right and the arithmetic of this heap does not allow it:

| | slots | one heap holding every flight | separate heap a flight |
|---|---|---|---|
| title's heap | 1,245,184 | `flights × slots ≤ 1,000,000` → **impossible at `flights` = 1** | `slots ≤ 1,000,000` → **impossible** |
| the mirror as capped (`M`) | 737,855 | `flights ≤ 1` | `flights ≤ 1` |
| on a host that takes 2^21 | 1,245,184 | `flights ≤ 1` (2 × 1,245,184 > 2,097,152) | `flights ≤ 1` |

So on this heap, at either ceiling and in either shape, **the mirror is one heap and one
flight** — not because one flight is cheaper, but because the title's heap is bigger than the
driver lets one shader-visible heap be, and the mirror's slot count is capped first. What that
costs is the gate: every frame's `CopyDescriptors` must wait until no command list that
references the mirror can still run, which is the fence of the frame before — the same fence
`wait_one` already waits for when the lane is full (`victory2-lane/src/lib.rs:53-61, 94-110`).

That is a real price and it must be in the report, not discovered later: with one flight the
descriptor write is serialised against the card, so the lane's overlap is lost *for this write*,
while S1's memcpy and its copy stay overlapped. Two ways out, in order of how much they cost to
try:

1. **The fine gate.** Write only the slots that are dirty *and* that no in-flight frame reads.
   The recorder knows every slot a frame's tables bind, so the set exists; the test is a
   subtraction of two sorted lists, not a lookup. That keeps one heap and gains the overlap back
   on the frames where the dirty slots and the in-flight read set do not meet.
2. **A smaller heap.** Cap the mirrored range below `1,000,000 / 2` and take two heaps — which
   costs the null-slot contract for every slot past 500,000, and the title already uses 720,000.
   Not available for this title.

`heap.rs`'s interface needs the number, not the rule: `heaps(shape, in_flight)` must become "how
many heaps the ceiling allows", and `base(shape, flight)` must become the slot's identity within
its heap, since with separate heaps the flight selects the *heap*, not an offset inside one. The
`flight × slots` form is the shape for a heap small enough to fit twice; this one is not, and a
build that keeps the old form will produce an offset past the null slot.

### 3.3 What `heap::plan` must become

`plan` is right about what to copy and too expensive at this size, in two places:

| the cost | why | what v1 needs |
|---|---|---|
| `Written` is a `Vec<u32>` of slots (`heap.rs:84-90`) | at 1,245,184 slots a full record is 5 MB, allocated and rebuilt by `covered` every frame (`heap.rs:334-346`), which sorts it | a **bitmap**: `M / 8` = 90 KiB, `covered` becomes an OR of the runs, and `is_full` a popcount |
| `plan` sorts and dedupes `dirty` (`heap.rs:247-250`) | 316,416 entries a frame (2,472 pages × 128, §4) sorted per frame is milliseconds, not microseconds | an **ascending** input, which the page source gives for free, and a scan that unions two ascending sets instead of sorting |

The first is arithmetic: a `Vec<u32>` at this size allocates 5 MB a frame and sorts a million
entries, and the frame is 17 ms long on a good day. The second is why §4's page unit is not
merely a bookkeeping detail: it decides whether the plan walks pages or entries.

## 4. From a fault page to a run of slots

### 4.1 The one multiplication

A slot is 32 bytes, measured on the device and not assumed (`design.md:152-155`). So:

| unit | slots | where it comes from |
|---|---|---|
| one 4 KiB page | **128** | the kernel's watch, and the guard's unit |
| one 64 KiB block | **2,048** | the first layer's accounting unit (`watch.rs:33-36`) |
| the page a slot is in | `slot / 128` | division; no table |
| the slots a page names | `page × 128 ..= page × 128 + 127` | multiplication; no table |

Page to slots is one shift (`<< 7`), and the reverse is one division. There is no map to build
and nothing to allocate: the identity mapping is what makes that true (`lib.rs:68-72`).

### 4.2 What page rounding costs, and why it is still the right unit

Measured, on the heavy windows of `fe7eec4`: **154.6 blocks** of the heap's 608 trip a guard on a
frame — 2,472 of its 9,728 pages, a quarter of the heap — and **85,422 entries** of 1,245,184
genuinely changed (7.0 %). Multiply it out:

| | entries | bytes | copy at 2.5 ns an entry |
|---|---|---|---|
| truly changed (`fe7eec4`) | 85,422 | 2.61 MiB | 214 µs |
| named by the pages | 2,472 × 128 = **316,416** | 9.66 MiB | **791 µs** |
| the inflation | **3.70×** | 3.70× | **+577 µs** |

So a plan fed from pages copies 3.7 times the entries that really changed, and the `224 µs` of
"the make" in `fe7eec4` is the price of the *exact* set, which only a byte compare produces.
**`fe7eec4`'s 4.9 ms therefore does not include the page inflation**, and a build that takes the
page set straight to the copy pays about **5.5 ms**, not 4.9. That correction is worth 0.58 ms and
it belongs in the design rather than in a surprise.

The other side of the same trade is that the compare which buys the exact set costs **3,794 µs**
for 9.66 MiB — six and a half times the 577 µs it saves. So the right answer is not "compare
harder", it is **do not compare**, and accept the 3.7× in entries:

| the frame's dirty-source bill | per frame | source |
|---|---|---|
| guards: faults + protection + make, **no compare** | 14 + 870 + 801 = **1.69 ms** | `fe7eec4`'s unit prices, page-rounded |
| the kernel's watch: the ask + make, no compare | ≈ 0.30–0.52 + 0.80 = **1.1–1.3 ms** | derived (§8) |
| either, with the compare, exact set | 4.9 ms | `fe7eec4` |
| the first layer's own guards path, same heap | 9.35 ms | `fe7eec4`, `t71` |

The 3.7× is also why the 75 % rule fires sooner here than in an entry-shaped design: the page set
saturates a count of slots long before the entries do. §4.4 is the other half of that sentence —
firing sooner is not the same as firing cheaper, and at this heap's size it is not cheaper.

### 4.3 `GAP` is inert here

`GAP` = 8 entries, measured and defended (`design.md:184-190`): two runs are joined across a gap
of at most 8 unchanged entries because copying an unchanged entry writes the bytes it already
holds. With a page source that constant can never fire, and the reason is arithmetic rather than
measurement: between two runs made of whole pages there is at least one page nobody wrote, so
the gap is at least 128 slots — sixteen times `GAP`. Every joinable pair is already one run
because two adjacent pages are contiguous by construction.

Two consequences:

- the run count is the **page-run** count, and `fe7eec4`'s 394 runs (at `GAP` = 8, from the
  entry set) is an **upper bound** on it, not an estimate: the page set contains the entry set
  and is closed under each page, so it cannot break a run the entries did not break;
- the join rule that *does* matter is the page gap, and it should stay 0: joining across one
  missing page adds 128 entries (320 ns) to save one range (25 ns on the mirror). `guard.rs`'s
  `runs(pages, gap)` already takes that number and `rearm` prices it.

So a build should not port `join` to this path at all. It should walk pages, merge adjacent
pages, and emit one `Segment` a run of `128 × pages` slots.

### 4.4 The three-quarter rule, and what it is worth here

`WHOLE_ABOVE = 0.75` (`lib.rs:37-43`) is the planner's rule and v1 keeps it — as a ceiling, not
as a saving, because the prices the rule was drawn from do not look the same at this size.

The choice it makes is one `CopyDescriptorsSimple` over the whole table against one
`CopyDescriptors` over the runs. On the mirror a run costs **25–27 ns** and an entry **2.5 ns**
(`design.md`, "B, measured"), so the frame's 394 runs are about **10 µs** of call against 791 µs
of entries: the call is a hundredth of the copy, and that 10 µs is all a whole-table copy saves.
What it costs is the entries the pages did not name — `M` − the page set, which at the measured
figures is 737,855 − 316,416 = 421,439 entries, **1.05 ms**. At exactly 75 % of the pages the
runs carry 553,391 entries (1.38 ms + 10 µs) against the table's 737,855 (1.84 ms). So on these
prices the threshold sits at "the pages already cover the table", not at three quarters, and a
build must not assume the rule fires.

Two things keep the rule in the code:

- **it is the ceiling on page rounding.** A frame whose pages cover the table can never cost
  more than one copy of the table, so the page unit's 3.70× is bounded by a constant of the heap
  rather than by the title's writing — which is the property §4.2 needs;
- **it is the correctness fallback.** `Rebuilt` and `FirstFill` are already whole-table answers
  (`heap.rs:244-256`), and `VICTORY2_DESC=whole` (§7) is the switch for a heap whose pages cannot
  be trusted. The threshold is that same code path.

So v1 keeps the constant, prints how often it fires, and does not depend on it: a firing frame
says the title rewrote its whole heap, which is worth knowing whether or not the copy came out
cheaper (§9 item 6).

## 5. The seams: S1, recording, submission

The mirror is not an upload, and the difference decides the seam. `CopyDescriptors` and
`CopyDescriptorsSimple` are `ID3D12Device` methods: they run **on the calling thread and are
done when they return**. They are not command-list calls, take no barrier, use no copy engine,
and signal no fence. So:

| | S1's upload (`s1-design.md` §1) | B's mirror |
|---|---|---|
| runs on | our prepare thread | our prepare thread |
| reaches the card through | the frame's prelude list, copy engine | nowhere: the card reads the heap the bytes are in |
| ordered against the card by | the queue's own order | the fence of the frame that last read the heap (§3.2) |
| costs a submission | yes, rides the frame's | no |
| per frame | memcpy + one `CopyBufferRegion` a run | one `CopyDescriptors` |

Who writes the mirror, and when:

1. **the take** — the frame's pages, at the frame boundary, on our prepare thread (`Backend::begin`,
   never the title's thread: `victory2-lane/src/lib.rs:53-61`);
2. **the plan** — pages to runs to `Segment`s (§4.3), with the 75 % check (§4.4);
3. **the gate** — the previous frame's fence, observed. With one flight this is the same wait
   `wait_one` already performs (`victory2-lane/src/lib.rs:98`), so it costs the prepare thread
   and never the title;
4. **the copy** — one `CopyDescriptors` (or one `CopyDescriptorsSimple`), source and destination
   offsets the same number because of the identity mapping (`heap.rs:127-132`);
5. **the record** — the frame's lists bind `mirror.get_gpu_descriptor_handle_for_heap_start() +
   slot × 32`; nothing else changes, because the handle is affine in the slot;
6. **the submit** — no new work. The card reads the mirror because the table points into it.

Two notes that a build will otherwise get wrong:

- **S1's prelude is the wrong place for this.** A prelude entry would have to be a command, and
  there is no command that copies descriptors. Putting the mirror's work in the prelude's *time*
  window is right; putting it in the prelude's *list* is not possible.
- **the mirror's per-frame bill belongs in S1's own `Frame`** (`victory2-s1/src/lib.rs:338-362`)
  as `desc_*` fields beside `ask_us`/`memcpy_us`/`record_us`, so the two shapes print one line
  and the frame line stays comparable with the first layer's decomposition
  (`s1-design.md` §6.4).

The frame's **read set** — the slots its tables bind — is the fourth seam, and v0 does not need
it: uploading a superset is still correct (§3.2's fine gate is the only consumer, and it is an
optimisation with a correctness-neutral fallback).

The ownership contract this leaves the title is the same one S1 states, one step stronger,
because there is no copy on the card: **a byte written into a descriptor slot before the frame's
hand-over is what that frame's draws read; a byte written after it may be read by a later
frame.** A title that writes a descriptor and binds it in the same frame is following the
console's rule and cannot tell the difference; a title that rewrites a table another in-flight
frame is reading is relying on execution timing, and §3.2's fine gate is where that is paid for
properly.

## 6. v0: one heap, one resource, one closed loop

### 6.1 What the test does

One device test, `the_title_writes_one_slot_and_the_card_reads_it`, in `crates/victory2-dev`
(device tests hold the crate's `SERIAL` lock: two of them in parallel take each other down).
No lane, no S1, no second heap.

1. **the title's heap**: `VirtualAlloc2(128 KiB, MEM_COMMIT | MEM_RESERVE | MEM_WRITE_WATCH)` at
   an address of our choosing, filled with a null descriptor — 4,096 slots of 32 bytes, 32 pages.
2. **the mirror**: `CreateDescriptorHeap(CBV_SRV_UAV, 4,096, SHADER_VISIBLE)`, plus two 256-byte
   buffers A and B, each with a raw SRV, a root signature with one table of one SRV range, and a
   compute program that writes into a UAV what it read through the table.
3. **frame 0, the fill**: `Written::nothing` → `plan` says `FirstFill` → one
   `CopyDescriptorsSimple(4,096)`; slot 7 is A's SRV; dispatch; readback equals A's bytes.
4. **frame 1, one slot**: the *title* writes 32 bytes at slot 7 — B's SRV — with a plain store.
   `take()` must name exactly page 0; `plan` must answer `Runs` of one segment,
   `Segment { first: 0, count: 128 }`; exactly **one** `CopyDescriptors` recorded; dispatch;
   readback equals B's bytes.
5. **frame 2, nothing**: no store. `take()` names no page, `plan` is `Nothing`, **zero**
   `CopyDescriptors`, and the readback still equals B's bytes.
6. **the falsified run**: with `VICTORY2_DESC_DROP=1` the one copy is not made, and the readback
   must still read **A's** bytes — the test fails, naming the page. A check that has never failed
   is decoration (`s1-design.md` §5.3 makes the same argument about its own verify pass).

### 6.2 v0's acceptance

| | the number |
|---|---|
| `CopyDescriptors` calls | **1** on frame 1, **0** on frame 2, 1 on frame 0 |
| the run copied on frame 1 | `first = 0`, `count = 128` — page 0's slots, and nothing else |
| what the card reads | A's bytes after frame 0, B's after frame 1, B's after frame 2 |
| the falsified run | the frames-1 and 2 comparisons fail at slot 7 |
| timers printed | `ask_us`, `plan_us`, `copy_us`, `record_us`, `execute_us` |
| the gate | `cargo test -p victory2-dev` green, `cargo test --workspace` exit 0 |

### 6.3 What v0 cannot show, and the honest reason

**A descriptor heap cannot be read back, so "the mirror is byte-exact" is not a claim v0 can
make.** `GetCPUDescriptorHandleForHeapStart` is a handle for `CopyDescriptors`, not an address
(`heap.rs:24-29`), and reading through one is undefined. What is checkable is the *effect*: the
card reads the resource the descriptor at that slot names, which is what steps 3–5 compare. The
byte claim stays on the CPU side — the title's page bytes against a shadow — and §7's sampling is
where it lives.

Also not in v0, and each a later step: any flight arithmetic (§3.2 — there is one heap and no
frames in flight), the 75 % rule beyond the first fill, a guard as the source, more than one
descriptor heap, sampler heaps, the read set, and the lane.

### 6.4 v0 as built, and what it measured

`crates/victory2-desc/src/own.rs` (the reservation, the pages-to-runs arithmetic, the plan, the
counts, the two switches) and `crates/victory2-desc/tests/own.rs` (the one device test). The
demonstration switch is `VICTORY2_DESC_OWN`, **off by default and read by nothing** — v0 is a
device test, not a path the title is on, and with the switch off nothing in this repository
behaves differently than it did before.

| | as built |
|---|---|
| the title's heap | `VirtualAlloc2(MEM_RESERVE \| MEM_COMMIT \| MEM_WRITE_WATCH, PAGE_READWRITE)`: 128 KiB, 4,096 records of 32 B, 32 pages; private, no placeholder, no section, registered in nothing (§1.3's contract 1) |
| the mirror | `CreateDescriptorHeap(CBV_SRV_UAV, 4096, SHADER_VISIBLE)`, and two 256-byte buffers behind raw SRVs |
| the ask | one `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` a frame over the reservation; the granularity it reports is asserted to be 4,096 |
| pages → runs | `page × 128`, `guard::runs(pages, 0)`, one `Segment` a run — no entry join, no compare (§4.3) |
| the copy | `CopyDescriptorsSimple(4096)` on the fill; `CopyDescriptors` over the runs after it |
| the card's answer | a compute kernel reads through a table based at slot 7 of the mirror and writes what it read through a root UAV; the readback is the bytes of whichever buffer that descriptor names |

The counts, which are asserted (release, three runs, the same numbers every time):

| frame | pages | runs | copies | entries | the card read |
|---|---|---|---|---|---|
| 0, the fill | 32 | 1 | **1** (`CopyDescriptorsSimple(4096)`) | 4,096 | A |
| 1, one plain 32-byte store into slot 7 | **1** (page 0) | **1** | **1** (`CopyDescriptors`) | **128** | B |
| 2, nothing stored | 0 | 0 | **0** | 0 | B |

The timers, printed and never asserted (µs, release, the range over three runs):

| frame | `ask_us` | `plan_us` | `copy_us` | `record_us` | `execute_us` |
|---|---|---|---|---|---|
| 0 | 8.4–11.1 | 0.3–0.5 | 13.1–14.6 | 7.2–15.0 | 1,709–7,474 |
| 1 | 1.9–4.0 | 0.4–0.8 | 2.5–6.6 | 0.5–2.0 | 451–714 |
| 2 | 1.2–2.3 | 0.2–0.3 | 0.0–0.3 | 0.0–0.1 | 742–757 |

What those numbers say, and what they do not:

- **The ask is priced by the pages it names, not by the range it walks.** The same 128 KiB costs
  8.4–11.1 µs when 32 pages are named and 1.9–4.0 µs when one is. §8's 0.30–0.52 ms for the
  title's heap is a straight line through a 2 GiB series and v0 cannot confirm it — 128 KiB is
  300 times smaller — but the page term is the one that dominates, which is what the line assumes.
- **The copy is the small part.** 4,096 entries in 13.1–14.6 µs is 3.2–3.6 ns an entry, a little
  over `device.rs`'s 2.5 ns on the same kind of heap (a smaller table and a cold path), and one
  run of 128 costs 2.5–6.6 µs — the run's own 25 ns is visible at that size, which is what §4.4
  said would happen.
- **`execute_us` is the fence, not the loop.** One dispatch and an idle-queue `Signal` and wait is
  450–760 µs. v0 does not price a frame; it prices the three steps a frame's descriptor work is
  made of, and the submission is not one of them.
- **Not measured**: anything at the title's size. 4,096 slots is 1/304 of 1,245,184, one heap is
  not one flight, and there is no second asker who could steal the page set.

The capability v1 rests on, now measured rather than inferred (§9's item 7, for one descriptor
kind): **a CPU descriptor handle that is an address in a reservation this layer placed is accepted
by the driver.** The raw buffer SRV made into slot 7 of the watchable reservation left 13 of its
32 bytes nonzero, a plain 32-byte store after it made the kernel's watch name page 0, and
`CopyDescriptors` read that memory into the mirror — after which the card read B. Sampler and
texture views are not covered by this run.

The falsified run, and its exit code: `VICTORY2_DESC_DROP=1` leaves frame 1's run out of the
copy, the mirror keeps A's record, and the card reads A (words from `0xA000_0000`) where the test
requires B (`0xB000_0000`). The test fails at that assertion, exit code 101, and the message names
slot 7 and page 0. Without the variable the same binary passes. A check that has never failed is
decoration, so this is the check's own proof.

## 7. Failure modes, and the switches back

| failure | what the card does | how it is found | the switch |
|---|---|---|---|
| **a store the source missed** (a page never named) | reads the previous descriptor: a texture from a released resource, a vertex buffer with the last frame's stride, a stale constant buffer. The cheap version is a wrong frame; the expensive one is a descriptor pointing at freed memory, which is a device removal | **the complement sample**: compare *pages the take called clean* against a shadow, `n` pages a frame. A difference there is a missed write by definition — sampling the pages it did name only re-tests what is already known | `VICTORY2_DESC_VERIFY=<pages>` |
| a **torn** 32-byte record (the title's store split by our copy) | a descriptor holding half of each of two views: fields from different resources, so usually a wrong read and sometimes a bad address | the same sample; and the copy is per page, so a tear can only happen inside one page and never across the copy's own boundaries | as above |
| a page taken and **never re-armed** (guard fallback only) | silent from then on: the next store there is invisible | a free invariant: `armed pages == pages − pages whose take has not been re-armed`; a break is a leak, not a timing question | — |
| **a second asker** on the same reservation | neither side sees a complete page set; intermittent wrong frames | assert the ownership: the heap is in exactly one registry (§1.3), and one `OnceLock` names its owner | — |
| **the gate missed** (a copy while a list is in flight) | a frame drawn from a different frame's descriptors; intermittent, and the worst kind to find | the flight's fence is the gate; count the copies made while the fence is unmet — that count must be 0 | — |
| **the ceiling reached** (a slot at or past `M`) | the null slot: the draw reads nothing, which is visible | count and print the first slot at or past `M` in a frame | a second mirror heap |

The way back, in the order a person should reach for it:

| switch | meaning | when |
|---|---|---|
| `VICTORY2_DESC=mirror` | the design above | default |
| `VICTORY2_DESC=whole` | every frame copies the whole table, one `CopyDescriptorsSimple`, no watch and no page set | the heap turns out unwatchable, or a missed write is suspected: correctness first, at 22.5 MiB of entries a frame |
| `VICTORY2_DESC=off` | the old path (first layer) or nothing (new layer) | the last resort, and the one the third measured death was |
| `WHOLE_ABOVE` = 0.75 | per frame, as the planner already decides | automatic (§4.4) |
| `VICTORY2_DESC_VERIFY=<pages>` | the complement sample | a dev build, or a suspicion |
| `VICTORY2_DESC_DROP=<n>` | drop the frame's `n`-th run | proving the verify path is live |

The 75 % rule is the design's own fallback and it is already written (`lib.rs:37-43`,
`heap.rs:259-271`). §4.4 shows what it is worth on this heap: it bounds the page rounding and it
is the same code path as `Rebuilt`/`FirstFill`/`--desc=whole`, so it is kept — but it is not a
saving, because at 75 % of the pages the runs are already cheaper than the table. So do not build
on it firing and do print it when it does: a frame that takes the whole-table route says the
title rewrote its whole heap, and that is a fact about the title rather than a win.

## 8. The bill against the measured numbers

Every item, with where it comes from. Where a number is a measured block it is timed; where it is
"priced" it is a measured unit cost multiplied out, which is how `fe7eec4` prices the protection
and the make, and it says so.

| per frame, heavy windows | value | source |
|---|---|---|
| the heap | 38.0 MiB, 1,245,184 slots, 9,728 pages, 608 blocks | `dcd8f1a`, `fe7eec4` |
| pages written | 2,472 (154.6 blocks, 25.4 % of the heap) | `fe7eec4` |
| entries really changed | 85,422 (7.0 %) | `fe7eec4` |
| entries a page-fed plan copies | 316,416 (3.70×) | derived, §4.2 |
| the guard: fault handling | 14.07 µs (90 ns a fault) | `fe7eec4` |
| the guard: protection, in and out | 870 µs (154.6 × 2,815 ns × 2) | `fe7eec4` |
| the kernel's watch: the ask | ≈ 0.30–0.52 ms | derived from `s1-design.md` §2.1 |
| the make, exact set | 224 µs (85,422 × 2.5 ns + 394 runs × 25 ns) | `fe7eec4` |
| the make, page-fed | 801 µs (316,416 × 2.5 ns + ≤394 × 25 ns) | derived, §4.2 |
| the compare (only with an entry-fed plan) | 3,794 µs for 9.66 MiB | `fe7eec4` |
| one list thread rebuilding its tables | 17,160 µs | `f073192` |
| the first layer's own guards path, same heap | 9.35 ms | `fe7eec4`, `t71` |

And the check that the published figure is the sum of its parts, which it is:

```
14.07 (faults) + 870 (protection) + 3,794 (compare) + 224 (make, exact) = 4,902 µs ≈ 4.9 ms
```

v1's two shapes, priced:

| | per frame | of one list thread's 17,160 µs |
|---|---|---|
| guards, no compare, page-fed | 14 + 870 + 801 = **1.69 ms** | 9.8 % |
| the kernel's watch, no compare, page-fed | 0.30–0.52 + 0.80 = **1.1–1.3 ms** | 6.4–7.6 % |
| `fe7eec4`'s published figure | 4.9 ms | 28.6 % |
| the first layer's guards path | 9.35 ms | 54.5 % |

Three of those numbers are inferences and are marked so in §9: the ask's price, and both
page-fed makes. The fault handling and the protection are `fe7eec4`'s own, and the compare is a
measured block whose removal is the design's claim, not a measurement.

## 9. What is inferred, what is measured, what is still to verify

### Design inference (this page's argument, not a measurement)

- **The heap is ours to place.** This layer implements `CreateDescriptorHeap` itself, so the
  memory behind the handle a title receives is a reservation we make — that is the premise §1.2
  rests on, and the first layer's opposite (a view of a section made by the allocator) is what
  `dcd8f1a` measured.
- **The compare leaves the bill.** It exists to translate a record into a host descriptor
  (§1.3); with a byte mirror, copying an unchanged entry rewrites the bytes it holds
  (`heap.rs:46-52`). The inference is that nothing else needed the compare — the old path's
  make/null/twin decisions move to the moment the descriptor is made.
- **A page-fed plan is 3.7× the entries and cheaper anyway.** 316,416 entries at 2.5 ns is
  791 µs; the compare that would cut them to 85,422 costs 3,794 µs (`fe7eec4`, priced).
- **The kernel's watch is available once we allocate.** The refusal in `dcd8f1a` is the
  allocator's placeholder and section (`xmem.rs:114-138`), and `s1-design.md` §8 item 6 measured
  that a private `VirtualAlloc2` reservation at the title's address requirements is watchable and
  answers exactly. That the title's descriptor heap needs no section is `design.md:116-117`.
- **The ask's price at this size**: 38,912 KiB walked at 0.5–0.8 ns a KiB (19–31 µs) plus 2,472
  pages named at 115–200 ns (284–494 µs), from `s1-design.md` §2.1's series. It is a
  straight-line extrapolation from a 2 GiB reservation, not a run on this heap.
- **One heap, one flight** (§3.2) is ceiling arithmetic, not a device test: it needs the
  measured `PORTABLE_VIEWS` (1,000,000) and the title's 1,245,184 slots, both known.
- **`GAP` is inert at a page unit** (§4.3) is arithmetic on 128 slots a page.
- **The ordering contract** of §5 is a decision, and a deviation from the mapped route for one
  class of title behaviour.

### Measured numbers this rests on

| number | where |
|---|---|
| the heap: 38.0 MiB, 1,245,184 slots of 32 B, 9,728 pages | `dcd8f1a`, `fe7eec4` |
| `GetWriteWatch` refused: 87 `ERROR_INVALID_PARAMETER`, 231 asks / 231 refusals / 0 pages, 12 µs a refused ask, three `MEM_MAPPED / PAGE_READONLY` regions | `dcd8f1a` (`docs/victory2/design.md`, "B's gate") |
| a guard on this heap: 154.6 blocks a frame, 2,472 pages, 53 blocks with one page, 9.66 MiB read, 85,422 entries, 394 runs, 14.07 µs of faults, 2,815 ns a 64 KiB protection change | `fe7eec4` |
| 4.9 ms a frame, 28.6 % of 17,160 µs | `fe7eec4` |
| the first layer's guards path, same heap: 9.35 ms | `fe7eec4` (`t71`) |
| the descriptor work is eight threads' sum: 17.16 ms a thread, 6.66 µs a draw, concurrency 1.17 | `f073192` |
| a descriptor handle's increment is 32 B, asked of the device | `design.md:152-155` |
| a copy into the shader-visible mirror: 2.5 ns an entry, 25 ns a run, 2,800 × 200 in one `Simple` = 1.65 ms | `design.md`, "B, measured" |
| the view-heap ceiling: 1,000,000 on this host, 2^21 where the host takes it; the highest title slot seen ≈ 720,000 | `host.rs:1447-1534` |
| one ask costs 0.6–0.8 ns a KiB watched plus 115–200 ns a page named; a private watched reservation at the title's requirements answers exactly; a section and a placeholder cannot be watched | `s1-design.md` §2.1, §8 item 6 (`watch.rs::probe`) |

### Still to verify — in this order, before more than v0 is built

1. **The transition, in the game** (captain only): `VICTORY_HEAP_SYNC=0` with v1's mirror writing
   the same heap. It is the one experiment the three deaths did not run — their third had the
   sync off and nothing in its place (§1.3). Until it runs, "v1 replaces the sync" is an
   argument, not a result. The counters that decide it are the frame line's
   `descriptor records … changed heap pages` (must stay near 154.6, now from v1), the draw count,
   and a crash log with no `0xc0000005` in heap memory.
2. **The ask's price on this heap**: v0's `ask_us` on 38.0 MiB / 9,728 pages, one call a frame,
   against the 0.30–0.52 ms extrapolated in §8. This is the only number in v1's bill that has
   never been timed at this size, and it is 30 lines of the v0 test to get.
3. **The page-run count**: §4.3 says it is at most 394 and that `GAP` cannot merge two of them.
   Count it from the same take (`guard.rs::runs` on the page set) and confirm; if it comes out
   far above 394, the pages are scattered rather than in tables, and §4.2's 791 µs is optimistic.
4. **The gate's cost** (§3.2): with one flight, the prepare thread waits for the previous frame's
   fence before every copy. The number to watch is the lane's own `wait_us` and `full_waits`
   (`victory2-lane/src/lib.rs:123-125`) plus a new `desc_gate_us`. If the descriptor write
   serialises the lane, the fine gate of §3.2 is the next piece of work, not a later option.
5. **Whether two shader-visible heaps can be bound at once**, and whether a table handle from the
   second resolves while the first is also bound. §3.2 does not need the answer — one heap is
   enough here — but the second mirror heap that §7's ceiling fallback names does, and it is a
   20-line device test rather than a design question.
6. **The 75 % rule's firing rate on this title**: how often the page set reaches 0.75 of the
   mirror. If it is often, the title rewrites most of its heap every frame, the dirty source buys
   little, and that is worth knowing before the page machinery is trusted.
7. **The record we put in the title's slot** (§1.3): a build must show that a D3D12 descriptor
   written into the title's heap survives the title's own copies and is what `CopyDescriptors`
   reads. The first layer already writes such records for buffer views
   (`VICTORY_RAW_VIEWS`, "raw twins"), so the shape is proven for one descriptor kind; a sampler
   and a texture view are the two that are not. **Answered for a raw buffer SRV by v0** (§6.4):
   the view the runtime made into this layer's reservation is what `CopyDescriptors` read and what
   the card then followed. A sampler view and a texture view are still open, and so is the case the
   title copies a record into a slot *itself* rather than under our hand.
