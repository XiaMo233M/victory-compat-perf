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
use std::time::Instant;

use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_EVENT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, GetProcessTimes, SwitchToThread,
    WaitForSingleObject, INFINITE,
};
use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;

use crate::d3d12::buffer;
use crate::{Backend, Frame};

/// How a thread waits for a fence value. Two shapes, because the wait is the one part of a
/// full window that is not ours to design away, and which shape it is decides whether the
/// card's completion reaches us as a wake or as a poll. (The third, which polls and observes
/// the wake beside it, is a diagnostic for pricing the second against the first.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitMode {
    /// `SetEventOnCompletion` + `WaitForSingleObject`: the thread is off the processor until
    /// the driver signals, so the cost is whatever the wake costs.
    Event,
    /// `GetCompletedValue` in a loop, spinning first and then handing the processor over
    /// (`SwitchToThread`, which is what the thread we wait for needs), and falling back to
    /// the event once the wait outlasts the policy's patience.
    Poll,
    /// `Poll`, with the event armed as well but only *observed* after the value was seen: the
    /// wait itself is the poll's, and the distance between the two prices the wake. A
    /// diagnostic — it pays for a driver call the poll would not need.
    PollProbingEvent,
}

/// The poll's shape: how long to spin, and when to stop asking altogether.
///
/// The default is shaped by what the wait is for. A fence that is about to be signalled is
/// worth a few microseconds of spinning. A wait of a whole card frame is not: the thread that
/// will move the value is *our* recording thread, so the useful thing to do is give the
/// processor away (`SwitchToThread`) while still reading the value — a spin would fight that
/// thread for its core. And a wait past the policy's patience is a wait no poll should pay
/// for, so it goes back to the event.
#[derive(Clone, Copy, Debug)]
pub struct PollPolicy {
    /// Spin (`spin_loop`) for this long before handing the processor over.
    pub spin_ns: u64,
    /// Stop reading the value and take the event's way after this long.
    pub fallback_ns: u64,
}

impl Default for PollPolicy {
    fn default() -> Self {
        Self { spin_ns: 30_000, fallback_ns: 4_000_000 }
    }
}

/// How the title's thread waits for one completion, mode and poll shape together.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wait {
    pub mode: WaitMode,
    pub policy: PollPolicy,
}

impl Default for WaitMode {
    fn default() -> Self {
        Self::Event
    }
}

/// What a wait cost, measured by the wait itself. Printed, never asserted: a threshold on a
/// wall clock goes red on a busy machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct WaitCost {
    /// `SetEventOnCompletion`, before anything is waited for.
    pub arm_ns: u64,
    /// The waiting itself: `WaitForSingleObject`, or the poll up to the read that saw the
    /// value. (For a poll this is the value becoming *visible*, not the card finishing.)
    pub wait_ns: u64,
    /// Reads of the value.
    pub polls: u64,
    /// Times the processor was handed over (`SwitchToThread`).
    pub yields: u64,
    /// Whether the policy's patience ran out and the event did the rest.
    pub fell_back: bool,
    /// Cycles this thread ran during the whole wait: a wait off the processor has none.
    pub cycles: u64,
    /// [`WaitMode::PollProbingEvent`] only: how long after the value was visible the event
    /// was signalled. Zero when the event was already signalled.
    pub event_latency_ns: u64,
    /// [`WaitMode::PollProbingEvent`] only: whether the event was seen at all.
    pub event_signalled: bool,
}

/// The cycles this thread has run, kernel and user together, or 0 when the platform will not
/// say. The point is telling "not running" from "running and slow": a stretch with wall time
/// and no cycles is a stretch off the processor.
pub fn thread_cycles() -> u64 {
    let mut cycles = 0u64;
    // SAFETY: a pseudo-handle to this thread, and a live local for the out parameter.
    let asked = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
    if asked.is_ok() { cycles } else { 0 }
}

/// This process's processor time, kernel and user together, in 100 ns units: what a run
/// cost the machine rather than what it cost the wall clock.
pub fn process_cpu_100ns() -> u64 {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: the pseudo-handle of this process, and four live locals for the out parameters.
    let asked = unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user)
    };
    if asked.is_err() {
        return 0;
    }
    let ticks = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
    ticks(kernel) + ticks(user)
}

/// Cycles this thread runs in a nanosecond of wall clock, measured here rather than assumed
/// (a processor whose clock is not the wall clock's makes cycles unreadable as time).
pub fn cycles_per_ns() -> f64 {
    let before = thread_cycles();
    let started = Instant::now();
    let mut turns = 0u64;
    while started.elapsed().as_micros() < 5_000 {
        turns = turns.wrapping_add(1);
        std::hint::spin_loop();
    }
    let spent = started.elapsed().as_nanos().max(1) as f64;
    let cycles = thread_cycles().saturating_sub(before) as f64;
    // (`turns` only exists so that the loop is not optimised into nothing.)
    if turns == 0 { 0.0 } else { cycles / spent }
}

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

    /// Wait for `value` the way `wait` says, and report what the wait cost.
    ///
    /// The two ways are not two implementations of the same thing: the event is a wake the
    /// driver performs, and the poll is one the thread performs. What separates their costs
    /// is the subject of `tests/end_to_end.rs`.
    pub fn wait_as(&self, value: u64, wait: &Wait) -> WaitCost {
        let mut cost = WaitCost::default();
        let before = thread_cycles();
        match wait.mode {
            WaitMode::Event => {
                let armed = Instant::now();
                // SAFETY: a live fence and this handle's own event.
                unsafe {
                    self.fence.SetEventOnCompletion(value, self.event).expect("an event on completion");
                }
                cost.arm_ns = nanos(armed, Instant::now());
                let waited = Instant::now();
                // SAFETY: the event was armed for this value immediately above.
                let signalled = unsafe { WaitForSingleObject(self.event, INFINITE) };
                cost.wait_ns = nanos(waited, Instant::now());
                assert_eq!(signalled, WAIT_EVENT(0), "the fence for {value} did not signal");
            }
            WaitMode::Poll => self.poll_until(value, false, &wait.policy, &mut cost),
            WaitMode::PollProbingEvent => self.poll_until(value, true, &wait.policy, &mut cost),
        }
        cost.cycles = thread_cycles().saturating_sub(before);
        cost
    }

    /// The value, asked for in a loop. See [`PollPolicy`] for the shape and why.
    fn poll_until(&self, value: u64, probe_event: bool, policy: &PollPolicy, cost: &mut WaitCost) {
        if probe_event {
            let armed = Instant::now();
            // SAFETY: a live fence and this handle's own event, armed before the value is
            // read so that the wake can be priced and not decided by it.
            unsafe {
                self.fence.SetEventOnCompletion(value, self.event).expect("an event on completion");
            }
            cost.arm_ns = nanos(armed, Instant::now());
        }
        let started = Instant::now();
        loop {
            cost.polls += 1;
            if self.reached() >= value {
                break;
            }
            let spending = started.elapsed().as_nanos() as u64;
            if spending < policy.spin_ns {
                std::hint::spin_loop();
            } else if spending < policy.fallback_ns {
                // (Hand the processor over: the thread this waits for is the one that has to
                // run to make the value move, and it is not on another core for free.)
                cost.yields += 1;
                // SAFETY: no state is touched; yielding the rest of the slice is always
                // allowed, and there is no other correct thing to do here.
                unsafe {
                    let _ = SwitchToThread();
                }
            } else {
                // (Past the policy's patience: a core spent polling a wait this long is worth
                // more than the wake it would save.)
                cost.fell_back = true;
                self.wait_for_event(value);
                cost.wait_ns = nanos(started, Instant::now());
                return;
            }
        }
        cost.wait_ns = nanos(started, Instant::now());
        if probe_event {
            // (The value is visible. How much later does the event the fence promises get
            // signalled? Asked without a timeout, because a timeout would round the answer to
            // whole milliseconds, and this answer is expected in microseconds.)
            let seen = Instant::now();
            loop {
                // SAFETY: this handle's own event, asked without blocking.
                let looked = unsafe { WaitForSingleObject(self.event, 0) };
                if looked == WAIT_EVENT(0) {
                    cost.event_signalled = true;
                    break;
                }
                if seen.elapsed().as_millis() > 1_000 {
                    break;
                }
            }
            cost.event_latency_ns = nanos(seen, Instant::now());
        }
    }

    /// The event's way, for the poll's fall-back.
    fn wait_for_event(&self, value: u64) {
        // SAFETY: a live fence and this handle's own event.
        unsafe {
            self.fence.SetEventOnCompletion(value, self.event).expect("an event on completion");
            let signalled = WaitForSingleObject(self.event, INFINITE);
            assert_eq!(signalled, WAIT_EVENT(0), "the fence for {value} did not signal");
        }
    }
}

/// The nanoseconds between two readings of the same clock.
fn nanos(from: Instant, to: Instant) -> u64 {
    to.saturating_duration_since(from).as_nanos() as u64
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
