# The bandwidth bench: the shapes, already established

Two attempts at `crates/victory2-bench` ran out of budget on `windows` 0.62 API shapes,
not on the measurement. This note exists so that a third attempt starts from the
answers instead of rediscovering them. Everything below was checked against code in
this repository that already compiles; the line numbers are the evidence.

## What the crate needs

- A crate of its own (`crates/*` is a workspace member automatically), depending on
  `windows` with the same features `crates/victory-gpu/Cargo.toml` names, plus
  `Win32_Security` (for `CreateEventW`).
- `D3D_FEATURE_LEVEL_12_0` comes from `Win32::Graphics::Direct3D`, not from
  `Direct3D12`.

## Shapes that must be copied, not composed

| call | where the working shape is |
|---|---|
| `D3D12CreateDevice` | `host.rs`, the device creation there; the return must be bound to a named type when the never-type fallback is involved (edition 2024 makes it an error) |
| `CreateCommittedResource` (6 arguments), `D3D12_RESOURCE_DESC` with `Alignment: 0` | `host.rs:259-290` |
| `CreateDescriptorHeap` | `book.rs:259` |
| `D3DCompile` (11 arguments) | `compose.rs:45-65` |
| `CreateRootSignature(0, &code)` — the second argument is `&[u8]` | `ambient.rs:362` |
| PSO's root signature field: `pRootSignature: std::mem::transmute_copy(&root)`, with `root: Option<ID3D12RootSignature>` | `ambient.rs:362-368` |
| `CreateCommandList`, then `Interface::cast` once into `ID3D12CommandList` and keep that; later `ExecuteCommandLists(&[Some(list.clone())])` needs no cast | `host.rs:231` |

An **empty** root signature needs no compiled blob: four `u32`s written by hand —
`[1, 0, 0, 0]` (version 1, no flags, no parameters, no static samplers).

`SetComputeRootUnorderedAccessResourceView` **does not exist** in 0.62. Read and write
through a descriptor table instead: two descriptors in a `CBV_SRV_UAV` heap (a raw SRV
and a raw UAV), then `SetComputeRootDescriptorTable(0, gpu_handle)`; see `raw_at` for
how a GPU handle is taken.

## Two traps that cost a whole attempt each

1. `let _: () = unsafe { CALL(...)? };` is not a statement — the `?` belongs outside the
   `unsafe` block, and the bindings must have names.
2. Edition 2024 turned the never-type fallback into an error: a call whose result is
   `Result<()>` must be bound (`let created = unsafe { ... };`) before `?`.

## What the bench must show

The same bytes and the same dispatch, once from an upload heap and once from video
memory, at 4, 64 and 256 MiB, timing from before `ExecuteCommandLists` to after
`WaitForSingleObject` returns on the fence — the card's time, not the CPU's estimate.
Three medians a size. The number that matters is the ratio, because it decides how much
of the working set may live in upload memory (see the conservative split in
`docs/victory2/design.md`).

## Shader compilation, as learned the hard way

`D3DCompile` is eleven arguments and, when it fails, it puts its reason in the **error
blob** — never in the HRESULT, which is always `0x80004005`. Pass `Some(&mut why)` and read
the blob, or every failure looks like "an unspecified error".

Two HLSL mistakes that cost an attempt each:

1. `out` is a reserved word (a parameter modifier). A buffer named `out` is
   `error X3000: syntax error: unexpected token 'out'`.
2. A write every thread performs unconditionally on the same address is
   `error X3694: race condition writing to shared resource detected`. Guard the write, or
   give each thread its own address.

## An empty root signature is not four words

`[1, 0, 0, 0]` — version 1, no flags, no parameters, no samplers — was taken to be the
serialised form of an empty root signature, so that `CreateRootSignature(0, &bytes)` would
need no serialising call. On this machine it is refused:

```
CreateRootSignature(0, [1,0,0,0]) → E_INVALIDARG (0x80070057)
```

The route that remains: build a `D3D12_ROOT_SIGNATURE_DESC` with no parameters and call
`D3D12SerializeVersionedRootSignature` (or `D3D12SerializeRootSignature`), then pass that
blob's bytes to `CreateRootSignature`. Recorded here because the four-word claim was
repeated twice before it was tried on a device.

## Serialising an empty root signature: three import facts, for the next attempt

The route through `D3D12SerializeRootSignature` needs a `D3D12_ROOT_SIGNATURE_DESC` with no
parameters, then `CreateRootSignature(0, blob bytes)`. Three things about the bindings, found
by compiling:

1. **`ID3DBlob` lives in `Win32::Graphics::Direct3D`, not in `Direct3D12`.** This crate
   already imports it from there; importing it again from `Direct3D12` is
   `E0432: unresolved import`.
2. **`D3D_ROOT_SIGNATURE_VERSION_1` is not in `Win32::Graphics::Direct3D`.** The compiler's
   own suggestion is to refer to it directly, which locates it in the `Direct3D12` module
   alongside the call.
3. After those two, one `E0282` remains (a type annotation the call needs), which is where
   the attempt stopped.

The four-word attempt before this one is recorded above: `[1,0,0,0]` is refused with
`E_INVALIDARG`.

## Resolved: an empty root signature

The route through the serialiser works, and the `E0282` above was the **untyped null**:
`pParameters: std::ptr::null::<D3D12_ROOT_PARAMETER>()` and
`pStaticSamplers: std::ptr::null::<D3D12_STATIC_SAMPLER_DESC>()`. With those named, and with
`ID3DBlob` taken from `Direct3D` while `D3D_ROOT_SIGNATURE_VERSION_1` comes from `Direct3D12`,
`D3D12SerializeRootSignature` produces a blob and `CreateRootSignature(0, bytes)` accepts it.
Verified on the machine: `an_empty_root_signature_is_made` passes.

## A pipeline is validated against its root signature

`CreateComputePipelineState` refused a shader that binds `t0`/`u0` under an **empty** root
signature with `E_INVALIDARG (0x80070057)`. The description was otherwise right — the shape
that works is `pRootSignature: transmute_copy(&Some(signature))` and
`CS: D3D12_SHADER_BYTECODE { pShaderBytecode, BytecodeLength }` from the blob — so the fault
was the pairing, not the call.

Consequence for the next step: the reading kernel needs a root signature **with a parameter**
(a descriptor table), not the empty one. An empty signature admits only a shader that binds
nothing, which is what the passing test uses.

## A root signature with a descriptor table, first try

The shape that works, for the next reader:

```
D3D12_DESCRIPTOR_RANGE { RangeType: SRV, NumDescriptors: 1, BaseShaderRegister: 0, RegisterSpace: 0,
                         OffsetInDescriptorsFromTableStart: 0 }
D3D12_ROOT_PARAMETER { ParameterType: DESCRIPTOR_TABLE,
                       Anonymous: D3D12_ROOT_PARAMETER_0 { DescriptorTable:
                           D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range } },
                       ShaderVisibility: ALL }
D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: &parameter, NumStaticSamplers: 0,
                            pStaticSamplers: null(), Flags: NONE }
```

The union field in `windows` 0.62 is `Anonymous`, holding `D3D12_ROOT_PARAMETER_0`. Serialised
through `D3D12SerializeRootSignature` and made with `CreateRootSignature(0, bytes)`; verified
on the machine (`a_table_root_signature_is_made`).

## A table of two ranges: a raw SRV at `t0` and a raw UAV at `u0`

Verified on the machine: `a_srv_uav_root_signature_is_made` and
`the_card_reads_the_bytes_the_cpu_wrote` in `crates/victory2-dev`. This is the shape the
reading kernel needs, because `windows` 0.62 has no
`SetComputeRootUnorderedAccessResourceView` and both bindings therefore go through one table.

```
let ranges = [
    D3D12_DESCRIPTOR_RANGE { RangeType: SRV, NumDescriptors: 1, BaseShaderRegister: 0,
                             RegisterSpace: 0, OffsetInDescriptorsFromTableStart: 0 },
    D3D12_DESCRIPTOR_RANGE { RangeType: UAV, NumDescriptors: 1, BaseShaderRegister: 0,
                             RegisterSpace: 0, OffsetInDescriptorsFromTableStart: 1 },
];
D3D12_ROOT_PARAMETER { ParameterType: DESCRIPTOR_TABLE,
    Anonymous: D3D12_ROOT_PARAMETER_0 {
        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
            NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } },
    ShaderVisibility: ALL }
```

The one-range version passed `&range`; with an array it is `ranges.as_ptr()`. The two
`OffsetInDescriptorsFromTableStart` values are what bind `t0` and `u0` — the view creation
order does not, the slot each view is written to does.

## The heap, the two handles, and the two raw views

- `CreateDescriptorHeap` is generic over its return type, so the call needs an annotation:
  `let heap: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC
  { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags:
  D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 })? };`
- `D3D12_CPU_DESCRIPTOR_HANDLE { ptr: usize }`, `D3D12_GPU_DESCRIPTOR_HANDLE { ptr: u64 }`. The
  second slot is the first plus `device.GetDescriptorHandleIncrementSize(...)`, a run-time
  value — never `sizeof` of the handle type.
- `CreateShaderResourceView(resource, pdesc, at)` takes `Option<*const D3D12_SHADER_RESOURCE_VIEW_DESC>`
  in this version: pass `Some(&desc as *const _)`, not `Some(&desc)`. The same for
  `CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc as *const _), at)`.
- A buffer the shader **writes** must be created with `D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`;
  a raw SRV needs no flag. Measured: made without the flag, the dispatch does not merely read
  wrong — the device is removed and `computed_sums` comes back with `0x887A0005`
  (`DXGI_ERROR_DEVICE_REMOVED`). (`victory2-dev` has `buffer_with` for this.)

The two raw descriptions, as this machine accepted them (`words` is the buffer's size in
32-bit words; `64` is this kernel's `SUM_LANES`):

```
let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
    Format: DXGI_FORMAT_R32_TYPELESS,
    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,   // required
    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
        Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: words,
                                   StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } } };
let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
    Format: DXGI_FORMAT_R32_TYPELESS,
    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
        Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: 64, StructureByteStride: 0,
                                   CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW } } };
```

`D3D12_BUFFER_UAV` has `CounterOffsetInBytes` and the SRV does not; `NumElements` counts
32-bit words, so a 1024-byte buffer is `256`. Both `FirstElement` fields are in words.

## Dispatch, one barrier, and the way back

- The queue, allocator and list are `D3D12_COMMAND_LIST_TYPE_COMPUTE`; `Dispatch(1, 1, 1)` runs
  one group of `[numthreads(64, 1, 1)]`. `SetDescriptorHeaps` takes
  `&[Option<ID3D12DescriptorHeap>]` — `&[Some(heap.clone())]`.
- The order on the list that works: `SetDescriptorHeaps`, `SetComputeRootSignature`,
  `SetComputeRootDescriptorTable(0, gpu)`, `SetPipelineState`, `Dispatch`.
- The UAV buffer is made in a default heap already in
  `D3D12_RESOURCE_STATE_UNORDERED_ACCESS`. A copy may not read it in that state, so the
  working shape inserts one transition barrier to `D3D12_RESOURCE_STATE_COPY_SOURCE` before
  `CopyBufferRegion`. This one is written from the API's contract, not from an observed
  failure: the debug layer is not enabled here, and a missing barrier on a small buffer is
  silent. The union field carries `ManuallyDrop` in this version —
  `D3D12_RESOURCE_BARRIER_0 { Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER
  { pResource: ManuallyDrop::new(Some(buffer.clone())), Subresource:
  D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, StateBefore, StateAfter }) }`.
- Reading back is `round_trip`'s own shape: a `READBACK` buffer created in `COPY_DEST`,
  `CopyBufferRegion`, fence + event, `Map(0, None, Some(&mut at))`, then copy out of `at`.

The test that proves it reads **the shader's** answer, not the CPU's bytes, was falsified once
on purpose: adding `+ 1` inside the kernel made it fail with `lane 0 ... left: 1165 right: 1164`.

## Descriptor copies: two API traps and two measurement traps

`crates/victory2-desc/tests/device.rs` is the working shape (`cargo test -p victory2-desc
--features device --release -- --nocapture`). It cost an attempt on the first item below, and
each of the other three would have produced a table of numbers that reads backwards.

1. **`CreateShaderResourceView(NULL, NULL, slot)` is not a null descriptor.** The call returns
   `void`, so nothing failed and the test ran to the end — on a dead device, printing zeroes.
   `GetDeviceRemovedReason` answered `0x887A0001` (`DXGI_ERROR_INVALID_CALL`) for everything.
   The debug layer said it in one line per slot, which is the whole argument for turning it on
   when a `void` call is suspect:

   > `ID3D12Device::CreateShaderResourceView: A ShaderResourceView cannot be created from a NULL Resource and NULL Desc.`

   Fill a heap with a **real** view instead: one 256-byte upload buffer and a raw
   `D3D12_SHADER_RESOURCE_VIEW_DESC` (`Format: R32_TYPELESS`, `ViewDimension: BUFFER`,
   `NumElements: 1`, `Flags: RAW`) written into every slot once, untimed.

2. **A shader-visible heap cannot be the source of `CopyDescriptors`/`CopyDescriptorsSimple`.**
   Only the destination may be shader-visible:

   > `ID3D12Device::CopyDescriptorsSimple: SrcDescriptorRangeStart points to a descriptor heap type that is CPU write only, so reading it (in this case a copy source) is invalid.`

   This is a constraint on decision B, not only on the test: the title's heap is the CPU-only
   one, and ours is the shader-visible one.

3. **The debug layer's messages, in `windows` 0.62.** Enable it *before* the device exists
   (`D3D12GetDebugInterface::<ID3D12Debug>`, then `EnableDebugLayer()`); afterwards
   `device.cast::<ID3D12InfoQueue>()`. `GetMessage` takes a buffer the caller owns and sizes, by
   a first call with `None`: allocate it as `Vec<u64>` (`D3D12_MESSAGE` holds a pointer, so a
   `Vec<u8>` would be misaligned), pass `Some(ptr as *mut D3D12_MESSAGE)`, then read
   `pDescription`/`DescriptionByteLength`. Drain at phase boundaries and `ClearStoredMessages`,
   or one fault floods 1,024 identical lines and hides where it happened. The layer validates
   per call, so its microseconds are not the card's — and for these calls it *was* the whole
   difference between 0.4 ns and 86 ns an entry, so never measure with it on by accident: gate it
   behind an environment variable and print which way it is.

4. **Two measurement traps in the same file.** A `Vec` built inside the timed body put 0.15 µs of
   allocator in front of every `CopyDescriptors` and made a pair of runs read cheaper to keep
   apart than it is; build the three arrays once. And a loop that writes the *same* range
   thousands of times is not a frame: a repeated write to a shader-visible range costs 12.5 ns a
   call at 8 repeats against 67 ns at 4,096 on this driver, so cycle a few dozen regions and
   print a flatness check beside the table.

## S1 v0: the dirty upload's shapes, and the one that cost a run

`crates/victory2-s1` is one resource in video memory written through a page upload
(`docs/victory2/s1-design.md` §6). The device code is `round_trip`'s shapes, with three
additions. One of them failed first, and the failure is worth the paragraph:

- **A copy-type command list cannot carry the prelude's transition.** The resident lives in
  `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE` and a `CopyBufferRegion` into it needs
  `COPY_DEST`, so the list records a barrier around the copies. On a
  `D3D12_COMMAND_LIST_TYPE_COPY` queue the barrier is refused at `Close()` — `E_INVALIDARG`,
  `0x80070057` ("参数错误"), with no other clue, and the debug layer is not enabled here. A
  copy queue may only use the copy-compatible states (`COPY_DEST`, `COPY_SOURCE`, `COMMON`,
  `GENERIC_READ`), so a transition whose `StateBefore` is a shader-read state is invalid
  there. The prelude belongs on the frame's own **direct** queue and list, which is where
  §3.1 puts it anyway: same `ExecuteCommandLists`, same fence.
- **`CopyBufferRegion(&dst, dst_offset, &src, src_offset, bytes)`** — both offsets named. The
  earlier code in this repository only ever copied from 0 into 0; a run at its own offset in
  both resources is the same call with the two numbers given.
- **Reading a DEFAULT resource back** needs both states named: `COPY_SOURCE` around the copy
  into the `READBACK` buffer, and back to `NON_PIXEL_SHADER_RESOURCE` after it, because the
  next frame's copies assume that state. An upload heap keeps its persistent `Map` across
  every frame, as in `frame_costs`.

### The four timers, from real submissions

One page (`4 KiB`) written in a `4 MiB` resident, 20 back-to-back frames, median of each
block; release build (`cargo test --release -p victory2-s1 -- --nocapture`), three runs:

| block | median, three runs | what it is |
|---|---|---|
| `watch` | 0.1–0.2 µs | the pages-to-runs merge and the 3/4 rule — **not** a `GetWriteWatch`: v0's page list is declared by the caller |
| `memcpy` | 0.1 µs | one `copy_nonoverlapping` of 4 KiB into the staging buffer |
| `record` | 6.7–9.8 µs | `Reset`, the two barriers, one `CopyBufferRegion`, `Close` |
| `execute` | 137–171 µs | `ExecuteCommandLists` + `Signal` + the fence wait — **card time exposed on the CPU**, not accounting |

Two things those numbers say, and one they do not:

- The list's fixed `Reset`/`Close` is the whole of `record` at this size: a frame that records
  **no** copy at all (`nothing` in the test) still pays 12–32 µs, and one 4 KiB
  `CopyBufferRegion` does not move that off its floor. §3.1's claim — the submission is the
  expensive unit and recording is the cheap one — holds here.
- `execute` is the submit and the fence, so it is the number the design says the lane removes
  rather than makes smaller (§4.2). Do not add it to a frame's accounting bill.
- The **cost of one `CopyBufferRegion` on its own** is still not measured (§8 item 3): at one
  copy it is inside the `Reset`/`Close` noise, and separating it needs a list of 1 against a
  list of 100 in one timed region.

The whole-resident frames in the same test, for scale: `memcpy` 149–392 µs for 4 MiB,
`record` 24–42 µs, `execute` 243–995 µs. The first frame of all (creation, 4 MiB) records in
~300 µs rather than ~25 µs: the first `Close` on a fresh list pays the driver's own set-up, so
frame 0 is a warm-up and not a steady number — the same effect `frame_costs` steps around with
one untimed rep.

## S2 v0: the lane on a real queue, and the clock that proves `submit` returns

`crates/victory2-lane`'s rules were written against a `Backend` a test drives by hand. The
device behind that trait (`src/d3d12.rs`) is a **copy** queue, `slots` command lists with one
allocator each, and one fence; the test that puts a clock on it is `tests/device.rs`, behind
the crate's non-default `device` feature. `[[test]] required-features = ["device"]` keeps the
device test out of a `cargo test --workspace` run, so the workspace stays device-free.

**The measurement** — `cargo test -p victory2-lane --features device --release -- --nocapture`,
NVIDIA GeForce RTX 5070 Ti, three runs. `submit` is the microseconds the call took on the
title's thread (record, close, `ExecuteCommandLists`, `Signal`); `fence` is how long the fence
behind that same frame took to be reached **after** `submit` had already returned:

| frame work | submit µs, three runs | fence µs, three runs |
|---|---|---|
| 1 MiB | 61 / 17 / 31 | 88 / 92 / 87 |
| 4 MiB | 20 / 25 / 17 | 235 / 237 / 235 |
| 16 MiB | 17 / 21 / 14 | 888 / 833 / 1,048 |
| 64 MiB | 46 / 14 / 33 | 3,612 / 3,649 / 3,845 |
| 128 MiB | 40 / 38 / 42 | 7,261 / 6,836 / 7,498 |

The claim is asserted twice, and neither way is "it looked fast": on the clock
(`fence` > `submit`, by 40 to 180 times at 16 MiB and above, and the lane reports
`waited() == (0, 0)` because it never made the title wait), and on the **fence** — at the
moment `submit` returned, the value it had just signalled was still ahead of
`GetCompletedValue()`. A card that had already finished the frame would fail that.

**Back-pressure, in the same test.** Capacity 2, two 64 MiB frames handed over, then a third
submission: it blocked 2,609 to 4,057 µs — a real block, well over a fence read — the lane
counted exactly one wait (`waited() == 1`), the backend's own record of what it waited for was
`[101]` (the oldest, one frame), and `in_flight()` was 2 afterwards, so one frame left and one
entered. The remaining pair then drained in 3,037 to 4,872 µs more: wait plus drain is about
the card time of **both** frames, which is what "waited for one of two" looks like. `reap`
returned the completions in the order they were handed over (`[102, 103]`), and four frames in
a capacity-4 lane were handed over with no wait at all and reaped as `[201, 202, 203, 204]`.

### Shapes and traps

- **One allocator and one list per in-flight slot, not one of each.** A command allocator may
  not be reset while the card may still be executing a list recorded from it, and a list may
  not be reset while it may still be executing. `begin` takes the next slot and, before
  `Reset`, waits on the fence value that slot last signalled if the card has not reached it.
  With the lane's capacity no larger than the slot count that wait never happens; it is there
  so that being handed more frames than the lane allows is slow rather than wrong.
- **A list from `CreateCommandList` is already recording, and `Reset` refuses a recording
  list.** Close it once at creation, then every `begin` starts from `Reset` — the same fact
  `victory2-s1`'s `Machine::new` records.
- **A copy list carries no barrier.** An upload-heap source sits in `GENERIC_READ` and the
  readback destination in `COPY_DEST`, both copy-compatible, so `CopyBufferRegion` needs no
  transition. This is also why the failure S1 costed (a shader-read state inside a barrier on
  a copy queue, refused at `Close()` with `E_INVALIDARG`) cannot arise on this path.
- **Every slot's first use pays the driver's set-up.** One warm-up frame is not enough: with
  only slot 0 warmed, the next slot's first `Close` read **312 µs** against 14–46 µs after all
  eight slots had been used once. The warm-up now hands over one frame per slot and throws
  them away, as `frame_costs` does with its untimed rep.
- **A hand-over on a queue that has work in it is not free either.** In the capacity-2 part,
  the record and the signal *after* the wait cost **499 to 658 µs** while two 64 MiB copies
  were outstanding, against 14 to 46 µs for the same shape on an idle queue. That is driver
  time under contention, not a constant to add to a frame's bill; it is reported, not modelled.

### What the numbers do and do not say

`submit` is 14 to 61 µs whatever the frame's size, and the card's time behind it is
milliseconds — at 64 MiB, one hand-over is about **1/100** of the frame it starts. That is
decision C's claim, with a clock on it. What this does **not** say: the lane is not wired into
`victory.exe`. `victory2-lane` has no dependents in this workspace, the device lives behind a
non-default feature, and the backend here copies one buffer into another — a real frame's
work would be the frame's own command lists. The ordering and back-pressure rules are the same
whichever lists the queue receives.

## S2 v0.1: the lane's two threads, and S1's prelude as the frame

`tests/device.rs` proved the hand-over against the card with **one** thread and a stand-in copy.
That is not the arrangement decision C asks for, and it says nothing about the title's thread
being free while *our* thread records. `crates/victory2-lane` now has both:

- `prelude::Prelude` — S1's page upload as the `Backend`: one `DIRECT` list a frame, barrier to
  `COPY_DEST`, **one `CopyBufferRegion` a 4 KiB page** into a resident in video memory, barrier
  back, `ExecuteCommandLists`, `Signal`, and no wait. A `Frame`'s work is the page list of what
  the title wrote, which is S1 v0's declared source.
- `service::{pair, Title, Service}` — the window across two threads: the title hands over,
  *our* thread takes each frame out of the queue, records it and reaps.

### Why not one `Mutex<Lane<Prelude>>`

A lock around the whole lane is the obvious way to put a `&mut self` rule on two threads, and it
puts the recording back on the title: measured, recording one 16 MiB frame **on the title's own
thread** (what `Lane::submit` does) costs **2.5 to 3.1 ms**, against **0.2 to 0.3 µs** to hand
the same frame to our thread. So the two threads share only what is cheap — the window, the
queue, the fence values — and the title waits for a completion **on its own handle of the
fence** (`FenceHandle`: a fence clone and its own event), never on the service thread's lock.

### The numbers

`cargo test -p victory2-lane --features device --release -- --nocapture`, NVIDIA GeForce RTX
5070 Ti, 28 cores available, 24 frames of 16 MiB (4,096 pages each), window 4, three runs:

| per frame | run 1 | run 2 | run 3 |
|---|---|---|---|
| hand-over, room in the window | **0.2 µs** | 0.2 | 0.3 |
| hand-over, window full (the whole call) | 2,275 µs | 2,319 | 2,092 |
| └ of which the fence wait, measured inside the lane | 1,160 µs | 1,199 | 1,112 |
| └ of which the thread not running | 1,080 µs | 979 | 987 |
| our thread: memcpy + 4,096 copies + execute + signal | 2,197 µs | 2,250 | 2,133 |
| the card | 2,258 µs | 2,346 | 2,149 |
| the same frame recorded on the title's thread (control) | 3,060 µs | 3,068 | 2,588 |

An open hand-over is about **1/7,000 to 1/11,000 of one card frame**, and the window's wait is
about **one card frame** — 0.5 of it the fence, 0.5 of it the thread not running. Structure that
is asserted, not timed: exactly `capacity` frames go over without a wait and every one after
waits; the lane's own count of waits equals the count of `Took::Waited` and their sum; both
halves see the same totals; completions come back in the order they were handed over; 24 × 4,096
`CopyBufferRegion`s were recorded (384 MiB reached staging); and four pages read back out of the
resident are the title's bytes.

### The number this does not explain

**The title's thread is off-CPU for about a millisecond of every full-window hand-over.** The
call is 2.1–2.3 ms, the fence wait inside it 1.1–1.2 ms, and the rest is a stretch in which the
thread is simply not running: while this was being built, the two mutex acquisitions, the pop,
the push and the unlock inside `Title::hand_over` were each timed with `Instant` and each came
out at **0 µs**, and the two clocks that bracket the missing millisecond are read on the same
thread — one in the test, one inside the library. 28 cores were available, so it is not core
starvation, and replacing the service thread's `yield_now` with a 200 µs sleep changed nothing.
It is reported, not modelled. The next experiments: poll `GetCompletedValue()` instead of
`SetEventOnCompletion` + `WaitForSingleObject`, and measure the fence's own lag behind the card
before blaming the wake.

### Shapes and traps

- **The window must count the frame being recorded.** `begin_next` takes a frame out of the
  queue and records it for milliseconds; during that time it is in neither the queue nor the
  begun list, and counting only those two lets `capacity` N admit N+1 frames without a wait
  (measured: 5 open hand-overs with a window of 4). `Shared` keeps `recording`, and the test
  asserts the count is **exactly** the capacity.
- **A frame the title waited for is still in the backend's book.** The title takes it out of the
  window by waiting on the fence; the backend still reports it in `finished()` later, and the
  reaper must skip it (release builds hid this; the debug build's `debug_assert` on completion
  order caught it: `left: Some(21), right: Some(1)`). `Shared.accounted` is that list.
- **A prelude list needs a `DIRECT` queue.** A copy queue refuses the transition barrier — S1
  paid for that one (§"S1 v0"), and this backend starts from the right answer.
- **The title's own frame description is not free either**: building the 4,096-entry page list
  costs **1 to 13 µs** on the title's thread. It is the title's cost, not the lane's, and the
  test times it apart for that reason.

### What this does and does not say

It says the hand-over is microseconds while the card and our recorder are milliseconds, with the
two threads actually running. It does not say the title's *frame* is unaffected: the window is
four frames, and a title that hands over faster than the card retires (which this test's title
does, since it has no work of its own) waits one card frame per frame from the fifth on — by
design, and it is the number `waited()` reports. The off-CPU millisecond above is the one part
of that wait that is not the design's.

## S2 v0.2: the wait itself — the event against the value, and the millisecond that was not off-CPU

S2 v0.1 printed one number and did not explain it: a full-window hand-over costs about one
card frame, the fence wait inside it about half of that, and the other half — 0.98 to 1.08 ms —
was printed as **"the thread not running"**. Two clocks read on the same thread, 28 cores
idle, and a sleep in the service thread all left it where it was. It is now explained, and it
was neither the scheduler nor the fence.

### The two shapes, and the third that prices one of them

`prelude::{Wait, WaitMode, PollPolicy}` names the wait as something the caller chooses:

- **`WaitMode::Event`** — `SetEventOnCompletion` + `WaitForSingleObject`. What S2 v0.1 did.
- **`WaitMode::Poll`** — `GetCompletedValue` in a loop, with a policy that says what to do
  between reads: **spin** (`spin_loop`) for the first 30 µs, then **hand the processor over**
  (`SwitchToThread`, because the thread that has to run to move the value is *our* recording
  thread, and a spin would fight it for its core), and after **4 ms** — longer than a card
  frame here — stop paying for the wait and take the event's way.
- **`WaitMode::PollProbingEvent`** — the same poll with the event armed but only *observed*
  after the value was seen. It prices "value visible → event signalled" without letting the
  wake decide the wait. A diagnostic, and it pays for a driver call the poll does not need.

`service::pair_with` carries the shape into the lane, and `Title::trace` reports where the call
went, segment by segment:

| segment | what it is |
|---|---|
| `entry_lock_ns` | acquiring the shared window, all rounds added up |
| `probe_ns` | `room()` and the queue's front, all rounds added up |
| `spin_ns`, `spin_rounds` | the rounds of **"the window is full but nothing of ours has been begun yet"** |
| `wait_ns`, `wait` | the wait itself, as this side and as the fence measured it |
| `exit_lock_ns` | the shared window again after the wait |
| `tail_ns` | pop, push, unlock, return |
| `cycles` | cycles this thread ran through it (`QueryThreadCycleTime`) |

`tests/end_to_end.rs`, `fn a_full_window_waits_the_same_two_ways_and_the_missing_millisecond_is_ours`,
`cargo test -p victory2-lane --features device --release -- --nocapture --test-threads=1`,
NVIDIA GeForce RTX 5070 Ti, 28 cores, 24 frames of 16 MiB (4,096 pages), window 4 — that is 20
waited hand-overs a pass, **four passes over the same scene and a fifth with the title doing
900 µs of its own work**, the whole set run **four times**:

### The millisecond, in four pieces

| per waited hand-over, µs | run 1 | run 2 | run 3 | run 4 |
|---|---|---|---|---|
| **the whole call**, median | 2,311 | 2,678 | 2,440 | 2,491 |
| p95 | 2,957 | 3,508 | 3,639 | 3,071 |
| **the fence wait** (event), median | 1,091 | 1,199 | 1,278 | 1,271 |
| p95 | 1,350 | 1,584 | 1,523 | 1,505 |
| **outside the fence wait**, median | 1,163 | 1,360 | 1,274 | 1,208 |
| p95 | 1,865 | 2,019 | 2,186 | 1,905 |
| └ **the retry loop** | **588** | **689** | **637** | **599** |
| └ the two locks | 214 | 258 | 239 | 223 |
| └ `SetEventOnCompletion` | 5 | 5 | 6 | 5 |
| └ the probe and the tail | 174 | 197 | 188 | 177 |
| the thread ran, of the whole call | 1,175 (53%) | 1,362 (50%) | 1,300 (53%) | 1,191 (47%) |
| the thread ran, of the fence wait | 8.7 (1%) | 9.8 (1%) | 10.5 (1%) | 9.3 (1%) |

**1. It is our own retry loop, and it is a spin.** `Title::hand_over` has a branch for "the
window is full and nothing of ours has been begun yet": there is no fence value to wait for, so
it drops the lock, `yield_now()`, and asks again. Median **7,108 to 8,244 rounds** of that a
full-window hand-over at **81 to 83 ns a round**, which is 588 to 689 µs; the lock acquisition
of each of those rounds adds another 214 to 258 µs (30 ns a round) and the window probe of each
another 174 to 197 µs. Together they are **976 to 1,144 µs of the 1,163 to 1,360 µs the call
spent outside the fence wait — 83 to 84% of the 1.0 to 1.4 ms that was called "the thread not
running"**. The segment timings S2 v0.1 took
could not have found it: they timed the lock, the pop, the push and the unlock of the *waiting*
path, and the retry's own rounds are not one of those segments.

**2. The thread is running through it, not preempted.** `QueryThreadCycleTime` says the thread
ran 1,191 to 1,362 µs of a 2.3 to 2.7 ms call — 47 to 53% — and the stretch outside the fence
wait is 1,163 to 1,360 µs: the cycle count matches it to within a few per cent. What is *off*
the processor is the fence wait itself: 8.7 to 10.5 µs of CPU for 1.1 to 1.3 ms of wall. The
old label was measuring our own spinning as if it were idleness, and 28 idle cores could not
have helped because nothing was waiting to be scheduled.

**3. It goes away when the title has work of its own.** Same scene, same lane, same event
wait, but **900 µs of the title's own work** before each hand-over — more than our recording
thread needs to begin a frame, less than the card needs to finish one:

| the same event wait, with 900 µs of the title's work | run 1 | run 2 | run 3 | run 4 |
|---|---|---|---|---|
| the whole call, median / p95 | 1,519 / 1,973 | 1,307 / 1,751 | 1,300 / 1,695 | 1,663 / 2,071 |
| the fence wait | 1,263 | 1,176 | 1,143 | 1,272 |
| outside the fence wait | 343 | 160 | 176 | 370 |
| └ the retry loop | 172 | 79 | 89 | 194 |

The retry runs only while the title is faster than our recording thread. This test's title has
6 to 10 µs of frame work of its own; a title at 30 fps has 33 ms.

**4. The fence is not where a millisecond could hide.** Three readings:

- **value visible → event signalled: 0.3 to 0.5 µs** median, 20 of 20 of them, when the event
  is armed and *observed* rather than waited on. The driver's signalling costs microseconds.
- **an empty list's fence is visible before the submit returns**: the submit (record, execute,
  signal) is 2.6 to 2.7 µs median, and in 20 of 20 the value was already reached when it
  returned. The fence's own lag is **under ~3 µs**.
- **polling the value gives the same wait**: 1,111 to 1,279 µs against the event's 1,091 to
  1,278 µs, across four runs. If a millisecond were in the wake, the poll would have found it.

### The poll's price, and which one the default is

| per waited hand-over | run 1 | run 2 | run 3 | run 4 |
|---|---|---|---|---|
| the fence wait, event (µs) | 1,091 | 1,199 | 1,278 | 1,271 |
| the fence wait, poll (µs) | 1,196 | 1,279 | 1,151 | 1,174 |
| p95 | 1,449 | 1,482 | 1,337 | 1,331 |
| the poll's own CPU, of that wait | 1,197 µs (99%) | 1,248 (98%) | 1,134 (98%) | 1,150 (100%) |
| reads of the value a wait | 12,099 | 13,067 | 11,737 | 12,325 |
| reads a second while polling | 9.9 M | 10.1 M | 10.1 M | 10.3 M |
| the event's own CPU, of its wait | 8.7 µs (1%) | 9.8 (1%) | 10.5 (1%) | 9.3 (1%) |
| poll 200 µs then event: the wait | 1,125 | 1,159 | 1,132 | 1,169 |
| └ its CPU, of that wait | 203 µs (18%) | 213 (18%) | 212 (18%) | 219 (18%) |

**Default: the event.** Polling buys no time at all here and costs a full core for the length
of every wait — 1.1 to 1.3 ms of a 3.4 GHz processor a frame, at 20 waits a run, and the
process's own CPU goes from 130 to 170% to 181 to 195% while a pass polls. The hybrid (spin 30
µs, poll to 200 µs, then the event) costs 17 to 18% of the wait for a wait that is 1.1 to 1.2
ms — it pays its 200 µs and gets nothing back. Polling is worth having in the crate as the
measured alternative and for a wait known to be microseconds; it is not the default.

**What N has to leave.** A full window always waits for **the oldest** frame, so the wait is
one card frame (1.1 to 1.3 ms here) whether N is 4 or 40 — N does not shrink it. What N does
buy is jitter, and one thing is structural: our recording thread must have *begun* the oldest
frame before the title can wait on it, so N must leave room for one frame being recorded, one
handed over, and one running — **3 as the floor, 4 with one frame of slack**, which is what
this lane is built with. The 0.6 to 0.7 ms of spinning above is the title arriving faster than
our 16 MiB `memcpy`; a title whose own frame is longer than our begin never sees it. The
measured door out of it, if it ever matters, is not the fence: it is to give the retry loop a
wake — an event the service thread sets when it begins a frame — so that the title sleeps
instead of asking 8,000 times.

### Shapes and traps

- **`QueryThreadCycleTime` is in `Win32::System::WindowsProgramming`**, not
  `Win32::System::Threading` where `GetProcessTimes` lives. Same `windows` crate, one more
  module feature (`Win32_System_WindowsProgramming`); no new dependency.
- **A cycle count is not wall time.** Measured here: **3.40 cycles a nanosecond** (a 5 ms
  calibration loop). Print the rate beside every number converted from cycles.
- **The trace's own price**: `Instant::now()` is 19 to 20 ns here and `QueryThreadCycleTime`
  115 ns, so a waited hand-over pays about six clock reads (~0.1 µs) and an open one four
  (~80 ns) — which is why an open hand-over reads 0.4 µs here against the 0.2 to 0.3 µs S2 v0.1
  printed before the trace existed.
- **"Value visible → event" must be measured without a timeout.**
  `WaitForSingleObject(event, 0)` in a loop; any timeout rounds the answer to milliseconds and
  the answer is microseconds.
- **A poll is a spin unless it hands the processor over.** `SwitchToThread` between reads is
  what keeps the poll from fighting the recording thread; the thread is still on a processor
  98 to 100% of the wait, and that is the number to compare against the event's 1%.
- **The trace's parts are a partition, and only that is asserted**: their sum is never greater
  than the whole. Time numbers in this test are printed, never thresholded.

### What this says and does not say

It says the missing millisecond was ours: a `yield_now` retry of about 8,000 rounds, on a
thread that was running the whole time, waiting for *our* recording thread to begin a frame
before the card could be waited on. It says the fence's own lag — signal to visible, value to
event — is single-digit microseconds, and that polling cannot beat it.

It does not say when the card *actually finished* each frame: that wants a `TIMESTAMP` query
on the queue and an offset against `QPC` calibrated on an idle device, and it is the next
experiment rather than a number to guess at. It also does not say the arrangement is right for
a real frame: the prelude here is still one list of 4,096 copies built for the test.
