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
use windows::Win32::Graphics::Dxgi::Common::{DXGI_SAMPLE_DESC, DXGI_FORMAT_UNKNOWN};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

/// A buffer of the given size, in a heap both sides can reach.
fn buffer(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    initial: D3D12_RESOURCE_STATES,
    bytes: u64,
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
                Flags: D3D12_RESOURCE_FLAG_NONE,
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
        D3D12SerializeRootSignature, D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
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

#[cfg(test)]
mod tests {
    /// One device test at a time: each makes its own device and heaps, and in parallel
    /// they take each other down (see docs/victory2/state.md).
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Hold this for the length of a test that touches the device.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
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
    fn the_bytes_of_the_title_go_to_the_card_and_come_back() {
        let written = [7u8, 11, 13, 17, 19, 23, 29, 31];
        let back = super::round_trip(&written).expect("a round trip");
        assert_eq!(back, written, "the card must see the title's own bytes");
    }

    #[test]
    fn a_device_can_be_made_and_answers() {
        let device = match super::device() {
            Ok(device) => device,
            Err(error) => panic!("no device: {error}"),
        };
        assert!(super::nodes(&device) >= 1, "a device has at least one node");
    }
}