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
