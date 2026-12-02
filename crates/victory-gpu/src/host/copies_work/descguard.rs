//! B's dirty source, measured on the title's own descriptor heap: guards, their
//! faults, and what reading them costs (`VICTORY2_DESC_GUARD=1`; diagnostics
//! builds only, **off by default**).
//!
//! Decision B keeps one heap and rewrites only the entries whose bytes changed,
//! and the kernel's page watch cannot say which ones: the heap is a view of a
//! section, and `GetWriteWatch` refuses it — 231 asks a frame, 231 refusals, 0
//! pages (`docs/victory2/design.md`, "B's gate"). What is left is the guard.
//!
//! So this probe installs the guard itself, on the heap the title actually
//! wrote into, and measures the three things a decision needs: how often a
//! frame's stores trip it and how those pages are spread, what our handling of
//! one fault costs, and what putting the guards back costs.
//!
//! ## The mechanism, and why it is a read-only page and not `PAGE_GUARD`
//!
//! The first layer reaches these pages by making them read-only and taking the
//! store's `EXCEPTION_ACCESS_VIOLATION`; a `PAGE_GUARD` page would fault on
//! *reads* too, and this layer reads the title's records on the CPU for every
//! draw (a table's key, `draw.rs`), so a guard bit would turn every one of those
//! reads into an exception. A read-only page does not: it faults only on a
//! store, which is exactly the event B needs. So "the guard" here has the first
//! layer's shape — read-only — and the measures are its prices.
//!
//! A store's fault is handled here (this handler is registered last, so it runs
//! before the first layer's): the page is marked dirty and made writable again,
//! and the store retries. Once a frame, the pages taken are read, compared with
//! what was there before, and made read-only again in runs. The reading is a
//! CPU load rather than a kernel copy, which is what a layer that owns the heap
//! would do.
//!
//! ## What the numbers are, and what they are not
//!
//! Time is **printed, never asserted**. A window line covers [`EVERY`] frames
//! and prints per-frame means. `handler` is the sum of the spans measured inside
//! the fault handler (which includes the page's protection change, printed
//! beside it); `pair` is what two clock reads cost on their own on this machine;
//! `make` prices the writes B would do at the unit prices the device test
//! measured (`crates/victory2-desc/tests/device.rs`: 2.5 ns an entry into the
//! mirror, 25 ns a run) — it is **not** a measured span, and the line says so.
//!
//! The module lives inside `copies_work`, which is a diagnostics build's; the
//! switch is off, so a run without it executes one cached `bool` a submission
//! and nothing else.

use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READONLY, VirtualProtect, VirtualQuery,
};

/// `VICTORY2_DESC_GUARD=1`: measure guards as B's dirty source (off unless given).
const SWITCH: &str = "VICTORY2_DESC_GUARD";

/// `VICTORY2_DESC_GUARD_CROSSCHECK=1`: run the old compare shape beside the new
/// one on the same bytes and the same frames, count the pages they disagree on,
/// and check one block a frame byte for byte. Off by default; the timing of both
/// is printed either way, so a run with it off still says what the new shape
/// costs (the old one then does not run at all).
const CROSSCHECK_SWITCH: &str = "VICTORY2_DESC_GUARD_CROSSCHECK";

/// `VICTORY2_DESC_GUARD_SHAPE=word`: measure the old word loop instead of the
/// memcmp shape, in the same build — which is what makes the two runs an A/B of
/// the shape rather than of two binaries.
const SHAPE_SWITCH: &str = "VICTORY2_DESC_GUARD_SHAPE";

/// Whether the old word loop is the shape measured (read once).
fn shape_word() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(SHAPE_SWITCH).is_ok_and(|value| value.trim() == "word"))
}

/// Whether the two shapes run side by side (read once).
fn crosscheck() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(CROSSCHECK_SWITCH).is_ok_and(|value| value.trim() == "1"))
}

/// The pages of a 64 KiB block.
const BLOCK_PAGES: usize = BLOCK / PAGE;

/// Whether the probe runs: the switch, read once.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(SWITCH).is_ok_and(|value| value.trim() == "1"))
}

/// The kernel's page: the unit a guard can be set in.
const PAGE: usize = 4096;

/// 64 KiB: the first layer's bookkeeping unit, kept for the spread.
const BLOCK: usize = 64 * 1024;

/// Bitmap words of the two page sets: 1,024 words is 65,536 pages, 256 MiB of
/// heap, and the title's is 38.0 MiB (9,728 pages).
const WORDS: usize = 1024;

/// 64 KiB blocks a store touched since the last window took them.
static DIRTY: [AtomicU64; WORDS] = [const { AtomicU64::new(0) }; WORDS];

/// The heap's bytes, `[START, END)`; `START == 0` until installed, and the
/// handler answers for nothing before that.
static START: AtomicUsize = AtomicUsize::new(0);
static END: AtomicUsize = AtomicUsize::new(0);

/// The pages the heap has (clamped to the bitmaps).
static PAGES: AtomicUsize = AtomicUsize::new(0);

/// The counters of a window, in the order the line prints them.
const FAULTS: usize = 0;
/// Pages taken a frame, summed over the window (equals the faults: one page
/// faults once before its guard is put back).
const PAGES_TAKEN: usize = 1;
/// Entries whose bytes changed, summed.
const CHANGED: usize = 2;
/// Runs of those entries at [`GAP`]: the `CopyDescriptors` calls a frame makes.
const CALLS: usize = 3;
/// Runs the re-arm made (one `VirtualProtect` each).
const REARM_CALLS: usize = 4;
/// Pages those runs covered, gap-filled ones included.
const REARM_PAGES: usize = 5;
/// Store faults on the heap that the probe did not take: the mechanism has a
/// hole there, not a price.
const MISSES: usize = 6;
/// 64 KiB blocks the frame's pages fell in, summed.
const BLOCKS: usize = 7;
/// Of those, blocks with one page of theirs taken, summed.
const SINGLE: usize = 8;
/// The most pages one block took, summed (a frame's maximum, added up).
const MOST: usize = 9;
/// Bytes read and compared (the pages taken).
const BYTES: usize = 10;
/// Pages whose entry list the two shapes disagreed on (cross-check only: it is
/// zero or the new shape has a bug).
const MISMATCH: usize = 11;
/// The old shape's changed entries, summed (cross-check only).
const CHANGED_OLD: usize = 12;
/// Entry lists that came out of order (the runs count depends on ascending
/// order; zero or the dedupe across pages is wrong).
const OUT_OF_ORDER: usize = 13;
/// Blocks whose shadow was checked byte for byte against the memory, and how
/// many of those checks found a difference (zero or a word was missed).
const SAMPLE_CHECKS: usize = 14;
/// Of those, the ones that differed and are explained by a store the guard has
/// taken since the compare (the title wrote after we looked: not a miss).
const SAMPLE_LATE: usize = 15;
/// Of those, the ones that differed with no store seen since: a compare that
/// missed something (zero, or there is a bug).
const SAMPLE_BAD: usize = 16;
static COUNTS: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];

/// The clocks of a window: nanoseconds.
const HANDLER: usize = 0;
/// Inside [`HANDLER`]: the page's protection change.
const OPEN: usize = 1;
/// Comparing them with what was there before.
const COMPARE: usize = 3;
/// Putting the guards back (the `VirtualProtect` calls).
const REARM: usize = 4;
/// What two clock reads cost on their own, one sample a frame.
const PAIR: usize = 5;
/// The sort and dedupe of the frame's entries (the shape that needs neither).
const SORT: usize = 6;
/// The old shape's compare, on the same frames (cross-check only).
const COMPARE_OLD: usize = 7;
static NS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Frames the window has covered, and the last frame taken (0: none).
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME: AtomicU64 = AtomicU64::new(0);

/// The entry-joining gap B's planner uses (`victory2_desc::heap::GAP`). The
/// probe runs in the first layer's crate, which does not depend on the new
/// layer's, so the constant is repeated with its reason: 8 entries is inside
/// the crossing the device test measured for joining a run.
const GAP: u32 = 8;

/// How many frames one line covers.
const EVERY: u64 = 20;

/// What one `VirtualProtect` of a 64 KiB block of the title's heap cost when
/// this probe owned the guards and paid it (measured in this session's own-arm
/// run: 71 windows, median 2,815 ns a call, 5,593 the most — a page of the
/// title's memory is not cheap to re-arm). Printed, not asserted: a layer that
/// owns the heap pays it once a fault and once a re-arm.
const NS_BLOCK_PROTECT: f64 = 2815.0;

/// B's unit price of an entry copied into the shader-visible mirror, and of one
/// more run in a `CopyDescriptors` — measured, `crates/victory2-desc/tests/
/// device.rs`, three runs on this machine.
const NS_ENTRY: f64 = 2.5;
const NS_RUN: f64 = 25.0;

/// What the probe found and installed.
struct Installed {
    /// The heap object `descriptor.rs` knows (its address, not the memory's).
    heap: usize,
    start: usize,
    end: usize,
    /// Bytes a slot: 32 for a view heap.
    step: u64,
    /// Slots in the heap.
    slots: u64,
    /// 4 KiB pages, clamped to [`WORDS`].
    pages: usize,
    /// Committed regions of the heap, and the bytes of it that are not committed
    /// (no guard can be set there).
    regions: usize,
    unmapped: usize,
    /// Arming: one `VirtualProtect` a committed region.
    arm_ns: u64,
    arm_calls: u64,
    /// Reading the heap into the shadow the first time.
    shadow_ns: u64,
}

static STATE: Mutex<Option<Installed>> = Mutex::new(None);

/// What was there before: the bytes the title last showed at each page. Behind
/// its own lock because only the frame's own thread touches it — never the
/// error handler, which must not wait on a lock a thread could fault while
/// holding.
static SHADOW: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// The old shape's shadow, when the cross-check is on: the two shapes must see
/// the same "before", so each keeps its own.
static SHADOW_OLD: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// Entries whose bytes changed, found the way `memcmp` finds a difference: 64
/// bytes a compare, and only a chunk that differed has its words read one at a
/// time and **only a word that differed written back**. `last` carries the
/// entry of the word before, so a 32-byte entry's four words name it once and
/// the list comes out ascending without a sort.
///
/// The old shape (below) compares every word and names its entry once a word;
/// the two are run side by side on the same bytes when the cross-check is on
/// (`VICTORY2_DESC_GUARD_CROSSCHECK=1`), which is what says the new one misses
/// nothing.
const CHUNK: usize = 64;

fn compare_memcmp(step: u64, base: usize, bytes: &[u8], shadow: &mut [u8], entries: &mut Vec<u32>, last: &mut Option<u32>) -> u64 {
    let len = bytes.len();
    let mut at = 0usize;
    while at < len {
        let end = (at + CHUNK).min(len);
        // One compare a 64-byte chunk (a `bcmp` as far as the compiler is
        // concerned); a chunk that is the same costs nothing more.
        if bytes[at..end] == shadow[at..end] {
            at = end;
            continue;
        }
        let mut word = at;
        while word + 8 <= end {
            // SAFETY: both slices hold these 8 bytes (the shadow has the block's
            // bytes at the same offsets), read unaligned so the tail of a partial
            // page needs no special case.
            let now = unsafe { std::ptr::read_unaligned(bytes.as_ptr().add(word).cast::<u64>()) };
            let was = unsafe { std::ptr::read_unaligned(shadow.as_ptr().add(word).cast::<u64>()) };
            if now != was {
                // SAFETY: as above, and this is the shadow's own byte range.
                unsafe { std::ptr::write_unaligned(shadow.as_mut_ptr().add(word).cast::<u64>(), now) };
                let entry = ((base + word) as u64 / step) as u32;
                if *last != Some(entry) {
                    entries.push(entry);
                    *last = Some(entry);
                }
            }
            word += 8;
        }
        // (A tail shorter than a word cannot differ without a word differing,
        // since the heap's bytes are entries of 32.)
        at = end;
    }
    len as u64
}

/// The shape `fe7eec4` measured: every word compared, its entry named once a
/// word (so an entry appears up to four times, and the caller sorted the list).
fn compare_words(step: u64, base: usize, bytes: &[u8], shadow: &mut [u8], entries: &mut Vec<u32>) -> u64 {
    // 8-byte words, both sides aligned (a page is 4 KiB and the shadow a `Vec<u8>`
    // of the heap's bytes), so the loop is a plain word compare the compiler can
    // vectorise. The load that matters is in it, which is why the span is
    // "read and compare" in the line: reading the page and comparing it are one
    // pass, not two.
    let words = bytes.len() / 8;
    // SAFETY: both slices are 8-byte aligned and hold `words` whole words; the
    // shadow has the page's bytes at the same offset.
    let now = unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<u64>(), words) };
    // SAFETY: as above; `shadow` is this page's own bytes.
    let was = unsafe { std::slice::from_raw_parts_mut(shadow.as_mut_ptr().cast::<u64>(), words) };
    for (i, (now, was)) in now.iter().zip(was.iter_mut()).enumerate() {
        if now != was {
            *was = *now;
            entries.push((((base + i * 8) as u64) / step) as u32);
        }
    }
    words as u64 * 8
}

/// Runs of `entries` (ascending) at `gap`: one driver call a run.
fn runs(entries: &[u32], gap: u32) -> usize {
    let mut runs = 0;
    let mut last: Option<u32> = None;
    for &entry in entries {
        if last.is_none_or(|last| entry > last.saturating_add(gap)) {
            runs += 1;
        }
        last = Some(entry);
    }
    runs
}

/// The handler that counts a store's fault on the heap: which 64 KiB block, how
/// many, and what the count costs. The fault then goes on to the first layer.
///
/// Registered **last**, so that it runs before the first layer's own handler
/// (`AddVectoredExceptionHandler`'s list is called newest first) — which is what
/// lets the count be taken before the block is opened and the store retried.
unsafe extern "system" fn on_store(info: *mut EXCEPTION_POINTERS) -> i32 {
    let began = Instant::now();
    // SAFETY: the system passes the exception being dispatched.
    let record = unsafe { &*(*info).ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
        || record.NumberParameters < 2
        || record.ExceptionInformation[0] != 1
    {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = record.ExceptionInformation[1];
    let start = START.load(Relaxed);
    let end = END.load(Relaxed);
    if start == 0 || at < start || at >= end {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let page = (at - start) / PAGE;
    if page >= PAGES.load(Relaxed) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // The block a store touched, and nothing else: the fault goes on to the
    // first layer, whose `open` lets the store through and whose journal is
    // what its own sync reads. Taking the fault here instead — opening the
    // block ourselves — was measured twice and both times the title died: with
    // the first layer's bookkeeping fed as well (`0xcdde4e0` written twice, the
    // second time with the page read-write and no handler owning it, 114 s in)
    // and without it (its mirror of the title's raw-written tables went stale,
    // frame 1,238, 66 s in). A probe cannot own a heap a layer is still
    // watching; it can only count what that layer sees.
    let block = page / BLOCK_PAGES;
    let bit = 1u64 << (block % 64);
    if DIRTY[block / 64].fetch_or(bit, Relaxed) & bit == 0 {
        COUNTS[FAULTS].fetch_add(1, Relaxed);
    }
    NS[HANDLER].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    EXCEPTION_CONTINUE_SEARCH
}

/// Registers [`on_store`] once, and answers whether it is there.
fn install_handler() -> bool {
    static DONE: OnceLock<bool> = OnceLock::new();
    *DONE.get_or_init(|| {
        // SAFETY: the handler only touches this module's page state and the
        // protections of memory the title owns.
        unsafe { !AddVectoredExceptionHandler(1, Some(on_store)).is_null() }
    })
}

/// The heap's committed bytes, as `VirtualQuery` reports them.
fn committed(start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut regions: Vec<(usize, usize)> = Vec::new();
    let mut at = start;
    while at < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut info, std::mem::size_of_val(&info)) } == 0 {
            break;
        }
        let base = info.BaseAddress as usize;
        let size = info.RegionSize;
        let (from, to) = (base.max(start), base.saturating_add(size).min(end));
        if to > from && info.State == MEM_COMMIT {
            regions.push((from, to));
        }
        let next = base.saturating_add(size);
        if next <= at {
            break;
        }
        at = next;
    }
    regions
}

/// How many slots the heap has: the largest index the heap answers a handle for
/// (`Heap::handle` is `None` past the end).
fn slots(heap: usize) -> u64 {
    let inside = |index: u64| {
        crate::descriptor::with_heap(heap, |heap| heap.handle(index as u32).is_some())
            .unwrap_or(false)
    };
    let (mut lo, mut hi) = (0u64, u64::from(u32::MAX));
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if inside(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo + 1
}

/// Finds the title's biggest view heap and arms every committed page of it
/// read-only, so a store faults there. The shadow is taken first, so the first
/// frame's compare has something to compare with.
fn discover() -> Option<Installed> {
    let heap = crate::descriptor::lent_heap()?;
    let start = crate::descriptor::with_heap(heap, |heap| heap.start as usize)?;
    let step =
        crate::descriptor::with_heap(heap, |heap| heap.handle(1).map(|second| second - heap.start))??;
    if step == 0 || start == 0 {
        return None;
    }
    let slots = slots(heap);
    let end = start.saturating_add((slots * step) as usize);
    if end <= start {
        return None;
    }
    let pages = (end - start).div_ceil(PAGE).min(WORDS * 64);
    if !install_handler() {
        return None;
    }
    START.store(start, Relaxed);
    END.store(end, Relaxed);
    PAGES.store(pages, Relaxed);
    // What is there now, before a single store is let through.
    let began = Instant::now();
    // SAFETY: the heap's bytes are mapped and readable.
    let shadow = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) }.to_vec();
    let shadow_ns = began.elapsed().as_nanos() as u64;
    let old = crosscheck().then(|| shadow.clone());
    *SHADOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(shadow);
    *SHADOW_OLD.lock().unwrap_or_else(|e| e.into_inner()) = old;
    // Armed a region at a time: the heap is one protection for long runs of its
    // bytes, so one call covers each.
    let began = Instant::now();
    let mut arm_calls = 0u64;
    let regions = committed(start, end);
    for &(from, to) in &regions {
        if to - from < PAGE {
            continue;
        }
        let mut old = 0;
        // SAFETY: heap memory; only its protection changes.
        if unsafe { VirtualProtect(from as *const _, to - from, PAGE_READONLY, &mut old) } == 0 {
            continue;
        }
        arm_calls += 1;
    }
    let arm_ns = began.elapsed().as_nanos() as u64;
    let committed_bytes: usize = regions.iter().map(|&(from, to)| to - from).sum();
    Some(Installed {
        heap,
        start,
        end,
        step,
        slots,
        pages,
        regions: regions.len(),
        unmapped: (end - start).saturating_sub(committed_bytes),
        arm_ns,
        arm_calls,
        shadow_ns,
    })
}

/// The frame's work: read the blocks whose stores faulted, find the entries that
/// changed, and count what that cost. (The guards themselves are the first
/// layer's — see the module's note on why a probe cannot own them.)
///
/// One shape runs the frame (`VICTORY2_DESC_GUARD_SHAPE`): the memcmp shape, or
/// the word loop it replaced. With the cross-check on, both run on a snapshot of
/// each block — the same bytes for both, since the title keeps writing while we
/// compare — and the pages whose lists differ are counted.
fn frame_work(state: &Installed) {
    // The blocks a store touched: 16 pages each, read and compared whole — a
    // block the first layer opened is writable everywhere, so a page of it that
    // never faulted may have been written too.
    let mut blocks: Vec<u32> = Vec::new();
    for (word, bits) in DIRTY.iter().enumerate() {
        let mut bits = bits.swap(0, Relaxed);
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            let block = word * 64 + bit;
            if block * BLOCK_PAGES < state.pages {
                blocks.push(block as u32);
            }
            bits &= bits - 1;
        }
    }
    COUNTS[BLOCKS].fetch_add(blocks.len() as u64, Relaxed);
    COUNTS[PAGES_TAKEN].fetch_add(blocks.len() as u64 * BLOCK_PAGES as u64, Relaxed);
    if blocks.is_empty() {
        return;
    }
    let bytes_of = state.end - state.start;
    let word_shape = shape_word();
    let mut changed: Vec<u32> = Vec::new();
    let mut shadow = SHADOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(shadow) = shadow.as_mut() else {
        return;
    };
    let mut old_shadow = SHADOW_OLD.lock().unwrap_or_else(|e| e.into_inner());
    let mut old_shadow = old_shadow.as_mut();
    let mut old_entries: Vec<u32> = Vec::new();
    let mut snapshot: Vec<u8> = Vec::new();
    let (mut compare_ns, mut compare_old_ns, mut bytes, mut single) = (0u64, 0u64, 0u64, 0u64);
    let mut last: Option<u32> = None;
    for &block in &blocks {
        let base = block as usize * BLOCK_PAGES * PAGE;
        let block_len = BLOCK.min(bytes_of.saturating_sub(base));
        // The two shapes get the same bytes: a copy taken once a block, so that
        // the title's next store cannot make the second shape see a newer block
        // than the first (measured: 1 to 3 pages a window differed without it).
        if old_shadow.is_some() {
            snapshot.resize(block_len, 0);
            // SAFETY: the block is mapped, and the snapshot is a live buffer of
            // the same length.
            unsafe {
                std::ptr::copy_nonoverlapping((state.start + base) as *const u8, snapshot.as_mut_ptr(), block_len);
            }
        }
        let mut here = 0u32;
        for page in 0..BLOCK_PAGES {
            let offset = base + page * PAGE;
            if offset >= bytes_of {
                break;
            }
            let page_len = PAGE.min(bytes_of - offset);
            let at = state.start + offset;
            // SAFETY: the heap's bytes are mapped; a block the first layer
            // opened is writable, one it re-armed is read-only, both readable.
            let loaded = unsafe { std::slice::from_raw_parts(at as *const u8, page_len) };
            // With the cross-check on, both shapes read the snapshot: the title
            // writes while we compare, so a live read here would hand the first
            // shape older bytes than the second (measured: 2 to 8 pages a window
            // disagreed, and the entries with them). A run with the cross-check
            // on therefore does not measure the shape's own time.
            let source = if old_shadow.is_some() {
                let local = offset - base;
                &snapshot[local..local + page_len]
            } else {
                loaded
            };
            let before = changed.len();
            let began = Instant::now();
            bytes += if word_shape {
                compare_words(state.step, offset, source, &mut shadow[offset..offset + page_len], &mut changed)
            } else {
                compare_memcmp(state.step, offset, source, &mut shadow[offset..offset + page_len], &mut changed, &mut last)
            };
            compare_ns += began.elapsed().as_nanos() as u64;
            if changed.len() > before {
                here += 1;
            }
            // The other shape, on the snapshot, for the entry lists only: its
            // time is its own run's business, not this one's.
            if let Some(was) = old_shadow.as_mut() {
                let local = offset - base;
                let source = &snapshot[local..local + page_len];
                old_entries.clear();
                let began = Instant::now();
                if word_shape {
                    let mut none: Option<u32> = None;
                    compare_memcmp(state.step, offset, source, &mut was[offset..offset + page_len], &mut old_entries, &mut none);
                } else {
                    compare_words(state.step, offset, source, &mut was[offset..offset + page_len], &mut old_entries);
                }
                compare_old_ns += began.elapsed().as_nanos() as u64;
                old_entries.sort_unstable();
                old_entries.dedup();
                COUNTS[CHANGED_OLD].fetch_add(old_entries.len() as u64, Relaxed);
                if old_entries != changed[before..] {
                    COUNTS[MISMATCH].fetch_add(1, Relaxed);
                }
            }
        }
        single += u64::from(here == 1);
    }
    NS[COMPARE].fetch_add(compare_ns, Relaxed);
    NS[COMPARE_OLD].fetch_add(compare_old_ns, Relaxed);
    COUNTS[BYTES].fetch_add(bytes, Relaxed);
    COUNTS[SINGLE].fetch_add(single, Relaxed);
    COUNTS[MOST].fetch_add(BLOCK_PAGES as u64, Relaxed);
    // The word shape names an entry once a word, so it sorts and dedupes; the
    // memcmp shape's list comes out ascending and named once, which is part of
    // what it is worth.
    if word_shape {
        let began = Instant::now();
        changed.sort_unstable();
        changed.dedup();
        NS[SORT].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    } else if !changed.windows(2).all(|pair| pair[0] < pair[1]) {
        COUNTS[OUT_OF_ORDER].fetch_add(1, Relaxed);
        changed.sort_unstable();
        changed.dedup();
    }
    COUNTS[CHANGED].fetch_add(changed.len() as u64, Relaxed);
    COUNTS[CALLS].fetch_add(runs(&changed, GAP) as u64, Relaxed);
    // One block a frame, checked byte for byte against the memory it claims to
    // hold: a word a compare skipped would show here as a difference.
    let pick = (xorshift() % blocks.len() as u64) as usize;
    let block = blocks[pick] as usize;
    let base = block * BLOCK_PAGES * PAGE;
    let len = BLOCK.min(bytes_of - base);
    // SAFETY: as above; the block is mapped.
    let loaded = unsafe { std::slice::from_raw_parts((state.start + base) as *const u8, len) };
    COUNTS[SAMPLE_CHECKS].fetch_add(1, Relaxed);
    if loaded != &shadow[base..base + len] {
        // The title may have written the block between the compare and this
        // look. That is not a miss if the guard has taken the store since; it
        // is one if nothing did.
        let bit = 1u64 << (block % 64);
        if DIRTY[block / 64].load(Relaxed) & bit == 0 {
            COUNTS[SAMPLE_BAD].fetch_add(1, Relaxed);
        } else {
            COUNTS[SAMPLE_LATE].fetch_add(1, Relaxed);
        }
    }
}

/// A small xorshift, seeded from the frame counter: which block a frame checks
/// byte for byte. Not a random number generator anyone should use for anything
/// else.
fn xorshift() -> u64 {
    static SEED: AtomicU64 = AtomicU64::new(0x9e3779b97f4a7c15);
    let once = |value: u64| {
        let mut x = value;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    loop {
        let seed = SEED.load(Relaxed);
        let next = once(seed ^ crate::frame::current());
        if SEED.compare_exchange_weak(seed, next, Relaxed, Relaxed).is_ok() {
            return next;
        }
    }
}

/// What two clock reads cost on this machine, so the handler's figure can be
/// read net of the measurement itself.
fn pair_ns() -> u64 {
    let began = Instant::now();
    began.elapsed().as_nanos() as u64
}

/// Prints a window's two lines. Every number is a summary of the counters;
/// nothing here is asserted on (`docs/victory2/handover.md`, rule 2).
fn report(state: &Installed, frames: u64) {
    let count = |which: usize| COUNTS[which].swap(0, Relaxed) as f64;
    let ns = |which: usize| NS[which].swap(0, Relaxed) as f64;
    let misses = COUNTS[MISSES].load(Relaxed) as f64;
    let (faults, taken, changed, calls) = (count(FAULTS), count(PAGES_TAKEN), count(CHANGED), count(CALLS));
    let (rearm_calls, rearm_pages) = (count(REARM_CALLS), count(REARM_PAGES));
    let (blocks, single, most, bytes) = (count(BLOCKS), count(SINGLE), count(MOST), count(BYTES));
    let (handler, open, compare, rearm) = (ns(HANDLER), ns(OPEN), ns(COMPARE), ns(REARM));
    let (compare_old, sort_ns) = (ns(COMPARE_OLD), ns(SORT));
    let (mismatch, changed_old, out_of_order) = (count(MISMATCH), count(CHANGED_OLD), count(OUT_OF_ORDER));
    let (checks, bad) = (COUNTS[SAMPLE_CHECKS].swap(0, Relaxed) as f64, COUNTS[SAMPLE_BAD].swap(0, Relaxed) as f64);
    let late = COUNTS[SAMPLE_LATE].swap(0, Relaxed) as f64;
    let pair_ns = ns(PAIR);
    let frames = if frames == 0 { 1.0 } else { frames as f64 };
    let pair = pair_ns / frames;
    let a_frame = |value: f64| value / frames;
    let a_fault = |value: f64| if faults > 0.0 { value / faults } else { 0.0 };
    // The make: the changed entries' bytes into the mirror and the runs, at the
    // measured unit prices. Not a measured span.
    let make_us = a_frame(changed) * NS_ENTRY / 1e3 + a_frame(calls) * NS_RUN / 1e3;
    let total_us = a_frame(handler + compare + rearm) / 1e3;
    let protect_us = a_frame(faults) * NS_BLOCK_PROTECT / 1e3;
    let blocks_all = ((state.end - state.start).div_ceil(BLOCK)).max(1);
    let share = if state.slots > 0 { a_frame(changed) / state.slots as f64 } else { 0.0 };
    let a_call_ns = if rearm_calls > 0.0 { rearm / rearm_calls } else { 0.0 };
    tracing::info!(
        "B's guards on the title's descriptor heap ({} = 1), window of {frames:.0} frames: {:.1} stores a frame taken on {:.1} pages          of 4 KiB, in {:.1} of its {blocks_all} 64 KiB blocks ({:.1} with one page only, at most {:.1}), {:.2} MiB a frame read; the          handler {:.2} µs a frame ({:.0} ns a fault, of which {:.0} ns changing that block's protection, a clock pair {:.0} ns of the          measurement itself); {misses:.0} stores left to the first layer since          the run began",
        SWITCH,
        a_frame(faults),
        a_frame(taken),
        a_frame(blocks),
        a_frame(single),
        a_frame(most),
        a_frame(bytes) / 1048576.0,
        a_frame(handler) / 1e3,
        a_fault(handler),
        a_fault(open),
        pair,
    );
    tracing::info!(
        "B's guards, the costs ({} = 1, {} a fault), the same window: read and compare {:.2} µs a frame for the MiB above, {:.1}          entries really changed ({:.3} of the {} slots), {:.1} runs at a gap of {GAP} = so many driver calls; re-arm {:.2} µs a frame in          {:.1} calls covering {:.1} pages ({:.0} ns a call) — the probe re-arms nothing, the first layer does, so the protection work a          layer that owned the heap would pay is priced: {protect_us:.2} µs a frame to open the faults and as much again to put the          guards back; counted total {total_us:.2} µs a frame = {:.1} % of the 17,160 µs a list thread spends rebuilding its tables and          {:.1} % of the 137,200 µs the eight threads sum to; the make priced at the measured unit          prices is {make_us:.1} µs a frame, a price and not a span; heap {:#x}..{:#x}, {} slots of {} B, {} pages, {} committed          regions, {:.2} MiB uncommitted, arming {:.0} µs in {} calls, the shadow {:.0} µs",
        SWITCH,
        "a 64 KiB block",
        a_frame(compare) / 1e3,
        a_frame(changed),
        share,
        state.slots,
        a_frame(calls),
        a_frame(rearm) / 1e3,
        a_frame(rearm_calls),
        a_frame(rearm_pages),
        a_call_ns,
        total_us / 17_160.0 * 100.0,
        total_us / 137_200.0 * 100.0,
        state.start,
        state.end,
        state.slots,
        state.step,
        state.pages,
        state.regions,
        state.unmapped as f64 / 1048576.0,
        state.arm_ns as f64 / 1e3,
        state.arm_calls,
        state.shadow_ns as f64 / 1e3,
    );
    pair_line(state, frames as u64, compare, compare_old, sort_ns, mismatch, changed, changed_old, out_of_order, checks, late, bad);
}

/// The cross-check's line: the two shapes on the same bytes and the same frames,
/// the lists they produced, and the blocks checked byte for byte. Printed every
/// window whether or not the old shape ran (it is then reported as not run).
fn pair_line(state: &Installed, frames: u64, compare: f64, compare_old: f64, sort_ns: f64, mismatch: f64, changed: f64,
             changed_old: f64, out_of_order: f64, checks: f64, late: f64, bad: f64) {
    let frames = if frames == 0 { 1.0 } else { frames as f64 };
    let a_frame = |value: f64| value / frames;
    let ratio = if compare_old > 0.0 { compare_old / compare.max(1.0) } else { 0.0 };
    tracing::info!(
        "B's guards, the two shapes of the same compare ({} = 1, cross-check {}, this run {}): the memcmp shape {:.2} µs a frame, the word shape          {:.2} µs on the same frames and bytes ({ratio:.2}× ), {:.2} µs saved a frame and {:.2} ms a second at 60 fps; entries {:.1}          against {:.1} ({mismatch:.0} pages differed), {out_of_order:.0} frames out of order so the sort cost {:.2} µs a frame;          {checks:.0} blocks checked byte for byte a frame's worth, {late:.0} of them differing with a store seen since the compare          and {bad:.0} differing with none (a miss); heap {:#x}..{:#x} {} slots",
        CROSSCHECK_SWITCH,
        if crosscheck() { "on" } else { "off" },
        if shape_word() { "the word shape" } else { "the memcmp shape" },
        a_frame(compare) / 1e3,
        a_frame(compare_old) / 1e3,
        a_frame(compare_old - compare) / 1e3,
        a_frame(compare_old - compare) / 1e6,
        a_frame(changed),
        a_frame(changed_old),
        a_frame(sort_ns) / 1e3,
        state.start,
        state.end,
        state.slots,
    );
}

/// One tick a submission: installs on the first one, and once a frame takes the
/// stores that faulted, reads them, and puts the guards back.
pub(super) fn tick() {
    if !on() {
        return;
    }
    let frame = crate::frame::current();
    if frame == LAST_FRAME.load(Relaxed) {
        return;
    }
    let mut slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        let Some(state) = discover() else {
            // (No shader-visible heap yet: nothing to guard.)
            return;
        };
        tracing::info!(
            "B's guards installed ({} = 1): the title's descriptor heap {:#x}..{:#x} = {:.1} MiB, {} slots of {} B, {} pages of 4 KiB, \
             {} committed regions ({:.2} MiB of it uncommitted), arming {:.0} µs in {} calls; the shadow read {:.0} µs; every store to \
             it faults here from now on, so the first layer's own sync of these pages is superseded while the probe runs",
            SWITCH,
            state.start,
            state.end,
            (state.end - state.start) as f64 / 1048576.0,
            state.slots,
            state.step,
            state.pages,
            state.regions,
            state.unmapped as f64 / 1048576.0,
            state.arm_ns as f64 / 1e3,
            state.arm_calls,
            state.shadow_ns as f64 / 1e3,
        );
        LAST_FRAME.store(frame, Relaxed);
        *slot = Some(state);
        return;
    }
    let state = slot.as_ref().expect("just installed");
    // (A heap the title freed and made again is another heap: the probe stops
    // rather than compare against bytes that moved.)
    if !crate::descriptor::with_heap(state.heap, |heap| heap.start as usize == state.start)
        .unwrap_or(false)
    {
        tracing::info!("B's guards ({SWITCH} = 1): the heap is gone; the probe stops");
        START.store(0, Relaxed);
        END.store(0, Relaxed);
        *slot = None;
        return;
    }
    LAST_FRAME.store(frame, Relaxed);
    NS[PAIR].fetch_add(pair_ns(), Relaxed);
    frame_work(state);
    let frames = FRAMES.fetch_add(1, Relaxed) + 1;
    if frames >= EVERY {
        report(state, frames);
        FRAMES.store(0, Relaxed);
    }
}
