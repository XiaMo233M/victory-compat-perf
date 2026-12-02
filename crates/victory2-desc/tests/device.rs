//! What a descriptor copy costs on a real card, and what a run or a slot costs inside it.
//!
//! The planner in `crates/victory2-desc/src/heap.rs` answers "one call per heap, whose runs are
//! joined across gaps of at most [`GAP`] entries". Both halves of that sentence are prices: a
//! call has a fixed cost, and joining a gap pays for the entries it copies that nobody changed.
//! Neither was measured in this layer — `GAP` = 8 and "one call is cheap" were carried over from
//! the first layer's 25 ns an entry, which is a different shape, a fresh table per draw. **This
//! test is that measurement**, and it is the one number in decision B that was a guess.
//!
//! So it prints what the shapes cost, in microseconds, as a median and a p95 over [`REPS`] timed
//! reps, behind a table of what a run, a call and an entry each cost:
//!
//! | shape | what it is |
//! |---|---|
//! | one `CopyDescriptors` over the planner's runs | `Call::Ranges` |
//! | one `CopyDescriptorsSimple` a run | the naive answer, `k` calls |
//! | one `CopyDescriptorsSimple` over the span of the runs | `Call::Simple` at that volume |
//! | one `CopyDescriptorsSimple` over the whole table | `Call::Simple`, whole |
//!
//! and three questions asked of those shapes rather than inferred from them:
//!
//! | the question | how it is asked |
//! |---|---|
//! | what should `GAP` be? | two entries `gap` apart, joined into one run against kept as two |
//! | `Simple` or `Ranges`? | one call of `k` runs against `k` calls, same entries |
//! | is a repeated measurement telling the truth? | the same decision at growing repeat counts |
//!
//! ## What it found
//!
//! A copy of 8,192 entries costs 3.8–5.6 µs into a CPU-only heap — the same as a `memcpy` of
//! the same 256 KiB — and 23.7–24.3 µs into a shader-visible one, which is the mirror decision
//! B writes: 2.5 ns an entry rather than 0.4. A call's own cost is nanoseconds, a run is 25 ns
//! there, and `GAP` = 8 sits inside the measured crossing (≈ 6 on the mirror, ≈ 24–32 on a
//! CPU-only heap). The numbers, and what they do and do not say, are in `docs/victory2/design.md`
//! under "B, measured".
//!
//! Two `void` calls were wrong here first and only the debug layer said so: a null view made
//! from a `NULL` resource and `NULL` description, and a copy whose *source* was a shader-visible
//! heap. Both are in `docs/victory2/bench-shapes.md` under "Descriptor copies", with the way to
//! read the layer's messages in `windows` 0.62.
//!
//! ## What is timed, and why the fence is beside the copy rather than inside it
//!
//! `CopyDescriptors` and `CopyDescriptorsSimple` are immediate calls on the device: no command
//! list, no queue entry, and no fence value of their own. There is nothing on the card's
//! timeline to wait for, so a fence cannot be *inside* the measurement of one — that would be
//! timing a queue round trip and calling it a descriptor copy.
//!
//! Instead, every timed region is bracketed by a card-complete point on both sides: before the
//! clock starts an empty list is executed and its fence waited for (the card is idle and the
//! driver holds nothing of ours), and after the clock is read the same empty list is executed
//! and waited for again. Three numbers come out of a rep:
//!
//! - `copy` — the calls alone, on this thread. **This is what a frame pays.**
//! - `seal` — the empty list and its fence afterwards: the price of knowing the card is done.
//! - `sealed` — the whole rep, from before the calls to after the fence.
//!
//! The empty-list round trip is not free, so it is measured as a cell of its own (`seal floor`,
//! with no copy in front of it) and printed beside the rest; subtract it to read `sealed` as a
//! copy.
//!
//! A shader-visible heap is measured beside a CPU-only one because D3D12 treats them
//! differently: a write into a heap the card reads may be deferred to the next submission, which
//! moves the cost out of `copy` and into `seal`. That is exactly the distinction the planner's
//! `Shape::shader_visible` carries, so both kinds are in the table.
//!
//! ## What is asserted
//!
//! No time is asserted: a threshold on a busy machine is a red test that means nothing, so every
//! number here is printed. What is asserted is structure — each measured shape is the planner's
//! own answer for the dirty set built to produce it (`Reason::Entries`, that many runs, each of
//! that length) — plus that the device never went away, and that the timer's own floor is
//! printed so a reader can tell a real microsecond from a clock read.
//!
//! `CopyDescriptors` returns nothing, so a malformed range list cannot be caught by an
//! `HRESULT`: it is a debug-layer error. The shapes here are built from the planner's segments,
//! one destination and one source handle a run from the same offset, which is the pairing the
//! identity mapping guarantees. When something does go wrong, `VICTORY2_DESC_DEBUG_LAYER=1`
//! turns the layer on and drains its messages beside the phase that produced them; that variable
//! is off by default, because the layer validates every call and the numbers it leaves behind are
//! the validator's.

#![cfg(feature = "device")]

use std::time::{Duration, Instant};

use victory2_desc::heap::{self, GAP, Reason, Segment, Shape, Written};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Error, Interface, Result};

/// One device test at a time: two of them in one crate run in parallel and take each other
/// down (see `docs/victory2/state.md`). This crate has one.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The kind of descriptor: one heap type, which is all a table of resources needs.
const TYPE: D3D12_DESCRIPTOR_HEAP_TYPE = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;

/// Entries in each of the two heaps.
///
/// Large enough for the widest shape here — 256 runs of 8 entries, `GAP + 1` entries apart, is
/// 4,343 entries — and for the whole-table copy. Small enough that "the whole table" is a
/// plausible table rather than a stress test.
const SLOTS: u32 = 8_192;

/// Timed reps a cell: enough for a median and a nearest-rank p95 (with 25 samples, the second
/// largest).
const REPS: usize = 25;

/// How many times the `GAP` sweep repeats one decision inside a rep.
///
/// One decision costs about ten nanoseconds against a clock that reads in hundred-nanosecond
/// steps, so a cell has to carry hundreds of them before the two answers can be told apart. Why
/// hundreds and not thousands is measured below (`how much of it is the repetition`): past a few
/// hundred back-to-back `CopyDescriptorsSimple` calls into a shader-visible heap, the driver takes
/// a slower path and the repetition count starts deciding the answer.
const DECISIONS: usize = 512;

/// How many regions the `GAP` sweep cycles, and how far apart they are.
///
/// A frame's plan writes each region once, so the sweep moves each decision to the next region
/// instead of repeating it in place: a repeated write to one shader-visible range is a different,
/// slower path in the driver (see `how much of it is the repetition`). 32 regions of 64 entries
/// stay inside the 2,048 entries the widest decision needs.
const TILES: u32 = 32;
const STRIDE: u32 = 64;

/// The region decision number `decision` writes in.
fn tile(decision: usize) -> u32 {
    (decision as u32 % TILES) * STRIDE
}

/// The repetition counts the artifact above is read at, one pass each.
const REPEATS: [usize; 4] = [8, 64, 512, 4_096];

/// How many plans the call-shape comparison repeats in a rep, for the same reason: a whole plan
/// of 256 runs costs about two microseconds, and a plan of two runs tens of nanoseconds.
const PLANS: usize = 512;

/// Turn the debug layer on, when the caller asked for it.
///
/// The layer is the only way to learn *which* call was invalid: `CopyDescriptors` and
/// `CopyDescriptorsSimple` return nothing at all, so a malformed range list, a heap past its own
/// end, or a heap the card is still reading cannot be caught as a failed `HRESULT` — the device
/// is removed instead, and `GetDeviceRemovedReason` answers with one code for all of them
/// (`DXGI_ERROR_INVALID_CALL`), which is where the search stops without the layer's messages.
///
/// Off by default and switched on by `VICTORY2_DESC_DEBUG_LAYER=1`, because the layer validates
/// every call, so the microseconds from a run with it on are not the card's. (Measured here: for
/// these calls the layer moved the medians by a fraction of a per-cent — the copies are `void`
/// and the validator's work is per call — but that is a fact about this driver's layer rather
/// than a promise, so the two runs are still reported apart.)
fn debug_layer() -> Result<ID3D12Debug> {
    let mut debug: Option<ID3D12Debug> = None;
    // SAFETY: `D3D12GetDebugInterface` fills a live local; the layer is enabled before any
    // device exists, which is the only time it may be enabled.
    let made = unsafe { D3D12GetDebugInterface(&mut debug) };
    made?;
    let debug = debug.ok_or_else(Error::empty)?;
    // SAFETY: an interface the call above just made, used once.
    unsafe { debug.EnableDebugLayer() };
    Ok(debug)
}

/// Whether this run asked for the debug layer.
fn wants_debug_layer() -> bool {
    matches!(std::env::var("VICTORY2_DESC_DEBUG_LAYER").as_deref(), Ok("1") | Ok("on"))
}

/// The device's own account of what was wrong with the calls, drained at every phase boundary.
///
/// Drained rather than read at the end, so that a message is printed beside the phase it came
/// from: the whole point is to tell the heap the fault is in from the main loop's shape.
struct Validation {
    queue: Option<ID3D12InfoQueue>,
    loud: bool,
}

impl Validation {
    fn attach(device: &ID3D12Device, loud: bool) -> Self {
        // (A `cast` here is a query, and it answers `None` when the debug layer is off, which is
        // what the option carries: a device made without the layer stores no messages.)
        let queue = device.cast::<ID3D12InfoQueue>().ok();
        Self { queue, loud }
    }

    /// Print and clear everything the device stored since the last drain.
    fn drain(&self, phase: &str) {
        let Some(queue) = &self.queue else { return };
        // SAFETY: a live info queue. A message's text is copied out of the queue's own buffer
        // with the byte count the queue itself reports, before that buffer is cleared.
        unsafe {
            let stored = queue.GetNumStoredMessages();
            if stored > 0 && self.loud {
                println!("    [debug] {stored} message(s) at {phase}:");
            }
            for index in 0..stored {
                let mut length = 0usize;
                if queue.GetMessage(index, None, &mut length).is_err() || length == 0 {
                    continue;
                }
                // `D3D12_MESSAGE` holds an 8-byte pointer, so the buffer is words, not bytes.
                let mut buffer = vec![0u64; length.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(index, Some(message), &mut length).is_err() {
                    continue;
                }
                let message = &*message;
                let text = std::slice::from_raw_parts(
                    message.pDescription,
                    message.DescriptionByteLength,
                );
                let text = String::from_utf8_lossy(text);
                let text = text.trim_end_matches('\0').trim_end();
                println!(
                    "    [debug] #{} {} [{:?}]: {text}",
                    message.ID.0,
                    severity(message.Severity),
                    message.Category,
                );
            }
            queue.ClearStoredMessages();
        }
    }
}

/// The severity of a debug-layer message, as a word.
fn severity(severity: D3D12_MESSAGE_SEVERITY) -> &'static str {
    match severity {
        D3D12_MESSAGE_SEVERITY_CORRUPTION => "CORRUPTION",
        D3D12_MESSAGE_SEVERITY_ERROR => "ERROR",
        D3D12_MESSAGE_SEVERITY_WARNING => "WARNING",
        D3D12_MESSAGE_SEVERITY_INFO => "INFO",
        _ => "MESSAGE",
    }
}

/// One heap of descriptors, and the arithmetic that turns a slot number into a handle.
///
/// A `D3D12_CPU_DESCRIPTOR_HANDLE` is an address the driver gave us; it is not memory the CPU
/// may read or index as bytes, so the increment comes from the device at run time and is never
/// `size_of` anything.
struct Heap {
    heap: ID3D12DescriptorHeap,
    start: usize,
    step: usize,
}

impl Heap {
    fn make(device: &ID3D12Device, slots: u32, visible: bool) -> Result<Self> {
        let flags = if visible {
            D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE
        } else {
            D3D12_DESCRIPTOR_HEAP_FLAG_NONE
        };
        // SAFETY: plain heap creation; the returned heap owns its descriptor memory and is kept
        // alive by this struct.
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: TYPE,
                NumDescriptors: slots,
                Flags: flags,
                NodeMask: 0,
            })?
        };
        // SAFETY: the heap was just made and holds `slots` descriptors.
        unsafe {
            let step = device.GetDescriptorHandleIncrementSize(TYPE) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            assert!(start != 0, "a heap with an address");
            assert!(step > 0, "an increment size of its own");
            Ok(Self { heap, start, step })
        }
    }

    fn at(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(slot < SLOTS);
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + slot as usize * self.step }
    }

    /// Write a real view into every slot, so that what a copy moves is a descriptor a title
    /// would have made rather than whatever the driver left in the allocation.
    ///
    /// The first version of this wrote a **null** view — `CreateShaderResourceView(NULL, NULL,
    /// slot)` — and that is not a null descriptor in D3D12 on this machine: the debug layer
    /// answered "A ShaderResourceView cannot be created from a NULL Resource and NULL Desc" once
    /// per slot, and the device was removed with `DXGI_ERROR_INVALID_CALL` before the first
    /// copy. (The call returns `void`, so nothing failed; only the layer said why.) With the
    /// layer off the same run reached the end and printed a table of zeroes on a dead device,
    /// which is what this test's own `still_there` assertions exist to refuse.
    ///
    /// So every slot is a raw buffer SRV of one word of a real buffer. It costs one call a slot,
    /// once, and is never timed.
    fn fill(&self, device: &ID3D12Device, from: &ID3D12Resource) {
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: 1,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        for slot in 0..SLOTS {
            // SAFETY: a live device and buffer, a live heap, `slot < SLOTS`, and the description
            // outlives the call.
            unsafe { device.CreateShaderResourceView(from, Some(&srv as *const _), self.at(slot)) };
        }
    }
}

/// The one buffer the views look at: a word, in an upload heap, never read or written by
/// anything. A view needs a resource; nothing here needs the resource to be interesting.
fn a_word(device: &ID3D12Device) -> Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain resource creation, 256 bytes in an upload heap; the out parameter is a live
    // local and a failure is returned rather than assumed away.
    let created = unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Alignment: 0,
                Width: 256,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            },
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut made,
        )
    };
    created?;
    made.ok_or_else(Error::empty)
}

/// The machinery that puts a card-complete point at both ends of a timed region: one direct
/// queue, one allocator, one list, one fence and one event.
///
/// A `DIRECT` queue and not a copy queue because a shader-visible descriptor heap may only be
/// bound by a direct list (`SetDescriptorHeaps`), and the commit of a deferred descriptor write
/// belongs to a submission of that kind — which is what a real frame is.
struct Machine {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    submit: [Option<ID3D12CommandList>; 1],
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
}

impl Machine {
    fn make(device: &ID3D12Device) -> Result<Self> {
        // SAFETY: plain object creation; the list is closed before anything is submitted, so
        // every later use starts with `Reset` (a list from `CreateCommandList` is already
        // recording, and `Reset` refuses a recording list).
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
            let submit: [Option<ID3D12CommandList>; 1] = [Some(list.cast()?)];
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Self { queue, allocator, list, submit, fence, event, value: 0 })
        }
    }

    /// Execute an empty list — with `bound` set as the descriptor heap, if there is one — signal
    /// the fence and wait for the card to reach it.
    ///
    /// The allocator is reset every time, which is legal only because every earlier submission
    /// has already been waited for: the card is idle at both ends of a timed region here.
    fn seal(&mut self, bound: Option<&Heap>) -> Result<()> {
        // SAFETY: the card is idle (each seal waits for its own fence before the next reset), so
        // resetting the allocator and the list is legal; `bound` outlives the submission.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            if let Some(bound) = bound {
                self.list.SetDescriptorHeaps(&[Some(bound.heap.clone())]);
            }
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&self.submit);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            self.fence.SetEventOnCompletion(self.value, self.event)?;
            if WaitForSingleObject(self.event, INFINITE) != WAIT_EVENT(0) {
                return Err(Error::from(windows::Win32::Foundation::E_FAIL));
            }
        }
        Ok(())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own and is closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// One cell's samples, in microseconds.
#[derive(Clone, Debug, Default)]
struct Samples {
    us: Vec<f64>,
}

impl Samples {
    fn add(&mut self, spent: Duration) {
        self.us.push(spent.as_secs_f64() * 1e6);
    }

    fn median(&self) -> f64 {
        quantile(&self.us, 0.5)
    }

    fn p95(&self) -> f64 {
        quantile(&self.us, 0.95)
    }

    fn text(&self) -> String {
        format!("{:.2} / {:.2}", self.median(), self.p95())
    }

    /// Median and p95 as nanoseconds a repeated decision, for a cell that repeats its body
    /// `decisions` times: a decision costs about ten nanoseconds and the clock reads hundreds.
    fn ns_a_decision(&self, decisions: usize) -> String {
        let decisions = decisions.max(1) as f64;
        format!(
            "{:.1} / {:.1}",
            self.median() * 1_000.0 / decisions,
            self.p95() * 1_000.0 / decisions
        )
    }
}

/// The `q`-quantile of `samples` (0 to 1), nearest rank: no interpolation, so the 0.95 quantile
/// of 25 samples is one of the samples rather than an average of two.
fn quantile(samples: &[f64], q: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let index = (q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// What one cell cost: the copy alone, the seal after it, and the two together.
struct Cell {
    copy: Samples,
    seal: Samples,
    sealed: Samples,
}

impl Cell {
    fn new() -> Self {
        Self { copy: Samples::default(), seal: Samples::default(), sealed: Samples::default() }
    }
}

/// The shapes this test puts on the device.
///
/// (`Nothing` is not one of them: the seal floor is an empty body, measured with the same
/// `measure` and no copy at all.)
#[derive(Clone, Copy, Debug)]
enum Form {
    /// One `CopyDescriptorsSimple` a run: what a caller that never joins runs pays.
    PerRun,
    /// One `CopyDescriptorsSimple` over `span` entries from entry 0: the planner's `Call::Simple`
    /// at the volume the runs cover.
    Span(u32),
    /// One `CopyDescriptorsSimple` over the whole table: the planner's `Call::Simple` for a
    /// first fill, a rebuilt heap, or a table that mostly changed.
    Table,
}

/// The three arrays one `CopyDescriptors` reads, built **once** so that the timed region is the
/// call and not the caller's bookkeeping.
///
/// The first version built them inside the timed body — three `Vec::with_capacity` and a push a
/// segment — and that put an allocator round trip of about 0.15 to 0.2 µs in front of every
/// `CopyDescriptors`. At two segments that was a third of the number, which is enough to decide
/// `GAP` the wrong way: the sweep read a pair of runs as cheaper to keep apart than it is. What a
/// frame pays for building these is a real cost, but it belongs to the caller's frame and not to
/// the call, and mixing them hides which of the two the planner's rule is about.
struct Pairs {
    to: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    from: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    sizes: Vec<u32>,
}

impl Pairs {
    fn make(source: &Heap, dest: &Heap, segments: &[Segment]) -> Self {
        let mut pairs = Self {
            to: Vec::with_capacity(segments.len()),
            from: Vec::with_capacity(segments.len()),
            sizes: Vec::with_capacity(segments.len()),
        };
        for segment in segments {
            pairs.from.push(source.at(segment.first));
            pairs.to.push(dest.at(segment.first));
            pairs.sizes.push(segment.count);
        }
        pairs
    }

    /// The planner's `Call::Ranges`: one `CopyDescriptors`, the runs paired with themselves.
    fn call(&self, device: &ID3D12Device) {
        let count = self.sizes.len() as u32;
        // SAFETY: two live heaps of the same type; `count` destination ranges and `count` source
        // ranges, each `count` from `sizes`, every one of them inside both heaps because
        // `segment.first + segment.count <= SLOTS`; the three slices outlive the call.
        unsafe {
            device.CopyDescriptors(
                count,
                self.to.as_ptr(),
                Some(self.sizes.as_ptr()),
                count,
                self.from.as_ptr(),
                Some(self.sizes.as_ptr()),
                TYPE,
            );
        }
    }

    /// The same call with no sizes array, which `CopyDescriptors` allows when every range is
    /// exactly one descriptor — the shape a set of scattered single entries gets, and the one
    /// that tells "a range costs" from "walking the two sizes arrays costs".
    fn call_unit(&self, device: &ID3D12Device) {
        let count = self.to.len() as u32;
        // SAFETY: as `call`, with every range one descriptor long, which is what the `None`
        // sizes declare and what the caller built.
        unsafe {
            device.CopyDescriptors(
                count,
                self.to.as_ptr(),
                None,
                count,
                self.from.as_ptr(),
                None,
                TYPE,
            );
        }
    }
}

/// Run `form` against the two heaps.
fn copy(device: &ID3D12Device, form: Form, source: &Heap, dest: &Heap, segments: &[Segment]) {
    match form {
        Form::PerRun => {
            for segment in segments {
                simple(device, *segment, source, dest);
            }
        }
        Form::Span(span) => simple(device, Segment::new(0, span), source, dest),
        Form::Table => simple(device, Segment::new(0, SLOTS), source, dest),
    }
}

fn simple(device: &ID3D12Device, segment: Segment, source: &Heap, dest: &Heap) {
    // SAFETY: a live run inside both heaps, `segment.count` descriptors long.
    unsafe {
        device.CopyDescriptorsSimple(
            segment.count,
            dest.at(segment.first),
            source.at(segment.first),
            TYPE,
        );
    }
}

/// Time `body` [`REPS`] times, with a card-complete point at both ends of every rep.
///
/// Two untimed reps first: the first `CopyDescriptors` on a fresh heap and the first
/// `SetDescriptorHeaps` on a fresh list both pay the driver's own set-up, and neither is a
/// steady number (S1 and S2 paid for that lesson twice).
fn measure(
    machine: &mut Machine,
    bound: Option<&Heap>,
    body: &dyn Fn(),
) -> Result<Cell> {
    for _ in 0..2 {
        body();
        machine.seal(bound)?;
    }
    let mut cell = Cell::new();
    for _ in 0..REPS {
        // (The card is idle before the clock starts: what is timed is not behind older work.)
        machine.seal(None)?;
        let began = Instant::now();
        body();
        let copied = began.elapsed();
        let seal_began = Instant::now();
        machine.seal(bound)?;
        let sealed_after = seal_began.elapsed();
        cell.copy.add(copied);
        cell.seal.add(sealed_after);
        cell.sealed.add(began.elapsed());
    }
    Ok(cell)
}

/// The dirty set that makes the planner answer exactly `runs` runs of `slots` entries each.
///
/// The runs are `GAP + 1` unchanged entries apart: one more than the planner bridges, so it does
/// not join them. Every entry is inside a table of [`SLOTS`], and the volume is under the
/// three-quarter threshold, so the planner answers `Reason::Entries` and not a whole-table copy.
fn dirty(runs: u32, slots: u32) -> Vec<u32> {
    let stride = slots + GAP + 1;
    let mut entries = Vec::with_capacity((runs * slots) as usize);
    for run in 0..runs {
        let first = run * stride;
        entries.extend(first..first + slots);
    }
    entries
}

/// The planner's answer for that dirty set, asserted to be the shape this test measures.
fn planned(runs: u32, slots: u32, visible: bool) -> Vec<Segment> {
    let shape = Shape { slots: SLOTS, shader_visible: visible, generation: 1 };
    let plan = heap::plan(shape, &dirty(runs, slots), &Written::all(shape));
    assert_eq!(
        plan.reason,
        Reason::Entries,
        "a dirty set of {runs} runs x {slots} entries over {SLOTS} slots is entry work",
    );
    assert_eq!(plan.segments.len(), runs as usize, "the planner joins nothing across GAP");
    assert!(
        plan.segments.iter().all(|segment| segment.count == slots),
        "every run is {slots} entries long",
    );
    assert_eq!(plan.calls(), 1, "and it is one call");
    assert!(!plan.whole, "the runs are not the table");
    plan.segments
}

/// Least squares through `points` as `(intercept, slope)`, both in microseconds.
fn fit(points: &[(f64, f64)]) -> (f64, f64) {
    let n = points.len() as f64;
    if points.len() < 2 {
        return (0.0, 0.0);
    }
    let sum_x: f64 = points.iter().map(|(x, _)| x).sum();
    let sum_y: f64 = points.iter().map(|(_, y)| y).sum();
    let sum_xy: f64 = points.iter().map(|(x, y)| x * y).sum();
    let sum_xx: f64 = points.iter().map(|(x, _)| x * x).sum();
    let denominator = n * sum_xx - sum_x * sum_x;
    if denominator.abs() < f64::EPSILON {
        return (sum_y / n, 0.0);
    }
    let slope = (n * sum_xy - sum_x * sum_y) / denominator;
    let intercept = (sum_y - slope * sum_x) / n;
    (intercept, slope)
}

/// A device on the first adapter at feature level 12.0.
fn make_device() -> Result<ID3D12Device> {
    let mut made: Option<ID3D12Device> = None;
    // SAFETY: plain object creation with no adapter preference; the out parameter is a live
    // local and a failure is reported rather than assumed away.
    let created = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut made) };
    created?;
    made.ok_or_else(Error::empty)
}

/// The adapter a number came from, because a cost without the card is not a measurement.
fn adapter_name(device: &ID3D12Device) -> Result<String> {
    // SAFETY: a live device; the factory and the adapter are fresh objects released on drop.
    unsafe {
        let luid = device.GetAdapterLuid();
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(luid)?;
        let desc = adapter.GetDesc()?;
        Ok(format!("{}", String::from_utf16_lossy(&desc.Description).trim_end_matches('\0')))
    }
}

/// How much of a number is the clock itself: two reads with nothing between them.
fn timer_floor() -> Samples {
    let mut samples = Samples::default();
    for _ in 0..REPS {
        let began = Instant::now();
        let _second = Instant::now();
        samples.add(began.elapsed());
    }
    samples
}

/// Whether the card is still answering, and why not if it is not.
///
/// A removed device is the one failure that makes a table of numbers meaningless rather than
/// slow, and every call after it silently returns zero work, so it is checked between the
/// parts rather than only at the end.
fn still_there(device: &ID3D12Device) -> String {
    // SAFETY: a live device, asked a question it cannot change.
    match unsafe { device.GetDeviceRemovedReason() } {
        Ok(()) => "present".to_string(),
        Err(e) => format!("REMOVED: {e:?}"),
    }
}

#[test]
fn what_a_descriptor_copy_costs_on_the_card() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let loud = wants_debug_layer();
    if loud {
        match debug_layer() {
            Ok(_debug) => {
                println!("\ndebug layer: ON (a correctness run: the messages are the answer)")
            }
            Err(e) => panic!(
                "VICTORY2_DESC_DEBUG_LAYER asked for the layer and it is not available: {e:?}"
            ),
        }
    } else {
        println!(
            "\ndebug layer: off (VICTORY2_DESC_DEBUG_LAYER=1 turns it on: the messages are the only \
             way to learn which copy call was invalid)"
        )
    }
    let device = make_device().expect("a device");
    let validation = Validation::attach(&device, loud);
    validation.drain("device creation");
    match adapter_name(&device) {
        Ok(name) => println!("\nadapter: {name}"),
        Err(e) => println!("\nadapter: (not asked: {e})"),
    }
    let floor = timer_floor();
    println!(
        "timer floor: {:.3} us median, {:.3} us p95 (one clock read; every number below has one \
         built into it)",
        floor.median(),
        floor.p95(),
    );
    let mut machine = Machine::make(&device).expect("the seal machinery");
    validation.drain("the seal machinery");

    // The volumes the runs cover, measured once each rather than once a cell: a span copy of
    // `runs x slots` entries is the same call whatever the runs were.
    let volumes: [u32; 9] = [1, 4, 8, 32, 64, 256, 512, 1_024, 2_048];
    let grid: [(u32, u32); 12] =
        [(1, 1), (1, 4), (1, 8), (8, 1), (8, 4), (8, 8), (64, 1), (64, 4), (64, 8), (256, 1), (256, 4), (256, 8)];

    for visible in [false, true] {
        // (The **source** is a CPU-only heap in both cases, and not because the shapes differ:
        // a shader-visible heap cannot be the source of a descriptor copy at all. The debug layer
        // says it in one line — "SrcDescriptorRangeStart points to a descriptor heap type that is
        // CPU write only, so reading it (in this case a copy source) is invalid" — and this test
        // found it by copying shader-visible to shader-visible. That is a constraint on decision
        // B: the title's heap has to be the CPU-only one, ours the shader-visible one.)
        let source = Heap::make(&device, SLOTS, false).expect("a source heap");
        let dest = Heap::make(&device, SLOTS, visible).expect("a destination heap");
        validation.drain("the two heaps");
        let word = a_word(&device).expect("a word for the views to look at");
        source.fill(&device, &word);
        dest.fill(&device, &word);
        validation.drain("the heaps' views");
        let bound = if visible { Some(&dest) } else { None };
        println!(
            "\n===== {} destination ===== (device {}), a descriptor is {} bytes",
            if visible { "SHADER_VISIBLE" } else { "CPU-only" },
            still_there(&device),
            dest.step,
        );

        // The seal's own price, with no copy in front of it: what a reader subtracts from
        // `sealed` to read it as a copy.
        let nothing = measure(&mut machine, bound, &|| {}).expect("a seal");
        println!(
            "  seal floor, no copy:            copy {:>15}  seal {:>15}  sealed {:>15}",
            nothing.copy.text(),
            nothing.seal.text(),
            nothing.sealed.text(),
        );

        // The whole table in one call: the planner's `Call::Simple` for a fill or a rebuild.
        let table = measure(&mut machine, bound, &|| copy(&device, Form::Table, &source, &dest, &[]))
            .expect("a whole-table copy");
        println!(
            "  one Simple over {SLOTS} entries:  copy {:>15}  (seal {:>11}, sealed {:>11})",
            table.copy.text(),
            table.seal.median().to_string(),
            table.sealed.text(),
        );

        // Every volume once, one `CopyDescriptorsSimple` each: the per-slot marginal comes from
        // these points.
        let mut span: Vec<(u32, Cell)> = Vec::with_capacity(volumes.len());
        for &volume in &volumes {
            let cell = measure(&mut machine, bound, &|| {
                copy(&device, Form::Span(volume), &source, &dest, &[])
            })
            .expect("a span copy");
            span.push((volume, cell));
        }
        validation.drain("the span cells");
        println!("  (after the span cells: device {})", still_there(&device));

        // The grid: the planner's runs, three answers for the same dirty set.
        let mut ranges: Vec<((u32, u32), Cell)> = Vec::with_capacity(grid.len());
        let mut per_run: Vec<((u32, u32), Cell)> = Vec::with_capacity(grid.len());
        for &(runs, slots) in &grid {
            let segments = planned(runs, slots, visible);
            let pairs = Pairs::make(&source, &dest, &segments);
            let one =
                measure(&mut machine, bound, &|| pairs.call(&device)).expect("one CopyDescriptors");
            let k = measure(&mut machine, bound, &|| {
                copy(&device, Form::PerRun, &source, &dest, &segments)
            })
            .expect("k CopyDescriptorsSimple");
            ranges.push(((runs, slots), one));
            per_run.push(((runs, slots), k));
        }
        validation.drain("the run grid");
        println!("  (after the run grid: device {})", still_there(&device));

        println!(
            "\n  copy alone, us (median / p95)   runs  slots    one Ranges            runs x Simple         one Simple, same span",
        );
        for &(runs, slots) in &grid {
            let one = ranges.iter().find(|(key, _)| *key == (runs, slots)).map(|(_, cell)| cell);
            let k = per_run.iter().find(|(key, _)| *key == (runs, slots)).map(|(_, cell)| cell);
            let same = span.iter().find(|(volume, _)| *volume == runs * slots).map(|(_, cell)| cell);
            println!(
                "                                  {:>4}  {:>5}    {:>15}     {:>15}     {:>15}",
                runs,
                slots,
                one.map(|cell| cell.copy.text()).unwrap_or_default(),
                k.map(|cell| cell.copy.text()).unwrap_or_default(),
                same.map(|cell| cell.copy.text()).unwrap_or_default(),
            );
        }

        // The `GAP` question, asked directly rather than inferred from a fit: two entries `gap`
        // apart, answered the two ways the planner could answer them — joined into one run (one
        // `CopyDescriptorsSimple` over `gap + 2` entries) or left apart (one `CopyDescriptors`
        // carrying two one-entry runs). Whichever is cheaper at that gap is the answer the
        // planner should give, and the gap where they cross is what `GAP` should be.
        //
        // The arithmetic of `join` in `heap.rs` is `entry - run.end() <= GAP`, so "a gap of `g`
        // unchanged entries" is entries `0` and `g + 1`, which is what the sweep builds.
        //
        // One decision is about ten nanoseconds and the clock reads in hundreds of them, so each
        // cell repeats the same decision [`DECISIONS`] times and divides. The two shapes repeat
        // identically, which is what makes their difference readable while neither absolute
        // number is: with the debug layer off, a single pair of entries reads 0.00 against 0.00.
        let gaps: [u32; 9] = [1, 2, 4, 6, 8, 12, 16, 24, 32];
        let mut joined: Vec<(u32, Cell)> = Vec::with_capacity(gaps.len());
        let mut apart: Vec<(u32, Cell)> = Vec::with_capacity(gaps.len());
        for &gap in &gaps {
            let one = measure(&mut machine, bound, &|| {
                for decision in 0..DECISIONS {
                    // (Cycled over regions, not hammered on one: see `TILES`.)
                    simple(&device, Segment::new(tile(decision), gap + 2), &source, &dest);
                }
            })
            .expect("joined pairs");
            let pairs: Vec<Pairs> = (0..TILES)
                .map(|region| {
                    let first = region * STRIDE;
                    Pairs::make(
                        &source,
                        &dest,
                        &[Segment::new(first, 1), Segment::new(first + gap + 1, 1)],
                    )
                })
                .collect();
            let two = measure(&mut machine, bound, &|| {
                for decision in 0..DECISIONS {
                    pairs[(decision as u32 % TILES) as usize].call(&device);
                }
            })
            .expect("pairs of runs");
            joined.push((gap, one));
            apart.push((gap, two));
        }

        println!(
            "\n  the GAP question, ns a decision ({DECISIONS} decisions a rep)   gap   joined: one Simple of gap+2   apart: one Ranges of 2 runs   cheaper"
        );
        for &gap in &gaps {
            let one = joined.iter().find(|(key, _)| *key == gap).map(|(_, cell)| cell);
            let two = apart.iter().find(|(key, _)| *key == gap).map(|(_, cell)| cell);
            let which = match (one, two) {
                (Some(one), Some(two)) if one.copy.median() <= two.copy.median() => "joined",
                (Some(_), Some(_)) => "apart",
                _ => "",
            };
            println!(
                "                                                              {:>3}   {:>27}   {:>27}   {which}",
                gap,
                one.map(|cell| cell.copy.ns_a_decision(DECISIONS)).unwrap_or_default(),
                two.map(|cell| cell.copy.ns_a_decision(DECISIONS)).unwrap_or_default(),
            );
        }
        if let Some(gap) = gaps.iter().copied().find(|gap| {
            let one = joined.iter().find(|(key, _)| key == gap).map(|(_, c)| c.copy.median());
            let two = apart.iter().find(|(key, _)| key == gap).map(|(_, c)| c.copy.median());
            matches!((one, two), (Some(one), Some(two)) if two < one)
        }) {
            println!(
                "    (from a gap of {gap} entries apart is the cheaper answer: the planner's GAP is {GAP})"
            );
        } else {
            println!("    (joining stayed cheaper at every gap measured: the planner's GAP is {GAP})");
        }

        // Scattered single entries: the one shape where `CopyDescriptors` can be asked without a
        // sizes array, and therefore the one that says whether a *range* costs or the two arrays
        // beside it do. (Three answers for the same entries are in the grid above; this adds the
        // fourth, sizes-free call, and prints them side by side.)
        let mut unit: Vec<(u32, Cell)> = Vec::new();
        let mut spelled: Vec<(u32, Cell)> = Vec::new();
        for runs in [8u32, 64, 256] {
            let segments = planned(runs, 1, visible);
            let pairs = Pairs::make(&source, &dest, &segments);
            unit.push((
                runs,
                measure(&mut machine, bound, &|| pairs.call_unit(&device))
                    .expect("one CopyDescriptors without sizes"),
            ));
            spelled.push((
                runs,
                measure(&mut machine, bound, &|| pairs.call(&device))
                    .expect("one CopyDescriptors with sizes"),
            ));
        }
        println!(
            "\n  scattered single entries, us (median / p95)   runs   Ranges, sizes given   Ranges, sizes None   runs x Simple   one Simple, same count"
        );
        for runs in [8u32, 64, 256] {
            let with = spelled.iter().find(|(key, _)| *key == runs).map(|(_, c)| c.copy.text());
            let without = unit.iter().find(|(key, _)| *key == runs).map(|(_, c)| c.copy.text());
            let k = per_run.iter().find(|(key, _)| key == &(runs, 1)).map(|(_, c)| c.copy.text());
            let same = span.iter().find(|(volume, _)| *volume == runs).map(|(_, c)| c.copy.text());
            println!(
                "                                               {:>3}   {:>19}   {:>18}   {:>14}   {:>24}",
                runs,
                with.unwrap_or_default(),
                without.unwrap_or_default(),
                k.unwrap_or_default(),
                same.unwrap_or_default(),
            );
        }

        // How much of the sweep above is the repetition itself: the same decision at eight entries
        // apart, cycled over the regions as the sweep does it, with the body repeated a growing
        // number of times. Flat across the four repeats is what a real number looks like. (The
        // first version of this measured one region hammered, and that climbs on a shader-visible
        // destination — 12.5 ns a call at 8 repeats, 67 ns at 512 — because the driver keeps a
        // shader-visible heap's pending writes as a queue and merges a second write to a range
        // already queued. A frame's plan writes each region once, so the sweep cycles regions and
        // this check exists to show that the cycling is what makes the number stable.)
        println!(
            "
  how much of it is the repetition, ns a decision, eight entries apart   repeats   joined (one Simple of 10)   apart (one Ranges of 2)"
        );
        for &repeats in &REPEATS {
            let pairs: Vec<Pairs> = (0..TILES)
                .map(|region| {
                    let first = region * STRIDE;
                    Pairs::make(
                        &source,
                        &dest,
                        &[Segment::new(first, 1), Segment::new(first + 9, 1)],
                    )
                })
                .collect();
            let one = measure(&mut machine, bound, &|| {
                for decision in 0..repeats {
                    simple(&device, Segment::new(tile(decision), 10), &source, &dest);
                }
            })
            .expect("joined, cycled");
            let two = measure(&mut machine, bound, &|| {
                for decision in 0..repeats {
                    // (The one pair of runs, moved to the region this decision writes. The three
                    // arrays are built once, outside the timed body: that is the caller's cost,
                    // not the call's, and building them inside put 0.15 µs a decision in here.)
                    pairs[(decision as u32 % TILES) as usize].call(&device);
                }
            })
            .expect("apart, cycled");
            println!(
                "                                                                         {:>7}   {:>26}   {:>21}",
                repeats,
                one.copy.ns_a_decision(repeats),
                two.copy.ns_a_decision(repeats),
            );
        }

        // The plan-shape question, aggregated the same way: one `CopyDescriptors` carrying `runs`
        // runs of eight entries against `runs` separate `CopyDescriptorsSimple` calls moving the
        // same entries. A plan costs tens of nanoseconds, so each cell repeats [`PLANS`] plans and
        // divides; the two answers move the same entries either way, which is what makes the
        // comparison about the calls and not about bytes.
        println!(
            "\n  the plan's shape, ns a plan ({PLANS} plans a rep), 8 entries a run   runs   one Ranges   k x Simple   cheaper"
        );
        for runs in [2u32, 8, 32, 128, 256] {
            let segments = planned(runs, 8, visible);
            let pairs = Pairs::make(&source, &dest, &segments);
            let one = measure(&mut machine, bound, &|| {
                for _ in 0..PLANS {
                    pairs.call(&device);
                }
            })
            .expect("one CopyDescriptors a plan");
            let k = measure(&mut machine, bound, &|| {
                for _ in 0..PLANS {
                    copy(&device, Form::PerRun, &source, &dest, &segments);
                }
            })
            .expect("k CopyDescriptorsSimple a plan");
            println!(
                "                                                                    {:>4}   {:>10}   {:>10}   {}",
                runs,
                one.copy.ns_a_decision(PLANS),
                k.copy.ns_a_decision(PLANS),
                if one.copy.median() <= k.copy.median() { "Ranges" } else { "k calls" },
            );
        }

        // The marginals, and the number the planner's `GAP` is really made of: how many
        // unchanged entries one more run is worth.
        let span_points: Vec<(f64, f64)> =
            span.iter().map(|(volume, cell)| (f64::from(*volume), cell.copy.median())).collect();
        let (span_fixed, per_slot) = fit(&span_points);
        let range_points: Vec<(f64, f64)> = [1u32, 8, 64, 256]
            .iter()
            .map(|runs| {
                let cell = ranges.iter().find(|(key, _)| key == &(*runs, 8)).map(|(_, c)| c);
                (f64::from(*runs), cell.map(|c| c.copy.median()).unwrap_or(0.0))
            })
            .collect();
        let (range_fixed, per_run_us) = fit(&range_points);
        let call_points: Vec<(f64, f64)> = [1u32, 8, 64, 256]
            .iter()
            .map(|runs| {
                let cell = per_run.iter().find(|(key, _)| key == &(*runs, 1)).map(|(_, c)| c);
                (f64::from(*runs), cell.map(|c| c.copy.median()).unwrap_or(0.0))
            })
            .collect();
        let (call_fixed, per_call) = fit(&call_points);

        println!("\n  marginal costs, fitted least squares over the cells above:");
        println!("    one Simple of V entries:  {span_fixed:>7.2} us + {per_slot:>8.4} us an entry");
        println!("    one Ranges of N runs:     {range_fixed:>7.2} us + {per_run_us:>8.4} us a run (8 entries a run)");
        println!("    N Simple calls:           {call_fixed:>7.2} us + {per_call:>8.4} us a call (1 entry each)");
        if per_slot > 0.0 {
            println!(
                "    an unchanged entry is worth {:.4} us, a run {:.4} us: joining a gap of g entries \
                 pays while g < {:.1}",
                per_slot,
                per_run_us,
                per_run_us / per_slot,
            );
        } else {
            println!("    the per-entry slope is at or under the clock's resolution: no gap is worth a run");
        }
        println!("    the planner's GAP is {GAP}");

        // The first layer's shape, measured: a fresh table of about two hundred entries for each
        // draw, one `CopyDescriptors` each, 2,800 draws a frame. Forty table regions are cycled
        // because a heap of this size holds forty of them; what that misses is a cache the
        // first layer never had either.
        let regions = SLOTS / 200;
        let old = measure(&mut machine, bound, &|| {
            for draw in 0..2_800u32 {
                let first = (draw % regions) * 200;
                simple(&device, Segment::new(first, 200), &source, &dest);
            }
        })
        .expect("a first-layer frame");
        let per_draw = old.copy.median() / 2_800.0;
        println!(
            "\n  the first layer's frame, {regions} table regions cycled: 2,800 x Simple(200) = {:.1} us \
             median ({:.3} us a draw)",
            old.copy.median(),
            per_draw,
        );
        println!(
            "    the doc's 25 ns an entry would make one draw of 200 entries 5.00 us and a frame 14.0 ms; \
             measured here a draw is {per_draw:.3} us and a frame {:.2} ms",
            per_draw * 2_800.0 / 1_000.0,
        );

        // For scale only: the same bytes through a plain copy, warmed the same way. A descriptor
        // copy is not byte work on this driver, and this line is what says so — without it,
        // "86 ns an entry" reads like a memory number and invites the wrong fix.
        let bytes = SLOTS as usize * dest.step;
        let from = vec![0u8; bytes];
        let mut to = vec![0u8; bytes];
        let mut plain = Samples::default();
        for _ in 0..REPS {
            // SAFETY: two separate allocations of `bytes` each; the regions do not overlap.
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.as_mut_ptr(), bytes) };
        }
        for _ in 0..REPS {
            let began = Instant::now();
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.as_mut_ptr(), bytes) };
            plain.add(began.elapsed());
        }
        let gib = bytes as f64 / plain.median().max(f64::MIN_POSITIVE) / 1_000.0;
        println!(
            "    for scale: the same {} KiB through `copy_nonoverlapping` is {:.2} us median \
             ({gib:.1} GB/s), against {:.1} us through one Simple of the same {SLOTS} entries",
            bytes / 1024,
            plain.median(),
            table.copy.median(),
        );

        assert_eq!(
            still_there(&device),
            "present",
            "the device is still there -- a removed device would answer otherwise",
        );
    }

    println!();
    validation.drain("the end");
}
