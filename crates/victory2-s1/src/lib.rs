//! S1 v0: one resource in video memory, written by the title, updated by a page upload.
//!
//! The design is `docs/victory2/s1-design.md`, and the section this crate is built from is
//! §6, "the smallest version that runs". The shape is: the resource is created **once**, in
//! video memory; the title keeps writing its own memory; once a frame we ask which 4 KiB
//! pages the title wrote, copy only those into the resource, and let the card read it. There
//! is no CPU-side copy of the title's bytes, so there is nothing to refresh and nothing to
//! diff dword by dword.
//!
//! What v0 deliberately does not do (§6.3): no lane and no frame read set, no gap joining, no
//! whole-resource threshold beyond creation, no textures (buffers only), no multiple frames in
//! flight, no staging ring, and no fallback switch beyond `whole`. One resource, one page, one
//! copy, one test.
//!
//! The dirty pages are **declared by the caller** in v0 — the test declares the page it wrote.
//! The write watch that reports them from the kernel (§2.1: one `GetWriteWatch` per watched
//! reservation, then a merge walk) is the next step, and [`Pages`] is the seam it drops into:
//! the watch produces the same ascending, deduplicated page list a declared one is.
//!
//! The switch ([`Switches`], `VICTORY2_S1_UPLOAD`) is **off** by default. With it off the
//! frame copies the whole resident and reads no page list at all — the behaviour of the first
//! layer's stage today. Nothing else in the repository calls this crate, so off means exactly
//! that and nothing more.
//!
//! `VICTORY2_S1_WATCH=1` replaces the declared list with the kernel's own answer
//! ([`Watch`], §2.1). It is a second switch and off by default too: with it off the caller's
//! declaration is what the frame reads, exactly as before.

// The kernel's write watch: the source the design's §2.1 names, and the calls that answer §8
// item 6 (is the title's own memory watchable?) with the kernel's own codes.
pub mod watch;
pub use watch::Watch;

// ---------------------------------------------------------------------------------
// The rules, with no device in them: what one resident's page list becomes this frame.
// ---------------------------------------------------------------------------------

/// The unit the kernel's write watch answers in, and the unit v0 copies (§2.2).
pub const PAGE: u64 = 4096;

/// `plan()` answers [`Upload::Whole`] at or above this fraction of the resource: the same
/// 3/4 threshold `victory2-desc` uses for descriptor tables (§3.4). It also caps the page
/// rounding at the resource's own size.
pub const WHOLE_ABOVE_NUM: u64 = 3;
/// The denominator of the same fraction.
pub const WHOLE_ABOVE_DEN: u64 = 4;

/// The pages of one resident that this frame's ask reported, as the source reported them.
///
/// `base_page` is the resident's first page in the reservation the pages are numbered in, so
/// a page list taken once per reservation can be handed to each resident in it. A page past
/// the resident's end is clipped away by [`plan`], not here: this type only carries what the
/// source said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pages {
    base_page: u64,
    pages: Vec<u64>,
}

impl Pages {
    /// The pages `pages` (reservation-relative) seen from a resident that starts at
    /// `base_page`. Sorted and deduplicated, because a declared list and a watched list must
    /// be the same thing to everything downstream — the kernel's answer is already both, and
    /// doing it again costs one sort of a list that is short by construction.
    pub fn new(base_page: u64, pages: Vec<u64>) -> Self {
        let mut pages = pages;
        pages.sort_unstable();
        pages.dedup();
        Self { base_page, pages }
    }

    /// Nothing was written: the frame has nothing to send.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The pages that hold the bytes `ranges` name, in the reservation's numbering: a
    /// caller that knows its dirty bytes as `(offset, end)` ranges — the first layer's dword
    /// diff — arrives at the same page list a caller that is told the pages has (the kernel's
    /// watch, §2.1), so that one plan serves both.
    ///
    /// `base_page` is the resident's first page in the reservation the pages are numbered in,
    /// so offset `at` of the resident is page `base_page + at / PAGE`. A range is read as the
    /// pages its bytes lie in — `from / PAGE` to `(to - 1) / PAGE` — never fewer; an empty
    /// range names none. The bytes between two ranges that share a page go up with the page:
    /// that is the unit's cost, and why the caller weighs it (§3.4, and the counter the first
    /// layer prints beside its old path's bytes).
    pub fn from_ranges(base_page: u64, ranges: &[(usize, usize)]) -> Self {
        let mut pages: Vec<u64> = Vec::with_capacity(ranges.len());
        for &(from, to) in ranges {
            if from >= to {
                continue;
            }
            // (A page count of the bytes, not of the range: the last page of a range that
            // ends on a page boundary is the one before it.)
            let first = (from as u64) / PAGE;
            let last = ((to as u64) - 1) / PAGE;
            for page in first..=last {
                pages.push(base_page + page);
            }
        }
        // (Sorted and deduplicated here, so that a range list out of order, or two ranges
        // in one page, is the page list the kernel's own answer would be: what `runs` and
        // `clipped` walk has to be ascending and without repeats.)
        Self::new(base_page, pages)
    }

    /// Did the ask report anything at all?
    pub fn any(&self) -> bool {
        !self.pages.is_empty()
    }

    /// How many pages the ask reported, after deduplication.
    pub fn count(&self) -> usize {
        self.pages.len()
    }

    /// The page numbers themselves, ascending.
    pub fn pages(&self) -> &[u64] {
        &self.pages
    }

    /// The dirty pages as `(offset, len)` runs in bytes, relative to the resident's start,
    /// ascending, adjacent pages merged (§3.1: one `CopyBufferRegion` per merged run).
    ///
    /// A page is `[page * PAGE, page * PAGE + PAGE)`; a page before `base_page` is dropped,
    /// because it belongs to an earlier resident in the same reservation. Runs are not
    /// clipped to the resource's length here — [`plan`] does that, because only it knows the
    /// length.
    pub fn runs(&self) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::with_capacity(self.pages.len());
        for &page in &self.pages {
            let Some(index) = page.checked_sub(self.base_page) else {
                continue;
            };
            let offset = index.saturating_mul(PAGE);
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == offset => last.1 += PAGE,
                _ => runs.push((offset, PAGE)),
            }
        }
        runs
    }

    /// The same runs, clipped to a resident `len` bytes long: a page past the end is dropped
    /// and the last page of a resource whose length is not a page multiple is shortened. Both
    /// remain 4-byte aligned, which is what `CopyBufferRegion` wants (§2.1, §8 item 5).
    pub fn clipped(&self, len: u64) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        for (offset, bytes) in self.runs() {
            if offset >= len {
                continue;
            }
            let end = offset.saturating_add(bytes).min(len);
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == offset => last.1 = end - last.0,
                _ => runs.push((offset, end - offset)),
            }
        }
        runs
    }
}

/// What to send for one resident this frame (§2.1, §3.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Upload {
    /// Nothing was written: record nothing, copy nothing.
    Nothing,
    /// These `(offset, len)` runs, one `CopyBufferRegion` each, in bytes from the resident's
    /// start, ascending and merged.
    Runs(Vec<(u64, u64)>),
    /// The whole resident: it was just created, most of it was written, or the caller asked
    /// for `VICTORY2_UPLOAD=whole`.
    Whole,
}

impl Upload {
    /// The bytes this frame sends.
    pub fn bytes(&self, resident_len: u64) -> u64 {
        match self {
            Self::Nothing => 0,
            Self::Runs(runs) => runs.iter().map(|(_, bytes)| *bytes).sum(),
            Self::Whole => resident_len,
        }
    }

    /// The runs to record, `Whole` being one run over the resource.
    pub fn runs(&self, resident_len: u64) -> Vec<(u64, u64)> {
        match self {
            Self::Nothing => Vec::new(),
            Self::Runs(runs) => runs.clone(),
            Self::Whole if resident_len > 0 => vec![(0, resident_len)],
            Self::Whole => Vec::new(),
        }
    }

    /// A short name, for the printed line.
    pub fn named(&self) -> &'static str {
        match self {
            Self::Nothing => "nothing",
            Self::Runs(_) => "runs",
            Self::Whole => "whole",
        }
    }
}

/// What this frame should send: the page list, the resident's length, the threshold of §3.4.
pub fn plan(resident_len: u64, dirty: &Pages) -> Upload {
    if resident_len == 0 || !dirty.any() {
        return Upload::Nothing;
    }
    let runs = dirty.clipped(resident_len);
    if runs.is_empty() {
        return Upload::Nothing;
    }
    let sent: u64 = runs.iter().map(|(_, bytes)| *bytes).sum();
    // (Whole at 3/4: above that, many single copies cost more than one range copy, and the
    // page rounding can never inflate past the resource itself.)
    if sent.saturating_mul(WHOLE_ABOVE_DEN) >= resident_len.saturating_mul(WHOLE_ABOVE_NUM) {
        Upload::Whole
    } else {
        Upload::Runs(runs)
    }
}

// ---------------------------------------------------------------------------------
// The switches. Off by default, and the only fallback v0 has is `whole` (§5.4, §6.3).
// ---------------------------------------------------------------------------------

/// `VICTORY2_S1_UPLOAD=1`: upload the pages the title wrote instead of the whole resident.
/// **Off** unless asked, so an unset environment leaves the stage's behaviour alone.
pub const SWITCH: &str = "VICTORY2_S1_UPLOAD";
/// `VICTORY2_UPLOAD=whole`: one run over the whole resident, whatever the pages say.
pub const WHOLE_SWITCH: &str = "VICTORY2_UPLOAD";
/// `VICTORY2_VERIFY_DROP=1`: do not record the frame's runs, so a byte comparison must fail
/// at the page they would have carried (§6.1 step 6 — a check that cannot fail is not one).
pub const DROP_SWITCH: &str = "VICTORY2_VERIFY_DROP";
/// `VICTORY2_S1_WATCH=1`: the dirty pages are the kernel's answer ([`Watch::take`], §2.1) and not
/// the caller's declaration. **Off** unless asked; a title range whose ask fails goes whole (§2.4).
pub const WATCH_SWITCH: &str = "VICTORY2_S1_WATCH";

/// The three switches v0 has, as values, so that a test names them instead of the environment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    /// Upload the dirty pages rather than the whole resident.
    pub upload_pages: bool,
    /// One run over the whole resident, dirty pages or not.
    pub whole: bool,
    /// Record the runs but do not send them: the falsified run of §6.1.
    pub drop_runs: bool,
    /// Take the dirty pages from the kernel's watch instead of the caller's declaration (§2.1).
    pub watch_pages: bool,
}

impl Switches {
    /// Every switch off: the frame copies the whole resident, which is the stage's
    /// behaviour today.
    pub fn off() -> Self {
        Self::default()
    }

    /// The dirty-page upload, as the test runs it.
    pub fn pages() -> Self {
        Self { upload_pages: true, ..Self::default() }
    }

    /// The dirty pages from the kernel's watch, as the watched test runs them.
    pub fn watched() -> Self {
        Self { upload_pages: true, watch_pages: true, ..Self::default() }
    }

    /// Read the three environment variables from [`Switches::off`]: a variable that is not
    /// exactly `1` (or `whole` for `VICTORY2_UPLOAD`) leaves its switch off.
    pub fn from_env() -> Self {
        let on = |name: &str| std::env::var(name).is_ok_and(|value| value.trim() == "1");
        Self {
            upload_pages: on(SWITCH),
            whole: std::env::var(WHOLE_SWITCH).is_ok_and(|value| value.trim() == "whole"),
            drop_runs: on(DROP_SWITCH),
            watch_pages: on(WATCH_SWITCH),
        }
    }
}

// ---------------------------------------------------------------------------------
// The device half: one resource in video memory, one staging buffer, one prelude list a
// frame. The shapes are copied from `crates/victory2-dev/src/lib.rs` (`round_trip`, the
// `CopyMachine` beside it), which is code that already compiles on this machine: a buffer
// through `CreateCommittedResource`, a persistent `Map` of an upload heap, a closed list
// reset per frame, one `ExecuteCommandLists`, one fence, one event.
// ---------------------------------------------------------------------------------

use windows::core::Interface;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

/// A device on the first adapter at feature level 12.0.
pub fn device() -> windows::core::Result<ID3D12Device> {
    let mut made: Option<ID3D12Device> = None;
    // SAFETY: plain object creation with no adapter preference; the out parameter is a live
    // local, and a failure is reported rather than assumed away.
    let created = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut made) };
    created?;
    made.ok_or_else(windows::core::Error::empty)
}

/// A buffer of the given size in the given heap, with the resource flags named.
fn buffer(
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

/// A barrier that moves `resource` from one state to another, every subresource. (The field
/// is `ManuallyDrop` in this `windows` version; the call consumes the description, and the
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

/// One frame's bill, as §6.4 asks it to be printed: four wall-clock blocks and the count of
/// what was recorded. A count is not a claim — it is what went into the list.
#[derive(Clone, Debug)]
pub struct Frame {
    /// Which frame of this resident, counting the creation step as frame 0.
    pub frame: u32,
    /// What the plan said to send.
    pub plan: Upload,
    /// The `(offset, len)` runs actually recorded, in the order they were recorded.
    pub recorded: Vec<(u64, u64)>,
    /// How many `CopyBufferRegion` calls the prelude recorded. `plan.bytes()` is what the plan
    /// *would* send; this is what was sent.
    pub copies: u32,
    /// The pages-to-runs walk and `plan()`, plus the kernel ask when the pages came from a
    /// [`Watch`] (§2.1: "the ask + bucket + merge", so [`Frame::ask_us`] is the part of this that
    /// the kernel took).
    pub watch_us: f64,
    /// The `GetWriteWatch` itself, when [`Resident::frame_from_watch`] took the pages from the
    /// kernel: one ask a frame, priced by the reservation's pages (§2.1, measured in
    /// `watch.rs::probe`). Zero when the caller declared the pages.
    pub ask_us: f64,
    /// Title memory → the staging buffer, one `copy_nonoverlapping` per run.
    pub memcpy_us: f64,
    /// The prelude's list: reset, the two barriers, the copies, close.
    pub record_us: f64,
    /// `ExecuteCommandLists` and the fence behind it — the card's time exposed on the CPU.
    pub execute_us: f64,
}

impl Frame {
    /// The four timers and the count, as the test prints them.
    pub fn line(&self) -> String {
        format!(
            "frame {}: {} ({} copies, {} B recorded): ask {:.2} us, watch {:.2} us, memcpy {:.2} us, \
             record {:.2} us, execute {:.2} us",
            self.frame,
            self.plan.named(),
            self.copies,
            self.recorded.iter().map(|(_, bytes)| *bytes).sum::<u64>(),
            self.ask_us,
            self.watch_us,
            self.memcpy_us,
            self.record_us,
            self.execute_us,
        )
    }
}

/// The objects one upload a frame needs, kept alive across frames: one copy queue, one
/// allocator, one list, one fence and one event.
pub struct Machine {
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    submit: [Option<ID3D12CommandList>; 1],
    fence: ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    value: u64,
}

impl Machine {
    /// Make the machinery with the list closed, so that every frame starts with `Reset` (a
    /// list from `CreateCommandList` is already recording, and `Reset` refuses it then).
    pub fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        // SAFETY: plain object creation; nothing is submitted until a frame closes its list.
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

    /// Reset the allocator and the list, ready to record. Legal only while the card is done
    /// with every earlier submission, which is what `wait` leaves behind.
    fn reset(&self) -> windows::core::Result<()> {
        // SAFETY: the caller only resets after a `wait`.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
        }
        Ok(())
    }

    /// Move the resource between states, every subresource.
    fn barrier(&self, barriers: &[D3D12_RESOURCE_BARRIER]) {
        // SAFETY: the list is open (from `reset`) and the resources outlive the submission.
        unsafe { self.list.ResourceBarrier(barriers) }
    }

    /// One `CopyBufferRegion`, with both offsets named: a run is at an offset in the resource
    /// and at the same offset in the staging buffer.
    fn copy(
        &self,
        to: &ID3D12Resource,
        to_offset: u64,
        from: &ID3D12Resource,
        from_offset: u64,
        bytes: u64,
    ) {
        // SAFETY: the list is open, both resources outlive the submission, and the caller read
        // the offsets from a plan that keeps every run inside its resource.
        unsafe { self.list.CopyBufferRegion(to, to_offset, from, from_offset, bytes) }
    }

    /// Close the list so that it can be handed to the queue.
    fn close(&self) -> windows::core::Result<()> {
        // SAFETY: the list is open, and `Close` is called once per recording.
        unsafe { self.list.Close() }
    }

    /// Hand the closed list to the queue.
    fn submit(&self) {
        // SAFETY: the list is closed, and the queue outlives the list.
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

impl Drop for Machine {
    fn drop(&mut self) {
        // SAFETY: the handle is this struct's own, and it is closed once.
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

/// **The resource**: created once, in video memory, and written by the upload from then on.
///
/// A `DEFAULT`-heap buffer of the title's length rounded up to 64 KiB, in
/// `NON_PIXEL_SHADER_RESOURCE` (the state the draws want), and one staging buffer in an upload
/// heap with a mapping kept for the resident's whole life. Creation marks the resource
/// `whole`, so **the first frame uploads all of it once** — one path, not a special case at
/// creation (design §1.1), and no bytes before that first upload are ever read.
pub struct Resident {
    video: ID3D12Resource,
    staging: ID3D12Resource,
    staged: *mut u8,
    len: u64,
    whole: bool,
    frames: u32,
}

/// The resident's length is rounded up to this, the heap's own unit (design §1.1).
const RESIDENT_UNIT: u64 = 64 << 10;

impl Resident {
    /// Create the resource, the staging buffer and the kept mapping.
    pub fn new(device: &ID3D12Device, len: u64) -> windows::core::Result<Self> {
        let len = len.div_ceil(RESIDENT_UNIT).max(1) * RESIDENT_UNIT;
        let video = buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            len,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        let staging = buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            len,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        // SAFETY: a fresh upload buffer, mapped once and held for the resident's life; the
        // frames write it only while no copy out of it is in flight (each frame waits).
        let staged = unsafe {
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            staging.Map(0, None, Some(&mut at))?;
            at as *mut u8
        };
        Ok(Self { video, staging, staged, len, whole: true, frames: 0 })
    }

    /// The resident's length in bytes: the title's, rounded up to 64 KiB.
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Is it still waiting for its first, whole upload?
    pub fn whole(&self) -> bool {
        self.whole
    }

    /// One frame: plan, memcpy the runs, record the prelude, submit it, wait for it.
    ///
    /// `title` is the title's own memory for this resource, at least [`Resident::len`] bytes
    /// of it; `dirty` is what the source said the title wrote this frame. With
    /// `switches.upload_pages` off the page list is not read at all and the whole resident is
    /// copied, which is the stage's behaviour today.
    pub fn frame(
        &mut self,
        machine: &mut Machine,
        title: &[u8],
        dirty: &Pages,
        switches: &Switches,
    ) -> windows::core::Result<Frame> {
        if (title.len() as u64) < self.len {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
        }
        let number = self.frames;
        self.frames += 1;

        // What to send. Creation is `Whole` whatever the pages say; with the switch off the
        // pages are not consulted, which is the shape the first layer has today.
        let started = std::time::Instant::now();
        let plan = if self.whole || !switches.upload_pages || switches.whole {
            Upload::Whole
        } else {
            plan(self.len, dirty)
        };
        let watch_us = started.elapsed().as_secs_f64() * 1e6;
        let runs = plan.runs(self.len);

        // Title memory → staging, one memcpy a run, at the run's own offset: the copy engine
        // then reads the bytes where the memcpy put them.
        let started = std::time::Instant::now();
        for &(offset, bytes) in &runs {
            // SAFETY: the title's slice is at least `len` bytes (checked above) and the
            // staging mapping is `len` bytes; the run is inside both by construction. No copy
            // out of the staging is in flight, because the previous frame waited.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    title.as_ptr().add(offset as usize),
                    self.staged.add(offset as usize),
                    bytes as usize,
                );
            }
        }
        let memcpy_us = started.elapsed().as_secs_f64() * 1e6;

        // The prelude: one list, two barriers around the copies (§3.1). A copy into a DEFAULT
        // resource in `NON_PIXEL_SHADER_RESOURCE` is a debug-layer error, so the state is moved
        // to `COPY_DEST` and back rather than assumed.
        let mut recorded = Vec::with_capacity(runs.len());
        let mut copies = 0u32;
        let started = std::time::Instant::now();
        machine.reset()?;
        if !runs.is_empty() {
            machine.barrier(&[transition(
                &self.video,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            for &(offset, bytes) in &runs {
                if switches.drop_runs {
                    continue;
                }
                machine.copy(&self.video, offset, &self.staging, offset, bytes);
                recorded.push((offset, bytes));
                copies += 1;
            }
            machine.barrier(&[transition(
                &self.video,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
        }
        machine.close()?;
        let record_us = started.elapsed().as_secs_f64() * 1e6;

        let started = std::time::Instant::now();
        machine.submit();
        machine.wait()?;
        let execute_us = started.elapsed().as_secs_f64() * 1e6;

        self.whole = false;
        Ok(Frame {
            frame: number,
            plan,
            recorded,
            copies,
            watch_us,
            ask_us: 0.0,
            memcpy_us,
            record_us,
            execute_us,
        })
    }

    /// One frame whose dirty pages come from **the kernel's watch** (§2.1) instead of a declared
    /// list: the switch [`WATCH_SWITCH`] turned on, and `watch` being the title's own memory.
    ///
    /// The ask happens once a frame, whatever the plan turns out to be, because the kernel's bits
    /// must be consumed by the frame that covers them: a frame that sends the whole resident
    /// covers every page, so its answer is taken and dropped, not carried into the next frame. And
    /// when the ask **fails** — a range that is not watched, which is what a physical-page view is
    /// (§8 item 6) — the whole resident goes, never nothing (§2.4: "memory not watchable → the
    /// call fails, and the fallback must be `Whole`").
    pub fn frame_from_watch(
        &mut self,
        machine: &mut Machine,
        watch: &mut Watch,
        switches: &Switches,
    ) -> windows::core::Result<Frame> {
        if (watch.len() as u64) < self.len {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG));
        }
        let mut plan_whole = *switches;
        // With the switch off nothing is asked and the whole resident goes: the stage's behaviour
        // today, because no page list was declared in this call.
        if !switches.watch_pages {
            plan_whole.whole = true;
            return self.frame(machine, watch.bytes(), &Pages::empty(), &plan_whole);
        }
        // The ask is timed on its own and then folded into the frame's `watch_us`: §6.4's first
        // timer is "the ask + bucket + merge", and the ask is the part S1 adds to the stage. Its
        // cost is priced by the watched reservation's pages, not by the pages it names (§2.1).
        let started = std::time::Instant::now();
        let answer = watch.take_result();
        let ask_us = started.elapsed().as_secs_f64() * 1e6;
        let dirty = match answer {
            // The pages the ask named, planned against a resident that is not waiting for its
            // creation upload: one ask serves the reservation, and v0's reservation is the
            // resident's own.
            Ok(pages) if !self.whole && !switches.whole && switches.upload_pages => Pages::new(0, pages),
            // The whole resident goes anyway (creation, or a switch that asks for it), so the
            // frame covers every page the ask named: the answer is dropped here.
            Ok(_) => {
                plan_whole.whole = true;
                Pages::empty()
            }
            // Not watchable, or the ask failed: the whole resident, never nothing.
            Err(_) => {
                plan_whole.whole = true;
                Pages::empty()
            }
        };
        let mut frame = self.frame(machine, watch.bytes(), &dirty, &plan_whole)?;
        frame.ask_us = ask_us;
        frame.watch_us += ask_us;
        Ok(frame)
    }

    /// The resource's bytes as the card has them: a copy into a readback buffer, the list
    /// executed and waited for, the buffer mapped. The resident is moved to `COPY_SOURCE` and
    /// back, so the card's next frame still finds it where the draws want it.
    pub fn read_back(
        &self,
        device: &ID3D12Device,
        machine: &mut Machine,
    ) -> windows::core::Result<Vec<u8>> {
        let back = buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            self.len,
            D3D12_RESOURCE_FLAG_NONE,
        )?;
        machine.reset()?;
        machine.barrier(&[transition(
            &self.video,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        machine.copy(&back, 0, &self.video, 0, self.len);
        machine.barrier(&[transition(
            &self.video,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )]);
        machine.close()?;
        machine.submit();
        machine.wait()?;
        // SAFETY: a readback buffer of `len` bytes whose copy has been waited for; the
        // mapping is taken for the copy out and released at once.
        unsafe {
            let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
            back.Map(0, None, Some(&mut at))?;
            let mut out = vec![0u8; self.len as usize];
            std::ptr::copy_nonoverlapping(at as *const u8, out.as_mut_ptr(), out.len());
            back.Unmap(0, None);
            Ok(out)
        }
    }
}

impl Drop for Resident {
    fn drop(&mut self) {
        // SAFETY: the mapping is this struct's own, released once, and the queue has been
        // waited out by every frame that used it.
        unsafe {
            self.staging.Unmap(0, None);
        }
    }
}

/// One device test at a time. Each test makes its own device, heaps and resources, and in
/// parallel they take each other down (`docs/victory2/state.md`, "Device tests must not run
/// in parallel"). At the crate root because more than one module may touch the device.
#[cfg(test)]
pub(crate) static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Hold this for the length of a test that touches the device.
#[cfg(test)]
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_page_of_a_resident_plans_one_run_of_one_page() {
        // (The shape of the test's frame 1, with no device: one page written at a known
        // offset becomes one run at that offset, because the plan is the pages, not a walk.)
        let dirty = Pages::new(0, vec![37]);
        assert!(dirty.any());
        assert_eq!(dirty.runs(), vec![(37 * PAGE, PAGE)]);
        assert_eq!(plan(4 << 20, &dirty), Upload::Runs(vec![(37 * PAGE, PAGE)]));
    }

    #[test]
    fn adjacent_pages_are_one_run_and_a_gap_makes_two() {
        let dirty = Pages::new(0, vec![10, 11, 12, 20, 22]);
        assert_eq!(dirty.runs(), vec![(10 * PAGE, 3 * PAGE), (20 * PAGE, PAGE), (22 * PAGE, PAGE)]);
        // (The same, unordered and repeated, which is what a declared list may look like.)
        let shuffled = Pages::new(0, vec![22, 11, 20, 10, 11, 12]);
        assert_eq!(shuffled, dirty, "one page list, however it was written down");
    }

    #[test]
    fn a_page_is_read_from_the_resident_that_owns_it() {
        // (One ask per reservation, handed to each resident in it: the page list is the same,
        // the offsets are not. Page 99 is before this resident's first page, so it is not ours
        // to send; 100 and 103 are.)
        let dirty = Pages::new(100, vec![100, 103, 99]);
        assert_eq!(dirty.clipped(4 * PAGE), vec![(0, PAGE), (3 * PAGE, PAGE)]);
    }

    #[test]
    fn a_page_past_the_end_is_dropped_and_the_last_one_is_shortened() {
        // (A resident whose length is not a page multiple: the tail run must not run past it,
        // or the copy would read outside the resource. Contiguous pages stay one run, only
        // shorter.)
        let dirty = Pages::new(0, vec![0, 1, 2]);
        assert_eq!(dirty.clipped(PAGE + 100), vec![(0, PAGE + 100)]);
        let past = Pages::new(0, vec![9]);
        assert_eq!(plan(4 * PAGE, &past), Upload::Nothing, "a page past the end sends nothing");
    }

    #[test]
    fn a_byte_range_names_the_pages_its_bytes_lie_in() {
        // (§2.2's unit, from the other source: a caller whose dirty bytes are ranges. One
        // range inside a page is that page; one that crosses a page boundary is two; two
        // ranges in one page are one page — and the bytes between them go up with it.)
        let inside = Pages::from_ranges(0, &[(100, 200)]);
        assert_eq!(inside.pages(), &[0], "one range inside a page is one page");
        assert_eq!(inside.runs(), vec![(0, PAGE)], "and one run of the page");
        let crossing = Pages::from_ranges(0, &[(PAGE as usize - 4, PAGE as usize + 4)]);
        assert_eq!(crossing.pages(), &[0, 1], "a range over a boundary is two pages");
        assert_eq!(crossing.runs(), vec![(0, 2 * PAGE)], "and one run, the pages being adjacent");
        let apart = Pages::from_ranges(0, &[(3000, 3010), (10, 20)]);
        assert_eq!(apart.pages(), &[0], "two ranges in one page, however they were written down");
        // (An empty range names no page, and a page past the resident's end is the plan's to
        // drop, as it is for a declared list.)
        assert!(!Pages::from_ranges(0, &[(7, 7)]).any());
        assert_eq!(Pages::from_ranges(0, &[(PAGE as usize, PAGE as usize + 8)]).clipped(PAGE), Vec::new());
        // (`base_page`: the same byte range seen from a resident that starts one page in.)
        let second = Pages::from_ranges(100, &[(PAGE as usize, 2 * PAGE as usize)]);
        assert_eq!(second.pages(), &[101]);
        assert_eq!(second.runs(), vec![(PAGE, PAGE)], "the resident's own offset, not the reservation's");
    }

    #[test]
    fn nothing_written_plans_nothing() {
        assert_eq!(plan(4 << 20, &Pages::empty()), Upload::Nothing);
        assert_eq!(plan(0, &Pages::new(0, vec![0])), Upload::Nothing, "an empty resource sends nothing");
        assert_eq!(Upload::Nothing.bytes(4 << 20), 0, "and moves no bytes");
        assert!(Upload::Nothing.runs(4 << 20).is_empty(), "and has no runs");
    }

    #[test]
    fn three_quarters_of_a_resident_is_sent_whole() {
        // (The threshold of §3.4, from both sides: 767 of 1024 pages is runs, 768 is whole.)
        let under: Vec<u64> = (0..767).collect();
        let at: Vec<u64> = (0..768).collect();
        assert!(matches!(plan(1024 * PAGE, &Pages::new(0, under)), Upload::Runs(_)));
        assert_eq!(plan(1024 * PAGE, &Pages::new(0, at)), Upload::Whole);
        // (And whole is one run over the resource, not its pages.)
        assert_eq!(Upload::Whole.runs(4 << 20), vec![(0, 4 << 20)]);
        assert_eq!(Upload::Whole.bytes(4 << 20), 4 << 20);
    }

    #[test]
    fn every_offset_the_plan_can_name_is_four_byte_aligned() {
        // (§8 item 5: `CopyBufferRegion` wants both offsets 4-byte aligned. A page offset is
        // 4096-aligned by construction, and the shortened tail of a resident keeps its
        // offset; the test that touches the device checks the rule itself.)
        for len in [PAGE, 4 << 20, PAGE * 3 + 4] {
            for page in [0u64, 1, 37, 767] {
                for (offset, bytes) in plan(len, &Pages::new(0, vec![page])).runs(len) {
                    assert_eq!(offset % 4, 0, "offset {offset} for page {page}");
                    assert_eq!(bytes % 4, 0, "{bytes} bytes for page {page}");
                    assert!(offset + bytes <= len, "the run stays inside the resource");
                }
            }
        }
    }

    #[test]
    fn every_switch_is_off_until_it_is_asked_for() {
        // (The default is the stage's behaviour: nothing new is entered. A switch turned on in
        // a shell must not be what makes the crate's own default work.)
        let off = Switches::off();
        assert!(!off.upload_pages, "VICTORY2_S1_UPLOAD is off by default");
        assert!(!off.whole, "VICTORY2_UPLOAD is not `whole` by default");
        assert!(!off.drop_runs, "VICTORY2_VERIFY_DROP is off by default");
        assert!(!off.watch_pages, "VICTORY2_S1_WATCH is off by default");
        assert!(Switches::pages().upload_pages);
        assert!(Switches::watched().watch_pages);
        assert_eq!(Switches::off(), Switches::default());
    }

    #[test]
    fn the_switches_are_read_from_the_environment_and_an_absent_one_is_off() {
        // (The environment is how the layer will be switched on from a shell, so the read path
        // is worth a test of its own: a variable that is not `1` — and `whole` for
        // `VICTORY2_UPLOAD` — leaves its switch off. `set_var` is unsafe in edition 2024
        // because another thread reading the environment at the same time is undefined
        // behaviour; nothing else in this crate reads it, and the variables are put back as
        // they were before this returns.)
        let names = [SWITCH, WHOLE_SWITCH, DROP_SWITCH, WATCH_SWITCH];
        let saved: Vec<Option<String>> =
            names.iter().map(|name| std::env::var(name).ok()).collect();
        // SAFETY: as above — this is the only place in the crate that writes the environment,
        // and no other thread of this crate reads it.
        unsafe {
            std::env::set_var(SWITCH, "1");
            std::env::set_var(WHOLE_SWITCH, "whole");
            std::env::set_var(DROP_SWITCH, "1");
            std::env::set_var(WATCH_SWITCH, "1");
        }
        let on = Switches::from_env();
        assert!(on.upload_pages, "VICTORY2_S1_UPLOAD=1 turns the page upload on");
        assert!(on.whole, "VICTORY2_UPLOAD=whole asks for the whole resident");
        assert!(on.drop_runs, "VICTORY2_VERIFY_DROP=1 drops the run");
        assert!(on.watch_pages, "VICTORY2_S1_WATCH=1 takes the pages from the kernel");
        // SAFETY: as above.
        unsafe {
            std::env::set_var(SWITCH, "0");
            std::env::set_var(WHOLE_SWITCH, "1");
            std::env::set_var(DROP_SWITCH, "");
            std::env::set_var(WATCH_SWITCH, "");
        }
        assert_eq!(Switches::from_env(), Switches::off(), "only `1` (and `whole`) turns one on");
        // SAFETY: as above, and the values are the ones that were there before this test.
        unsafe {
            for (name, value) in names.iter().zip(&saved) {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// The title's memory, a page-varying ramp: a page the upload did not carry holds a byte
    /// the title no longer has, so a missing copy shows up as a difference at that page.
    fn title_memory(len: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; len];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = ((i / PAGE as usize) as u8).wrapping_mul(7).wrapping_add(3);
        }
        bytes
    }

    /// Write one page the title has no other way to write: every byte differs from the flat
    /// value the previous frame's upload left behind, and `salt` makes each frame's write
    /// differ from the one before it.
    fn write_page(title: &mut [u8], page: u64, salt: u8) {
        let at = (page * PAGE) as usize;
        for (k, byte) in title[at..at + PAGE as usize].iter_mut().enumerate() {
            *byte = (k as u8) ^ 0xA5 ^ salt;
        }
    }

    /// The middle of a handful of samples: one sample a frame is a shape, not a number.
    fn median(samples: &[f64]) -> f64 {
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        sorted[(sorted.len() - 1) / 2]
    }

    /// How many times the steady one-page frame is repeated for the printed line.
    const REPS: usize = 20;

    #[test]
    fn the_page_the_title_writes_reaches_video_memory_in_one_copy() {
        // (The acceptance of `docs/victory2/s1-design.md` §6.2, on the device: one run a
        // page, the counts from the list that was recorded, and the card's own bytes compared
        // with the title's after each frame. Run with `--nocapture` for the four timers.)
        let _serial = serial();
        let device = device().expect("a device");
        let len = 4 << 20;
        let mut title = title_memory(len);
        let mut machine = Machine::new(&device).expect("a copy queue, a list and a fence");
        let mut resident = Resident::new(&device, len as u64).expect("one resource in video memory");
        let pages = Switches::pages();

        // Frame 0 — creation. The whole resource goes once, so frame 1 has exactly one copy
        // and not two; the card then holds the title's bytes.
        assert!(resident.whole(), "a fresh resident is whole until its first upload");
        let frame = resident.frame(&mut machine, &title, &Pages::empty(), &pages).expect("frame 0");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Whole, "creation uploads all of it, one path");
        assert_eq!(frame.copies, 1, "one run, one copy, at creation");
        assert_eq!(frame.recorded, vec![(0, len as u64)], "one range over the resource");
        let back = resident.read_back(&device, &mut machine).expect("the card's bytes");
        assert_eq!(back, title, "after creation the card holds the title's bytes");

        // Frame 1 — one page written. The plan is that page and nothing else, and the card's
        // whole 4 MiB is still the title's, byte for byte: the other 1023 pages were not sent
        // and did not need to be.
        let page = 37u64;
        write_page(&mut title, page, 1);
        let dirty = Pages::new(0, vec![page]);
        assert!(dirty.any(), "the ask reported the page the title wrote");
        let frame = resident.frame(&mut machine, &title, &dirty, &pages).expect("frame 1");
        println!("{}", frame.line());
        assert!(!resident.whole(), "the creation mark is cleared by its own frame");
        assert_eq!(frame.plan, Upload::Runs(vec![(page * PAGE, PAGE)]), "one page, one run");
        assert_eq!(frame.copies, 1, "exactly one CopyBufferRegion");
        assert_eq!(frame.recorded, vec![(page * PAGE, PAGE)], "at exactly that page");
        let back = resident.read_back(&device, &mut machine).expect("the card's bytes");
        assert_eq!(back, title, "the card's 4 MiB is the title's, byte for byte");

        // Frame 2 — nothing written. No page, no run, no copy: **zero** `CopyBufferRegion`,
        // counted rather than declared. The card still holds the title's bytes, so nothing was
        // lost by not sending anything.
        let frame = resident.frame(&mut machine, &title, &Pages::empty(), &pages).expect("frame 2");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Nothing, "nothing was written");
        assert_eq!(frame.copies, 0, "zero copies recorded");
        assert!(frame.recorded.is_empty(), "no range at all");
        let back = resident.read_back(&device, &mut machine).expect("the card's bytes");
        assert_eq!(back, title, "and the card's bytes did not change");

        // Frame 3 — the switch off (`VICTORY2_S1_UPLOAD` unset): the page list is not read at
        // all and the whole resident goes — the stage's behaviour today, on this device, with
        // its own numbers.
        let frame = resident.frame(&mut machine, &title, &dirty, &Switches::off()).expect("switch off");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Whole, "off means the whole resident");
        assert_eq!(frame.copies, 1, "one range, not two");
        assert_eq!(frame.recorded, vec![(0, len as u64)]);

        // Frame 4 — the falsified run. The same page, the same run, one difference: the run is
        // dropped, so the comparison **must** fail, at exactly that page and nowhere else.
        let page = 512u64;
        write_page(&mut title, page, 2);
        let dirty = Pages::new(0, vec![page]);
        let dropped = Switches { drop_runs: true, ..Switches::pages() };
        let frame = resident.frame(&mut machine, &title, &dirty, &dropped).expect("the dropped frame");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Runs(vec![(page * PAGE, PAGE)]), "the plan still says one page");
        assert_eq!(frame.copies, 0, "nothing was recorded, so the check must fail");
        let back = resident.read_back(&device, &mut machine).expect("the card's bytes");
        assert_ne!(back, title, "the dropped run must show up as a wrong byte");
        let first = back.iter().zip(&title).position(|(card, wrote)| card != wrote).expect("a difference");
        assert_eq!(first as u64, page * PAGE, "the difference is at exactly that page");
        let (from, to) = (page as usize * PAGE as usize, (page + 1) as usize * PAGE as usize);
        assert_eq!(back[..from], title[..from], "before the page, the card is right");
        assert_eq!(back[to..], title[to..], "after it, too: the drop is the only difference");

        // Frame 5 — the same write, the run kept. The only difference from frame 4 is the
        // drop, and the answer flips: the page crosses, the rest stays right.
        let frame = resident.frame(&mut machine, &title, &dirty, &pages).expect("the kept frame");
        println!("{}", frame.line());
        assert_eq!(frame.copies, 1, "the run is recorded this time");
        assert_eq!(frame.recorded, vec![(page * PAGE, PAGE)]);
        let back = resident.read_back(&device, &mut machine).expect("the card's bytes");
        assert_eq!(back, title, "with the run kept, the card has the title's bytes again");

        // Then the same one-page frame twenty times over, so that the four timers of §6.4 are
        // a median and not one sample. Each rep writes the page again (a different pattern
        // each time, so the run carries new bytes) and sends exactly one 4 KiB run.
        let mut watch_us = Vec::with_capacity(REPS);
        let mut memcpy_us = Vec::with_capacity(REPS);
        let mut record_us = Vec::with_capacity(REPS);
        let mut execute_us = Vec::with_capacity(REPS);
        for rep in 0..REPS as u64 {
            write_page(&mut title, page, rep as u8 + 3);
            let dirty = Pages::new(0, vec![page]);
            let frame = resident.frame(&mut machine, &title, &dirty, &pages).expect("a steady frame");
            assert_eq!(frame.copies, 1, "one page, one copy, every rep");
            assert_eq!(frame.recorded, vec![(page * PAGE, PAGE)], "the same page, every rep");
            watch_us.push(frame.watch_us);
            memcpy_us.push(frame.memcpy_us);
            record_us.push(frame.record_us);
            execute_us.push(frame.execute_us);
        }
        print!("steady frame, {REPS} reps (median): ");
        println!(
            "watch {:.2} us, memcpy {:.2} us, record {:.2} us, execute {:.2} us",
            median(&watch_us),
            median(&memcpy_us),
            median(&record_us),
            median(&execute_us)
        );
        let back = resident.read_back(&device, &mut machine).expect("the card's bytes");
        assert_eq!(back, title, "after twenty frames the card still holds the title's bytes");

        // (§8 item 5: `CopyBufferRegion` wants 4-byte offsets. Every offset this crate can
        // name is page-aligned, so the rule is never exercised with a coarser one; what the
        // device accepted here are page-aligned runs.)
        for (offset, bytes) in
            frame.recorded.iter().copied().chain(Upload::Whole.runs(resident.len()))
        {
            assert_eq!(offset % 4, 0, "offset {offset} is 4-byte aligned");
            assert_eq!(bytes % 4, 0, "{bytes} bytes keeps the end aligned");
        }
    }

    /// §2.1's seam, with the switch on: the dirty pages are **the kernel's answer** for the title's
    /// own memory, and the card's bytes are still the title's, byte for byte.
    ///
    /// This is v0's proof with the declared list replaced: the title's memory is a [`Watch`]
    /// (`VirtualAlloc` with `MEM_WRITE_WATCH`, the shape `xmem.rs:126-139` gives every title range),
    /// the page the title writes is the page the ask returns, and the frame that follows is one
    /// 4 KiB copy. With the switch off the same call sends the whole resident — the stage today.
    #[test]
    fn the_pages_the_kernel_watch_names_reach_video_memory() {
        let _serial = serial();
        let device = device().expect("a device");
        let len = 4 << 20;
        let mut machine = Machine::new(&device).expect("a copy queue, a list and a fence");
        let mut resident = Resident::new(&device, len as u64).expect("one resource in video memory");
        // The title's own memory, watched: the allocation the design asks about (§8 item 6).
        let mut watch = Watch::allocate(len).expect("a watched 4 MiB reservation, the title's shape");
        for (i, byte) in watch.bytes_mut().iter_mut().enumerate() {
            *byte = ((i / PAGE as usize) as u8).wrapping_mul(7).wrapping_add(3);
        }
        let watched = Switches::watched();

        // Frame 0 — creation, and the ask has nothing to say: the whole resident goes once.
        let frame = resident.frame_from_watch(&mut machine, &mut watch, &watched).expect("frame 0");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Whole, "creation uploads all of it, one path");
        assert_eq!(frame.copies, 1);
        assert_eq!(resident.read_back(&device, &mut machine).expect("the card's bytes"), watch.bytes());

        // Frame 1 — the title writes one page. **The ask names exactly that page**, and the frame is
        // one copy of 4 KiB, not the 4 MiB the stage would copy today.
        let page = 37u64;
        let at = (page * PAGE) as usize;
        for (k, byte) in watch.bytes_mut()[at..at + PAGE as usize].iter_mut().enumerate() {
            *byte = (k as u8) ^ 0x5A;
        }
        let named = watch.peek().expect("the ask answers");
        println!("the ask over the title's 4 MiB after one page written -> {named:?}");
        assert_eq!(named, vec![page], "exactly the page the title wrote");
        // The same page handed back as this frame's dirty list: v0's seam, now fed by the kernel.
        let frame = resident.frame_from_watch(&mut machine, &mut watch, &watched).expect("frame 1");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Runs(vec![(page * PAGE, PAGE)]), "one page, one run");
        assert_eq!(frame.copies, 1, "exactly one CopyBufferRegion");
        assert_eq!(frame.recorded, vec![(page * PAGE, PAGE)], "at exactly that page");
        assert_eq!(
            resident.read_back(&device, &mut machine).expect("the card's bytes"),
            watch.bytes(),
            "the card's 4 MiB is the title's, byte for byte"
        );

        // Frame 2 — nothing written since the ask: no page, no run, no copy, and the card still
        // holds the title's bytes.
        let frame = resident.frame_from_watch(&mut machine, &mut watch, &watched).expect("frame 2");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Nothing, "nothing was written");
        assert_eq!(frame.copies, 0, "zero copies recorded");
        assert_eq!(resident.read_back(&device, &mut machine).expect("the card's bytes"), watch.bytes());

        // Frame 3 — the watch switch off: the whole resident goes, the stage's behaviour today.
        let frame = resident.frame_from_watch(&mut machine, &mut watch, &Switches::pages()).expect("switch off");
        println!("{}", frame.line());
        assert_eq!(frame.plan, Upload::Whole, "watch off means the whole resident");
        assert_eq!(frame.recorded, vec![(0, len as u64)]);
    }
}
