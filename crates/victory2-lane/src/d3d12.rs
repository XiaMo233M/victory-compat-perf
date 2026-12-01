//! The device behind the lane: a copy queue, one command list per in-flight slot, one fence.
//!
//! Everything in the parent module is a rule about *when* things happen; this is the thing
//! those rules are about. [`D3d12`] implements [`Backend`]:
//!
//! - `begin` records the frame's work on a copy list — one `CopyBufferRegion` per
//!   [`Frame::work`] entry, each entry a byte count — closes it, hands it to the queue, and
//!   signals a fence value of its own. It does **not** wait for the card: that is the whole
//!   point, and `tests/device.rs` puts a clock on it.
//! - `wait_one` blocks on the fence value of the **oldest** frame in flight and reports
//!   which frame that was. The lane calls it only when it is full.
//! - `finished` reads the fence without blocking and returns the frames the card has
//!   reached, oldest first.
//!
//! ## Why one allocator a frame
//!
//! A command allocator may not be reset while the card may still be executing a list
//! recorded from it, and a list may not be reset while the card may still be executing it.
//! One allocator and one list are kept for each in-flight slot, and a slot's `begin` waits
//! on the fence value that slot last signalled if the card has not reached it yet. With the
//! lane's capacity no larger than the slot count that wait never happens — it is the same
//! fact the lane enforces, checked at the fence, so that being handed more frames than the
//! lane allows is slow rather than wrong.
//!
//! ## The numbers this exists for
//!
//! `tests/device.rs` reports, per frame size, the microseconds `submit` took on the title's
//! thread and the microseconds the fence behind it took afterwards. The first is the hand-
//! over; the second is card time that the lane keeps off the title's thread.
//!
//! The shapes are `crates/victory2-dev/src/lib.rs` (`round_trip`, `frame_costs`) and
//! `crates/victory2-s1/src/lib.rs` (`Machine`): a buffer through `CreateCommittedResource`,
//! a persistent `Map` of an upload heap, a closed list reset per frame, one
//! `ExecuteCommandLists`, one fence, one event. A copy list carries no barrier, because
//! both resources are already in copy-compatible states.

use std::collections::VecDeque;

use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

use crate::{Backend, Frame};

/// A device on the first adapter at feature level 12.0.
pub fn device() -> windows::core::Result<ID3D12Device> {
    let mut made: Option<ID3D12Device> = None;
    // SAFETY: plain object creation with no adapter preference; the out parameter is a live
    // local, and a failure is reported rather than assumed away.
    let created = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut made) };
    created?;
    made.ok_or_else(windows::core::Error::empty)
}

/// The adapter's name, so that a reported number says which card produced it.
pub fn adapter_name() -> windows::core::Result<String> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, IDXGIAdapter, IDXGIFactory4, DXGI_CREATE_FACTORY_FLAGS,
    };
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

/// A buffer of the given size in the given heap, with no resource flags: a both-sides buffer
/// needs none.
pub(crate) fn buffer(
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

/// One in-flight slot: its own allocator and its own list, plus the fence value of the last
/// list recorded from them.
struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    value: u64,
}

/// A real [`Backend`]: a copy queue, `slots` command lists, and one fence.
pub struct D3d12 {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The source of every copy: written once on the CPU, read only by the card.
    up: ID3D12Resource,
    /// The destination: a read-back buffer, so that a copy really lands somewhere.
    down: ID3D12Resource,
    /// The largest copy this backend will record, in bytes; a larger `work` entry is cut
    /// down to it rather than refused, so that a frame is never silently dropped.
    bytes: u64,
    slots: Vec<Slot>,
    next: usize,
    /// The last fence value signalled.
    value: u64,
    /// Frames handed over and not yet accounted for: `(frame number, fence value)`.
    started: VecDeque<(u64, u64)>,
    /// The frames `wait_one` blocked for, in order: what the lane's own count must agree with.
    waited_for: Vec<u64>,
}

impl D3d12 {
    /// A backend with its own device, `bytes` of staging on each side, and `slots` lists.
    ///
    /// `slots` should be at least the lane's capacity; more is harmless, fewer only makes the
    /// slot wait in `begin` do the work the lane's capacity would have done.
    pub fn new(bytes: usize, slots: usize) -> windows::core::Result<Self> {
        let device = device()?;
        Self::on(&device, bytes, slots)
    }

    /// The same, on a device the caller keeps: one device can serve more than one lane.
    pub fn on(device: &ID3D12Device, bytes: usize, slots: usize) -> windows::core::Result<Self> {
        assert!(slots > 0, "a backend needs at least one command allocator");
        let size = bytes.max(1) as u64;
        // SAFETY: plain object creation; nothing is submitted until a frame closes its list.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            let up = buffer(device, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ, size)?;
            let down = buffer(device, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST, size)?;
            // (Written once, here: a copy of unwritten staging would move nothing and the
            // card would be finished before the fence could show it working.)
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            up.Map(0, None, Some(&mut at))?;
            std::ptr::write_bytes(at as *mut u8, 0x5a, size as usize);
            up.Unmap(0, None);
            let mut made = Vec::with_capacity(slots);
            for _ in 0..slots {
                let allocator: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                // (A fresh list is already recording, and `Reset` refuses a recording list;
                // every frame's `begin` starts from `Reset`, so it is closed here.)
                list.Close()?;
                made.push(Slot { allocator, list, value: 0 });
            }
            Ok(Self {
                queue,
                fence,
                event,
                up,
                down,
                bytes: size,
                slots: made,
                next: 0,
                value: 0,
                started: VecDeque::new(),
                waited_for: Vec::new(),
            })
        }
    }

    /// The fence value the card has reached: what `finished` reads without blocking.
    pub fn reached(&self) -> u64 {
        // SAFETY: a live fence, and the value is a plain read.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// The last fence value signalled: how many frames have been handed to the card.
    pub fn signalled(&self) -> u64 {
        self.value
    }

    /// The frames `wait_one` blocked for, oldest first. The lane's own count of waits must
    /// match this one for one.
    pub fn waited_for(&self) -> &[u64] {
        &self.waited_for
    }

    /// How many frames have been handed over and not yet taken back.
    pub fn in_flight(&self) -> usize {
        self.started.len()
    }

    /// Block until the card has reached the last value signalled: every frame handed over is
    /// finished. Does not take anything out of the lane's bookkeeping — `reap` does that.
    pub fn wait_all(&self) {
        if self.value > self.reached() {
            self.block_until(self.value);
        }
    }

    /// Block until frame `number` has finished, leaving it in the bookkeeping for `wait_one`
    /// or `finished` to report. What a test uses to time a frame's card work without the
    /// lane: the lane waits for the oldest frame, a test can name any.
    pub fn wait_for(&self, number: u64) {
        if let Some(&(_, value)) = self.started.iter().find(|(n, _)| *n == number) {
            if self.reached() < value {
                self.block_until(value);
            }
        }
    }

    /// Block until the card has reached `value`.
    fn block_until(&self, value: u64) {
        // SAFETY: one live fence and one live event, waited on after a signal is queued.
        unsafe {
            self.fence.SetEventOnCompletion(value, self.event).expect("an event on completion");
            let waited = WaitForSingleObject(self.event, INFINITE);
            assert_eq!(waited, WAIT_EVENT(0), "the fence for {value} did not signal");
        }
    }
}

impl Backend for D3d12 {
    fn begin(&mut self, frame: &Frame) {
        let slot = self.next;
        self.next = (self.next + 1) % self.slots.len();
        // (A slot's allocator and list may only be reset when the card is done with the list
        // recorded from them last time. With the lane's capacity no larger than the slot
        // count this never waits; it is checked so that a caller who hands over more frames
        // than that is slow rather than wrong.)
        let used = self.slots[slot].value;
        if used != 0 && self.reached() < used {
            self.block_until(used);
        }
        let allocator = self.slots[slot].allocator.clone();
        let list = self.slots[slot].list.clone();
        // SAFETY: the slot's own allocator and list, reset only after the card is done with
        // them; both resources outlive the submission, and every copy stays inside them.
        unsafe {
            allocator.Reset().expect("a command allocator reset");
            list.Reset(&allocator, None).expect("a command list reset");
            for item in &frame.work {
                let bytes = (*item).min(self.bytes);
                if bytes > 0 {
                    list.CopyBufferRegion(&self.down, 0, &self.up, 0, bytes);
                }
            }
            list.Close().expect("a command list close");
            let generic: ID3D12CommandList = list.cast().expect("a command list");
            self.queue.ExecuteCommandLists(&[Some(generic)]);
        }
        self.value += 1;
        // SAFETY: a live queue and a live fence; the value is this backend's own counter.
        unsafe { self.queue.Signal(&self.fence, self.value).expect("a fence signal") };
        self.slots[slot].value = self.value;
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

impl Drop for D3d12 {
    fn drop(&mut self) {
        // (Let the card finish before the event and the resources go: a bounded wait, so that
        // a lost device in a test fails there rather than hanging the run.)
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
