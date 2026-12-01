//! The device, and nothing else yet.
//!
//! Stage S1 of `docs/victory2/design.md` starts here rather than with heaps, because two
//! attempts at a bench crate in this repository ran out of budget on the shapes of
//! `windows` 0.62 rather than on their subject. So: one function that makes a device, one
//! test that it can be made, and nothing to get wrong. Heaps, queues and fences come after
//! this compiles.
//!
//! The shapes are taken from code in this repository that already compiles
//! (`crates/victory-gpu/src/host.rs`): `D3D12CreateDevice(None, level, &mut device)`
//! returns a `Result<()>`, the device comes back through the out parameter, and the
//! feature level constant lives in `Win32::Graphics::Direct3D`, not in `Direct3D12`.
//! Edition 2024 makes the never-type fallback an error, so the call is bound before `?`.

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};

/// A device on the first adapter at feature level 12.0.
pub fn device() -> windows::core::Result<ID3D12Device> {
    let mut made: Option<ID3D12Device> = None;
    // SAFETY: plain object creation with no adapter preference; the out parameter is a
    // live local, and a failure is reported rather than assumed away.
    let created = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut made) };
    created?;
    made.ok_or_else(windows::core::Error::empty)
}

/// How many nodes the device reports: a cheap fact, and a check that it answers at all.
pub fn nodes(device: &ID3D12Device) -> u32 {
    // SAFETY: a live device.
    unsafe { device.GetNodeCount() }
}

// ---------------------------------------------------------------------------------
// What decision A needs to be true: the title's bytes, written once on the CPU, read
// by the card where they lie. The compute shader comes next; first the machinery —
// a mapped upload buffer, a copy on the card, a fence, and the bytes read back.
// ---------------------------------------------------------------------------------

use windows::core::Interface;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

/// A buffer of the given size, in a heap both sides can reach, with no resource flags.
fn buffer(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    initial: D3D12_RESOURCE_STATES,
    bytes: u64,
) -> windows::core::Result<ID3D12Resource> {
    buffer_with(device, kind, initial, bytes, D3D12_RESOURCE_FLAG_NONE)
}

/// The same, with the resource flags named: a buffer a shader *writes* needs
/// `D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`, and a raw SRV does not.
fn buffer_with(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    initial: D3D12_RESOURCE_STATES,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain object creation; the out parameter is a live local.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
            },
            initial,
            None,
            &mut made,
        )?
    };
    made.ok_or_else(windows::core::Error::empty)
}

/// Write `bytes` on the CPU into an upload buffer, have the card copy them into a readback
/// buffer, wait for it, and read them back.
///
/// This is the whole of the memory machinery decision A rests on, without a shader: the
/// CPU writes the bytes once, the card moves them, and the answer that comes back is the
/// title's bytes rather than a copy maintained by a per-frame walk.
pub fn round_trip(bytes: &[u8]) -> windows::core::Result<Vec<u8>> {
    let device = device()?;
    let size = bytes.len().max(1) as u64;
    let from = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, size)?;
    let to = buffer(&device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, size)?;
    // SAFETY: a live resource made in an upload heap, written once while nothing reads it.
    unsafe {
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        from.Map(0, None, Some(&mut at))?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        from.Unmap(0, None);
    }
    let queue: ID3D12CommandQueue = {
        // SAFETY: plain object creation.
        unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })? }
    };
    // SAFETY: plain object creation, and a list used once.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
        list.CopyBufferRegion(&to, 0, &from, 0, size);
        list.Close()?;
        let generic: ID3D12CommandList = list.cast()?;
        queue.ExecuteCommandLists(&[Some(generic)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        queue.Signal(&fence, 1)?;
        fence.SetEventOnCompletion(1, event)?;
        let waited = WaitForSingleObject(event, INFINITE);
        let _ = CloseHandle(event);
        if waited != windows::Win32::Foundation::WAIT_EVENT(0) {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
        }
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        to.Map(0, None, Some(&mut at))?;
        let mut back = vec![0u8; bytes.len()];
        std::ptr::copy_nonoverlapping(at as *const u8, back.as_mut_ptr(), bytes.len());
        to.Unmap(0, None);
        Ok(back)
    }
}

/// How fast the card copies `bytes` bytes of memory, in GB/s, over `rounds` copies,
/// timed on the card: from before the copies are sent to after the fence says they are
/// done. This is the copy engine, not the shader units — a shader bandwidth measurement
/// needs a pipeline this crate does not have yet, and the copy engine is enough to hold
/// the timing machinery still and to know what one gigabyte of moving costs here.
pub fn copy_gb_s(bytes: usize, rounds: u32) -> windows::core::Result<f64> {
    let device = device()?;
    let size = bytes.max(1) as u64;
    let from = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, size)?;
    let to = buffer(&device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, size)?;
    // SAFETY: plain object creation; one list, reused after a wait, on one queue.
    unsafe {
        let queue: ID3D12CommandQueue =
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut value = 0u64;
        let mut once = |rounds: u32, fence: &ID3D12Fence, queue: &ID3D12CommandQueue| -> windows::core::Result<()> {
            for _ in 0..rounds {
                list.CopyBufferRegion(&to, 0, &from, 0, size);
            }
            list.Close()?;
            let generic: ID3D12CommandList = list.cast()?;
            queue.ExecuteCommandLists(&[Some(generic)]);
            value += 1;
            queue.Signal(fence, value)?;
            fence.SetEventOnCompletion(value, event)?;
            if WaitForSingleObject(event, INFINITE) != windows::Win32::Foundation::WAIT_EVENT(0) {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            Ok(())
        };
        // (One round first: the first submission of a fresh queue pays for its own set-up.)
        once(1, &fence, &queue)?;
        let started = std::time::Instant::now();
        once(rounds, &fence, &queue)?;
        let spent = started.elapsed().as_secs_f64();
        let _ = CloseHandle(event);
        if spent <= 0.0 {
            return Ok(0.0);
        }
        Ok((size as f64 * f64::from(rounds)) / spent / 1e9)
    }
}

// ---------------------------------------------------------------------------------
// S3 starts here rather than with a pipeline: the one shape that has cost this
// repository the most attempts is the eleven arguments of `D3DCompile`. Compiling a
// shader and looking at its size is a step that can be checked on its own.
// ---------------------------------------------------------------------------------

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;

/// Compile `source`, entry point `entry`, profile `target` (for example `cs_5_1`).
pub fn compile(source: &str, entry: &str, target: &str) -> windows::core::Result<ID3DBlob> {
    let entry = std::ffi::CString::new(entry).expect("an entry point has no zero byte");
    let target = std::ffi::CString::new(target).expect("a profile has no zero byte");
    let name = windows::core::s!("victory2");
    let mut code: Option<ID3DBlob> = None;
    let mut why: Option<ID3DBlob> = None;
    // SAFETY: the source and the names live through the call; the out pointers are ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            name,
            None,
            None,
            windows::core::PCSTR(entry.as_ptr().cast()),
            windows::core::PCSTR(target.as_ptr().cast()),
            0,
            0,
            &mut code,
            Some(&mut why),
        )
    };
    if let Err(error) = compiled {
        // (The compiler writes its reason into the error blob, never into the HRESULT.)
        let said = why.map(|blob| {
            // SAFETY: a live blob; the text is valid for its lifetime.
            unsafe {
                let at = blob.GetBufferPointer() as *const u8;
                let len = blob.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(at, len)).into_owned()
            }
        });
        return Err(match said {
            Some(text) => windows::core::Error::new(error.code(), format!("{error}: {text}")),
            None => error,
        });
    }
    code.ok_or_else(windows::core::Error::empty)
}

/// How many bytes of compiled code a shader became.
pub fn shader_bytes(shader: &ID3DBlob) -> usize {
    // SAFETY: a live blob.
    unsafe { shader.GetBufferSize() }
}

/// An empty root signature: no parameters, no static samplers.
///
/// **Not right yet.** The four words were taken for the serialised form of an empty
/// signature; this machine refuses them with `E_INVALIDARG (0x80070057)`. What is left is
/// the route through `D3D12SerializeVersionedRootSignature` with a
/// `D3D12_ROOT_SIGNATURE_DESC` and no parameters, whose blob is what this call wants. The
/// function stays so that the next attempt changes only its body.
pub fn empty_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12SerializeRootSignature, D3D12_ROOT_PARAMETER, D3D12_ROOT_SIGNATURE_DESC,
        D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_STATIC_SAMPLER_DESC, D3D_ROOT_SIGNATURE_VERSION_1,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 0,
        // (The type has to be named: `null()` alone has nothing to infer it from.)
        pParameters: std::ptr::null::<D3D12_ROOT_PARAMETER>(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null::<D3D12_STATIC_SAMPLER_DESC>(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut why: Option<ID3DBlob> = None;
    // SAFETY: the description is a live local naming nothing that moves.
    let serialised = unsafe { D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut why)) };
    if let Err(error) = serialised {
        let said = why.map(|blob| {
            // SAFETY: a live blob; its text is valid for its lifetime.
            unsafe {
                let at = blob.GetBufferPointer() as *const u8;
                let len = blob.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(at, len)).into_owned()
            }
        });
        return Err(match said {
            Some(text) => windows::core::Error::new(error.code(), format!("{error}: {text}")),
            None => error,
        });
    }
    let blob = blob.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: a live blob of a serialised root signature.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
    // SAFETY: the bytes came from the serialiser and outlive the call.
    unsafe { device.CreateRootSignature(0, bytes) }
}

/// The compute pipeline: the empty root signature and the compiled shader.
///
/// The root signature goes into the description the way this repository already puts it
/// there: `transmute_copy` of an option, because the field is a raw pointer and the
/// interface is what the runtime wants behind it.
pub fn compute_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    shader: &ID3DBlob,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_SHADER_BYTECODE,
    };
    let held = Some(root.clone());
    // SAFETY: a live blob; its bytes outlive the call, which copies what it needs.
    let (code, size) = unsafe { (shader.GetBufferPointer(), shader.GetBufferSize()) };
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: the option holds a live interface, which is what the field means.
        pRootSignature: unsafe { std::mem::transmute_copy(&held) },
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code, BytecodeLength: size },
        ..Default::default()
    };
    // SAFETY: a live description naming a live signature and a live blob.
    unsafe { device.CreateComputePipelineState(&desc) }
}

/// A root signature with one descriptor table: one SRV at `t0`, visible to every stage.
///
/// The reading kernel binds a buffer, so it needs a parameter — an empty signature refuses
/// it (the pipeline is validated against the signature's bindings, `bench-shapes.md`).
pub fn table_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
        D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
        D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_VISIBILITY_ALL, D3D_ROOT_SIGNATURE_VERSION_1,
    };
    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let parameter = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: 1,
                pDescriptorRanges: &range,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 1,
        pParameters: &parameter,
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    serialise_and_make(device, &desc, D3D_ROOT_SIGNATURE_VERSION_1)
}

/// Serialise `desc` and make a root signature of it, with the serialiser's own reason on
/// failure — never a bare HRESULT.
fn serialise_and_make(
    device: &ID3D12Device,
    desc: &windows::Win32::Graphics::Direct3D12::D3D12_ROOT_SIGNATURE_DESC,
    version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION,
) -> windows::core::Result<ID3D12RootSignature> {
    use windows::Win32::Graphics::Direct3D12::D3D12SerializeRootSignature;
    let mut blob: Option<ID3DBlob> = None;
    let mut why: Option<ID3DBlob> = None;
    let serialised = unsafe { D3D12SerializeRootSignature(desc, version, &mut blob, Some(&mut why)) };
    if let Err(error) = serialised {
        let said = why.map(|blob| unsafe {
            let at = blob.GetBufferPointer() as *const u8;
            let len = blob.GetBufferSize();
            String::from_utf8_lossy(std::slice::from_raw_parts(at, len)).into_owned()
        });
        return Err(match said {
            Some(text) => windows::core::Error::new(error.code(), format!("{error}: {text}")),
            None => error,
        });
    }
    let blob = blob.ok_or_else(windows::core::Error::empty)?;
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
    unsafe { device.CreateRootSignature(0, bytes) }
}

/// A root signature whose single parameter is one descriptor table of **two** ranges: a
/// raw SRV at `t0` (table offset 0) and a raw UAV at `u0` (table offset 1).
///
/// The reading kernel both reads and writes, and `windows` 0.62 has no
/// `SetComputeRootUnorderedAccessResourceView`, so both bindings go through the one
/// table (`bench-shapes.md`). This is `table_root_signature` with the second range added.
pub fn srv_uav_root_signature(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV, D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
        D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
        D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_VISIBILITY_ALL, D3D_ROOT_SIGNATURE_VERSION_1,
    };
    // (Two ranges in one table, in the order the descriptors are placed: SRV first, then
    // UAV. The offsets are what the shader's `t0`/`u0` are found by.)
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 1,
        },
    ];
    let parameter = D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: 2,
                pDescriptorRanges: ranges.as_ptr(),
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 1,
        pParameters: &parameter,
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    serialise_and_make(device, &desc, D3D_ROOT_SIGNATURE_VERSION_1)
}

// ---------------------------------------------------------------------------------
// S3: the card reads what the CPU wrote. The bytes go into an upload buffer, a table of
// two descriptors (raw SRV, raw UAV) is bound as the shader's only parameter, one group
// of 64 threads sums four words each, and the answers come back through a readback
// buffer. The shader writes each thread's own slot: a write every thread makes to one
// address is `X3694` (bench-shapes.md).
// ---------------------------------------------------------------------------------

/// How many lanes the kernel runs, and how many sums it leaves behind.
pub const SUM_LANES: usize = 64;

/// The sum kernel: each of 64 lanes adds four words of the source (`id`, `id + 64`,
/// `id + 128`, `id + 192`) and stores the sum in its own slot of the destination.
pub const SUM_KERNEL: &str = r#"
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[numthreads(64, 1, 1)]
void cs(uint id : SV_DispatchThreadID) {
    uint sum = src.Load(id * 4)
            + src.Load((id + 64) * 4)
            + src.Load((id + 128) * 4)
            + src.Load((id + 192) * 4);
    dst.Store(id * 4, sum);
}
"#;

/// The card reads the bytes the CPU wrote: `source` (at least `SUM_LANES * 4` words) is
/// written into an upload buffer, a compute shader reads it through a raw SRV and writes
/// `SUM_LANES` sums through a raw UAV, and those sums are copied to a readback buffer and
/// mapped.
///
/// This is `round_trip` with the copy engine replaced by the shader units, which is the
/// machinery the bandwidth measurement needs: the same bytes, read by the card rather
/// than moved by it.
pub fn computed_sums(source: &[u32]) -> windows::core::Result<Vec<u32>> {
    let words = SUM_LANES * 4;
    if source.len() < words {
        return Err(windows::core::Error::from(
            windows::Win32::Foundation::E_INVALIDARG,
        ));
    }
    let source_bytes = (words * std::mem::size_of::<u32>()) as u64;
    let sums_bytes = (SUM_LANES * std::mem::size_of::<u32>()) as u64;
    let device = device()?;
    let read = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, source_bytes)?;
    // (A buffer the shader writes must say so when it is made, or its UAV is refused.)
    let write = buffer_with(
        &device,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        sums_bytes,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    let back = buffer(&device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, sums_bytes)?;
    // SAFETY: a live upload resource, written once on the CPU while nothing reads it.
    unsafe {
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        read.Map(0, None, Some(&mut at))?;
        std::ptr::copy_nonoverlapping(source.as_ptr(), at as *mut u32, words);
        read.Unmap(0, None);
    }
    // SAFETY: plain heap creation; two slots, the ones the table names in order.
    let (heap, srv_at, uav_at, table) = unsafe {
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        let step = u64::from(device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV));
        let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let gpu = heap.GetGPUDescriptorHandleForHeapStart().ptr;
        (
            heap,
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu },
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + step as usize },
            D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu },
        )
    };
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        // (Required; the view is refused without it.)
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: words as u32,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: SUM_LANES as u32,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            },
        },
    };
    // SAFETY: live buffers covering the ranges, and the two slots of a live heap.
    unsafe {
        device.CreateShaderResourceView(&read, Some(&srv as *const _), srv_at);
        device.CreateUnorderedAccessView(&write, None::<&ID3D12Resource>, Some(&uav as *const _), uav_at);
    }
    let root = srv_uav_root_signature(&device)?;
    let shader = compile(SUM_KERNEL, "cs", "cs_5_1")?;
    let pipeline = compute_pipeline(&device, &root, &shader)?;
    // SAFETY: plain object creation; one list, used once, on a compute queue.
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            ..Default::default()
        })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        list.SetComputeRootDescriptorTable(0, table);
        list.SetPipelineState(&pipeline);
        list.Dispatch(1, 1, 1);
        // (The sums are unordered-access memory: the copy may read them only after a
        // transition, or the debug layer — or the card — reads what was there before.)
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(write.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        }]);
        list.CopyBufferRegion(&back, 0, &write, 0, sums_bytes);
        list.Close()?;
        let generic: ID3D12CommandList = list.cast()?;
        queue.ExecuteCommandLists(&[Some(generic)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        queue.Signal(&fence, 1)?;
        fence.SetEventOnCompletion(1, event)?;
        let waited = WaitForSingleObject(event, INFINITE);
        let _ = CloseHandle(event);
        if waited != windows::Win32::Foundation::WAIT_EVENT(0) {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
        }
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at))?;
        let mut sums = vec![0u32; SUM_LANES];
        std::ptr::copy_nonoverlapping(at as *const u32, sums.as_mut_ptr(), SUM_LANES);
        back.Unmap(0, None);
        Ok(sums)
    }
}

// ---------------------------------------------------------------------------------
// S1's last number: how much slower the card reads bytes that live in system memory
// (an upload heap, over the bus) than bytes that live in video memory. `victory2-mem`'s
// `home()` puts everything up to 1 MB in mapped memory on the strength of a guess; this
// is the measurement that decides whether the guess holds (`docs/victory2/bandwidth.md`).
//
// The shape is `computed_sums` with the source buffer's heap swapped: one kernel, one
// table of two descriptors, a dispatch loop, and the same bytes on both sides.
// ---------------------------------------------------------------------------------

/// How many bytes one timed pass reads. A fence round trip and a dispatch cost a few
/// microseconds, so every size is measured over the same volume and the fence is not the
/// measurement.
pub const READ_PASS_BYTES: u64 = 256 << 20;

/// The reading kernel's shape: 256 groups of 256 threads is 2,048 warps in flight, enough
/// to keep a modern card's memory system busy without a loop so long that a latency spike
/// hides inside it.
pub const READ_GROUPS: u32 = 256;
/// Threads in one group of the reading kernel.
pub const READ_THREADS: u32 = 256;

/// The reading kernel: every thread adds the words at its own stride until it has passed
/// the end of the buffer, then stores its own sum.
///
/// `words` and `threads` are baked into the source because this root signature has no root
/// constants. At one size the same compiled kernel, the same pipeline and the same
/// dispatch read both heaps.
fn read_kernel_source(words: u64, threads: u64) -> String {
    format!(
        r#"ByteAddressBuffer src : register(t0);
RWByteAddressBuffer sums : register(u0);
[numthreads({threads_per_group}, 1, 1)]
void cs(uint id : SV_DispatchThreadID) {{
    uint sum = 0;
    [loop]
    for (uint i = id; i < {words}; i += {threads}) {{
        sum += src.Load(i * 4);
    }}
    sums.Store(id * 4, sum);
}}
"#,
        threads_per_group = READ_THREADS,
        words = words,
        threads = threads,
    )
}

/// What the kernel's `lane`-th sum must be when word `i` of the buffer holds `i`: a closed
/// form, so the check costs nothing per size and still proves every word was read.
fn ramp_sum(lane: u64, words: u64, threads: u64) -> u32 {
    let rounds = if lane >= words { 0 } else { (words - 1 - lane) / threads + 1 };
    let total = (rounds as u128) * (lane as u128)
        + (threads as u128) * (rounds as u128) * ((rounds.saturating_sub(1)) as u128) / 2;
    (total % (1u128 << 32)) as u32
}

/// The middle value of `samples`: the lower of the two middle values for an even count,
/// and 0 for none.
fn median(samples: &[f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    sorted[(sorted.len() - 1) / 2]
}

/// A barrier that moves `resource` from one state to another, every subresource.
fn transition(
    resource: &ID3D12Resource,
    from: D3D12_RESOURCE_STATES,
    to: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // (The field is `ManuallyDrop` in this version; the call consumes the
                // description, and the resources outlive it either way.)
                pResource: std::mem::ManuallyDrop::new(Some(<ID3D12Resource as Clone>::clone(resource))),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    }
}

/// One size's two readings: the same kernel over the same bytes, from video memory and
/// from a mapped upload buffer.
#[derive(Clone, Debug)]
pub struct ReadRow {
    /// Bytes of source the kernel reads.
    pub bytes: u64,
    /// Dispatches per timed pass, so that a pass reads `READ_PASS_BYTES`.
    pub passes: u32,
    /// The card's read bandwidth from a default (video memory) heap, in GB/s: the median
    /// of the timed passes.
    pub vram_gb_s: f64,
    /// The same, from an upload heap (mapped system memory the card reads over the bus).
    pub upload_gb_s: f64,
    /// The timed passes themselves, so a reader can see the spread rather than trust the
    /// median alone.
    pub samples_vram: Vec<f64>,
    /// The same for the upload heap.
    pub samples_upload: Vec<f64>,
}

impl ReadRow {
    /// How many times faster the card reads video memory than mapped system memory. The
    /// number `home()`'s 1 MB line rests on.
    pub fn ratio(&self) -> f64 {
        if self.upload_gb_s <= 0.0 {
            0.0
        } else {
            self.vram_gb_s / self.upload_gb_s
        }
    }
}

/// Measure one heap at one size: a warm-up pass, `reps` timed passes, then one more pass
/// whose sums are read back and checked against the ramp's closed form.
///
/// Timing is the card's own: `Instant::now` just before `ExecuteCommandLists`, and the
/// elapsed time read after `WaitForSingleObject` returns on a fence signalled behind the
/// last dispatch.
#[allow(clippy::too_many_arguments)]
fn read_side(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    allocator: &ID3D12CommandAllocator,
    list: &ID3D12GraphicsCommandList,
    submit: &[Option<ID3D12CommandList>],
    fence: &ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    root: &ID3D12RootSignature,
    pipeline: &ID3D12PipelineState,
    source: &ID3D12Resource,
    words: u64,
    passes: u32,
    reps: usize,
    value: &mut u64,
) -> windows::core::Result<Vec<f64>> {
    let threads = u64::from(READ_GROUPS) * u64::from(READ_THREADS);
    let sums_bytes = threads * 4;
    // SAFETY: every buffer is made here and lives through the calls; the heap has the two
    // slots the table names, and the list and allocator are reset only after the fence.
    unsafe {
        let sums = buffer_with(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            sums_bytes,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )?;
        let back = buffer(device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, sums_bytes)?;
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 2,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        let step = u64::from(device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV));
        let cpu = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let srv_at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu };
        let uav_at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu + step as usize };
        let table = heap.GetGPUDescriptorHandleForHeapStart();
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: words as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: threads as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        device.CreateShaderResourceView(source, Some(&srv as *const _), srv_at);
        device.CreateUnorderedAccessView(&sums, None::<&ID3D12Resource>, Some(&uav as *const _), uav_at);
        // (One pass' timed section: record the dispatches, then measure the card from the
        // moment they are sent to the moment the fence behind them has been waited out.)
        let mut one_pass = |dispatches: u32| -> windows::core::Result<f64> {
            list.Reset(allocator, None)?;
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(root);
            list.SetComputeRootDescriptorTable(0, table);
            list.SetPipelineState(pipeline);
            for _ in 0..dispatches {
                list.Dispatch(READ_GROUPS, 1, 1);
            }
            list.Close()?;
            let started = std::time::Instant::now();
            queue.ExecuteCommandLists(submit);
            *value += 1;
            queue.Signal(fence, *value)?;
            fence.SetEventOnCompletion(*value, event)?;
            if WaitForSingleObject(event, INFINITE) != windows::Win32::Foundation::WAIT_EVENT(0) {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "read_side: the fence behind a timed pass never signalled"));
            }
            let spent = started.elapsed().as_secs_f64();
            allocator.Reset()?;
            Ok(spent)
        };
        // (The first submission of a fresh queue and pipeline pays for its own set-up.)
        let _ = one_pass(passes)?;
        let mut samples = Vec::with_capacity(reps);
        for _ in 0..reps {
            let spent = one_pass(passes)?.max(1e-9);
            samples.push((f64::from(passes) * (words as f64) * 4.0) / spent / 1e9);
        }
        // (One more pass, and its sums come back: a kernel that skipped a word cannot
        // produce the sums a ramp produces, at every one of 65,536 lanes.)
        let _ = one_pass(1)?;
        list.Reset(allocator, None)?;
        list.ResourceBarrier(&[transition(
            &sums,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyBufferRegion(&back, 0, &sums, 0, sums_bytes);
        list.Close()?;
        queue.ExecuteCommandLists(submit);
        *value += 1;
        queue.Signal(fence, *value)?;
        fence.SetEventOnCompletion(*value, event)?;
        if WaitForSingleObject(event, INFINITE) != windows::Win32::Foundation::WAIT_EVENT(0) {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "read_side: the fence behind the sums copy never signalled"));
        }
        allocator.Reset()?;
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at))?;
        let seen = std::slice::from_raw_parts(at as *const u32, threads as usize);
        let wrong = (0..threads).find_map(|lane| {
            let want = ramp_sum(lane, words, threads);
            let got = seen[lane as usize];
            (got != want).then_some((lane, got, want))
        });
        back.Unmap(0, None);
        if let Some((lane, got, want)) = wrong {
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                format!("lane {lane} summed {got}; a full read of the ramp gives {want}"),
            ));
        }
        Ok(samples)
    }
}

/// The card's read bandwidth at each of `sizes`, from video memory and from mapped system
/// memory, `reps` timed passes a side, medians in the row.
///
/// Both sides read the same bytes with the same kernel and the same dispatch loop; the
/// only difference is the heap the bytes were made in. Video memory is filled by one
/// untimed copy from the upload buffer, which is what "uploaded once when the title
/// writes" costs.
pub fn read_bandwidth(sizes: &[u64], reps: usize) -> windows::core::Result<Vec<ReadRow>> {
    let device = device()?;
    let mut rows = Vec::with_capacity(sizes.len());
    // SAFETY: plain object creation; one queue, one allocator, one list and one fence for
    // the whole run, all reused only after the fence says the card is finished with them.
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            ..Default::default()
        })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None)?;
        // (`CreateCommandList` hands back a list that is already recording, and a list
        // that is recording cannot be `Reset` — closed at once, so that every recording
        // in this function starts from the one state `Reset` accepts.)
        list.Close()?;
        let submit: [Option<ID3D12CommandList>; 1] = [Some(list.cast()?)];
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut value = 0u64;
        for &bytes in sizes {
            let words = (bytes / 4).max(1);
            let threads = u64::from(READ_GROUPS) * u64::from(READ_THREADS);
            let passes = ((READ_PASS_BYTES + bytes - 1) / bytes).max(1) as u32;
            let shader = compile(&read_kernel_source(words, threads), "cs", "cs_5_1")?;
            let root = srv_uav_root_signature(&device)?;
            let pipeline = compute_pipeline(&device, &root, &shader)?;
            let upload = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, bytes)?;
            let vram = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST, bytes)?;
            // (The title's bytes as a ramp: `word[i] = i`, so a lane's sum says exactly
            // which words it read.)
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut at))?;
            let ramp = std::slice::from_raw_parts_mut(at as *mut u32, words as usize);
            for (i, word) in ramp.iter_mut().enumerate() {
                *word = i as u32;
            }
            upload.Unmap(0, None);
            // (The one-time upload into video memory; not timed, and the same bytes.)
            list.Reset(&allocator, None)?;
            list.CopyBufferRegion(&vram, 0, &upload, 0, bytes);
            list.ResourceBarrier(&[transition(
                &vram,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            list.Close()?;
            queue.ExecuteCommandLists(&submit);
            value += 1;
            queue.Signal(&fence, value)?;
            fence.SetEventOnCompletion(value, event)?;
            if WaitForSingleObject(event, INFINITE) != windows::Win32::Foundation::WAIT_EVENT(0) {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "read_bandwidth: the fence behind the one-time upload never signalled"));
            }
            allocator.Reset()?;
            let samples_vram = read_side(
                &device, &queue, &allocator, &list, &submit, &fence, event, &root, &pipeline, &vram,
                words, passes, reps, &mut value,
            )?;
            let samples_upload = read_side(
                &device, &queue, &allocator, &list, &submit, &fence, event, &root, &pipeline, &upload,
                words, passes, reps, &mut value,
            )?;
            rows.push(ReadRow {
                bytes,
                passes,
                vram_gb_s: median(&samples_vram),
                upload_gb_s: median(&samples_upload),
                samples_vram,
                samples_upload,
            });
        }
        let _ = CloseHandle(event);
        Ok(rows)
    }
}

/// The table the measurement is reported as: one row a size, video memory against mapped
/// system memory, and the ratio between them.
pub fn bandwidth_table(rows: &[ReadRow]) -> String {
    let mut text = String::from("size | reads | vram GB/s | upload GB/s | vram/upload\n");
    for row in rows {
        text.push_str(&format!(
            "{} MiB | {} | {:.1} | {:.1} | {:.1}x\n",
            row.bytes >> 20,
            row.passes,
            row.vram_gb_s,
            row.upload_gb_s,
            row.ratio(),
        ));
    }
    text
}

/// One size's copy price: bytes moved from the mapped upload buffer into video memory on
/// the copy engine, timed like the reads are.
#[derive(Clone, Debug)]
pub struct CopyRow {
    /// Bytes one copy moves.
    pub bytes: u64,
    /// Copies per timed pass, so that a pass moves `READ_PASS_BYTES`.
    pub passes: u32,
    /// The card's copy bandwidth, in GB/s: the median of the timed passes.
    pub gb_s: f64,
    /// The timed passes themselves.
    pub samples: Vec<f64>,
}

/// What the other side of `Home::Mapped` costs: one copy from mapped system memory into
/// video memory, on the copy engine, `passes` copies a timed pass, medians of `reps`.
///
/// This is the "one dirty upload" a frame would pay if the bytes lived in video memory.
/// Both sides of the trade are then measured: a read of S over the bus against a copy of S
/// over the bus.
pub fn copy_to_video(sizes: &[u64], reps: usize) -> windows::core::Result<Vec<CopyRow>> {
    let device = device()?;
    let mut rows = Vec::with_capacity(sizes.len());
    // SAFETY: plain object creation; one copy queue, one allocator, one list and one
    // fence, all reused only after the fence says the card is finished with them.
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COPY,
            ..Default::default()
        })?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
        // (Closed at once, for the same reason as in `read_bandwidth`.)
        list.Close()?;
        let submit: [Option<ID3D12CommandList>; 1] = [Some(list.cast()?)];
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut value = 0u64;
        for &bytes in sizes {
            let passes = ((READ_PASS_BYTES + bytes - 1) / bytes).max(1) as u32;
            let upload = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, bytes)?;
            let vram = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST, bytes)?;
            // (The destination stays a copy destination between passes, so no barrier is
            // needed; what is measured is the bus, not a state change.)
            let mut one_pass = |copies: u32| -> windows::core::Result<f64> {
                list.Reset(&allocator, None)?;
                for _ in 0..copies {
                    list.CopyBufferRegion(&vram, 0, &upload, 0, bytes);
                }
                list.Close()?;
                let started = std::time::Instant::now();
                queue.ExecuteCommandLists(&submit);
                value += 1;
                queue.Signal(&fence, value)?;
                fence.SetEventOnCompletion(value, event)?;
                if WaitForSingleObject(event, INFINITE) != windows::Win32::Foundation::WAIT_EVENT(0) {
                    return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
                }
                let spent = started.elapsed().as_secs_f64();
                allocator.Reset()?;
                Ok(spent)
            };
            let _ = one_pass(passes)?;
            let mut samples = Vec::with_capacity(reps);
            for _ in 0..reps {
                let spent = one_pass(passes)?.max(1e-9);
                samples.push((f64::from(passes) * (bytes as f64)) / spent / 1e9);
            }
            rows.push(CopyRow { bytes, passes, gb_s: median(&samples), samples });
        }
        let _ = CloseHandle(event);
        Ok(rows)
    }
}

/// The copy table: the other side of the trade, in GB/s and in microseconds for one
/// buffer-sized copy.
pub fn copy_table(rows: &[CopyRow]) -> String {
    let mut text = String::from("size | copy GB/s | us a copy\n");
    for row in rows {
        let us = (row.bytes as f64) / (row.gb_s * 1e9) * 1e6;
        text.push_str(&format!("{} MiB | {:.1} | {:.1}\n", row.bytes >> 20, row.gb_s, us));
    }
    text
}

// ---------------------------------------------------------------------------------
// The other half of the same trade, and the one `victory2-mem::MAPPED_UP_TO` rests on:
// what one frame costs on the *CPU*. A mapping the title rewrites every frame is one
// memory write. The same bytes in video memory are one memory write, one recorded
// `CopyBufferRegion`, one `ExecuteCommandLists` and — if the frame waits for the copy to
// land — one fence. Those are wall-clock steps on the submit thread, so they are timed
// with `Instant`; a fence number here is card time *exposed on the CPU*, not bookkeeping,
// and the two are kept apart in the table.
// ---------------------------------------------------------------------------------

/// One step of one route, timed on the CPU: one wall-clock sample a rep, in microseconds.
#[derive(Clone, Debug, Default)]
pub struct Step {
    /// One sample a rep, in microseconds.
    pub samples_us: Vec<f64>,
}

impl Step {
    /// Add one rep's wall-clock cost.
    fn add(&mut self, spent: std::time::Duration) {
        self.samples_us.push(spent.as_secs_f64() * 1e6);
    }

    /// The middle sample: what one frame pays on a typical rep.
    pub fn median_us(&self) -> f64 {
        median(&self.samples_us)
    }

    /// The 95th percentile, nearest rank: with 20 samples, the second largest.
    pub fn p95_us(&self) -> f64 {
        percentile(&self.samples_us, 0.95)
    }

    /// The smallest and the largest sample, so a reader can see the spread.
    pub fn range_us(&self) -> (f64, f64) {
        let mut sorted = self.samples_us.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        (
            sorted.first().copied().unwrap_or(0.0),
            sorted.last().copied().unwrap_or(0.0),
        )
    }
}

/// The `q`-quantile of `samples` (0 to 1), nearest rank: no interpolation, so the 0.95
/// quantile of 20 samples is one of the samples rather than an average of two.
fn percentile(samples: &[f64], q: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let index = (q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// One size's CPU bill for both routes, a field a step: the table then says which part of
/// the frame each number belongs to, which is the whole point of measuring them apart.
#[derive(Clone, Debug, Default)]
pub struct FrameCostRow {
    /// Bytes one frame writes.
    pub bytes: u64,
    /// A timer read on its own, twice: the resolution floor of every number in this row.
    pub timer_floor: Step,
    /// The write both routes need, into ordinary memory: the floor they both stand on.
    pub host_write: Step,
    /// Route A with the mapping kept from when the resource was made: the write only.
    pub a_write_only: Step,
    /// Route A as a two-call frame: `Map`, the write, `Unmap`.
    pub a_map_write_unmap: Step,
    /// Route B, step 1: the same write into the upload buffer the card will read.
    pub b_staging_write: Step,
    /// Route B, step 2: reset the allocator and the list, record one `CopyBufferRegion`,
    /// close the list — one frame's list machinery plus the copy.
    pub b_record: Step,
    /// Route B's marginal command: `CopyBufferRegion` alone, recorded into a list that is
    /// already open. This is what a frame that already submits a list pays for the copy,
    /// as against the list machinery, which it pays anyway.
    pub b_copy_command: Step,
    /// Route B, step 3: `ExecuteCommandLists`.
    pub b_submit: Step,
    /// Route B, step 4: the wait for the copy to land. **Card time on the CPU**, not
    /// bookkeeping: a frame that does not wait for its copies does not pay this.
    pub b_fence: Step,
    /// The same wait with the queue idle: what one fence round trip costs when there is
    /// nothing to wait for.
    pub fence_floor: Step,
    /// Route B end to end, steps 1 to 3: the CPU bill of a frame that does not wait.
    pub b_total_no_wait: Step,
    /// Route B end to end, steps 1 to 4: the CPU bill of a frame that does.
    pub b_total_wait: Step,
}

impl FrameCostRow {
    /// Every step in the row, with the name the table prints.
    pub fn steps(&self) -> [(&'static str, &Step); 12] {
        [
            ("timer floor", &self.timer_floor),
            ("host write", &self.host_write),
            ("A: write only", &self.a_write_only),
            ("A: map+write+unmap", &self.a_map_write_unmap),
            ("B: staging write", &self.b_staging_write),
            ("B: record", &self.b_record),
            ("B: copy command", &self.b_copy_command),
            ("B: submit", &self.b_submit),
            ("B: wait for the copy", &self.b_fence),
            ("B: fence alone", &self.fence_floor),
            ("B: total, no wait", &self.b_total_no_wait),
            ("B: total, with wait", &self.b_total_wait),
        ]
    }
}

/// The objects one per-frame copy needs, kept alive across the timed reps: one copy queue,
/// one allocator, one list, one fence and one event.
struct CopyMachine {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    submit: [Option<ID3D12CommandList>; 1],
    fence: ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    value: u64,
}

impl CopyMachine {
    /// Make the machinery with the list closed, so that every later use starts with `Reset`
    /// (a list from `CreateCommandList` is already recording, and `Reset` refuses it then).
    fn make(device: &ID3D12Device) -> windows::core::Result<Self> {
        // SAFETY: plain object creation; nothing is submitted until `record` has run.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            let submit: [Option<ID3D12CommandList>; 1] = [Some(list.cast()?)];
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Self { queue, allocator, list, submit, fence, event, value: 0 })
        }
    }

    /// Reset the allocator and the list, ready to record.
    fn reset(&self) -> windows::core::Result<()> {
        // SAFETY: the caller only calls this when the fence says the card is finished with
        // every earlier submission, which is what makes `Reset` legal here.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
        }
        Ok(())
    }

    /// Record one copy of the whole buffer into the open list.
    fn add_copy(&self, to: &ID3D12Resource, from: &ID3D12Resource, bytes: u64) {
        // SAFETY: the list is open (from `reset`) and both resources outlive the submission.
        unsafe { self.list.CopyBufferRegion(to, 0, from, 0, bytes) }
    }

    /// Close the list so that it can be handed to the queue.
    fn close(&self) -> windows::core::Result<()> {
        // SAFETY: the list is open, and `Close` is called once per recording.
        unsafe { self.list.Close() }
    }

    /// One frame's list, recorded for one copy: reset, the copy, close.
    fn record(&self, to: &ID3D12Resource, from: &ID3D12Resource, bytes: u64) -> windows::core::Result<()> {
        self.reset()?;
        self.add_copy(to, from, bytes);
        self.close()
    }

    /// Hand the list `record` closed to the queue.
    fn submit(&self) {
        // SAFETY: the list is closed by `record`, and the queue outlives the list.
        unsafe { self.queue.ExecuteCommandLists(&self.submit) }
    }

    /// Signal the fence and wait for the card to reach that value.
    fn wait(&mut self) -> windows::core::Result<()> {
        // SAFETY: one live fence and one live event, waited on after a signal is queued.
        unsafe {
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            self.fence.SetEventOnCompletion(self.value, self.event)?;
            if WaitForSingleObject(self.event, INFINITE)
                != windows::Win32::Foundation::WAIT_EVENT(0)
            {
                return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
            }
        }
        Ok(())
    }
}

impl Drop for CopyMachine {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own, and it is closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// What one frame costs the CPU on each route, at each size in `sizes`: `reps` timed reps a
/// size, every step of both routes timed on its own inside a rep, wall clock in microseconds.
///
/// Route A is the mapping: the resource was mapped when it was made, and a frame writes its
/// bytes into it (or, for a caller that has no persistent mapping, `Map`/write/`Unmap` — both
/// are in the row). Route B is the copy into video memory: the same write into an upload
/// buffer, one recorded `CopyBufferRegion`, one `ExecuteCommandLists` and, if the frame waits
/// for the copy, one fence. Nothing here is card time except `b_fence`, which is card time
/// *exposed on the CPU* and is named as such.
pub fn frame_costs(sizes: &[u64], reps: usize) -> windows::core::Result<Vec<FrameCostRow>> {
    let device = device()?;
    let mut machine = CopyMachine::make(&device)?;
    let reps = reps.max(1);
    let mut rows = Vec::with_capacity(sizes.len());
    for &bytes in sizes {
        let size = usize::try_from(bytes).unwrap_or(0);
        if size == 0 {
            continue;
        }
        // (The title's bytes, the same every frame in both routes.)
        let source = vec![0x5Au8; size];
        let mut host = vec![0u8; size];
        // (Three upload buffers, because their lifetimes differ: `kept` is never unmapped
        // while a frame writes it, `staging` must not be written while the card copies out
        // of it, and `cycled` is mapped and unmapped once a rep.)
        let kept = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, bytes)?;
        let cycled = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, bytes)?;
        let staging = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, bytes)?;
        let vram = buffer(&device, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COPY_DEST, bytes)?;
        // SAFETY: `kept` and `staging` stay mapped for the whole size's run, and the card
        // reads only `staging`, which the CPU writes only while no copy of it is in flight.
        let (kept_at, staging_at) = unsafe {
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            kept.Map(0, None, Some(&mut at))?;
            let kept_at = at as *mut u8;
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            staging.Map(0, None, Some(&mut at))?;
            (kept_at, at as *mut u8)
        };
        let mut row = FrameCostRow { bytes, ..FrameCostRow::default() };
        let mut one_rep = |row: &mut FrameCostRow| -> windows::core::Result<()> {
            // (The floor: a timer read twice with nothing between the two reads.)
            let started = std::time::Instant::now();
            row.timer_floor.add(started.elapsed());

            // The write both routes need, into ordinary memory.
            let started = std::time::Instant::now();
            // SAFETY: `host` and `source` are both `size` bytes, and `size` is copied.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), host.as_mut_ptr(), size) };
            row.host_write.add(started.elapsed());

            // Route A with the mapping kept: one write, nothing else.
            let started = std::time::Instant::now();
            // SAFETY: `kept_at` is `size` bytes of mapped upload memory, the same size as
            // `source`, and neither the card nor another thread reads either of them.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), kept_at, size) };
            row.a_write_only.add(started.elapsed());

            // Route A as a two-call frame: Map, write, Unmap.
            let started = std::time::Instant::now();
            // SAFETY: a fresh mapping of `cycled`, written and unmapped before the next rep;
            // nothing is submitted from it.
            unsafe {
                let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
                cycled.Map(0, None, Some(&mut at))?;
                std::ptr::copy_nonoverlapping(source.as_ptr(), at as *mut u8, size);
                cycled.Unmap(0, None);
            }
            row.a_map_write_unmap.add(started.elapsed());

            // Route B, step 1: the same write, into the buffer the card will copy out of.
            let started = std::time::Instant::now();
            // SAFETY: `staging_at` is `size` bytes, and no copy of it is in flight here (the
            // previous rep waited for its fence).
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), staging_at, size) };
            row.b_staging_write.add(started.elapsed());

            // Route B, steps 2 to 4, each timed on its own: record, submit, wait.
            let started = std::time::Instant::now();
            machine.record(&vram, &staging, bytes)?;
            row.b_record.add(started.elapsed());
            let started = std::time::Instant::now();
            machine.submit();
            row.b_submit.add(started.elapsed());
            let started = std::time::Instant::now();
            machine.wait()?;
            row.b_fence.add(started.elapsed());

            // Route B's marginal command, for a frame that submits a list anyway: the copy
            // command alone, into a list opened and closed outside the timed region.
            machine.reset()?;
            let started = std::time::Instant::now();
            machine.add_copy(&vram, &staging, bytes);
            row.b_copy_command.add(started.elapsed());
            machine.close()?;
            machine.submit();
            machine.wait()?;

            // The same wait with the queue idle: the round trip's own price.
            let started = std::time::Instant::now();
            machine.wait()?;
            row.fence_floor.add(started.elapsed());

            // Route B end to end, no wait: write, record, submit.
            let started = std::time::Instant::now();
            // SAFETY: as above; the waits above left the queue idle.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), staging_at, size) };
            machine.record(&vram, &staging, bytes)?;
            machine.submit();
            row.b_total_no_wait.add(started.elapsed());
            // (Untimed: the copy must land before the next rep writes `staging` again.)
            machine.wait()?;

            // Route B end to end, with the wait.
            let started = std::time::Instant::now();
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), staging_at, size) };
            machine.record(&vram, &staging, bytes)?;
            machine.submit();
            machine.wait()?;
            row.b_total_wait.add(started.elapsed());
            Ok(())
        };
        // (One untimed rep of the whole chain first: the first submission of a fresh queue
        // pays for its own set-up, and the fences below would charge it to the first sample.)
        one_rep(&mut row)?;
        row = FrameCostRow { bytes, ..FrameCostRow::default() };
        for _ in 0..reps {
            one_rep(&mut row)?;
        }
        // SAFETY: the last rep waited for its fence, so the card is idle and both mappings
        // can be released.
        unsafe {
            kept.Unmap(0, None);
            staging.Unmap(0, None);
        }
        std::hint::black_box(&host);
        rows.push(row);
    }
    Ok(rows)
}

/// The part of the same bill that needs no device at all: one frame writes its bytes into
/// ordinary memory, which is the floor both routes stand on. `reps` reps a size, wall clock.
pub fn host_write_costs(sizes: &[u64], reps: usize) -> Vec<HostWriteRow> {
    let reps = reps.max(1);
    let mut rows = Vec::with_capacity(sizes.len());
    for &bytes in sizes {
        let size = usize::try_from(bytes).unwrap_or(0);
        let source = vec![0x5Au8; size];
        let mut target = vec![0u8; size];
        let mut write = Step::default();
        for _ in 0..reps {
            let started = std::time::Instant::now();
            // SAFETY: `target` and `source` are both `size` bytes, and `size` is copied.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), target.as_mut_ptr(), size) };
            write.add(started.elapsed());
        }
        std::hint::black_box(&target);
        rows.push(HostWriteRow { bytes, write });
    }
    rows
}

/// One size's device-free write cost, and the floor every route is measured against.
#[derive(Clone, Debug)]
pub struct HostWriteRow {
    /// Bytes one frame writes.
    pub bytes: u64,
    /// The write itself.
    pub write: Step,
}

/// `bytes` as the tables print it: mebibytes when it divides evenly, kibibytes otherwise.
fn size_label(bytes: u64) -> String {
    if bytes % (1 << 20) == 0 {
        format!("{} MiB", bytes >> 20)
    } else {
        format!("{} KiB", bytes >> 10)
    }
}

/// The table the measurement is reported as: the two routes' totals at each size, the steps
/// each total is made of, and the same columns again at the 95th percentile.
pub fn frame_cost_table(rows: &[FrameCostRow]) -> String {
    let mut text = String::from(
        "\nmedians, microseconds a frame\n\
         size | A map+write+unmap | A write only | B write+record+submit | B with wait | fence alone\n",
    );
    for row in rows {
        text.push_str(&format!(
            "{} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2}\n",
            size_label(row.bytes),
            row.a_map_write_unmap.median_us(),
            row.a_write_only.median_us(),
            row.b_total_no_wait.median_us(),
            row.b_total_wait.median_us(),
            row.fence_floor.median_us(),
        ));
    }
    text.push_str(
        "\np95, microseconds a frame\n\
         size | A map+write+unmap | A write only | B write+record+submit | B with wait | fence alone\n",
    );
    for row in rows {
        text.push_str(&format!(
            "{} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2}\n",
            size_label(row.bytes),
            row.a_map_write_unmap.p95_us(),
            row.a_write_only.p95_us(),
            row.b_total_no_wait.p95_us(),
            row.b_total_wait.p95_us(),
            row.fence_floor.p95_us(),
        ));
    }
    text.push_str(
        "\nsteps, medians, microseconds\n\
         size | timer floor | host write | A write only | B staging write | B record | B copy cmd | B submit | B wait | B fence alone\n",
    );
    for row in rows {
        text.push_str(&format!(
            "{} | {:.3} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2} | {:.2}\n",
            size_label(row.bytes),
            row.timer_floor.median_us(),
            row.host_write.median_us(),
            row.a_write_only.median_us(),
            row.b_staging_write.median_us(),
            row.b_record.median_us(),
            row.b_copy_command.median_us(),
            row.b_submit.median_us(),
            row.b_fence.median_us(),
            row.fence_floor.median_us(),
        ));
    }
    text
}

/// The adapter the device was made on and its memory sizes: a bandwidth number without the
/// card it came from is not a measurement anyone can use.
pub fn adapter_name() -> windows::core::Result<String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, IDXGIAdapter, IDXGIFactory4, DXGI_CREATE_FACTORY_FLAGS};
    let device = device()?;
    // SAFETY: a live device; the factory and the adapter are fresh objects released on drop.
    unsafe {
        let luid = device.GetAdapterLuid();
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(luid)?;
        let desc = adapter.GetDesc()?;
        let name = String::from_utf16_lossy(&desc.Description);
        Ok(format!(
            "{} ({} MiB dedicated video memory, {} MiB shared system memory)",
            name.trim_end_matches('\0'),
            desc.DedicatedVideoMemory >> 20,
            desc.SharedSystemMemory >> 20,
        ))
    }
}

/// One device test at a time: each makes its own device and heaps, and in parallel they
/// take each other down (see docs/victory2/state.md). At the crate root because more than
/// one test module touches the device.
#[cfg(test)]
pub(crate) static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hold this for the length of a test that touches the device.
#[cfg(test)]
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::serial;

    #[test]
    fn a_srv_uav_root_signature_is_made() {
        let _serial = serial();
        let device = super::device().expect("a device");
        super::srv_uav_root_signature(&device).expect("a signature with two ranges");
    }

    #[test]
    fn a_table_root_signature_is_made() {
        let _serial = serial();
        let device = super::device().expect("a device");
        super::table_root_signature(&device).expect("a signature with a table");
    }

    #[test]
    fn a_compute_pipeline_is_made() {
        // (A pipeline is validated against its root signature's bindings: a shader that
        // binds nothing is what an empty signature admits. The reading kernel below needs a
        // descriptor table, which is the next step.)
        const SOURCE: &str = "[numthreads(1, 1, 1)]\n\
            void cs(uint id : SV_DispatchThreadID) { }\n";
        let _serial = serial();
        let device = super::device().expect("a device");
        let root = super::empty_root_signature(&device).expect("a root signature");
        let shader = super::compile(SOURCE, "cs", "cs_5_1").expect("a shader");
        super::compute_pipeline(&device, &root, &shader).expect("a compute pipeline");
    }
    #[test]
    fn an_empty_root_signature_is_made() {
        let _serial = serial();
        let device = super::device().expect("a device");
        super::empty_root_signature(&device).expect("an empty root signature");
    }

    #[test]
    fn a_compute_shader_compiles() {
        // (Add every byte of the upload buffer into one word: the smallest shader that
        // reads memory the CPU wrote, which is the shape decision A needs.)
        const SOURCE: &str = r#"
RWByteAddressBuffer dst : register(u0);
ByteAddressBuffer in_buf : register(t0);
[numthreads(64, 1, 1)]
void cs(uint id : SV_DispatchThreadID) {
    uint sum = 0;
    for (uint i = 0; i < 4096; i++) {
        sum += in_buf.Load((id * 4096 + i) * 4);
    }
    dst.Store(id * 4, sum);
}
"#;
        let shader = super::compile(SOURCE, "cs", "cs_5_1").expect("a compute shader");
        assert!(super::shader_bytes(&shader) > 0, "compiled code has bytes");
    }

    #[test]
    fn the_card_reads_the_bytes_the_cpu_wrote() {
        // (256 words written on the CPU; 64 lanes each add four of them, and each lane's
        // own answer is compared. A kernel that read nothing, read the wrong lane, or let
        // two lanes write one slot cannot pass all 64.)
        let mut source = [0u32; super::SUM_LANES * 4];
        for (i, word) in source.iter_mut().enumerate() {
            *word = (i as u32 + 1) * 3;
        }
        let _serial = serial();
        let sums = super::computed_sums(&source).expect("the card's own sums");
        assert_eq!(sums.len(), super::SUM_LANES, "one sum a lane");
        for lane in 0..super::SUM_LANES {
            let want = source[lane]
                + source[lane + super::SUM_LANES]
                + source[lane + 2 * super::SUM_LANES]
                + source[lane + 3 * super::SUM_LANES];
            assert_eq!(sums[lane], want, "lane {lane} read its own four words");
        }
    }

    #[test]
    fn the_card_reads_video_memory_and_mapped_memory_at_measured_speeds() {
        // (The number `victory2-mem::home()`'s 1 MB line rests on: the same kernel and the
        // same bytes, once from video memory and once from a mapped upload buffer. Run with
        // `--nocapture` to see the table; `docs/victory2/bandwidth.md` carries the numbers.)
        let sizes = [1 << 20, 4 << 20, 64 << 20, 256 << 20];
        let _serial = serial();
        if let Ok(name) = super::adapter_name() {
            println!("adapter: {name}");
        }
        let rows = super::read_bandwidth(&sizes, 5).expect("the card's read bandwidth");
        print!("{}", super::bandwidth_table(&rows));
        // (The other side of the trade: the copy a frame would pay if the bytes lived in
        // video memory. Both sides are then measured on this machine, in card time.)
        let copies = super::copy_to_video(&sizes, 5).expect("the copy's bandwidth");
        print!("{}", super::copy_table(&copies));
        for row in &copies {
            println!("{} MiB copies: {:?} GB/s", row.bytes >> 20, row.samples);
        }
        for row in &rows {
            println!(
                "{} MiB ({} reads a pass): video memory {:?} GB/s, mapped {:?} GB/s",
                row.bytes >> 20, row.passes, row.samples_vram, row.samples_upload
            );
        }
        assert_eq!(rows.len(), sizes.len(), "a row a size");
        assert_eq!(copies.len(), sizes.len(), "a copy row a size");
        for row in &copies {
            assert_eq!(row.samples.len(), 5, "five timed copies a size");
            assert!(row.gb_s > 0.0, "{} MiB: the card copied something", row.bytes >> 20);
        }
        for row in &rows {
            assert_eq!(row.samples_vram.len(), 5, "five timed passes from video memory");
            assert_eq!(row.samples_upload.len(), 5, "five timed passes from mapped memory");
            assert!(
                row.vram_gb_s > 0.0 && row.upload_gb_s > 0.0,
                "{} MiB: the card read something from both heaps",
                row.bytes >> 20
            );
        }
    }

    #[test]
    fn the_cpu_write_of_a_frame_is_measured_without_a_device() {
        // (Half of the trade needs no card at all: one frame writing its bytes into ordinary
        // memory, which is the floor both routes stand on. Run with `--nocapture` for the
        // numbers; `docs/victory2/bandwidth.md` carries them.)
        let sizes = [64 << 10, 1 << 20, 4 << 20];
        let reps = 40;
        let rows = super::host_write_costs(&sizes, reps);
        for row in &rows {
            let (low, high) = row.write.range_us();
            println!(
                "{} bytes: write median {:.2} us, p95 {:.2} us, range {:.2}-{:.2} us",
                row.bytes,
                row.write.median_us(),
                row.write.p95_us(),
                low,
                high,
            );
            assert_eq!(row.write.samples_us.len(), reps, "a sample a rep");
            assert!(row.write.median_us() > 0.0, "the write took time");
        }
        assert_eq!(rows.len(), sizes.len(), "a row a size");
    }

    #[test]
    fn a_frame_of_a_mapping_and_a_frame_of_a_copy_cost_the_cpu_these_microseconds() {
        // (The CPU half of the trade `bandwidth.md` measured in card time: the same 64 KiB,
        // 1 MiB and 4 MiB, once as a write into a mapping and once as a write into an upload
        // buffer plus the copy the card has to be given. The fence columns are card time
        // exposed on the CPU and are named apart from the bookkeeping.)
        let sizes = [64 << 10, 1 << 20, 4 << 20];
        let reps = 40;
        let _serial = serial();
        if let Ok(name) = super::adapter_name() {
            println!("adapter: {name}");
        }
        let rows = super::frame_costs(&sizes, reps).expect("the CPU cost of both routes");
        print!("{}", super::frame_cost_table(&rows));
        for row in &rows {
            for (name, step) in row.steps() {
                let (low, high) = step.range_us();
                println!(
                    "{} bytes: {name}: median {:.3} us, p95 {:.3} us, range {low:.3}-{high:.3} us",
                    row.bytes,
                    step.median_us(),
                    step.p95_us(),
                );
                assert_eq!(step.samples_us.len(), reps, "{name} at {}: a sample a rep", row.bytes);
                assert!(
                    step.samples_us.iter().all(|us| us.is_finite() && *us >= 0.0),
                    "{name} at {}: real samples",
                    row.bytes
                );
            }
            // (A total cannot be smaller than the write it contains: a total below half of
            // its own write step would mean the timer measured nothing.)
            assert!(
                row.b_total_no_wait.median_us() > row.b_staging_write.median_us() * 0.5,
                "the copy route's total contains its write at {}",
                row.bytes
            );
            assert!(
                row.b_total_wait.median_us() > row.b_staging_write.median_us() * 0.5,
                "the waiting copy route's total contains its write at {}",
                row.bytes
            );
            assert!(
                row.a_map_write_unmap.median_us() > row.a_write_only.median_us() * 0.5,
                "Map/Unmap wraps the same write at {}",
                row.bytes
            );
        }
        assert_eq!(rows.len(), sizes.len(), "a row a size");
    }

    #[test]
    fn the_bytes_of_the_title_go_to_the_card_and_come_back() {
        let written = [7u8, 11, 13, 17, 19, 23, 29, 31];
        let _serial = serial();
        let back = super::round_trip(&written).expect("a round trip");
        assert_eq!(back, written, "the card must see the title's own bytes");
    }

    #[test]
    fn a_device_can_be_made_and_answers() {
        let _serial = serial();
        let device = match super::device() {
            Ok(device) => device,
            Err(error) => panic!("no device: {error}"),
        };
        assert!(super::nodes(&device) >= 1, "a device has at least one node");
    }
}