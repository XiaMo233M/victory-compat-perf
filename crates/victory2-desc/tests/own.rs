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
    Frame, HEAP_BYTES, HEAP_PAGES, HEAP_SLOTS, PAGE_BYTES, PageCall, Reservation, SLOT_BYTES,
    Shadow, Us, drop_run, own_on, plan_from_pages, reason_name,
};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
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

/// The mirror: `slots` entries, shader-visible, made by the runtime — the heap the card reads.
///
/// v0 makes this one with `CreateDescriptorHeap` rather than placing it, because the card has to
/// read it and a shader-visible heap is the runtime's to place. What this layer places is the
/// *source* heap (§1.2), which is the one that has to be watchable.
fn mirror_heap(device: &ID3D12Device, slots: u32) -> Result<ID3D12DescriptorHeap> {
    // SAFETY: plain heap creation; the returned heap owns its descriptor memory.
    unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: slots,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    }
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
