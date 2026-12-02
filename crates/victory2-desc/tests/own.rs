//! v0 of B v1, on a card: **this layer places the title's descriptor heap itself**, watches it
//! with the kernel's page watch, and fills one shader-visible mirror from it —
//! `docs/victory2/b-v1-design.md` §6.
//!
//! One device test, `the_title_writes_one_slot_and_the_card_reads_it`, and it is the smallest
//! closed loop the design allows:
//!
//! | frame | the title does | the ask names | the plan | the calls |
//! |---|---|---|---|---|
//! | 0 | nothing (this layer builds slot 7's record) | all 32 pages | `FirstFill` | **one** `CopyDescriptorsSimple(4096)` |
//! | 1 | one plain 32-byte store into slot 7 | **page 0 only** | `Entries` | **one** `CopyDescriptors`, one run `{first: 0, count: 128}` |
//! | 2 | nothing | no page | `NothingChanged` | **none** |
//!
//! and after each frame the card is asked which buffer it read through that descriptor: A after
//! the fill, B after the store, B again after the quiet frame.
//!
//! ## What is asserted, and what is only printed
//!
//! The **counts** — one copy, one run, 128 entries, from one page; then zero copies — are
//! asserted, because they are structure, and a structure that changed is a bug rather than a busy
//! machine. The five timers (`ask_us`, `plan_us`, `copy_us`, `record_us`, `execute_us`) are
//! printed and never asserted: a threshold on a machine with a game beside it is a red test that
//! means nothing.
//!
//! ## The honest boundary (§6.3)
//!
//! **A descriptor heap cannot be read back.** `GetCPUDescriptorHandleForHeapStart` is a handle for
//! `CopyDescriptors`, not an address, so "the mirror holds the right bytes" is not a claim this
//! test can make about the mirror. Two things it does instead:
//!
//! 1. **the effect** — the card reads the resource the descriptor at slot 7 names, which is what
//!    frames 0–2 compare. That is why there are two buffers and a reading kernel rather than a
//!    byte compare.
//! 2. **a sample on the one array that is readable** — this layer's *own* reservation is plain
//!    memory, so the pages the ask named are diffed against a shadow ([`Shadow`]). On frame 1
//!    that diff must name exactly slot 7: the complement of what the card proves, because the card
//!    proves the descriptor was right while the diff proves the watch named the page that really
//!    changed and nothing else in it.
//!
//! ## The falsified run
//!
//! `VICTORY2_DESC_DROP=1` leaves frame 1's one run out of the copy on purpose. The mirror then
//! still holds A's descriptor, the card reads **A** where this test requires B, and the test
//! fails naming page 0 and slot 7:
//!
//! ```text
//! cargo test -p victory2-desc --features device --test own            # passes
//! VICTORY2_DESC_DROP=1 cargo test -p victory2-desc --features device --test own   # must fail
//! ```
//!
//! A check that has never failed is decoration (`s1-design.md` §5.3 makes the same argument about
//! its own verify pass).
//!
//! ## What v0 does not show (§6.3)
//!
//! No flight arithmetic (one heap, no frames in flight), no 75 % rule beyond the first fill, no
//! guard as the source, no second heap, no sampler heap, no read set, no lane. And **nothing here
//! is wired into the product**: `VICTORY2_DESC_OWN` is off by default and no code reads it — this
//! is a device test of a shape, not a path the title is on.

#![cfg(feature = "device")]

use std::time::Instant;

use victory2_desc::heap::Segment;
use victory2_desc::own::{
    Frame, HEAP_BYTES, HEAP_PAGES, HEAP_SLOTS, PAGE_BYTES, PageCall, Reservation, SAMPLER_BYTES,
    SAMPLER_SLOTS_PER_PAGE, SLOT_BYTES, SLOTS_PER_PAGE, Shadow, Us, drop_run, own_on,
    plan_from_pages, reason_name,
};

use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Error, Interface, Result};

/// One device test at a time: two of them in one crate run in parallel and take each other down
/// (see `docs/victory2/state.md`). Cargo runs one test *binary* at a time, so this holds for the
/// whole crate as long as each binary holds its own.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The slot the title writes, and the only slot the whole loop is about.
const SLOT: u32 = 7;

/// Words the reading kernel moves, and the size of both buffers: 64 lanes × one word.
const LANES: usize = 64;
const BUFFER_BYTES: u64 = (LANES * std::mem::size_of::<u32>()) as u64;

/// The word a buffer holds at index `i`. A and B differ in every word, so "which buffer did the
/// card read" is a question with an unambiguous answer.
const fn word(tag: u32, i: usize) -> u32 {
    tag.wrapping_add(i as u32)
}

/// A's tag and B's tag.
const TAG_A: u32 = 0xA000_0000;
const TAG_B: u32 = 0xB000_0000;

/// A device on the first adapter at feature level 12.0.
fn device() -> Result<ID3D12Device> {
    let mut made: Option<ID3D12Device> = None;
    // SAFETY: plain object creation with no adapter preference; the out parameter is a live local
    // and a failure is reported rather than assumed away.
    let created = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut made) };
    created?;
    made.ok_or_else(Error::empty)
}

/// A buffer of `bytes` in a heap of `kind`, in `state`, with no resource flags.
fn buffer(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
    bytes: u64,
) -> Result<ID3D12Resource> {
    buffer_with(device, kind, state, bytes, D3D12_RESOURCE_FLAG_NONE)
}

/// The same, with the resource flags named: a buffer a shader *writes* needs
/// `D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS`, and a raw SRV does not.
fn buffer_with(
    device: &ID3D12Device,
    kind: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    let properties = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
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
    };
    // SAFETY: plain resource creation; the description is a live local and the out parameter is
    // ours.
    let created = unsafe {
        device.CreateCommittedResource(&properties, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)
    };
    created?;
    made.ok_or_else(Error::empty)
}

/// A buffer in an upload heap holding the words of `tag`, and the same words beside it: what the
/// card should read if the descriptor it took names this buffer.
fn named_buffer(device: &ID3D12Device, tag: u32) -> Result<(ID3D12Resource, Vec<u32>)> {
    let words: Vec<u32> = (0..LANES).map(|i| word(tag, i)).collect();
    let buffer =
        buffer(device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, BUFFER_BYTES)?;
    // SAFETY: a live upload resource, written once on the CPU while nothing reads it.
    unsafe {
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut at))?;
        std::ptr::copy_nonoverlapping(words.as_ptr(), at as *mut u32, LANES);
        buffer.Unmap(0, None);
    }
    Ok((buffer, words))
}

/// A raw buffer SRV over `words` words — the description the title would use for a buffer view.
fn raw_srv(words: u32) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        // (Required; the view is refused without it.)
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: words,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    }
}

/// A shader-visible heap of `kind` with `slots` entries, made by the runtime — the heap the card
/// reads.
///
/// v0 makes this one with `CreateDescriptorHeap` rather than placing it, because the card has to
/// read it and a shader-visible heap is the runtime's to place. What this layer places is the
/// *source* heap (§1.2), which is the one that has to be watchable.
fn heap_of(device: &ID3D12Device, kind: D3D12_DESCRIPTOR_HEAP_TYPE, slots: u32) -> Result<ID3D12DescriptorHeap> {
    // SAFETY: plain heap creation; the returned heap owns its descriptor memory.
    unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: slots,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    }
}

/// The same for the heap of views v0's loop reads.
fn mirror_heap(device: &ID3D12Device, slots: u32) -> Result<ID3D12DescriptorHeap> {
    heap_of(device, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, slots)
}

/// The reading kernel: 64 lanes copy one word each from the buffer the table names into the buffer
/// the root UAV names. What comes back therefore answers "which buffer did the descriptor at that
/// slot name".
const KERNEL: &str = r#"
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[numthreads(64, 1, 1)]
void cs(uint id : SV_DispatchThreadID) {
    dst.Store(id * 4, src.Load(id * 4));
}
"#;

/// Compile `source`, entry point `entry`, profile `target`.
fn compile(source: &str, entry: &str, target: &str) -> Result<ID3DBlob> {
    let entry = std::ffi::CString::new(entry).expect("an entry point has no zero byte");
    let target = std::ffi::CString::new(target).expect("a profile has no zero byte");
    let name = windows::core::s!("victory2-desc-own");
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
            Some(text) => Error::new(error.code(), format!("{error}: {text}")),
            None => error,
        });
    }
    code.ok_or_else(Error::empty)
}

/// A root signature with two parameters: one descriptor table of **one raw SRV range** at `t0`,
/// and one root UAV at `u0`.
///
/// The table is the only thing the mirror is read through, and its base is the mirror's GPU handle
/// for a slot — so moving the table's base moves which descriptor the shader reads, with no
/// descriptor written anywhere.
fn srv_table_and_root_uav(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let range = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let parameters = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    root_signature(device, &parameters)
}

/// `parameters`, serialised and made into a root signature.
fn root_signature(
    device: &ID3D12Device,
    parameters: &[D3D12_ROOT_PARAMETER],
) -> Result<ID3D12RootSignature> {
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut why: Option<ID3DBlob> = None;
    // SAFETY: the description is a live local naming live locals, and the out parameters are ours.
    let serialised = unsafe {
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut why))
    };
    if let Err(error) = serialised {
        let said = why.map(|blob| {
            // SAFETY: a live blob; the text is valid for its lifetime.
            unsafe {
                let at = blob.GetBufferPointer() as *const u8;
                let len = blob.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(at, len)).into_owned()
            }
        });
        return Err(match said {
            Some(text) => Error::new(error.code(), format!("{error}: {text}")),
            None => error,
        });
    }
    let blob = blob.ok_or_else(Error::empty)?;
    // SAFETY: a live blob of a serialised root signature, read once.
    let bytes =
        unsafe { std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) };
    // SAFETY: the bytes came from the serialiser and outlive the call.
    unsafe { device.CreateRootSignature(0, bytes) }
}

/// The compute pipeline: the signature above and the compiled kernel.
fn pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    shader: &ID3DBlob,
) -> Result<ID3D12PipelineState> {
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

/// One `D3D12_RESOURCE_BARRIER` between two states of one subresource.
///
/// # Safety
///
/// `list` is recording, `resource` is live, and the pair of states is the resource's real before
/// and after.
unsafe fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    };
    // SAFETY: the caller's contract.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// The closed loop: the heap this layer places, the mirror it fills, and the kernel that says what
/// the card read at one slot.
struct Loop {
    device: ID3D12Device,
    /// The title's heap, as this layer places it: private, committed, write-watched.
    heap: Reservation,
    /// A single-slot reservation that exists only to have records made into it, so that a record
    /// can be copied into the heap with a plain store without dirtying a second page of it.
    scratch: Reservation,
    /// The heap the card reads: `HEAP_SLOTS` entries, shader-visible.
    mirror: ID3D12DescriptorHeap,
    /// The increment between the mirror's slots, from the device at run time.
    mirror_step: u32,
    /// What the kernel writes, and what it is read back through.
    out: ID3D12Resource,
    back: ID3D12Resource,
    out_va: u64,
    /// Whether `out` is in `COPY_SOURCE` now (the barrier's bookkeeping).
    out_copied: bool,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    root: ID3D12RootSignature,
    state: ID3D12PipelineState,
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
    /// What this layer has already seen of its own reservation.
    shadow: Shadow,
    /// Whether the mirror has been filled at least once.
    filled: bool,
    /// The slot the table is based at, and so the slot the shader reads.
    slot: u32,
}

impl Loop {
    fn make(device: &ID3D12Device, slot: u32) -> Result<Self> {
        // The title's heap, placed by this layer: 128 KiB, committed, with the write watch on.
        let mut heap = Reservation::new(HEAP_SLOTS)?;
        heap.null_fill();
        let scratch = Reservation::new(1)?;
        let mirror = mirror_heap(device, HEAP_SLOTS)?;
        let out = buffer_with(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            BUFFER_BYTES,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        )?;
        let back =
            buffer(device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, BUFFER_BYTES)?;
        // SAFETY: a live resource; the address is what a root UAV wants.
        let out_va = unsafe { out.GetGPUVirtualAddress() };
        let root = srv_table_and_root_uav(device)?;
        let shader = compile(KERNEL, "cs", "cs_5_1")?;
        let state = pipeline(device, &root, &shader)?;
        // SAFETY: plain object creation. A list from `CreateCommandList` is already recording, so
        // it is closed here and every later use starts with `Reset`.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            assert!(step > 0, "the driver has an increment for this heap type");
            Ok(Self {
                device: device.clone(),
                heap,
                scratch,
                mirror,
                mirror_step: step,
                out,
                back,
                out_va,
                out_copied: false,
                queue,
                allocator,
                list,
                root,
                state,
                fence,
                event,
                value: 0,
                shadow: Shadow::new(HEAP_BYTES),
                filled: false,
                slot,
            })
        }
    }

    /// The CPU descriptor handle of `slot` in the mirror.
    fn mirror_cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live shader-visible heap holding `HEAP_SLOTS` entries.
        let start = unsafe { self.mirror.GetCPUDescriptorHandleForHeapStart().ptr };
        assert!(start != 0, "a heap with an address");
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + slot as usize * self.mirror_step as usize }
    }

    /// The GPU handle the table is based at: `slot`'s.
    fn mirror_gpu(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: as above.
        let start = unsafe { self.mirror.GetGPUDescriptorHandleForHeapStart().ptr };
        assert!(start != 0, "a heap with an address");
        D3D12_GPU_DESCRIPTOR_HANDLE { ptr: start + u64::from(slot) * u64::from(self.mirror_step) }
    }

    /// The runs of `segments` that `dropped` leaves in the call, 1-based, or `None` when the
    /// switch took all of them.
    fn kept(segments: &[Segment], dropped: u32) -> Vec<Segment> {
        if dropped == 0 {
            return segments.to_vec();
        }
        segments
            .iter()
            .enumerate()
            .filter(|(index, _)| *index + 1 != dropped as usize)
            .map(|(_, segment)| *segment)
            .collect()
    }

    /// One frame of the loop, in §2.2's order: **ask, plan, copy, record, execute** — the five
    /// timers printed and never asserted.
    ///
    /// The counts in [`Frame`] are the acceptance: how many copies were made, from how many runs
    /// of how many entries, out of how many pages.
    fn frame(&mut self) -> Result<(Frame, Us, Vec<u32>)> {
        // 1. The ask: one `GetWriteWatch` over the reservation, which also clears it.
        let started = Instant::now();
        let (pages, granularity) = self.heap.take()?;
        let ask = started.elapsed().as_secs_f64() * 1e6;
        assert_eq!(granularity as usize, PAGE_BYTES, "the kernel's unit is one page");

        // 2. The plan: pages to runs, and the call for them.
        let started = Instant::now();
        let planned = plan_from_pages(HEAP_SLOTS, &pages, self.filled);
        let plan = started.elapsed().as_secs_f64() * 1e6;

        // 3. The copy. `VICTORY2_DESC_DROP=n` leaves the n-th run of the page-driven copy out.
        let dropped = drop_run();
        let started = Instant::now();
        let mut copies = 0u32;
        match &planned.call {
            PageCall::None => {}
            PageCall::Whole => {
                // SAFETY: both handles are live descriptor arrays covering `HEAP_SLOTS` entries:
                // the destination is the mirror, the source is this layer's own reservation,
                // which is the address the title was handed.
                unsafe {
                    self.device.CopyDescriptorsSimple(
                        HEAP_SLOTS,
                        self.mirror_cpu(0),
                        self.heap.cpu(0),
                        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    );
                }
                copies += 1;
            }
            PageCall::Runs(segments) => {
                let kept = Self::kept(segments, dropped);
                if !kept.is_empty() {
                    // (Two arrays, not one: the destination is the mirror's handle for a run's
                    // first entry and the source is this layer's address for the same entry. The
                    // *numbers* are the same because the mapping is the identity; the addresses
                    // are not.)
                    let dest: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> =
                        kept.iter().map(|segment| self.mirror_cpu(segment.first)).collect();
                    let src: Vec<D3D12_CPU_DESCRIPTOR_HANDLE> =
                        kept.iter().map(|segment| self.heap.cpu(segment.first)).collect();
                    let sizes: Vec<u32> = kept.iter().map(|segment| segment.count).collect();
                    // SAFETY: the runs are ascending, disjoint and inside both heaps; each handle
                    // points at its run's first entry and each length is that run's entry count.
                    unsafe {
                        self.device.CopyDescriptors(
                            sizes.len() as u32,
                            dest.as_ptr(),
                            Some(sizes.as_ptr()),
                            sizes.len() as u32,
                            src.as_ptr(),
                            Some(sizes.as_ptr()),
                            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        );
                    }
                    copies += 1;
                }
            }
        }
        let copy = started.elapsed().as_secs_f64() * 1e6;

        // 4. The record: the CPU-side sample of the pages the ask named, and the counts.
        let started = Instant::now();
        let mut sample = Vec::new();
        for &page in &pages {
            let live = self.heap.page(page);
            sample.extend(self.shadow.diff(page, live));
        }
        let record = started.elapsed().as_secs_f64() * 1e6;

        // 5. The frame on the card, and what it read through this slot's descriptor.
        let started = Instant::now();
        let read = self.execute()?;
        let execute = started.elapsed().as_secs_f64() * 1e6;

        if copies > 0 {
            self.filled = true;
        }
        let frame = Frame {
            asks: 1,
            pages: pages.len() as u32,
            // (What the *plan* asked for, not what was done: a frame whose run the drop switch
            // took still planned one run of 128 entries, and reporting 0 here would hide the
            // reason the frame did nothing.)
            runs: planned.runs(),
            copies,
            entries: planned.entries(),
            reason: reason_name(planned.reason),
            sample,
        };
        let us = Us { ask, plan, copy, record, execute };
        println!(
            "    frame: pages={} reason={} runs={} copies={} entries={} sample={:?} | \
             ask_us={:.3} plan_us={:.3} copy_us={:.3} record_us={:.3} execute_us={:.3}",
            frame.pages,
            frame.reason,
            frame.runs,
            frame.copies,
            frame.entries,
            frame.sample,
            us.ask,
            us.plan,
            us.copy,
            us.record,
            us.execute,
        );
        Ok((frame, us, read))
    }

    /// Execute one dispatch over the mirror's `slot` and read back what the kernel copied.
    fn execute(&mut self) -> Result<Vec<u32>> {
        // SAFETY: the card is idle (each frame waits for its own fence before the next reset), so
        // resetting the allocator and the list is legal, and every handle named here outlives the
        // submission.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            self.list.SetDescriptorHeaps(&[Some(self.mirror.clone())]);
            self.list.SetComputeRootSignature(&self.root);
            self.list.SetComputeRootDescriptorTable(0, self.mirror_gpu(self.slot));
            self.list.SetComputeRootUnorderedAccessView(1, self.out_va);
            self.list.SetPipelineState(&self.state);
            if self.out_copied {
                transition(
                    &self.list,
                    &self.out,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
            }
            self.list.Dispatch(1, 1, 1);
            transition(
                &self.list,
                &self.out,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            self.out_copied = true;
            self.list.CopyBufferRegion(&self.back, 0, &self.out, 0, BUFFER_BYTES);
            self.list.Close()?;
            let generic: ID3D12CommandList = self.list.cast()?;
            self.queue.ExecuteCommandLists(&[Some(generic)]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            self.fence.SetEventOnCompletion(self.value, self.event)?;
            if WaitForSingleObject(self.event, INFINITE) != WAIT_EVENT(0) {
                return Err(Error::from(windows::Win32::Foundation::E_FAIL));
            }
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            self.back.Map(0, None, Some(&mut at))?;
            let mut words = vec![0u32; LANES];
            std::ptr::copy_nonoverlapping(at as *const u32, words.as_mut_ptr(), LANES);
            self.back.Unmap(0, None);
            Ok(words)
        }
    }

    /// Make a raw buffer SRV of `words` words of `resource` at `slot` of **this layer's own**
    /// reservation — what a title does to the handle it was given, and the one capability v1
    /// cannot do without (§1.2).
    fn make_srv(&self, resource: &ID3D12Resource, slot: u32) -> Result<()> {
        let srv = raw_srv(LANES as u32);
        // SAFETY: a live resource covering the range, and a live reservation with `slot` inside it.
        unsafe {
            self.device.CreateShaderResourceView(resource, Some(&srv as *const _), self.heap.cpu(slot));
        }
        Ok(())
    }

    /// The 32-byte record a descriptor for `resource` is made of, taken from a single-slot
    /// reservation so that making it does not dirty a page of the heap.
    fn record_of(&self, resource: &ID3D12Resource) -> Result<Vec<u8>> {
        let srv = raw_srv(LANES as u32);
        // SAFETY: a live resource, and a live one-slot reservation whose only slot is 0.
        unsafe {
            self.device.CreateShaderResourceView(resource, Some(&srv as *const _), self.scratch.cpu(0));
        }
        Ok(self.scratch.record(0).to_vec())
    }
}

impl Drop for Loop {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own and is closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// **The closed loop**: the title writes one slot, and the card reads what is there.
#[test]
fn the_title_writes_one_slot_and_the_card_reads_it() -> Result<()> {
    let _one = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let device = match device() {
        Ok(device) => device,
        // (A machine with no D3D12 adapter is not a failure of this test: the device suites in
        // this workspace all answer this way.)
        Err(error) => {
            println!("no device: {error}");
            return Ok(());
        }
    };
    assert!(!own_on(), "VICTORY2_DESC_OWN is off unless it says so");
    println!("v0 of B v1: the layer places the title's heap, and the card reads the mirror");
    let mut case = Loop::make(&device, SLOT)?;

    // The two buffers the descriptor at slot 7 can name. A's record goes into the heap first, and
    // it stays the only record there until frame 1.
    let (a, a_words) = named_buffer(&device, TAG_A)?;
    let (b, b_words) = named_buffer(&device, TAG_B)?;
    assert_ne!(a_words, b_words, "the two buffers are told apart by every word");
    case.make_srv(&a, SLOT)?;
    // §1.2 asked of the driver: a CPU descriptor handle that is an address in memory this layer
    // placed. A driver that refused the handle would leave the entry as it was — and every later
    // assertion would then fail on the card instead of naming the reason, so it is named now.
    assert!(
        case.heap.record(SLOT).iter().any(|byte| *byte != 0),
        "the driver wrote nothing at slot {SLOT}: a CPU descriptor handle into memory this layer \
         placed was not accepted, which is the one capability v1 cannot do without"
    );
    let a_record = case.heap.record(SLOT).to_vec();
    println!(
        "    slot {SLOT} of the heap this layer placed holds A's record ({} of {} bytes nonzero)",
        a_record.iter().filter(|byte| **byte != 0).count(),
        SLOT_BYTES
    );

    // Frame 0: the mirror has never been filled, so the plan is the whole table in one call.
    let (fill, _us, read) = case.frame()?;
    assert_eq!(fill.copies, 1, "one copy on the fill, and it is frame 0's");
    assert_eq!(fill.runs, 1);
    assert_eq!(fill.entries, u64::from(HEAP_SLOTS), "the whole table: 4,096 entries");
    assert_eq!(fill.reason, "first-fill");
    assert_eq!(read, a_words, "the card read A through slot {SLOT}'s descriptor");
    println!("    frame 0: one whole-table copy; the card read A's bytes");

    // Frame 1: the title writes one record into one slot, with a plain store — the store the page
    // watch exists to see.
    let b_record = case.record_of(&b)?;
    assert_ne!(a_record, b_record, "B's record is not A's");
    case.heap.store(SLOT, &b_record);
    let (one, _us, read) = case.frame()?;
    // (The card is asked first, because that is the claim: the descriptor at slot 7 names B. With
    // `VICTORY2_DESC_DROP=1` this is the assertion that fails, and it fails saying so: the mirror
    // still holds A's record, so the card reads A's words where the frame requires B's.)
    assert_eq!(
        read, b_words,
        "after the store in slot {SLOT} of page 0, the card must read B through that slot's \
         descriptor; it read A's words instead, so the copy of page 0's 128 entries did not reach \
         the mirror"
    );
    assert_eq!(one.pages, 1, "the store touched exactly one page (page 0)");
    assert_eq!(one.reason, "entries");
    assert_eq!(one.runs, 1, "one page is one run");
    assert_eq!(one.copies, 1, "exactly one CopyDescriptors");
    assert_eq!(one.entries, 128, "page 0's slots and nothing else");
    assert_eq!(one.sample, vec![SLOT], "the CPU-side sample names exactly the slot stored");
    println!("    frame 1: one slot, one page, one run of 128 entries, one copy; the card read B");

    // Frame 2: nothing is stored, so nothing is copied, and the card still reads B.
    let (quiet, _us, read) = case.frame()?;
    assert_eq!(quiet.pages, 0, "no store, no page");
    assert_eq!(quiet.reason, "nothing-changed");
    assert_eq!(quiet.runs, 0);
    assert_eq!(quiet.copies, 0, "zero copies on a frame that wrote nothing");
    assert_eq!(quiet.entries, 0);
    assert!(quiet.sample.is_empty(), "nothing was stored, so nothing differs from the shadow");
    assert_eq!(read, b_words, "the card still reads B, because the mirror still holds B");
    println!("    frame 2: no store, no page, no call; the card still reads B");
    Ok(())
}

/// The two arms of the loop are told apart by every word, and the page arithmetic is the one §4.1
/// states. Device-free, and it runs beside the device test in this binary.
#[test]
fn the_two_buffers_and_the_two_records_are_told_apart() {
    let a: Vec<u32> = (0..LANES).map(|i| word(TAG_A, i)).collect();
    let b: Vec<u32> = (0..LANES).map(|i| word(TAG_B, i)).collect();
    assert_ne!(a, b);
    assert_eq!(BUFFER_BYTES, 256);
    assert_eq!(HEAP_PAGES, 32);
    assert_eq!(SLOT_BYTES, 32);
    let mut shadow = Shadow::new(HEAP_BYTES);
    let mut page = vec![0u8; PAGE_BYTES];
    page[SLOT as usize * SLOT_BYTES..(SLOT as usize + 1) * SLOT_BYTES].fill(1);
    assert_eq!(shadow.diff(0, &page), vec![SLOT], "the sample names exactly the slot stored");
}

/// **The title's own size**: 1,245,184 slots of 32 bytes, 38.0 MiB, 9,728 pages. The design's
/// numbers for the real heap (§1.1, §2.2) were derived, and the ask over a heap that size was never
/// made with the watch on — this asks it, and the timer is printed and not asserted.
///
/// What it settles without a game: the kernel answers for a reservation of the title's size, at a
/// page's granularity, and names exactly the pages stored into. What it cannot settle: whether the
/// title accepts memory this layer places — that is the product's question, and the real machine
/// answered it (`docs/victory2/state.md`, step 1: it does not; it pins the address).
#[test]
fn the_kernel_answers_for_a_heap_of_the_title_s_size() -> Result<()> {
    const TITLE_SLOTS: u32 = 1_245_184;
    const TITLE_BYTES: usize = TITLE_SLOTS as usize * SLOT_BYTES;
    let mut heap = Reservation::new(TITLE_SLOTS)?;
    assert_eq!(heap.bytes(), TITLE_BYTES);
    assert_eq!(TITLE_BYTES, 39_845_888, "38.0 MiB, the title's view heap");
    // The fill is 9,728 pages of this layer's own stores: the watch has to name every one.
    heap.null_fill();
    let started = Instant::now();
    let (pages, granularity) = heap.take()?;
    let fill_us = started.elapsed().as_secs_f64() * 1e6;
    assert_eq!(granularity as usize, PAGE_BYTES);
    assert_eq!(pages.len(), TITLE_BYTES / PAGE_BYTES, "every page of 38.0 MiB");
    // One slot at the far end, and the next ask names exactly its page and nothing else.
    let last = TITLE_SLOTS - 1;
    heap.store(last, &[0x5a; SLOT_BYTES]);
    let started = Instant::now();
    let (pages, _) = heap.take()?;
    let one_us = started.elapsed().as_secs_f64() * 1e6;
    assert_eq!(pages, vec![last / SLOTS_PER_PAGE], "one store, one page, of the 9,728");
    println!(
        "    the title's size: {TITLE_BYTES} bytes, {} pages, one ask over all of it; the fill's ask \
         named every page in {fill_us:.1} us, and the one store's ask named page {} in {one_us:.1} us",
        TITLE_BYTES / PAGE_BYTES,
        last / SLOTS_PER_PAGE
    );
    Ok(())
}

// =============================================================================================
// The second arm: the two kinds of descriptor a buffer's raw SRV is not — **a texture view and a
// sampler** — placed in memory this layer owns, copied into the mirror, and read by the card.
//
// Why an arm of its own: v0 proved one 32-byte record of a raw buffer SRV. The heap the title
// fills holds views of textures and samplers too, and a sampler is a **16-byte** entry in a heap
// of its own type — a different stride, a different `CopyDescriptors` heap type, and a different
// descriptor entirely. §6.3's "no sampler heap" is what this arm closes.
//
// What it asserts, and what it only prints: the four values the kernel reads through two texture
// views and two samplers are asserted (they are structure: a wrong one means a descriptor did not
// arrive), and nothing about time is asserted anywhere in this arm.
// =============================================================================================

/// The sampler heap this arm places: **two pages** of them — 512 entries of 16 bytes — so that a
/// slot in the second page can be named and the page arithmetic checked.
const SAMPLER_SLOTS: u32 = 2 * SAMPLER_SLOTS_PER_PAGE;

/// The four texels of the first texture, row 0 first: a linear sample of them at the centre of the
/// texture is `LINEAR_OF_A`, which is **none of the four** — so that value alone says the filter
/// the card used was the sampler this layer placed and copied, not a default one.
const TEXTURE_A: [f32; 4] = [10.0, 20.0, 30.0, 40.0];
const LINEAR_OF_A: f32 = 25.0;

/// The second texture is one value everywhere, so every filter of it is that value.
const TEXTURE_B: f32 = 500.0;

/// The slots the arm uses, and the reason each is where it is: the views heap's 3 and 4 are page 0
/// (128 entries a page); the sampler heap's 5 is page 0 and its 300 is page 1 (256 entries a page);
/// and the sampler mirror's 0 and 1 are where the two samplers are made.
const VIEW_A_SLOT: u32 = 3;
const VIEW_B_SLOT: u32 = 4;
const SAMPLER_SLOT: u32 = 5;
const SAMPLER_LATER_SLOT: u32 = 300;
const LINEAR_SLOT: u32 = 0;
const POINT_SLOT: u32 = 1;

/// The kernel of this arm: two textures through two samplers, and the four values they give.
const SAMPLING_KERNEL: &str = r#"
Texture2D<float> a : register(t0);
Texture2D<float> b : register(t1);
SamplerState s_linear : register(s0);
SamplerState s_point : register(s1);
RWByteAddressBuffer dst : register(u0);
[numthreads(1, 1, 1)]
void cs(uint3 id : SV_DispatchThreadID) {
    float2 uv = float2(0.5, 0.5);
    dst.Store4(0, asuint(float4(
        a.SampleLevel(s_linear, uv, 0),
        b.SampleLevel(s_linear, uv, 0),
        a.SampleLevel(s_point, uv, 0),
        b.SampleLevel(s_point, uv, 0))));
}
"#;

/// A root signature of three parameters: a table of **two SRV ranges** at `t0`, a table of **two
/// sampler ranges** at `s0`, and the root UAV the answer is read through.
///
/// The sampler table is what makes the sampler heap's copy a thing the card can be wrong about: a
/// sampler descriptor that did not arrive leaves the shader reading through whatever was there.
fn sampling_root(device: &ID3D12Device) -> Result<ID3D12RootSignature> {
    let views = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 2,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let samplers = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER,
        NumDescriptors: 2,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let table = |range: &D3D12_DESCRIPTOR_RANGE| D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: range },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let parameters = [
        table(&views),
        table(&samplers),
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    root_signature(device, &parameters)
}

/// A `Texture2D` SRV of one mip, `R32_FLOAT`: what a title makes at a view-heap slot for a texture
/// it reads through a table.
fn texture2d_srv() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_FLOAT,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        // (Required; the view is refused without it.)
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    }
}

/// One sampler of the two the arm needs: linear or point filtering, clamped, one mip level.
fn sampler(linear: bool) -> D3D12_SAMPLER_DESC {
    D3D12_SAMPLER_DESC {
        Filter: if linear { D3D12_FILTER_MIN_MAG_MIP_LINEAR } else { D3D12_FILTER_MIN_MAG_MIP_POINT },
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        // (Never: this sampler is not a shadow comparison one.)
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: [0.0; 4],
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
    }
}

/// One command queue, one list and one fence: the two submissions this arm makes — the textures'
/// fill and the read.
struct Card {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
}

impl Card {
    fn new(device: &ID3D12Device) -> Result<Self> {
        // SAFETY: plain object creation; a list from `CreateCommandList` is already recording, so
        // it is closed by the first `run`.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Self { device: device.clone(), queue, allocator, list, fence, event, value: 0 })
        }
    }

    /// Close, submit, wait for the card, and open the list again.
    fn run(&mut self) -> Result<()> {
        // SAFETY: the list is recording, nothing else holds the allocator, and the fence and the
        // event are live.
        unsafe {
            self.list.Close()?;
            let generic: ID3D12CommandList = self.list.cast()?;
            self.queue.ExecuteCommandLists(&[Some(generic)]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            self.fence.SetEventOnCompletion(self.value, self.event)?;
            if WaitForSingleObject(self.event, INFINITE) != WAIT_EVENT(0) {
                return Err(Error::from(E_FAIL));
            }
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
        }
        Ok(())
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own and is closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// A 2×2 `R32_FLOAT` texture holding `values` row by row (row 0 first), filled through an upload
/// buffer and left in the state a compute shader reads it.
///
/// Row pitch is 256 bytes, the alignment a texture's rows have.
fn square_texture(card: &mut Card, values: [f32; 4]) -> Result<ID3D12Resource> {
    const ROW_PITCH: u32 = 256;
    let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: 2,
        Height: 2,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain resource creation with a live description and our own out parameter.
    unsafe {
        card.device.CreateCommittedResource(
            &properties,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut made,
        )?
    };
    let texture = made.ok_or_else(Error::empty)?;
    let staging = buffer(
        &card.device,
        D3D12_HEAP_TYPE_UPLOAD,
        D3D12_RESOURCE_STATE_GENERIC_READ,
        u64::from(ROW_PITCH) * 2,
    )?;
    // SAFETY: a live upload resource written on the CPU while nothing reads it, two live resources
    // in the copy's two locations, and a recording list.
    unsafe {
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        staging.Map(0, None, Some(&mut at))?;
        let first = at as *mut f32;
        first.write(values[0]);
        first.add(1).write(values[1]);
        let second = (at as *mut u8).add(ROW_PITCH as usize) as *mut f32;
        second.write(values[2]);
        second.add(1).write(values[3]);
        staging.Unmap(0, None);
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R32_FLOAT,
                        Width: 2,
                        Height: 2,
                        Depth: 1,
                        RowPitch: ROW_PITCH,
                    },
                },
            },
        };
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(texture.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        card.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        transition(
            &card.list,
            &texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        );
    }
    // (The upload buffer lives until the copy has run; the wait inside `run` is what makes that
    // true, and the card is idle when it returns.)
    card.run()?;
    Ok(texture)
}

/// **The second arm**: a texture view and a sampler, written by the driver into memory this layer
/// placed, copied into the mirror, and read back by the card.
#[test]
fn a_texture_view_and_a_sampler_written_into_our_heap_are_read_by_the_card() -> Result<()> {
    let _one = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let device = match device() {
        Ok(device) => device,
        Err(error) => {
            println!("no device: {error}");
            return Ok(());
        }
    };
    println!("v0 of B v1, second arm: a texture view and a sampler, placed by this layer, and what the card reads");

    // The two heaps this layer places: views of 32 bytes an entry, and samplers of 16 — **two
    // pages** of sampler entries, so that a slot in the second page can be named.
    let mut views = Reservation::new(HEAP_SLOTS)?;
    views.null_fill();
    let mut samplers = Reservation::samplers(SAMPLER_SLOTS)?;
    samplers.null_fill();
    assert_eq!(views.step(), SLOT_BYTES, "a view is 32 bytes");
    assert_eq!(samplers.step(), SAMPLER_BYTES, "a console sampler is 16");
    // (The null fill is this layer's own writing: one ask forgets it, so the pages below are the
    // stores that matter and nothing else.)
    let (filled, _) = views.take()?;
    assert_eq!(filled.len() as u32, HEAP_PAGES, "the fill dirtied every page of the views heap");
    let _ = samplers.take()?;

    // The mirrors the card reads: made by the runtime, one of each heap type.
    let view_mirror = mirror_heap(&device, HEAP_SLOTS)?;
    let sampler_mirror = heap_of(&device, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER, SAMPLER_SLOTS)?;
    let mut card = Card::new(&device)?;
    let a = square_texture(&mut card, TEXTURE_A)?;
    let b = square_texture(&mut card, [TEXTURE_B; 4])?;

    // **The increments, measured and not assumed, and they are the finding of this arm.** A view is
    // 32 bytes on the host and 32 in this layer; a sampler is **16** in this layer's console heap
    // (`descriptor.rs`'s `increment`) and **32** on the host. So a sampler slot cannot be
    // byte-copied into the mirror at all — `CopyDescriptors` strides both sides by the driver's
    // increment — and the mirror of a sampler heap keeps the path it has today: the record is read
    // and a sampler is *made* at the mirror's slot. The views half is the byte copy v0 proved for a
    // raw SRV and this arm proves for a texture.
    let (view_step, sampler_step) = unsafe {
        (
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER),
        )
    };
    assert_eq!(view_step as usize, SLOT_BYTES, "the driver's view entry is the 32 bytes this layer placed them in");
    assert!(sampler_step >= 32, "the driver's sampler entry ({sampler_step}) is at least twice a console one");

    // The driver's own stores into the memory this layer placed: two texture views, written through
    // the CPU descriptor handles we gave it (§1.2's one capability).
    // SAFETY: two live textures and a live reservation with those slots inside it.
    unsafe {
        device.CreateShaderResourceView(&a, Some(&texture2d_srv()), views.cpu(VIEW_A_SLOT));
        device.CreateShaderResourceView(&b, Some(&texture2d_srv()), views.cpu(VIEW_B_SLOT));
    }
    for slot in [VIEW_A_SLOT, VIEW_B_SLOT] {
        assert!(
            views.record(slot).iter().any(|byte| *byte != 0),
            "the driver wrote nothing at slot {slot} of the heap this layer placed: a CPU descriptor \
             handle into its memory was not accepted"
        );
    }
    // And the title's own store into the sampler heap: 16 bytes at slot 5, and 16 more at slot 300
    // — the second page of it, because 4 KiB of 16-byte entries is 256 of them.
    samplers.store(SAMPLER_SLOT, &[0x5a; SAMPLER_BYTES]);
    samplers.store(SAMPLER_LATER_SLOT, &[0xa5; SAMPLER_BYTES]);
    // The watch has to name the pages the stores landed in, and only those.
    let (view_pages, granularity) = views.take()?;
    assert_eq!(granularity as usize, PAGE_BYTES, "the kernel's unit is one page");
    assert_eq!(view_pages, vec![0], "the driver's two texture views are page 0 of the heap this layer placed");
    let (sampler_pages, _) = samplers.take()?;
    assert_eq!(
        sampler_pages,
        vec![0, 1],
        "a page of a heap of 16-byte samplers is 256 entries: slot {SAMPLER_SLOT} is page 0 and slot \
         {SAMPLER_LATER_SLOT} is page 1"
    );
    println!(
        "    the driver wrote two texture views into page 0 of the views heap; the title's stores \
         are page 0 and page 1 of the sampler heap; the watch named exactly those"
    );

    // The copy the views make: one whole-table `CopyDescriptorsSimple`, as v0's first fill does.
    let view_cpu = |slot: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live shader-visible heap holding `HEAP_SLOTS` entries.
        ptr: unsafe { view_mirror.GetCPUDescriptorHandleForHeapStart().ptr }
            + slot as usize * view_step as usize,
    };
    // SAFETY: both handles are live descriptor arrays covering `HEAP_SLOTS` entries: the
    // destination is the mirror, the source is this layer's own reservation.
    unsafe {
        device.CopyDescriptorsSimple(
            HEAP_SLOTS,
            view_cpu(0),
            views.cpu(0),
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        );
    }
    // The samplers' mirror is *made*, slot by slot, for the reason above: the driver's increment is
    // not this layer's stride. This is the path a sampler heap keeps under B v1.
    // SAFETY: a live shader-visible sampler heap with both slots inside it.
    unsafe {
        let start = sampler_mirror.GetCPUDescriptorHandleForHeapStart();
        let at = |slot: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: start.ptr + slot as usize * sampler_step as usize,
        };
        device.CreateSampler(&sampler(true), at(LINEAR_SLOT));
        device.CreateSampler(&sampler(false), at(POINT_SLOT));
    }
    println!(
        "    copied: 1 x CopyDescriptorsSimple of {HEAP_SLOTS} views; the samplers are made at the \
         mirror's slots, because the driver's entry is {sampler_step} bytes and this layer's is \
         {SAMPLER_BYTES}"
    );

    // The card reads four values through those two tables: the two textures, each through the
    // linear sampler and through the point one.
    let root = sampling_root(&device)?;
    let shader = compile(SAMPLING_KERNEL, "cs", "cs_5_1")?;
    let state = pipeline(&device, &root, &shader)?;
    let out = buffer_with(
        &device,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        BUFFER_BYTES,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    let back = buffer(&device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, BUFFER_BYTES)?;
    // SAFETY: a live resource; the address is what a root UAV wants.
    let out_va = unsafe { out.GetGPUVirtualAddress() };
    // SAFETY: live heaps and a recording list; the table bases are the mirrors' GPU handles for the
    // slots the copied descriptors are in.
    let read: [f32; 4] = unsafe {
        let view_gpu = view_mirror.GetGPUDescriptorHandleForHeapStart().ptr
            + u64::from(VIEW_A_SLOT) * u64::from(view_step);
        let sampler_gpu = sampler_mirror.GetGPUDescriptorHandleForHeapStart().ptr;
        card.list.SetDescriptorHeaps(&[Some(view_mirror.clone()), Some(sampler_mirror.clone())]);
        card.list.SetComputeRootSignature(&root);
        card.list.SetComputeRootDescriptorTable(0, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: view_gpu });
        card.list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: sampler_gpu });
        card.list.SetComputeRootUnorderedAccessView(2, out_va);
        card.list.SetPipelineState(&state);
        card.list.Dispatch(1, 1, 1);
        transition(
            &card.list,
            &out,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        );
        card.list.CopyBufferRegion(&back, 0, &out, 0, BUFFER_BYTES);
        card.run()?;
        let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
        back.Map(0, None, Some(&mut at))?;
        let mut values = [0f32; 4];
        std::ptr::copy_nonoverlapping(at as *const f32, values.as_mut_ptr(), 4);
        back.Unmap(0, None);
        values
    };

    println!(
        "    the card read: A through linear = {}, B through linear = {}, A through point = {}, \
         B through point = {}",
        read[0], read[1], read[2], read[3]
    );
    assert_eq!(
        read[0], LINEAR_OF_A,
        "the texture view at slot {VIEW_A_SLOT} and the linear sampler at slot {LINEAR_SLOT} did \
         not both reach the mirror: the average of A's four texels is {LINEAR_OF_A}"
    );
    assert_eq!(read[1], TEXTURE_B, "the second texture view, the one at slot {VIEW_B_SLOT}, is not B's value");
    assert!(
        TEXTURE_A.contains(&read[2]) && read[2] != LINEAR_OF_A,
        "the point sampler at slot {POINT_SLOT} must give one of A's texels and not their average, \
         and gave {}",
        read[2]
    );
    assert_eq!(read[3], TEXTURE_B, "B is one value everywhere, whatever the filter");
    println!("    both kinds of descriptor arrived: the card read the textures through the samplers");
    Ok(())
}

