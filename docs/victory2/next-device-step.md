# The next device step, as a job that can be finished in one pass

Written after t46 ran out of budget with four compile errors and reverted. The point of this
page is that the next agent starts from the errors rather than from the start.

## What is to be built

Two functions and one test in `crates/victory2-dev`:

1. `srv_uav_root_signature(device) -> Result<ID3D12RootSignature>` — one descriptor table
   parameter holding **two** ranges: SRV at `t0` (table offset 0) and UAV at `u0` (table
   offset 1). The existing `table_root_signature()` has one SRV range only; extend that shape
   rather than inventing a new one.
2. A descriptor heap of two slots (`CBV_SRV_UAV`, `SHADER_VISIBLE`), a raw SRV over an UPLOAD
   buffer and a raw UAV over a second buffer, then `SetComputeRootSignature`,
   `SetDescriptorHeaps`, `SetComputeRootDescriptorTable(0, gpu)`, `Dispatch(1, 1, 1)`,
   `CopyBufferRegion` into a READBACK buffer, a fence and an event, `Map`, and a comparison.
3. `the_card_reads_the_bytes_the_cpu_wrote()` — the kernel sums `src[id] + src[id+64] +
   src[id+128] + src[id+192]` for each of 64 threads and writes its own slot, so the test can
   check every lane rather than one total.

## The four errors t46 hit, and where the answer is in this crate

| error | answer |
|---|---|
| shapes taken from `victory-gpu/src/host.rs` do not compile here | **This crate's `round_trip()` is the reference, not `host.rs`.** The two crates do not agree: in `victory2-dev`, `CreateCommittedResource` takes **six** arguments, and `ID3D12Resource::Map`'s return and its `expect` differ from the other crate's |
| `ID3D12Resource` not found in a test module | test modules do **not** inherit the parent's `use` declarations; import what the test names |
| `Shader4ComponentMapping` missing | it is a required field of `D3D12_SHADER_RESOURCE_VIEW_DESC`; set it to `D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING` |
| the other three follow from the first | — |

## The one structural change the test needs

`SERIAL` and `serial()` currently live inside `mod tests`. The new test is a second test module
(or a second test that touches the device), so **hoist both to the crate root** and import them
where needed. Without that, two device tests run in parallel and take each other down — this was
measured: a new test passed while four old ones failed.

## Shapes already verified on this machine (copy them, do not rediscover)

- descriptor heap: `D3D12_DESCRIPTOR_HEAP_DESC { Type: CBV_SRV_UAV, NumDescriptors, Flags: SHADER_VISIBLE, NodeMask: 0 }`
- raw SRV: `D3D12_SHADER_RESOURCE_VIEW_DESC { Format: DXGI_FORMAT_UNKNOWN, ViewDimension: SRV_DIMENSION_BUFFER, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: …{ Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: bytes/4, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW } } }`
- raw UAV: the same, with `D3D12_BUFFER_UAV` and `D3D12_BUFFER_UAV_FLAG_RAW`
- there is **no** `SetComputeRootUnorderedAccessResourceView` in `windows` 0.62 — bind through the table
- a pipeline is validated against its signature's bindings: a shader that binds nothing is what an empty signature admits
- `D3DCompile` puts its reason only in the error blob; the HRESULT is always `0x80004005`
- `out` is a reserved word in HLSL; an unconditional write by every thread to one address is `X3694`

## How to finish it

Compile after **each** of the three pieces, not after all of them. t46 wrote everything and
compiled once, which is how four errors arrived at the same time with no budget left to fix
them. If a piece does not compile, fix that piece before writing the next.

Acceptance: `cargo test -p victory2-dev` green with the new test, the six existing tests still
green, `cargo test --workspace` exit 0, then update `bench-shapes.md` and `state.md` and commit.
