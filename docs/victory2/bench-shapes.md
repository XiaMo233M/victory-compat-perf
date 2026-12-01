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
