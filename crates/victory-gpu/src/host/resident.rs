//! Whether new memory is mapped into the card's address space before anything can name it,
//! and the aside queue that waits for that.
//!
//! Moved out of `host.rs` verbatim when that file crossed the repository's size policy
//! (`policy::tests::repository_passes_policy`); nothing here changed in the move. The
//! parent's imports come in through `super::*`, and `host.rs` re-exports the names its
//! callers use (`mapped`, `not_resident`, `resident`, `resident_batch`).
//!
//! `VICTORY_RESIDENT_BATCH=1` moves the two calls a resource costs — `MakeResident` and
//! the wait for the mapping — from the thread that makes it to the submission that first
//! sends a list naming it, where all the resources a submission brought are made resident
//! with one call and waited for once ([`flush_resident`], [`resident_batch`]).

use super::*;

/// Whether new memory is made resident, and waited for, before anything can name it (on by
/// default; `VICTORY_WAIT_RESIDENT=0`: as before). A heap or resource of the default kind is
/// resident once it is made, but its mapping into the card's address space is work of the
/// system's that runs later: only lists sent after it wait for it. Lists sent before run on,
/// and read our descriptor heaps as they are: a slot that shows a texture in a new block is a
/// page fault for them until the block is mapped. The device losses of the night of
/// 2026-11-25 were that (run n08: the fault lay in a texture made in the same tenth of a
/// second, in a new block).
pub(super) fn wait_resident() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WAIT_RESIDENT").is_none_or(|v| v != "0"))
}

/// The flag memory is made with that [`resident`] waits for.
pub(crate) fn not_resident() -> D3D12_HEAP_FLAGS {
    if wait_resident() {
        // Counted for the card's memory line (`VICTORY_VRAM`): memory asked
        // to be mapped into the card's address space later, not now.
        #[cfg(feature = "diagnostics")]
        super::vram::made_not_resident();
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        D3D12_HEAP_FLAG_NONE
    }
}

/// A queue of its own that new memory is waited for with ([`mapped`]).
pub(super) struct Aside {
    queue: ID3D12CommandQueue,
    list: ID3D12CommandList,
    fence: ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    value: u64,
    _keep: (ID3D12CommandAllocator, [ID3D12Resource; 2]),
}
// SAFETY: D3D12 objects are free-threaded, the event is waited on by one
// thread at a time (the lock).
unsafe impl Send for Aside {}

/// New memory of the card is mapped into its address space when this
/// returns: a copy of a few bytes is sent to a queue of ours after the
/// memory was made, which the system starts only when all mappings asked
/// for so far are done, and waited for. (`MakeResident` came back before
/// that: run n11 was lost as n08 was with it alone.) Best done off a hot
/// path: a tenth of a millisecond to some.
///
/// Under `VICTORY_RESIDENT_BATCH` this is nothing: the memory of the resource
/// is not resident yet when its maker asks, and the flush before the next
/// submission makes it resident and waits there ([`super::flush_resident`]).
/// The wait at the maker would be a copy queue's round trip for nothing (47 of
/// them a second), and the safety of a list is the flush, not this.
pub(crate) fn mapped(device: &ID3D12Device) -> windows::core::Result<()> {
    if super::resident_batch() {
        return Ok(());
    }
    wait_mapped(device)
}

/// [`mapped`] itself: the wait, whichever switch is on. The flush that makes
/// the batch resident waits with this.
pub(super) fn wait_mapped(device: &ID3D12Device) -> windows::core::Result<()> {
    static ASIDE: Mutex<Option<Aside>> = Mutex::new(None);
    if !wait_resident() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let mut aside = ASIDE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: plain object creation; the objects the list names are kept.
    unsafe {
        if aside.is_none() {
            let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| -> windows::core::Result<ID3D12Resource> {
                let mut made: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    state,
                    None,
                    &mut made,
                )?;
                made.ok_or_else(windows::core::Error::empty)
            };
            let from = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
            let to = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.CopyBufferRegion(&to, 0, &from, 0, 16);
            list.Close()?;
            *aside = Some(Aside {
                queue,
                list: list.cast()?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                event: CreateEventW(None, false, false, None)?,
                value: 0,
                _keep: (allocator, [from, to]),
            });
        }
        let Some(a) = aside.as_mut() else { return Ok(()) };
        a.queue.ExecuteCommandLists(&[Some(a.list.clone())]);
        a.value += 1;
        a.queue.Signal(&a.fence, a.value)?;
        if a.fence.GetCompletedValue() < a.value {
            a.fence.SetEventOnCompletion(a.value, a.event)?;
            WaitForSingleObject(a.event, INFINITE);
        }
    }
    let us = started.elapsed().as_micros() as u64;
    // The wait for that mapping, for the card's memory line (`VICTORY_VRAM`).
    #[cfg(feature = "diagnostics")]
    super::vram::mapped_waited(us);
    MAPPED[0].fetch_add(1, Ordering::Relaxed);
    MAPPED[1].fetch_add(us, Ordering::Relaxed);
    MAPPED[2].fetch_max(us, Ordering::Relaxed);
    let n = MAPPED[0].load(Ordering::Relaxed);
    if n == 1 || n.is_multiple_of(200) {
        tracing::info!(
            "new card memory waited for until it is mapped (VICTORY_WAIT_RESIDENT=0: not), since the start: {n} times, {:.1} ms, the longest {:.1} ms",
            MAPPED[1].load(Ordering::Relaxed) as f64 / 1000.0,
            MAPPED[2].load(Ordering::Relaxed) as f64 / 1000.0
        );
    }
    Ok(())
}

/// Whether memory is made resident once for all that a submission brings
/// (`VICTORY_RESIDENT_BATCH=1`; off by default, and then as before: one
/// `MakeResident` and one wait for the mapping a resource).
///
/// With it on, [`resident`] only notes the object. The notes are flushed where a
/// submission sends its lists ([`flush_resident`]: `Host::submit` calls it before
/// every send path of a submission, and `Host::send_lists` before every send of
/// `host.rs`'s own): one `MakeResident` for the whole array, one wait for the
/// mapping of all of it. [`mapped`] is nothing then, as that wait is the flush's.
///
/// What it buys (the switch off, 240 s, 168 world seconds, the memory line): 4.8
/// `MakeResident` calls a frame (median; mean 6.9), 26.7 ms a second in the calls
/// (mean 36.7, longest 1.3–5.3 ms a call) and 12.4 ms a second waiting for the
/// mapping (47 waits a second) — 39.4 ms a second, or 3.9 ms a frame at this
/// run's 9.9 fps.
///
/// **It runs in the team's settings now, and buys less there than it did off
/// them** (t31, the standard set, 240 s a side, 4,828 and 4,822 draws a frame,
/// no device lost either side). The crashes t29 saw were three things: the 256 B
/// upload buffer of `neutral` (made resident here and now), the slot flips of
/// `VICTORY_SHOW_AFTER` (a flush now goes in before every descriptor this heap
/// writes — `descriptor::host::make_twinned`), and **heaps**, which are no longer
/// batched at all (a placed texture is named while its pooled block is handed
/// out; a page fault inside `texture 128x1 (in a block)` was a heap, DRED type 25).
///
/// What is left to batch in the world is small: **0.9 objects a frame**, all
/// buffers (10 a second; no textures, no heaps — the steady state makes none).
/// The calls that stay immediate are the CPU-visible upload and shared buffers,
/// which are copied from on queues of their own before any flush could cover
/// them. Measured, standard set: `MakeResident` 7.85 → 6.20 immediate calls a
/// frame plus 0.9 batched, the calls 3,597 → 2,847 + 744 µs a frame, the waits
/// 49 → 10 a second (1,141 → 231 µs a frame) — **4,738 → 3,460–3,920 µs a frame,
/// −17 % to −27 %** (the range is the frame count the per-second line leaves
/// uncertain), not the −48 % the `VICTORY_SHOW_AFTER=0` pair of t29 gave.
/// The frame time: an A/B run of 10 phases kept 2 pairs, ON − OFF median
/// −8.15 ms with a 95 % interval of [−14.40, 0.00] — **not separable from 0**.
pub(crate) fn resident_batch() -> bool {
    // A/B (`VICTORY_AB=<seconds>,VICTORY_RESIDENT_BATCH`): the switch moves
    // with the phases, so one run measures both sides in the same scene. The
    // bit is looked up once; the phase is an atomic load.
    #[cfg(all(windows, feature = "diagnostics"))]
    {
        static BIT: OnceLock<Option<u32>> = OnceLock::new();
        if let Some(bit) = BIT.get_or_init(|| crate::ab::bit("VICTORY_RESIDENT_BATCH")) {
            return crate::ab::on(*bit);
        }
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RESIDENT_BATCH").is_some_and(|v| v == "1"))
}

/// Memory made with [`not_resident`] and not yet made resident, for
/// [`flush_resident`]: what the submissions since the last flush brought.
static PENDING: Mutex<Vec<ID3D12Pageable>> = Mutex::new(Vec::new());

/// How many are on [`PENDING`], so a flush with none costs an atomic load and
/// not the lock — it is asked before every descriptor made and every send now.
static PENDING_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Makes resident all that was asked for since the last flush, with one call, and
/// waits once for the mapping of all of it ([`resident_batch`]). Called before a
/// submission sends its lists, and before a descriptor that names a resource is
/// written into a heap the card reads (`descriptor::host::make_twinned`): a list
/// can only name memory that was there when it was recorded, and a running list
/// reads the heap as it is now.
///
/// It runs even with [`resident_batch`] off: an A/B phase that turned the switch
/// off can leave what its last calls noted, and that must still be made resident.
pub(crate) fn flush_resident(device: &ID3D12Device) {
    if PENDING_LEN.load(Ordering::Acquire) == 0 {
        return;
    }
    let pending: Vec<Option<ID3D12Pageable>> = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        let taken = std::mem::take(&mut *pending);
        PENDING_LEN.fetch_sub(taken.len(), Ordering::AcqRel);
        taken.into_iter().map(Some).collect()
    };
    if pending.is_empty() {
        return;
    }
    let objects = pending.len();
    let started = std::time::Instant::now();
    // SAFETY: live heaps and resources of this device's.
    let made = unsafe { device.MakeResident(&pending) };
    let us = started.elapsed().as_micros() as u64;
    #[cfg(feature = "diagnostics")]
    super::vram::resident_batch(objects, us);
    if let Err(e) = made {
        tracing::warn!(error = %e, objects, "no memory made resident (a submission's at once)");
    }
    drop(pending);
    // The second half of the price, measured apart for the card's memory line
    // (`VICTORY_VRAM`): the waits are this one's, as [`mapped`] is nothing here.
    if let Err(e) = wait_mapped(device) {
        tracing::warn!(error = %e, "no wait for new memory to be mapped");
    }
}

impl Host {
    /// Sends lists to the direct queue, after making resident all that was made
    /// not resident since the last send: one `MakeResident` for the array and one
    /// wait for the mapping, instead of one of each a resource
    /// (`VICTORY_RESIDENT_BATCH`; with it off, [`flush_resident`] does nothing and
    /// this is the send it always was).
    pub(super) fn send_lists(&self, lists: impl AsRef<[Option<ID3D12CommandList>]>) {
        flush_resident(&self.device);
        // SAFETY: closed lists of this device's, sent on our queue.
        unsafe { self.queue.ExecuteCommandLists(lists.as_ref()) };
    }
}

/// New memory (made with [`not_resident`]) is resident when this returns.
pub(crate) fn resident(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    if !wait_resident() {
        return Ok(());
    }
    if resident_batch() {
        let object: ID3D12Pageable = object.cast()?;
        // A heap's placed resources are named by descriptors while the block it
        // is (a pooled block of texture memory) is handed out and reused, and
        // the card faults inside the block's range when it is not resident yet
        // (t31: 3 runs of 5, a page fault inside `texture 128x1 (in a block)`,
        // the DRED allocation a heap). A heap is a handful of calls a run, so it
        // is made resident here and now; only resources are kept for a flush.
        if kind_of(&object) == HEAP_KIND {
            return make_resident(device, &object);
        }
        // Kept for the flush before the next submission sends its lists
        // ([`flush_resident`]).
        #[cfg(feature = "diagnostics")]
        super::vram::resident_pending(kind_of(&object));
        PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(object);
        PENDING_LEN.fetch_add(1, Ordering::Release);
        return Ok(());
    }
    make_resident(device, object)
}

/// [`resident`] here and now, whatever `VICTORY_RESIDENT_BATCH` says. Memory the
/// CPU maps and writes ([`super::Host::upload_buffer`] and friends) is named by
/// copies on queues of their own (a 1×1 `neutral` copy among them) that no
/// submission's flush covers, so it is not kept for a flush.
pub(crate) fn resident_now(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    if !wait_resident() {
        return Ok(());
    }
    make_resident(device, object)
}

/// A buffer, a texture, or a heap, for [`kind_of`] and the card's memory line.
const BUFFER_KIND: usize = 0;
const TEXTURE_KIND: usize = 1;
const HEAP_KIND: usize = 2;

/// The kind of a pageable: a buffer, a texture, or a heap (not a resource).
fn kind_of(object: &ID3D12Pageable) -> usize {
    let Ok(resource) = object.cast::<ID3D12Resource>() else {
        return HEAP_KIND;
    };
    // SAFETY: a plain query on a live resource.
    let dimension = unsafe { resource.GetDesc() }.Dimension;
    if dimension.0 == D3D12_RESOURCE_DIMENSION_BUFFER.0 { BUFFER_KIND } else { TEXTURE_KIND }
}

/// [`resident`] itself: one `MakeResident`, and what the card's memory line
/// counts of it.
fn make_resident(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    let started = std::time::Instant::now();
    let object: ID3D12Pageable = object.cast()?;
    // Kept for the card's memory line (`VICTORY_VRAM`): the object this call
    // is for, which the call itself takes (a reference is one AddRef).
    #[cfg(feature = "diagnostics")]
    let noted = object.clone();
    // SAFETY: a live heap or resource of the device's.
    let made = unsafe { device.MakeResident(&[Some(object)]) };
    let us = started.elapsed().as_micros() as u64;
    // What this call cost and how many bytes it made resident, for the
    // card's memory line (`VICTORY_VRAM`).
    #[cfg(feature = "diagnostics")]
    super::vram::resident_returned(device, &noted, us);
    RESIDENT[0].fetch_add(1, Ordering::Relaxed);
    RESIDENT[1].fetch_add(us, Ordering::Relaxed);
    RESIDENT[2].fetch_max(us, Ordering::Relaxed);
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = RESIDENT[0].load(Ordering::Relaxed);
    if n >= 1000 * (SAID.load(Ordering::Relaxed) + 1) {
        SAID.store(n / 1000, Ordering::Relaxed);
        tracing::info!(
            "new memory waited for (VICTORY_WAIT_RESIDENT=0: not), since the start: {n} times, {:.1} ms, the longest {:.1} ms",
            RESIDENT[1].load(Ordering::Relaxed) as f64 / 1000.0,
            RESIDENT[2].load(Ordering::Relaxed) as f64 / 1000.0
        );
    }
    made
}

/// Times, microseconds and the longest of [`resident`].
static RESIDENT: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
