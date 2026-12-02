//! B v1, step 1: **the title's main view heap as a reservation this layer places, and the kernel's
//! page watch asked about it.**
//!
//! ## This does not run the title, and that is what step 1 found
//!
//! The shape below is built, wired and measured, and on the real machine it **breaks the title in
//! two tenths of a second**. `E:\vt\t79\own-230.err` (230 s, `VICTORY2_DESC_OWN=1`):
//!
//! ```text
//! …18:45:05.383 descriptor: B v1 step 1 (VICTORY2_DESC_OWN=1): the title's main view heap is this
//!   layer's own write-watched reservation at 0x1b98aa80000 (the title asked for 0x3e160000),
//!   1245184 slots, 39845888 bytes
//! VIctory: unhandled exception 0x80000003 at victory-image-b99f876b74d4a77f.dll+0x1cf336c
//!   rax 0x1b98aa80000  rbx 0x3e160000  rdi 0x2600000  r12 0x20  r13 0xb  (…)
//! ```
//!
//! `rax` is the descriptor handle this layer handed back; `rbx` is the address the title passed in
//! its placement; `rdi` is the heap's size in bytes and `r12` a 32-byte stride. The breakpoint is
//! in the **title's own image**, and it fires immediately after `CreateDescriptorHeap` returns —
//! so the title **pins the address of the heap it placed** and refuses memory somewhere else, which
//! contradicts the premise this step was built on (`b-v1-design.md` §1.2: "the memory behind the
//! handle we give back is ours to place"). Not one frame ran, so not one page was ever asked about.
//!
//! The control run says the crash is this layer's and not the machine's: the same binary, the same
//! settings, `VICTORY2_DESC_OWN` unset (`E:\vt\t79\off2-120.err`, 120 s) — no break, no step-1 line,
//! 109 descriptor frame lines. **With the switch off the path is unchanged.**
//!
//! What is *not* blocked is the watch itself, at the size that matters: the device test
//! `the_kernel_answers_for_a_heap_of_the_title_s_size` (`victory2-desc`) asks over **38,845,888
//! bytes, 9,728 pages** and the kernel answers — every page of a full fill in 766.9 µs, and one
//! slot's store named that page alone in 47.9 µs. So the next step is not `CreateDescriptorHeap`
//! at all: it is the **allocator** handing out the title's descriptor-heap allocation as a private,
//! write-watched reservation **at the address the title asked for** (`victory-hle`'s `xmem`), and
//! then the counters below, unchanged, would read it — `sync_heaps` asks the kernel first and only
//! falls back to guards when the ask is refused (`crate::watch::writes`).
//!
//! ## Where this step's shape came from
//!
//! `docs/victory2/b-v1-design.md` §1.2: in this layer `CreateDescriptorHeap` is a title call we
//! implement, so the memory behind the handle can be ours. The mirror the card reads, the copy that
//! fills it and the frame line that prices it are still the first layer's (`sync_heaps`), so a build
//! that did run would keep the picture and the shape of a frame the layer already has.
//!
//! ## Why the memory has to be ours for the watch to answer
//!
//! The title's own heap cannot be watched, and that was measured rather than argued: it is
//! **38.0 MiB at an address the title placed** (`0x39b80000` in one run), `VirtualQuery` reports
//! every byte of it `MEM_MAPPED` / `MEM_COMMIT` / `PAGE_READONLY` — a view of a section, which is
//! where `victory-hle`'s allocator puts it — and `GetWriteWatch` refused it **231 times in 231
//! frame lines, 0 pages named over a run** (`docs/victory2/state.md`, `VICTORY2_DESC_WATCH=1`).
//! A private reservation that *did* ask for the watch answers instead (`crate::descriptor`'s own
//! test `records_copied_as_bytes_are_made_at_the_next_sync` is the small version of exactly that:
//! a sampler heap placed in write-watched memory, a 16-byte store the descriptor API never saw,
//! and `sync_heaps` finding it).
//!
//! ## The two contracts step 1 keeps
//!
//! 1. **One owner per reservation.** The page set has exactly one asker: `Heap::written`, the
//!    `Tracked` `sync_heaps` already takes its changed pages from. This module never asks with
//!    `WRITE_WATCH_FLAG_RESET` on a frame path — [`Reservation::peek`] asks with flags 0 and does
//!    not clear the kernel's bitmap, which is the only reason a second view of the same pages is
//!    safe to take at all. (A heap registered in `SHADER_HEAPS` *and* asked twice per frame is the
//!    death `b-v1-design.md` §1.3 warns about: each ask resets, so the second asker steals the
//!    first one's pages. Step 1 leaves the registration in place only because the old mirror the
//!    card reads is still built from it, and puts the ask in the one place that already asks.)
//! 2. **No compare before the copy.** Nothing here filters a page or decides a run: the pages the
//!    kernel names go on into the layer's existing sync whole (`b-v1-design.md` §4.3).
//!
//! ## What step 1 proves, and what it only prints
//!
//! The claim this step has to make is one sentence: *the bytes the title writes into this heap are
//! pages the kernel's watch names back to us*. The line [`line`] prints three counts per frame,
//! and together they are that sentence:
//!
//! | the count | what it would be if the watch did not answer |
//! |---|---|
//! | asks that were answered, and the ones the kernel refused | every ask refused (`refused` = asks) |
//! | the 4 KiB pages named, and the 64 KiB blocks they fall in | nought |
//! | the blocks `sync_heaps` read as changed, of which how many the watch named | nought of nought |
//!
//! The third count is the one that is not circular: the sync path finds a changed block by
//! **reading the heap's bytes and comparing them with what it last saw**, which is evidence from
//! the memory itself and not from the watch. A block the sync found changed and the watch did not
//! name is a write the watch missed; a block the watch named that the sync did not find changed is
//! the page rounding §4.2 prices. Both are printed as they are.
//!
//! Time is printed and never asserted: a threshold on a machine with a game beside it is a red
//! number that means nothing.
//!
//! ## The switch
//!
//! `VICTORY2_DESC_OWN=1` — **off unless it says so, and it must stay off**: with it on, the title
//! breaks at the first `CreateDescriptorHeap` (see the top of this page). The product path it
//! changes is the title's main view heap and nothing else: a heap that is placed, shader-visible, of
//! the views kind, and at least [`MIN_SLOTS`] slots (3.2 MiB; the title's is 1,245,184). With the
//! switch off no reservation is made, no ask is counted, `Heap::own` is `None`, and every line of
//! `descriptor.rs` behaves as it did before this module existed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// The kernel's page: what a `GetWriteWatch` answer names.
const KERNEL_PAGE: usize = 4096;

/// The layer's unit, 64 KiB: what `sync_heaps` reads and prices (`crate::watch::PAGE`).
const PAGE: usize = crate::watch::PAGE;

/// Kernels' little blocks, Windows' spelling (`Win32_System_Memory`); `MEM_WRITE_WATCH` lives in
/// `Win32_System_SystemServices`, which this crate does not open, and is spelled out here as the
/// layer already does elsewhere (`inplace.rs`, `host.rs`).
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const MEM_WRITE_WATCH: u32 = 0x20_0000;
const PAGE_READWRITE: u32 = 0x04;

/// The smallest heap this step takes: 100,000 slots, 3.2 MiB. The title's main view heap is
/// 1,245,184 slots; a heap of two descriptors, a render-target ring or a two-slot staging heap is
/// not what this step is about, and taking one would ask the kernel about memory nothing writes.
const MIN_SLOTS: u32 = 100_000;

/// Whether this layer takes the title's main view heap — `VICTORY2_DESC_OWN`, off unless it says
/// `1`.
///
/// Read once: a switch that could change under a live heap would leave the heap's own answer and
/// the heap's memory disagreeing.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY2_DESC_OWN").is_some_and(|v| v == "1"))
}

/// Whether the heap `desc` describes is the one this step takes: **placed** (the title named the
/// memory, which is the heap that cannot be watched today), **shader-visible**, of the **views**
/// kind, and at least [`MIN_SLOTS`] slots.
///
/// The gate is a plain function of the description so that it can be held still without a device.
pub(crate) fn wanted(kind: u32, flags: u32, count: u32, placed: bool) -> bool {
    placed && kind == super::VIEWS_KIND && flags & super::SHADER_VISIBLE != 0 && count >= MIN_SLOTS
}

/// `VICTORY2_XMEM_PROBE`: whether to say where the title placed a heap and what the host says of
/// that memory. Off by default, and lines only: the allocator (`victory-hle`'s `xmem`) says what
/// becomes of the 64 KiB page pool such a heap lies in, and one line from here joins the two.
pub(crate) fn probe() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY2_XMEM_PROBE").is_some_and(|v| v == "1"))
}

/// One line: where the title's heap is, and the host's regions over it, as size, `State`,
/// `Protect` and `Type` — the "3 regions, every byte `MEM_MAPPED` / `MEM_COMMIT` /
/// `PAGE_READONLY`" of `docs/victory2/state.md` ("Decision B's gate") is this line's first run.
pub(crate) fn probe_placed(kind: u32, flags: u32, count: u32, address: u64, bytes: u64) {
    use std::fmt::Write;
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let (mut at, end) = (address as usize, (address as usize).saturating_add(bytes as usize));
    let mut regions: Vec<(u32, u32, u32, usize)> = Vec::new();
    while at < end {
        // SAFETY: plain data; zero is a valid value.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: our own process, and the buffer is the size that was passed.
        if unsafe { VirtualQuery(at as *const _, &raw mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let size = info.RegionSize.max(1);
        let here = size.min(end - at);
        let same = |r: &(u32, u32, u32, usize)| r.0 == info.State && r.1 == info.Protect && r.2 == info.Type;
        match regions.iter_mut().find(|r| same(r)) {
            Some((_, _, _, bytes)) => *bytes += here,
            None => regions.push((info.State, info.Protect, info.Type, here)),
        }
        at += size;
    }
    let mut said = String::new();
    for (state, protect, type_, bytes) in &regions {
        if !said.is_empty() {
            said.push_str(", ");
        }
        let _ = write!(said, "{bytes:#x} bytes state {state:#x} protect {protect:#x} type {type_:#x}");
    }
    tracing::info!(
        "xmem probe: the title's heap (kind {kind:#x}, flags {flags:#x}, {count} slots) is at \
         {address:#x}, {bytes:#x} bytes: {} host regions — {said}",
        regions.len()
    );
}

/// One private, committed, write-watched reservation of a heap's descriptors.
///
/// `VirtualAlloc2` rather than `VirtualAlloc` because a later step places at an address the title
/// requires (`MEM_EXTENDED_PARAMETER`); this one asks for no requirement, which is the same call
/// with a null parameter list, so the shape a later build moves to is already here.
pub(crate) struct Reservation {
    at: *mut u8,
    bytes: usize,
    /// The answer buffer of an ask, kept: 38 MiB is 9,728 pages, and a `Vec` a frame of that size
    /// is an allocation the frame did not need.
    found: Mutex<Vec<*mut std::ffi::c_void>>,
}

// SAFETY: the reservation is a plain allocation with no interior mutability of its own; the mutex
// serialises the only thing that is asked of it.
unsafe impl Send for Reservation {}
// SAFETY: as above (`&Reservation` can be asked from any thread; the answer buffer is behind the
// mutex).
unsafe impl Sync for Reservation {}

impl Reservation {
    /// Reserve and commit `bytes` with the write watch on, at an address of the system's choosing.
    pub(crate) fn new(bytes: usize) -> Option<Self> {
        use windows_sys::Win32::System::Memory::VirtualAlloc2;
        if bytes == 0 {
            return None;
        }
        // SAFETY: a fresh reservation; no base address and no extended parameters are asked for,
        // so nothing here outlives the call.
        let at = unsafe {
            VirtualAlloc2(
                std::ptr::null_mut(),
                std::ptr::null(),
                bytes,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        } as *mut u8;
        (!at.is_null()).then(|| Self { at, bytes, found: Mutex::new(Vec::new()) })
    }

    /// The address of slot 0: the CPU and the GPU descriptor handle of a heap the title asked the
    /// two handles of are this `+ slot × 32`.
    pub(crate) fn base(&self) -> u64 {
        self.at as u64
    }

    /// The reservation's size in bytes.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// The kernel's pages of the reservation.
    fn pages(&self) -> usize {
        self.bytes.div_ceil(KERNEL_PAGE)
    }

    /// What the kernel says was written since the last ask, **without clearing it** (flags 0), and
    /// the time the ask took.
    ///
    /// This is the diagnostic and not the frame's dirty source: the frame's one ask is
    /// `Heap::written`'s and it resets. Two asks a round are safe only because this one does not
    /// reset — the same reason `s1watch::peek` can look beside the layer's own ask.
    pub(crate) fn peek(&self) -> Peek {
        use windows_sys::Win32::System::Memory::GetWriteWatch;
        let started = Instant::now();
        let mut found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        let wanted = self.pages();
        if found.len() < wanted {
            found.resize(wanted, std::ptr::null_mut());
        }
        let mut count = wanted;
        let mut granularity = 0u32;
        // SAFETY: the range is this reservation's own, the answer buffer holds `wanted` address
        // slots, and only the `count` the kernel writes is read back.
        let refused = unsafe {
            GetWriteWatch(
                0,
                self.at.cast(),
                self.bytes,
                found.as_mut_ptr(),
                &mut count,
                &mut granularity,
            )
        } != 0;
        let mut blocks: Vec<u32> = Vec::new();
        if !refused {
            for at in found.iter().take(count.min(wanted)) {
                let offset = (*at as usize).saturating_sub(self.at as usize);
                let block = (offset / PAGE) as u32;
                if blocks.last() != Some(&block) {
                    blocks.push(block);
                }
            }
        }
        Peek {
            named: if refused { 0 } else { count.min(wanted) as u32 },
            blocks,
            refused,
            us: started.elapsed().as_micros() as u64,
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        // SAFETY: the reservation is this object's, is given back once, and `MEM_RELEASE` with a
        // zero size releases all of it.
        unsafe { _ = VirtualFree(self.at.cast(), 0, MEM_RELEASE) };
    }
}

/// What one ask with flags 0 named: how many 4 KiB pages, which 64 KiB blocks they fall in
/// (ascending, one entry a block), whether the kernel refused, and the microseconds it took.
pub(crate) struct Peek {
    pub(crate) named: u32,
    pub(crate) blocks: Vec<u32>,
    pub(crate) refused: bool,
    pub(crate) us: u64,
}

/// Counters since the last frame line. `AtomicU64` because `sync_heaps` reads its pages on several
/// threads (`crate::land::each_view`); only the frame line resets them.
static ASKS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static NAMED: AtomicU64 = AtomicU64::new(0);
static NAMED_BLOCKS: AtomicU64 = AtomicU64::new(0);
static ASK_US: AtomicU64 = AtomicU64::new(0);
static ROUNDS: AtomicU64 = AtomicU64::new(0);
static SYNC_BLOCKS: AtomicU64 = AtomicU64::new(0);
static SYNC_CHANGED: AtomicU64 = AtomicU64::new(0);
static SYNC_SLOTS: AtomicU64 = AtomicU64::new(0);
static SYNC_CHANGED_SLOTS: AtomicU64 = AtomicU64::new(0);

/// Note one ask of [`Reservation::peek`].
pub(crate) fn note_ask(peek: &Peek) {
    ASKS.fetch_add(1, Ordering::Relaxed);
    if peek.refused {
        REFUSED.fetch_add(1, Ordering::Relaxed);
    }
    NAMED.fetch_add(u64::from(peek.named), Ordering::Relaxed);
    NAMED_BLOCKS.fetch_add(peek.blocks.len() as u64, Ordering::Relaxed);
    ASK_US.fetch_add(peek.us, Ordering::Relaxed);
}

/// Note one round of `sync_heaps` over the heap this layer placed: the blocks it read as changed
/// (`changed`, ascending, one entry a block), the slots it looked at on them, and how many of those
/// slots' bytes really differed.
///
/// The comparison between what the watch named and what the bytes say is the whole of step 1's
/// evidence, so it is counted here and nowhere else.
pub(crate) fn note_round(peek: &Peek, changed: &[u32], slots: u64, changed_slots: u64) {
    ROUNDS.fetch_add(1, Ordering::Relaxed);
    SYNC_BLOCKS.fetch_add(changed.len() as u64, Ordering::Relaxed);
    SYNC_SLOTS.fetch_add(slots, Ordering::Relaxed);
    SYNC_CHANGED_SLOTS.fetch_add(changed_slots, Ordering::Relaxed);
    // Both lists are ascending and free of repeats: one walk of each.
    let (mut i, mut j, mut both) = (0usize, 0usize, 0u64);
    while i < changed.len() && j < peek.blocks.len() {
        match changed[i].cmp(&peek.blocks[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                both += 1;
                i += 1;
                j += 1;
            }
        }
    }
    SYNC_CHANGED.fetch_add(both, Ordering::Relaxed);
}

/// The frame line of step 1, beside the layer's own. Prints nothing until this layer has placed a
/// heap and asked the watch about it.
pub(crate) fn line(frames: f64) {
    let asks = ASKS.swap(0, Ordering::Relaxed);
    if asks == 0 {
        return;
    }
    let refused = REFUSED.swap(0, Ordering::Relaxed);
    let named = NAMED.swap(0, Ordering::Relaxed);
    let blocks = NAMED_BLOCKS.swap(0, Ordering::Relaxed);
    let us = ASK_US.swap(0, Ordering::Relaxed);
    let (rounds, changed) = (ROUNDS.swap(0, Ordering::Relaxed), SYNC_CHANGED.swap(0, Ordering::Relaxed));
    let read = SYNC_BLOCKS.swap(0, Ordering::Relaxed);
    let (slots, changed_slots) = (SYNC_SLOTS.swap(0, Ordering::Relaxed), SYNC_CHANGED_SLOTS.swap(0, Ordering::Relaxed));
    let frames = frames.max(1.0);
    tracing::info!(
        "B v1 step 1, the title's main view heap placed by this layer (VICTORY2_DESC_OWN=1, off unless it says so): \
         per frame {:.1} asks the kernel answered, of them {:.1} refused, {:.0} pages named (4 KiB) in {:.1} blocks; \
         {:.1} sync rounds over it, {:.1} blocks read as changed of which the watch named {:.0}; \
         {:.0} slots looked at, {:.0} whose bytes really differed; {:.2} ms asking",
        asks as f64 / frames,
        refused as f64 / frames,
        named as f64 / frames,
        blocks as f64 / frames,
        rounds as f64 / frames,
        read as f64 / frames,
        changed as f64 / frames,
        slots as f64 / frames,
        changed_slots as f64 / frames,
        us as f64 / 1000.0 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gate takes the placed, shader-visible view heap of the title and nothing else, and it
    /// says why in the numbers: 1,245,184 slots is that heap, 4,096 is the v0 test heap.
    #[test]
    fn only_the_placed_shader_visible_view_heap_of_size_is_taken() {
        let (views, samplers, visible) = (super::super::VIEWS_KIND, super::super::SAMPLERS, super::super::SHADER_VISIBLE);
        assert!(wanted(views, visible, 1_245_184, true));
        assert!(wanted(views, visible, MIN_SLOTS, true));
        // (Not placed: ours to allocate already, and the old path copies it by its API calls.)
        assert!(!wanted(views, visible, 1_245_184, false));
        // (A sampler heap is a heap of 16-byte entries and its own step.)
        assert!(!wanted(samplers, visible, 1_245_184, true));
        // (A CPU-only heap is not read by any draw.)
        assert!(!wanted(views, 0, 1_245_184, true));
        // (A small heap is not what this step is about.)
        assert!(!wanted(views, visible, 4_096, true));
        assert!(!wanted(views, visible, MIN_SLOTS - 1, true));
    }

    /// The switch is by its text, and its text is `1`.
    #[test]
    fn the_switch_says_one_or_nothing() {
        // SAFETY: this test does not read the process environment; it holds the answer of
        // `on()` still for a build whose environment has no `VICTORY2_DESC_OWN` at all, which is
        // how the workspace's own test runs go.
        assert_eq!(std::env::var_os("VICTORY2_DESC_OWN").is_some_and(|v| v == "1"), on());
    }
}
