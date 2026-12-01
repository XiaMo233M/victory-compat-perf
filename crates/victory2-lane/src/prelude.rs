//! The frame's own prelude as the work a lane hands over: S1's page upload, on a real queue.
//!
//! `crates/victory2-s1` uploads a frame with one list: two barriers around one
//! `CopyBufferRegion` per dirty run, into a resource that lives in video memory in
//! `NON_PIXEL_SHADER_RESOURCE` (design §3.1, `docs/victory2/s1-design.md` §6). This is that
//! shape as a [`Backend`], so that the lane's numbers are a frame's numbers and not a
//! stand-in copy between two buffers.
//!
//! A [`Frame`]'s work is interpreted here as **the 4 KiB pages the title wrote this frame**,
//! one entry a page index — which is v0's page list, declared by the caller until the write
//! watch exists. `begin` does what S1's resident does for those pages:
//!
//! 1. the layer's own memcpy, the pages from the title's memory into the staging mapping;
//! 2. one list per frame: barrier to `COPY_DEST`, one `CopyBufferRegion` a page, barrier back;
//! 3. close, `ExecuteCommandLists`, `Signal` — and no wait, which is the whole point.
//!
//! ## Why the numbers this backend produces are worth reading
//!
//! Recorded work is the part the first layer does on the title's thread. Here it is done on
//! whichever thread calls [`Backend::begin`], and `tests/end_to_end.rs` puts it on the service
//! thread on purpose: the title's thread should only hand a description over.
//!
//! The device shapes are `victory2-dev`'s `round_trip` and `victory2-s1`'s `Resident`/`Machine`,
//! which already compile: a buffer through `CreateCommittedResource` with the six arguments,
//! a persistent `Map` of an upload heap, a list closed once at creation and reset per frame,
//! one fence and one event. A `DIRECT` queue, not a copy queue: the prelude carries a
//! transition, and a copy list refuses one (see `bench-shapes.md`, "S1 v0").

use std::collections::VecDeque;

use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

use crate::d3d12::buffer;
use crate::{Backend, Frame};

/// The unit a page is in S1's page upload, in bytes.
pub const PAGE: u64 = 4096;

/// A barrier that moves `resource` from one state to another, every subresource. (The field is
/// `ManuallyDrop` in this `windows` version; the call consumes the description, and the
/// resource outlives it either way.)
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
                pResource: std::mem::ManuallyDrop::new(Some(<ID3D12Resource as Clone>::clone(resource))),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    }
}

/// One in-flight slot: its own allocator and its own list, and the fence value it last got.
struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    value: u64,
}

/// A handle to the backend's fence, for a thread that must wait for a frame but must not wait
/// for the backend's lock: the title's thread. Its own event, so two threads can wait at once.
pub struct FenceHandle {
    fence: ID3D12Fence,
    event: HANDLE,
}

// SAFETY: a D3D12 fence and an event handle are both usable from more than one thread, and
// nothing in this struct is borrowed. Sending it hands the title's thread the ability to wait
// on the same fence the service thread signals; that is exactly what it is for.
unsafe impl Send for FenceHandle {}
unsafe impl Sync for FenceHandle {}

impl FenceHandle {
    /// Block until the card has reached `value`: one frame's work is done.
    pub fn wait(&self, value: u64) {
        // SAFETY: a live fence and this handle's own event.
        unsafe {
            self.fence.SetEventOnCompletion(value, self.event).expect("an event on completion");
            let waited = WaitForSingleObject(self.event, INFINITE);
            assert_eq!(waited, WAIT_EVENT(0), "the fence for {value} did not signal");
        }
    }

    /// The value the card has reached, without blocking.
    pub fn reached(&self) -> u64 {
        // SAFETY: a live fence, and this is a plain read.
        unsafe { self.fence.GetCompletedValue() }
    }
}

impl Drop for FenceHandle {
    fn drop(&mut self) {
        // SAFETY: this handle's own event, closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// S1's page upload as a [`Backend`]: one resident in video memory, one staging buffer, one
/// list a frame, one fence.
pub struct Prelude {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The resource the prelude writes: video memory, in the state the draws want.
    resident: ID3D12Resource,
    /// The staging buffer the prelude reads: an upload heap with a mapping kept for its life.
    staging: ID3D12Resource,
    staged: *mut u8,
    /// The title's own bytes for this resident, as a stand-in for the title's memory.
    title: Vec<u8>,
    bytes: u64,
    slots: Vec<Slot>,
    next: usize,
    value: u64,
    started: VecDeque<(u64, u64)>,
    waited_for: Vec<u64>,
    /// The pages recorded into preludes so far, and the bytes memcpy'd into staging.
    pages: u64,
    written: u64,
}

// SAFETY: the backend is owned by one thread at a time; the raw pointer is the staging buffer's
// persistent mapping, which the card reads only from lists recorded against the same buffer.
unsafe impl Send for Prelude {}

impl Prelude {
    /// The resident, the staging buffer and the machinery: `bytes` of each, `slots` lists.
    pub fn new(device: &ID3D12Device, bytes: usize, slots: usize) -> windows::core::Result<Self> {
        assert!(slots > 0, "a backend needs at least one command allocator");
        let size = (bytes as u64).max(PAGE);
        // SAFETY: plain object creation; nothing is submitted until a frame closes its list.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            let resident = buffer(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                size,
            )?;
            let staging = buffer(device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, size)?;
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            staging.Map(0, None, Some(&mut at))?;
            let staged = at as *mut u8;
            // (The title's bytes, and a first copy of them into staging: a prelude that moved
            // zeros would still take the card the same time, but the bytes would prove nothing.)
            let title: Vec<u8> = (0..size).map(|i| (i as u8) ^ 0x5a).collect();
            std::ptr::copy_nonoverlapping(title.as_ptr(), staged, size as usize);
            let mut made = Vec::with_capacity(slots);
            for _ in 0..slots {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                // (A fresh list is already recording, and `Reset` refuses a recording list.)
                list.Close()?;
                made.push(Slot { allocator, list, value: 0 });
            }
            Ok(Self {
                device: device.clone(),
                queue,
                fence,
                event,
                resident,
                staging,
                staged,
                title,
                bytes: size,
                slots: made,
                next: 0,
                value: 0,
                started: VecDeque::new(),
                waited_for: Vec::new(),
                pages: 0,
                written: 0,
            })
        }
    }

    /// The resident's length, in bytes.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// A handle the title's thread can wait on without touching this backend.
    pub fn fence_handle(&self) -> windows::core::Result<FenceHandle> {
        let event = unsafe { CreateEventW(None, false, false, None)? };
        Ok(FenceHandle { fence: self.fence.clone(), event })
    }

    /// The fence value the frame `number` was given, if it is still in flight.
    pub fn value_of(&self, number: u64) -> Option<u64> {
        self.started.iter().find(|(n, _)| *n == number).map(|(_, value)| *value)
    }

    /// The fence value the card has reached.
    pub fn reached(&self) -> u64 {
        // SAFETY: a live fence, and this is a plain read.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// The last fence value signalled.
    pub fn signalled(&self) -> u64 {
        self.value
    }

    /// `(pages, bytes)` recorded into preludes so far.
    pub fn recorded(&self) -> (u64, u64) {
        (self.pages, self.written)
    }

    /// The pages `wait_one` blocked for, oldest first.
    pub fn waited_for(&self) -> &[u64] {
        &self.waited_for
    }

    /// Block until the card has reached the last value signalled.
    pub fn wait_all(&self) {
        if self.value > self.reached() {
            self.block_until(self.value);
        }
    }

    /// Block until frame `number` has finished, leaving it in the bookkeeping.
    pub fn wait_for(&self, number: u64) {
        if let Some(value) = self.value_of(number) {
            if self.reached() < value {
                self.block_until(value);
            }
        }
    }

    fn block_until(&self, value: u64) {
        // SAFETY: one live fence and one live event, waited on after a signal is queued.
        unsafe {
            self.fence.SetEventOnCompletion(value, self.event).expect("an event on completion");
            assert_eq!(WaitForSingleObject(self.event, INFINITE), WAIT_EVENT(0), "the fence did not signal");
        }
    }

    /// Read `pages` back out of the resident and hand them over in the order asked: the check
    /// that a prelude moved the title's bytes and not somebody else's.
    ///
    /// Only safe to call when the backend is idle; the lane is idle at the end of a run.
    pub fn read_pages(&mut self, pages: &[u64]) -> windows::core::Result<Vec<u8>> {
        let len = (pages.len() as u64) * PAGE;
        if len == 0 {
            return Ok(Vec::new());
        }
        self.wait_all();
        let down = buffer(&self.device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, len)?;
        let allocator = self.slots[0].allocator.clone();
        let list = self.slots[0].list.clone();
        // SAFETY: the backend is idle, both resources are sized for these copies, and the list
        // is reset and closed around them.
        unsafe {
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            list.ResourceBarrier(&[transition(
                &self.resident,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            for (i, page) in pages.iter().enumerate() {
                list.CopyBufferRegion(&down, i as u64 * PAGE, &self.resident, page * PAGE, PAGE);
            }
            list.ResourceBarrier(&[transition(
                &self.resident,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            list.Close()?;
            let generic: ID3D12CommandList = list.cast()?;
            self.queue.ExecuteCommandLists(&[Some(generic)]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            self.block_until(self.value);
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            down.Map(0, None, Some(&mut at))?;
            let mut back = vec![0u8; len as usize];
            std::ptr::copy_nonoverlapping(at as *const u8, back.as_mut_ptr(), len as usize);
            down.Unmap(0, None);
            Ok(back)
        }
    }

    /// The title's own bytes for a page, for a comparison against what the card holds.
    pub fn title_page(&self, page: u64) -> &[u8] {
        let at = page * PAGE;
        &self.title[at as usize..(at + PAGE) as usize]
    }
}

impl Backend for Prelude {
    fn begin(&mut self, frame: &Frame) {
        let slot = self.next;
        self.next = (self.next + 1) % self.slots.len();
        // (A slot's allocator and list may only be reset when the card is done with them.)
        let used = self.slots[slot].value;
        if used != 0 && self.reached() < used {
            self.block_until(used);
        }
        // The layer's own memcpy: the pages the title wrote, into the staging mapping. This is
        // S1's `memcpy` step, and it is the part the title's thread must never do.
        let mut written = 0u64;
        for page in &frame.work {
            let at = page.saturating_mul(PAGE);
            if at + PAGE <= self.bytes {
                // SAFETY: the page is inside both the title's buffer and the staging mapping,
                // both `bytes` long, and no copy out of staging is in flight (each begin is
                // preceded by the slot's fence check).
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.title.as_ptr().add(at as usize),
                        self.staged.add(at as usize),
                        PAGE as usize,
                    );
                }
                written += PAGE;
            }
        }
        let allocator = self.slots[slot].allocator.clone();
        let list = self.slots[slot].list.clone();
        // SAFETY: the slot's own allocator and list; the resources outlive the submission and
        // every page is inside both of them.
        unsafe {
            allocator.Reset().expect("a command allocator reset");
            list.Reset(&allocator, None).expect("a command list reset");
            if !frame.work.is_empty() {
                list.ResourceBarrier(&[transition(
                    &self.resident,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                for page in &frame.work {
                    let at = page.saturating_mul(PAGE);
                    if at + PAGE <= self.bytes {
                        list.CopyBufferRegion(&self.resident, at, &self.staging, at, PAGE);
                    }
                }
                list.ResourceBarrier(&[transition(
                    &self.resident,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
            list.Close().expect("a command list close");
            let generic: ID3D12CommandList = list.cast().expect("a command list");
            self.queue.ExecuteCommandLists(&[Some(generic)]);
        }
        self.value += 1;
        // SAFETY: a live queue and a live fence; the value is this backend's own counter.
        unsafe { self.queue.Signal(&self.fence, self.value).expect("a fence signal") };
        self.slots[slot].value = self.value;
        self.pages += frame.work.len() as u64;
        self.written += written;
        self.started.push_back((frame.number, self.value));
    }

    fn wait_one(&mut self) -> u64 {
        let Some(&(number, value)) = self.started.front() else {
            return 0;
        };
        if self.reached() < value {
            self.block_until(value);
        }
        self.started.pop_front();
        self.waited_for.push(number);
        number
    }

    fn finished(&mut self) -> Vec<u64> {
        let reached = self.reached();
        let mut out = Vec::new();
        while let Some(&(number, value)) = self.started.front() {
            if value > reached {
                break;
            }
            out.push(number);
            self.started.pop_front();
        }
        out
    }
}

impl Drop for Prelude {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own and is closed once; the fence is live.
        unsafe {
            if self.value > self.reached() {
                let _ = self.fence.SetEventOnCompletion(self.value, self.event);
                let _ = WaitForSingleObject(self.event, 5_000);
            }
            let _ = CloseHandle(self.event);
        }
    }
}
