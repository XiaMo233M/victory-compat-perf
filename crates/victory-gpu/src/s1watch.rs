//! S1's own write watch (`victory2-s1`'s `Watch`) asked over the same title
//! ranges the first layer's `kernel_written` asks about, for the frame line
//! (`docs/victory2/s1-design.md` §2.1). This is the seam t58 left open: the
//! design's source is the kernel's page bitmap, but the only place that
//! bitmap is asked in the game is the first layer, and `victory.exe` did not
//! link `victory2-s1` at all. Here both paths ask about one range, in one
//! frame, and the line below puts the two answers side by side.
//!
//! The order is what makes the comparison possible at all: a
//! `WRITE_WATCH_FLAG_RESET` ask clears the bits it reports, so two askers
//! cannot both reset the same pages. S1's [`Watch::peek`] does not clear
//! them (flags 0), so it reads exactly the answer the layer is about to
//! take, and the layer's resetting ask that follows still gets the same
//! pages. A peek that the kernel refuses (a range no `MEM_WRITE_WATCH`
//! reservation covers, or one that crosses two) costs half a microsecond and
//! leaves the layer's own fallback untouched.
//!
//! **What a peek costs, which t60 measured** (§2.1): the kernel prices an ask
//! by the range it walks and the pages it names, not by the bytes written —
//! 0.6-0.8 ns a KiB walked plus 115-220 ns for each 4 KiB page named (t59's
//! device-free probe). So the line below carries the peek's price split by
//! the range's size, by whether the peek was the first ask about its
//! reservation, and by the peek's number since the run began, and every peek
//! over `VICTORY2_S1_SLOW_US` is logged on its own with its range, its
//! reservation, its pages and — when the switch is on — how much of the wall
//! time the thread itself was running. The bookkeeping this module adds
//! (the answer buffer, the absolute addresses, the comparison, finding the
//! reservation, slicing a joined answer down to the range that asked for it)
//! is counted apart from the kernel's time, so the overhead the switch costs
//! is an account and not an estimate. Slicing is what a joined ask pays in
//! place of an ask a range, so the two shapes' totals are comparable only
//! with it counted.
//!
//! `VICTORY2_S1_JOIN=1` asks **once per reservation** instead of once per
//! range: the ranges of one [`Watch`] reservation are answered from one ask,
//! filtered to each range, which is the shape §2.1 wants S1 itself to have.
//! It is a measurement, not the default: a joined ask walks the whole
//! reservation (more than the ranges in it) and names the pages outside them
//! too, and it answers the ranges after the first with an answer that is
//! older than the layer's own. The line counts all three.
//!
//! `VICTORY2_S1_ASK=read-set|chunk` asks **less**: t62 priced the asks by
//! the bytes they walk (82% of the peek time is in the 142 asks of 1 MiB and
//! over), and what a peek walks is the span the first layer chose — the
//! frame's read ranges **merged** with gaps of up to 8 MiB, and each copy's
//! own span around its ranges. The gaps are not read: nothing of the frame
//! touches them, so an ask that walks them pays for bytes no page of which
//! can matter. `read-set` therefore asks only the parts of the layer's span
//! that the frame reads, and `chunk` rounds those parts out to the 1 MiB
//! chunks the first layer already counts dirt in (`crate::watch::CHUNK_PAGES`),
//! which is fewer asks and a little more walked. The read set is told to this
//! module by the asking line itself ([`note_reads`], called from
//! `crate::watch` with the page ranges it is about to ask about), so nothing
//! here guesses it: a span whose ranges were never noted is asked as the layer
//! asks it, and a peek whose read set says nothing is skipped whole. Pages
//! the layer names outside the read set are counted apart ([`OUTSIDE_READ`]),
//! never as pages S1 missed: the frame does not read them.
//!
//! `VICTORY2_S1_WATCH=1` (`victory2_s1::WATCH_SWITCH`), and off unless
//! given: with it off nothing here runs, no `Watch` is made and the frame
//! line says nothing new.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use victory2_s1::watch::KERNEL_PAGE;
use victory2_s1::{WATCH_SWITCH, Watch};

use crate::watch::PAGE;

/// `VICTORY2_S1_JOIN=1`: one S1 ask a reservation, not one a range (off unless given).
const JOIN_SWITCH: &str = "VICTORY2_S1_JOIN";
/// `VICTORY2_S1_JOIN_MAX=<MiB>`: the largest reservation one joined ask covers (64 unless given).
const JOIN_MAX_SWITCH: &str = "VICTORY2_S1_JOIN_MAX";
/// `VICTORY2_S1_SLOW_US=<µs>`: a peek this long is logged with its context (1,000 unless given).
const SLOW_SWITCH: &str = "VICTORY2_S1_SLOW_US";
/// `VICTORY2_S1_CPU=1`: read the thread's own CPU time around every peek (off unless given;
/// it costs about a third of a microsecond a peek, counted in the line's bookkeeping).
const CPU_SWITCH: &str = "VICTORY2_S1_CPU";
/// `VICTORY2_S1_ASK=read-set|chunk`: ask only the parts of the layer's span the frame reads
/// (off: the layer's span, as t62 measured it).
const ASK_SWITCH: &str = "VICTORY2_S1_ASK";
/// `VICTORY2_S1_ASK_GAP=<KiB>`: read ranges closer than this are asked together (0 unless given).
const ASK_GAP_SWITCH: &str = "VICTORY2_S1_ASK_GAP";
/// `VICTORY2_S1_ASK_CHUNK_KIB=<KiB>`: the chunk the `chunk` shape rounds its parts out to (1,024).
const ASK_CHUNK_SWITCH: &str = "VICTORY2_S1_ASK_CHUNK_KIB";

/// What a peek asks: the span the layer asks about, or only what the frame reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Shape {
    /// One ask over the layer's whole span (`VICTORY2_S1_ASK` unset).
    Span,
    /// One ask a read part of the span (`VICTORY2_S1_ASK=read-set`).
    ReadSet,
    /// One ask a chunk of the span that a read part falls in (`VICTORY2_S1_ASK=chunk`).
    Chunk,
}

/// Which shape the peek asks in (`VICTORY2_S1_ASK`; `Span` unless given).
fn shape() -> Shape {
    static SHAPE: OnceLock<Shape> = OnceLock::new();
    *SHAPE.get_or_init(|| match std::env::var(ASK_SWITCH).ok().map(|v| v.trim().to_owned()).as_deref() {
        Some("read-set" | "readset" | "read") => Shape::ReadSet,
        Some("chunk") => Shape::Chunk,
        _ => Shape::Span,
    })
}

/// The gap, in pages, under which two read ranges are one ask (`VICTORY2_S1_ASK_GAP`, KiB).
fn ask_gap() -> usize {
    static GAP: OnceLock<usize> = OnceLock::new();
    *GAP.get_or_init(|| {
        let kib = std::env::var(ASK_GAP_SWITCH).ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(0.0);
        (kib.max(0.0) as usize) / (PAGE >> 10)
    })
}

/// The pages a part of the `chunk` shape is rounded out to (`VICTORY2_S1_ASK_CHUNK_KIB`, 1 MiB by
/// default — the chunk `crate::watch::CHUNK_PAGES` counts dirt in).
fn ask_chunk() -> usize {
    static CHUNK: OnceLock<usize> = OnceLock::new();
    *CHUNK.get_or_init(|| {
        let kib = std::env::var(ASK_CHUNK_SWITCH).ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(1024.0);
        ((kib.max(64.0) as usize) / (PAGE >> 10)).max(1)
    })
}

/// Whether S1's watch is asked alongside the first layer's (`VICTORY2_S1_WATCH=1`; off otherwise).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(WATCH_SWITCH).is_ok_and(|v| v.trim() == "1"))
}

/// Whether one ask a reservation replaces one ask a range (`VICTORY2_S1_JOIN=1`).
fn join() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(JOIN_SWITCH).is_ok_and(|v| v.trim() == "1"))
}

/// The largest reservation a joined ask covers, in 64 KiB pages (`VICTORY2_S1_JOIN_MAX`, MiB).
///
/// A joined ask walks the whole reservation, so a reservation of the working set's size would
/// cost milliseconds to walk (the 24 GB bound §2.1 states); above this the range is asked alone.
fn join_max() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| {
        let mib = std::env::var(JOIN_MAX_SWITCH).ok().and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(64.0);
        ((mib.max(0.0) * 1048576.0) as usize / PAGE).max(1)
    })
}

/// A peek at least this long is logged on its own (`VICTORY2_S1_SLOW_US`, 1,000 µs).
fn slow_us() -> u64 {
    static US: OnceLock<u64> = OnceLock::new();
    *US.get_or_init(|| std::env::var(SLOW_SWITCH).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1_000))
}

/// Whether the thread's own CPU time is read around each peek (`VICTORY2_S1_CPU=1`).
fn cpu_split() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(CPU_SWITCH).is_ok_and(|v| v.trim() == "1"))
}

/// What the kernel answered S1's peek: the absolute addresses of the written
/// 4 KiB pages, as the layer's own ask reports them (ascending after
/// [`compare`] sorts them; the kernel's answer comes in its own order).
pub(crate) struct Peek {
    at: Vec<usize>,
    /// The page ranges `[first, last)` the peek asked about, when it asked
    /// less than the layer's span (`None`: the whole span, as t62 measured):
    /// what [`compare`] clips the layer's answer to, since the frame reads
    /// nothing outside them.
    scope: Option<Vec<(usize, usize)>>,
}

/// What the line counts. The first twelve are t58's; the rest are t60's
/// (the join and the bookkeeping).
const ASKS: usize = 0;
const S1_PAGES: usize = 1;
const LAYER_PAGES: usize = 2;
const DISAGREED: usize = 3;
const ONLY_LAYER: usize = 4;
const ONLY_S1: usize = 5;
const REFUSED: usize = 6;
const PEEK_NS: usize = 7;
const LONGEST_NS: usize = 8;
const PAGE64: usize = 9;
const FIRST_CODE: usize = 10;
const KIB: usize = 11;
/// The kernel asks a joined reservation made.
const JOINED_ASKS: usize = 12;
/// The ranges answered from a joined ask (its first range among them).
const SERVED: usize = 13;
/// The 4 KiB pages a joined ask named outside the ranges that asked for it.
const OUTSIDE_PAGES: usize = 14;
/// The nanoseconds between a joined ask and the ranges it answered later.
const LAG_NS: usize = 15;
/// The ranges the join could not take: no reservation, two, or one above `join_max`.
const UNJOINED: usize = 16;
/// The peeks whose range fell in a reservation (the census's denominator).
const SEEN: usize = 17;
/// The KiB a joined ask walked (the whole reservation).
const JOIN_KIB: usize = 18;
/// The layer's spans S1 was asked about (one a `peek`), which the narrowed shapes make into
/// more asks or none.
const SPANS: usize = 19;
/// The peeks a narrowed shape skipped whole: nothing of the span is read this frame.
const SKIPPED: usize = 20;
/// The KiB of the layer's spans a narrowed shape did not ask (the frame does not read them).
const SKIPPED_KIB: usize = 21;
/// The peeks a narrowed shape asked as the layer's span: the read set had nothing to say.
const FALLBACK: usize = 22;
/// The KiB of the layer's spans a narrowed shape asked (part of `KIB`).
const NARROWED_KIB: usize = 23;
/// The KiB the frame reads, as the asking line noted it (`note_reads`), asked or not.
const READ_KIB: usize = 24;
/// The read ranges noted this frame.
const READ_RANGES: usize = 25;
/// The 4 KiB pages the layer named outside the read set: counted apart, never as pages S1 missed.
const OUTSIDE_READ: usize = 26;

/// Since the last frame line: what one range's two askings found, and what
/// the peeks cost — all threads, taken by [`line`].
static COUNTS: [AtomicU64; 27] = [const { AtomicU64::new(0) }; 27];

fn tally(what: usize, n: u64) {
    COUNTS[what].fetch_add(n, Ordering::Relaxed);
}

/// The bookkeeping's own nanoseconds, apart from the kernel's: 0 growing the
/// answer buffer to the range's size, 1 turning the kernel's addresses into
/// absolute page addresses, 2 comparing the two answers, 3 finding the
/// reservation a range is in (`VirtualQuery`), 4 reading the thread's CPU,
/// 5 slicing a joined answer down to the range that asked for it (which is
/// what a joined ask pays instead of an ask a range).
const SETUP: usize = 0;
const CONVERT: usize = 1;
const COMPARE: usize = 2;
const FINDING: usize = 3;
const CPU: usize = 4;
const SERVE: usize = 5;
static BOOK: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The range-price buckets, in KiB: 1-16, 17-64, 65-256, 257-1,024, 1,025-8,192, 8,193-65,536,
/// and above. Each holds the asks in it, their nanoseconds, and the pages they named.
const SIZES: usize = 7;
static SIZE_N: [AtomicU64; SIZES] = [const { AtomicU64::new(0) }; SIZES];
static SIZE_NS: [AtomicU64; SIZES] = [const { AtomicU64::new(0) }; SIZES];
static SIZE_PAGES: [AtomicU64; SIZES] = [const { AtomicU64::new(0) }; SIZES];
static SIZE_KIB: [AtomicU64; SIZES] = [const { AtomicU64::new(0) }; SIZES];

/// The peeks that were the window's first ask about their reservation (0) and those that were not
/// (1): whether a reservation pays a setup cost the first time it is asked.
static FIRST_N: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static FIRST_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The peeks by their number since the run began: the first 100 (0), the next 900 (1), the rest
/// (2): whether the first askings of the process pay something the rest do not.
static WARM_N: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static WARM_NS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The peeks since the run began, for [`WARM_N`].
static PEEK_NO: AtomicU64 = AtomicU64::new(0);

/// The kernel's codes a refused peek can carry, named for the line.
fn named(code: u32) -> &'static str {
    match code {
        0 => "no error",
        5 => "ERROR_ACCESS_DENIED",
        87 => "ERROR_INVALID_PARAMETER",
        122 => "ERROR_INSUFFICIENT_BUFFER",
        487 => "ERROR_INVALID_ADDRESS",
        1450 => "ERROR_NO_SYSTEM_RESOURCES",
        _ => "another code",
    }
}

// ---------------------------------------------------------------------------
// Decision B's gate: is the title's descriptor heap visible to the kernel's
// write watch?
//
// B takes "which heap slots changed" from A's page-level write watch. The heap
// is the title's own memory: `descriptor::create_heap` (`descriptor.rs:1566`)
// uses the address the title places it at, and the title gets its memory from
// `XMemVirtualAlloc`. That call reserves 64 KiB-page pools as **placeholders**
// (`crates/victory-hle/src/modules/xmem.rs`: `MEM_RESERVE_PLACEHOLDER`, and
// `MEM_WRITE_WATCH` is deliberately not set on a placeholder — "placeholders
// cannot be watched"), whose physical pages are sections mapped in later.
// `GetWriteWatch` answers for a private reservation made with the watch and
// refuses a view of a section. So the question is not answered by reading the
// code: it is answered by the kernel about the heap address the game actually
// placed, which is what this probe asks.
//
// It takes the biggest view heap the layer registered (`descriptor::lent_heap`),
// its bytes from `VirtualQuery`, and asks `GetWriteWatch` with flags 0 — the
// layer's own asks keep their bits — once over the whole heap and once over the
// first page of every region. Then it asks the whole heap again each frame and
// prints what came back. `VICTORY2_DESC_WATCH=1`, off unless given.
// ---------------------------------------------------------------------------

/// `VICTORY2_DESC_WATCH=1`: probe the title's descriptor heap with the kernel's
/// write watch and say what it answers (off unless given).
const DESC_SWITCH: &str = "VICTORY2_DESC_WATCH";

fn desc_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(DESC_SWITCH).is_ok_and(|v| v.trim() == "1"))
}

/// One run of the heap's bytes, as `VirtualQuery` reports it, merged with the
/// run before it when nothing about them differs.
struct Region {
    base: usize,
    len: usize,
    state: u32,
    kind: u32,
    protect: u32,
    /// The allocation it is part of.
    alloc: usize,
}

/// The heap decision B's page watch would have to see, and what the kernel has
/// said about it.
struct Desc {
    /// The title heap, as `descriptor.rs` knows it (its `Heap` object).
    heap: usize,
    start: usize,
    end: usize,
    step: u64,
    slots: u64,
    regions: Vec<Region>,
    /// The one ask over the whole heap: the pages it named, or the code it
    /// refused with.
    whole: Result<usize, u32>,
    /// The first page of each region (at most 32 regions): pages, or a code.
    firsts: Vec<(usize, Result<usize, u32>)>,
    /// The heap's 64 KiB blocks the layer's guards hold (the path its own
    /// `Tracked` rides for view memory), of all blocks.
    guarded: usize,
    blocks: usize,
    /// Since the last frame line.
    asked: u64,
    refused: u64,
    pages: u64,
}

/// Since the run began: the probe's asks, the kernel's refusals, and the pages it named.
static DESC_TOTAL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The probe's state: `None` until a shader-visible heap exists.
static DESC: Mutex<Option<Desc>> = Mutex::new(None);

/// The kernel's ask over `[base, base + len)`, flags 0: the pages it names, or
/// the code it refused with. Nothing is cleared, so the layer's own ask of the
/// same range still gets its pages.
fn desc_ask(base: usize, len: usize) -> Result<usize, u32> {
    let buffer = SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
    // SAFETY: `base` is a live address of title memory and `len` bytes of it are
    // asked about; a range no watched reservation covers is answered with a
    // code by the kernel, not read.
    let mut watch = unsafe { Watch::of_with(base as *mut u8, len.max(1), buffer) };
    let answered = watch.peek_result();
    SCRATCH.with(|s| *s.borrow_mut() = watch.into_buffer());
    answered.map(|pages| pages.len())
}

/// The heap's bytes as `VirtualQuery` sees them.
fn desc_regions(start: usize, end: usize) -> Vec<Region> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut regions: Vec<Region> = Vec::new();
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
        if to > from {
            let region = Region {
                base: from,
                len: to - from,
                state: info.State,
                kind: info.Type,
                protect: info.Protect,
                alloc: info.AllocationBase as usize,
            };
            match regions.last_mut() {
                Some(last)
                    if last.state == region.state
                        && last.kind == region.kind
                        && last.protect == region.protect
                        && last.alloc == region.alloc
                        && last.base + last.len == region.base =>
                {
                    last.len += region.len;
                }
                _ => regions.push(region),
            }
        }
        let next = base.saturating_add(size);
        if next <= at {
            break;
        }
        at = next;
    }
    regions
}

/// The heap the layer registered, its bytes, and the kernel's one-time answer
/// about each part of them; `None` before a shader-visible heap exists.
fn desc_discover() -> Option<Desc> {
    let heap = crate::descriptor::lent_heap()?;
    let start = crate::descriptor::with_heap(heap, |heap| heap.start)?;
    let step = crate::descriptor::with_heap(heap, |heap| heap.handle(1).map(|second| second - heap.start))??;
    if step == 0 {
        return None;
    }
    // The heap's last index: `Heap::index` answers for an address inside it.
    let (mut lo, mut hi) = (0u64, u64::from(u32::MAX));
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let inside = crate::descriptor::with_heap(heap, |heap| heap.index(start + mid * step).is_some()).unwrap_or(false);
        if inside {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let slots = lo + 1;
    let (start, end) = (start as usize, (start + slots * step) as usize);
    let regions = desc_regions(start, end);
    let whole = desc_ask(start, end - start);
    let mut firsts = Vec::new();
    for region in regions.iter().take(32) {
        firsts.push((region.base, desc_ask(region.base, region.len.min(KERNEL_PAGE))));
    }
    let blocks = (end - start).div_ceil(PAGE);
    let guarded = (0..blocks)
        .filter(|&b| {
            let at = start + b * PAGE;
            crate::watch::guarded(at, (at + PAGE).min(end))
        })
        .count();
    Some(Desc {
        heap,
        start,
        end,
        step,
        slots,
        regions,
        whole,
        firsts,
        guarded,
        blocks,
        asked: 0,
        refused: 0,
        pages: 0,
    })
}

/// The state a `VirtualQuery` region is in, named.
fn desc_state(state: u32) -> &'static str {
    match state {
        0x1000 => "MEM_COMMIT",
        0x2000 => "MEM_RESERVE",
        0x10000 => "MEM_FREE",
        _ => "another state",
    }
}

/// The kind of memory a `VirtualQuery` region is, named: what tells a private
/// reservation (the watch's own memory) from a view of a section (refused).
fn desc_kind(kind: u32) -> &'static str {
    match kind {
        0x20000 => "MEM_PRIVATE",
        0x40000 => "MEM_MAPPED",
        0x1000000 => "MEM_IMAGE",
        _ => "no type",
    }
}

/// The regions as one text: how many, their bytes by state and kind, and the
/// first few in full.
fn desc_regions_text(regions: &[Region]) -> String {
    if regions.is_empty() {
        return "no region".to_owned();
    }
    let mut by_kind: Vec<(u32, u32, usize, usize)> = Vec::new();
    for r in regions {
        match by_kind.iter_mut().find(|(state, kind, _, _)| *state == r.state && *kind == r.kind) {
            Some((_, _, count, bytes)) => {
                *count += 1;
                *bytes += r.len;
            }
            None => by_kind.push((r.state, r.kind, 1, r.len)),
        }
    }
    let kinds: Vec<String> = by_kind
        .iter()
        .map(|&(state, kind, count, bytes)| {
            format!("{} {} {:.1} MiB in {count} regions", desc_kind(kind), desc_state(state), bytes as f64 / 1048576.0)
        })
        .collect();
    let first: Vec<String> = regions
        .iter()
        .take(6)
        .map(|r| format!("{:#x}+{:#x} {} {} protect {:#x}", r.base, r.len, desc_state(r.state), desc_kind(r.kind), r.protect))
        .collect();
    format!("{} regions: {}; first: {}", regions.len(), kinds.join(", "), first.join("; "))
}

/// [`line`]'s decision-B line: the heap, what `VirtualQuery` says it is, and
/// what `GetWriteWatch` answers for it — the first frame in full, then the
/// per-frame count. Printed only with `VICTORY2_DESC_WATCH=1`.
fn desc_line() {
    if !desc_on() {
        return;
    }
    static NO_HEAP: AtomicU64 = AtomicU64::new(0);
    let mut slot = DESC.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(desc) = slot.as_mut()
        && !crate::descriptor::with_heap(desc.heap, |heap| heap.start as usize == desc.start).unwrap_or(false)
    {
        *slot = None;
    }
    if slot.is_none() {
        *slot = desc_discover();
    }
    let Some(desc) = slot.as_mut() else {
        let n = NO_HEAP.fetch_add(1, Ordering::Relaxed);
        if n % 60 == 0 {
            tracing::info!(
                "decision B's gate ({} = 1): no shader-visible descriptor heap yet (no descriptor heap the layer would mirror has been \
                 drawn through), {n} frame lines waited",
                DESC_SWITCH
            );
        }
        return;
    };
    let began = Instant::now();
    let answered = desc_ask(desc.start, desc.end - desc.start);
    let ns = ns_since(began);
    desc.asked += 1;
    DESC_TOTAL[0].fetch_add(1, Ordering::Relaxed);
    let code = match &answered {
        Ok(pages) => {
            desc.pages += *pages as u64;
            DESC_TOTAL[2].fetch_add(*pages as u64, Ordering::Relaxed);
            0
        }
        Err(code) => {
            desc.refused += 1;
            DESC_TOTAL[1].fetch_add(1, Ordering::Relaxed);
            *code
        }
    };
    let mi = |bytes: usize| bytes as f64 / 1048576.0;
    if desc.asked == 1 {
        let answers: Vec<String> = desc
            .firsts
            .iter()
            .map(|&(base, answer)| match answer {
                Ok(pages) => format!("{base:#x}: {pages} pages"),
                Err(code) => format!("{base:#x}: {code} {}", named(code)),
            })
            .collect();
        tracing::info!(
            "decision B's gate ({} = 1): the title's descriptor heap {:#x}..{:#x} — {} slots of {} B = {:.1} MiB, reserved from \
             {:#x}; VirtualQuery: {}; one GetWriteWatch over the whole heap: {}; its first page in each of the {} regions asked: {}; \
             the layer's own guards hold {} of its {} 64 KiB blocks",
            DESC_SWITCH,
            desc.start,
            desc.end,
            desc.slots,
            desc.step,
            mi(desc.end - desc.start),
            desc.regions.first().map_or(0, |r| r.alloc),
            desc_regions_text(&desc.regions),
            match desc.whole {
                Ok(pages) => format!("{pages} pages of 4 KiB named"),
                Err(code) => format!("refused with {code} ({})", named(code)),
            },
            desc.firsts.len(),
            if answers.is_empty() { "none".to_owned() } else { answers.join(", ") },
            desc.guarded,
            desc.blocks,
        );
    }
    tracing::info!(
        "the descriptor heap's page watch at this frame line ({} = 1): {} ask over {} MiB, {} refused ({} {}), {} pages of 4 KiB named \
         by the kernel = {:.1} MiB; since the run began {} asks, {} refused, {} pages named; {:.2} µs an ask; the layer's own line on \
         the descriptor pages is beside this",
        DESC_SWITCH,
        desc.asked,
        mi(desc.end - desc.start),
        desc.refused,
        code,
        named(code),
        desc.pages,
        desc.pages as f64 * KERNEL_PAGE as f64 / 1048576.0,
        DESC_TOTAL[0].load(Ordering::Relaxed),
        DESC_TOTAL[1].load(Ordering::Relaxed),
        DESC_TOTAL[2].load(Ordering::Relaxed),
        ns as f64 / 1e3,
    );
}

fn ns_since(began: Instant) -> u64 {
    began.elapsed().as_nanos() as u64
}

// The one answer buffer a thread asks with: made once and kept, so an ask pays
// the kernel and not a zeroed `len / 4 KiB` array (the title's ranges are
// megabytes, so making one per peek would clear 4.5 MB a frame).
thread_local! {
    static SCRATCH: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// One kernel ask over the bytes `[base, base + len)` with `Watch`, with the
/// thread's kept buffer: the answer as page numbers relative to `base`, and
/// the nanoseconds the ask took (the buffer's growth is counted apart).
fn ask_kernel(base: usize, len: usize) -> (Result<Vec<u64>, u32>, u64) {
    let buffer = SCRATCH.with(|s| std::mem::take(&mut *s.borrow_mut()));
    let began = Instant::now();
    // SAFETY: `base` is a page-aligned address of title memory inside one
    // reservation made with `MEM_WRITE_WATCH` (a range the kernel refuses is
    // answered with a code, not read), and the buffer is this thread's own,
    // empty here.
    let mut watch = unsafe { Watch::of_with(base as *mut u8, len, buffer) };
    BOOK[SETUP].fetch_add(ns_since(began), Ordering::Relaxed);
    let began = Instant::now();
    let answered = watch.peek_result();
    let ns = ns_since(began);
    SCRATCH.with(|s| *s.borrow_mut() = watch.into_buffer());
    (answered, ns)
}

/// The thread's own CPU time (kernel and user) in nanoseconds, or `None` when
/// the call fails: what tells "the kernel worked 13 ms" from "the thread was
/// not running for most of the 13 ms".
fn thread_cpu_ns() -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero.clone(), zero.clone(), zero.clone(), zero);
    // SAFETY: four `FILETIME`s the call writes, and the pseudo-handle of this thread.
    let got = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    if got == 0 {
        return None;
    }
    let ns = |t: &FILETIME| ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) * 100;
    Some(ns(&kernel) + ns(&user))
}

/// What a peek knows about itself, for the price buckets and the slow line.
struct Where {
    /// The peek's number since the run began.
    number: u64,
    /// The reservation's length in KiB, when the range fell in one (0: not asked).
    res_kib: u64,
    /// Is this the window's first ask about that reservation?
    first_of_res: bool,
    /// The thread's CPU time before the ask, when `VICTORY2_S1_CPU=1`.
    cpu: Option<u64>,
}

/// S1's peek over the 64 KiB pages `[first, last)`, before the layer's own
/// resetting ask of the same range; `None` when the switch is off or the
/// kernel refused (the layer then falls back as it did).
pub(crate) fn peek(first: usize, last: usize) -> Option<Peek> {
    if !on() {
        return None;
    }
    if first >= last {
        return None;
    }
    tally(SPANS, 1);
    match shape() {
        Shape::Span => {
            if join() { joined(first, last) } else { per_range(first, last) }
        }
        shape => narrowed(first, last, shape),
    }
}

/// The ranges this frame reads, as 64 KiB page ranges `[first, last)`: what
/// the asking line (`crate::watch`) is about to ask the kernel about. Told
/// before the ask it belongs to, so a peek inside that ask knows it: the
/// first layer merges its ranges into spans (8 MiB apart at most, and a
/// copy's span around its own ranges) and only the parts that were noted are
/// read.
pub(crate) fn note_reads(pieces: &[(usize, usize)]) {
    if !on() || shape() == Shape::Span {
        return;
    }
    note_reads_always(pieces);
}

/// [`note_reads`] without the switches, for the tests.
fn note_reads_always(pieces: &[(usize, usize)]) {
    if pieces.is_empty() {
        return;
    }
    let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
    let kib: u64 = pieces.iter().map(|&(a, b)| (b.saturating_sub(a) * (PAGE >> 10)) as u64).sum();
    tally(READ_RANGES, pieces.len() as u64);
    tally(READ_KIB, kib);
    reads.ranges.extend(pieces.iter().copied().filter(|&(a, b)| a < b));
    reads.sorted = false;
}

/// The frame's read ranges, merged when a peek needs them.
static READS: Mutex<Reads> = Mutex::new(Reads { ranges: Vec::new(), sorted: true });

struct Reads {
    /// Page ranges `[first, last)`, in the order noted until something sorts them.
    ranges: Vec<(usize, usize)>,
    /// Are they sorted and disjoint?
    sorted: bool,
}

impl Reads {
    /// The parts of `[first, last)` the frame reads: its ranges cut to the
    /// span, cut again to `chunk`-page chunks for [`Shape::Chunk`], and
    /// merged when nearer than [`ask_gap`]. Empty when the frame reads none
    /// of the span.
    fn parts(&mut self, first: usize, last: usize, shape: Shape) -> Vec<(usize, usize)> {
        if !self.sorted {
            self.ranges.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::with_capacity(self.ranges.len());
            for &(a, b) in &self.ranges {
                match merged.last_mut() {
                    Some((_, e)) if a <= *e => *e = (*e).max(b),
                    _ => merged.push((a, b)),
                }
            }
            self.ranges = merged;
            self.sorted = true;
        }
        let from = self.ranges.partition_point(|r| r.1 <= first);
        let gap = ask_gap();
        let chunk = ask_chunk();
        let mut parts: Vec<(usize, usize)> = Vec::new();
        for &(a, b) in &self.ranges[from..] {
            if a >= last {
                break;
            }
            let (mut a, mut b) = (a.max(first), b.min(last));
            if shape == Shape::Chunk {
                a = a / chunk * chunk;
                b = b.div_ceil(chunk) * chunk;
            }
            let (a, b) = (a.max(first), b.min(last));
            if a >= b {
                continue;
            }
            match parts.last_mut() {
                Some((_, e)) if a <= *e + gap => *e = (*e).max(b),
                _ => parts.push((a, b)),
            }
        }
        parts
    }
}

/// [`Shape::ReadSet`] and [`Shape::Chunk`]: one ask a read part of the layer's
/// span, and none for a part that is not read. A span whose read set says
/// nothing (the note came after this ask, or there is none) is asked as the
/// layer asks it, counted apart.
fn narrowed(first: usize, last: usize, shape: Shape) -> Option<Peek> {
    let span_kib = ((last - first) * (PAGE >> 10)) as u64;
    let (parts, noted) = {
        let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
        let noted = !reads.ranges.is_empty();
        (reads.parts(first, last, shape), noted)
    };
    if parts.is_empty() {
        if !noted {
            // Nothing noted at all: the read set cannot say, so ask the span.
            tally(FALLBACK, 1);
            return per_range(first, last);
        }
        // Nothing of this span is read this frame: no ask, and nothing to compare.
        tally(SKIPPED, 1);
        tally(SKIPPED_KIB, span_kib);
        return None;
    }
    tally(SKIPPED_KIB, span_kib.saturating_sub(((parts.iter().map(|&(a, b)| b - a).sum::<usize>()) * (PAGE >> 10)) as u64));
    let mut at: Vec<usize> = Vec::new();
    for &(a, b) in &parts {
        let kib = ((b - a) * (PAGE >> 10)) as u64;
        let where_ = where_(a);
        let (answered, ns) = ask_kernel(a * PAGE, (b - a) * PAGE);
        tally(KIB, kib);
        tally(NARROWED_KIB, kib);
        match finish(a, b, a * PAGE, kib, where_, answered, ns, false) {
            Ok(mut pages) => at.append(&mut pages),
            // A part the kernel refused: the peek answers nothing, as a
            // refused ask over the whole span would.
            Err(_) => return None,
        }
    }
    Some(Peek { at, scope: Some(parts) })
}

/// One ask a range: the shape t58 measured.
fn per_range(first: usize, last: usize) -> Option<Peek> {
    let kib = ((last - first) * (PAGE >> 10)) as u64;
    let where_ = where_(first);
    let (answered, ns) = ask_kernel(first * PAGE, (last - first) * PAGE);
    tally(KIB, kib);
    finish(first, last, first * PAGE, kib, where_, answered, ns, false).ok().map(|at| Peek { at, scope: None })
}

/// One ask a reservation, the answer kept for the window's other ranges in it
/// (`VICTORY2_S1_JOIN=1`).
fn joined(first: usize, last: usize) -> Option<Peek> {
    let Some((base_page, end_page)) = reservation_of(first) else {
        tally(UNJOINED, 1);
        return per_range(first, last);
    };
    if last > end_page || end_page - base_page > join_max() {
        tally(UNJOINED, 1);
        return per_range(first, last);
    }
    let mut cache = joined_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = cache.get(&base_page) {
        return serve(entry, first, last);
    }
    let (base, len) = (base_page * PAGE, (end_page - base_page) * PAGE);
    let where_ = where_(first);
    let (answered, ns) = ask_kernel(base, len);
    tally(JOINED_ASKS, 1);
    tally(JOIN_KIB, (len >> 10) as u64);
    let answer = match finish(first, last, base, (len >> 10) as u64, where_, answered, ns, true) {
        Ok(at) => Answer::Pages(at),
        Err(code) => Answer::Refused(code),
    };
    let entry = Joined { answer, taken: Instant::now() };
    let served = serve(&entry, first, last);
    cache.insert(base_page, entry);
    served
}

/// [`Where`] for the peek about to be made, and the window's census of the
/// reservation the range is in (the base and its length, counted once).
fn where_(first: usize) -> Where {
    let number = PEEK_NO.fetch_add(1, Ordering::Relaxed);
    let mut res_kib = 0;
    let mut first_of_res = false;
    if let Some((base_page, end_page)) = reservation_of(first) {
        tally(SEEN, 1);
        res_kib = ((end_page - base_page) * (PAGE >> 10)) as u64;
        let mut seen = WINDOW_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        first_of_res = !seen.iter().any(|&(base, _)| base == base_page);
        if first_of_res {
            seen.push((base_page, end_page));
        }
    }
    let cpu = if cpu_split() {
        let began = Instant::now();
        let got = thread_cpu_ns();
        BOOK[CPU].fetch_add(ns_since(began), Ordering::Relaxed);
        got
    } else {
        None
    };
    Where { number, res_kib, first_of_res, cpu }
}

/// Turns the kernel's answer into absolute addresses, counts it, and logs a
/// slow peek with what it knows. `walked_kib` is the range the kernel walked,
/// which for a joined ask is the whole reservation.
fn finish(
    first: usize,
    last: usize,
    base: usize,
    walked_kib: u64,
    where_: Where,
    answered: Result<Vec<u64>, u32>,
    ns: u64,
    joined: bool,
) -> Result<Vec<usize>, u32> {
    let kib = ((last - first) * (PAGE >> 10)) as u64;
    tally(ASKS, 1);
    tally(PEEK_NS, ns);
    COUNTS[LONGEST_NS].fetch_max(ns, Ordering::Relaxed);
    let bucket = size_bucket(walked_kib);
    SIZE_N[bucket].fetch_add(1, Ordering::Relaxed);
    SIZE_NS[bucket].fetch_add(ns, Ordering::Relaxed);
    SIZE_KIB[bucket].fetch_add(walked_kib, Ordering::Relaxed);
    FIRST_N[usize::from(!where_.first_of_res)].fetch_add(1, Ordering::Relaxed);
    FIRST_NS[usize::from(!where_.first_of_res)].fetch_add(ns, Ordering::Relaxed);
    let warm = match where_.number {
        0..100 => 0,
        100..1_000 => 1,
        _ => 2,
    };
    WARM_N[warm].fetch_add(1, Ordering::Relaxed);
    WARM_NS[warm].fetch_add(ns, Ordering::Relaxed);
    match answered {
        Ok(pages) => {
            let began = Instant::now();
            let mut at: Vec<usize> = pages.iter().map(|&page| base + page as usize * KERNEL_PAGE).collect();
            BOOK[CONVERT].fetch_add(ns_since(began), Ordering::Relaxed);
            SIZE_PAGES[bucket].fetch_add(at.len() as u64, Ordering::Relaxed);
            // A joined answer is served range by range, which is a binary search: keep it ascending.
            let inside = if joined {
                at.sort_unstable();
                in_range(&at, first, last)
            } else {
                at.len()
            };
            if joined {
                // The pages the reservation has written outside the ranges that asked for it.
                tally(OUTSIDE_PAGES, (at.len() - inside) as u64);
            } else {
                tally(S1_PAGES, at.len() as u64);
            }
            if ns >= slow_us() * 1_000 {
                let began = Instant::now();
                let after = thread_cpu_ns();
                BOOK[CPU].fetch_add(ns_since(began), Ordering::Relaxed);
                let cpu_ns = where_.cpu.zip(after).map(|(before, after)| after.saturating_sub(before));
                tracing::warn!(
                    "S1's peek over {kib} KiB ({} of a {:.1} MB reservation, its {} ask about it this window, the {}th peek since the \
                     run began) took {:.1} µs and named {inside} pages of 4 KiB{}",
                    if joined { "the whole" } else { "part" },
                    where_.res_kib as f64 / 1024.0,
                    if where_.first_of_res { "first" } else { "next" },
                    where_.number,
                    ns as f64 / 1e3,
                    match cpu_ns {
                        Some(cpu) => format!(
                            "; the thread's own CPU ran {:.1} µs of it, so {:.1} µs was not this thread's",
                            cpu as f64 / 1e3,
                            (ns.saturating_sub(cpu)) as f64 / 1e3
                        ),
                        None => String::new(),
                    },
                );
            }
            Ok(at)
        }
        Err(code) => {
            // A joined refusal is counted per range it answers (`serve`), not once.
            if !joined {
                tally(REFUSED, 1);
            }
            let _ = COUNTS[FIRST_CODE].compare_exchange(0, u64::from(code), Ordering::Relaxed, Ordering::Relaxed);
            if ns >= slow_us() * 1_000 {
                let cpu_ns = where_.cpu.and_then(|before| {
                    let began = Instant::now();
                    let after = thread_cpu_ns();
                    BOOK[CPU].fetch_add(ns_since(began), Ordering::Relaxed);
                    after.map(|after| after.saturating_sub(before))
                });
                tracing::warn!(
                    "S1's peek over {kib} KiB (of a {:.1} MB reservation) was refused with {code} ({}) after {:.1} µs{}",
                    where_.res_kib as f64 / 1024.0,
                    named(code),
                    ns as f64 / 1e3,
                    match cpu_ns {
                        Some(cpu) => format!(", {:.1} µs of it the thread's own CPU", cpu as f64 / 1e3),
                        None => String::new(),
                    },
                );
            }
            Err(code)
        }
    }
}

/// The 4 KiB pages of `at` (ascending) that fall in the 64 KiB pages `[first, last)`.
fn in_range(at: &[usize], first: usize, last: usize) -> usize {
    let (lo, hi) = (first * PAGE, last * PAGE);
    let i = at.partition_point(|&x| x < lo);
    let j = at.partition_point(|&x| x < hi);
    j.saturating_sub(i)
}

/// A joined ask's answer, kept for the window.
enum Answer {
    /// The pages the reservation has written, absolute and ascending.
    Pages(Vec<usize>),
    /// The kernel refused the whole reservation with this code.
    Refused(u32),
}

struct Joined {
    answer: Answer,
    taken: Instant,
}

/// The window's joined answers, by the reservation's base page.
fn joined_cache() -> &'static Mutex<HashMap<usize, Joined>> {
    static JOINED: OnceLock<Mutex<HashMap<usize, Joined>>> = OnceLock::new();
    JOINED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The reservations the window's peeks fell in, for the census: `(base page, end page)`.
static WINDOW_SEEN: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// Answers `[first, last)` from a joined ask, counting the pages it names in
/// the range and how old the answer is by then.
fn serve(entry: &Joined, first: usize, last: usize) -> Option<Peek> {
    match &entry.answer {
        Answer::Refused(code) => {
            tally(REFUSED, 1);
            let _ = COUNTS[FIRST_CODE].compare_exchange(0, u64::from(*code), Ordering::Relaxed, Ordering::Relaxed);
            None
        }
        Answer::Pages(at) => {
            tally(SERVED, 1);
            tally(LAG_NS, ns_since(entry.taken));
            tally(KIB, ((last - first) * (PAGE >> 10)) as u64);
            let began = Instant::now();
            let (lo, hi) = (first * PAGE, last * PAGE);
            let i = at.partition_point(|&x| x < lo);
            let j = at.partition_point(|&x| x < hi);
            let inside = &at[i..j];
            tally(S1_PAGES, inside.len() as u64);
            let served = Peek { at: inside.to_vec(), scope: None };
            BOOK[SERVE].fetch_add(ns_since(began), Ordering::Relaxed);
            Some(served)
        }
    }
}

/// The reservations of the title's memory, as the kernel reports them
/// (`VirtualQuery`'s allocation base and the walk to its end), `(start page,
/// end page, base page)` sorted by start: what tells one peek from another
/// about the same reservation, and what the census counts.
static LAYOUT: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// The reservation the 64 KiB page `page` falls in, `(base page, end page)`;
/// asked of the kernel once and remembered, since a reservation's extent does
/// not change while it lives.
fn reservation_of(page: usize) -> Option<(usize, usize)> {
    let began = Instant::now();
    let found = {
        let layout = LAYOUT.lock().unwrap_or_else(|e| e.into_inner());
        match layout.partition_point(|&(start, _, _)| start <= page).checked_sub(1) {
            Some(i) if page < layout[i].1 => Some((layout[i].2, layout[i].1)),
            _ => None,
        }
    };
    let found = found.or_else(|| {
        let (base, end) = query(page)?;
        let mut layout = LAYOUT.lock().unwrap_or_else(|e| e.into_inner());
        let at = layout.partition_point(|&(start, _, _)| start < base);
        if layout.get(at).is_none_or(|&(start, _, _)| start != base) {
            layout.insert(at, (base, end, base));
        }
        Some((base, end))
    });
    BOOK[FINDING].fetch_add(ns_since(began), Ordering::Relaxed);
    found
}

/// Asks the kernel where the page's reservation starts and ends: `VirtualQuery`
/// at the page for the allocation's base, then its end by doubling and halving,
/// not a step a region — the title's heap is one allocation committed in
/// thousands of parts, so a step a region would both cost milliseconds and
/// stop at the cap before the allocation did (t60's first run reported
/// 346-384 MB reservations that way).
fn query(page: usize) -> Option<(usize, usize)> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `info` is the structure `VirtualQuery` writes, sized as it expects.
    if unsafe { VirtualQuery((page * PAGE) as *const c_void, &mut info, size) } == 0 || info.AllocationBase.is_null() {
        return None;
    }
    let base = info.AllocationBase as usize;
    // Whether the address is inside the allocation that starts at `base`.
    fn inside(at: usize, base: usize) -> bool {
        use std::ffi::c_void;
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut step = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: as above, at an address the caller is asking about.
        let got = unsafe { VirtualQuery(at as *const c_void, &mut step, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
        got != 0 && step.AllocationBase as usize == base && step.State != 0
    }
    // The first address known outside the allocation: doubling from one page.
    let (mut lo, mut hi) = (base, 0usize);
    let mut d = PAGE;
    while d < (1 << 46) {
        let at = base.saturating_add(d);
        if at <= base {
            break;
        }
        if inside(at, base) {
            lo = at;
            d = d.saturating_mul(2);
        } else {
            hi = at;
            break;
        }
    }
    if hi == 0 {
        return None;
    }
    // And then halving to a page: the end of the allocation.
    while hi - lo > PAGE {
        let mid = lo + ((hi - lo) / 2) / PAGE * PAGE;
        if mid <= lo {
            break;
        }
        if inside(mid, base) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    Some((base / PAGE, hi / PAGE))
}

fn size_bucket(kib: u64) -> usize {
    match kib {
        0..=16 => 0,
        17..=64 => 1,
        65..=256 => 2,
        257..=1_024 => 3,
        1_025..=8_192 => 4,
        8_193..=65_536 => 5,
        _ => 6,
    }
}

/// The layer's own ask of the same range answered `found` (absolute
/// addresses of written 4 KiB pages): counts the two answers against each
/// other. Pages a write between the two askings marked are a disagreement,
/// which is what the counter is for. When S1 asked less than the span
/// (`peek`'s scope), the layer's pages outside the read set are counted
/// apart: the frame reads none of them, so they are no page S1 missed.
pub(crate) fn compare(peeked: Peek, found: &[usize]) {
    let began = Instant::now();
    let Peek { at: theirs, scope } = peeked;
    let ours: Vec<usize> = match &scope {
        None => found.to_vec(),
        Some(parts) => {
            let inside = |at: usize| parts.iter().any(|&(a, b)| a * PAGE <= at && at < b * PAGE);
            let mut ours = Vec::with_capacity(found.len());
            for &at in found {
                if inside(at) {
                    ours.push(at);
                } else {
                    tally(OUTSIDE_READ, 1);
                }
            }
            ours
        }
    };
    tally(LAYER_PAGES, ours.len() as u64);
    let mut theirs = theirs;
    theirs.sort_unstable();
    let mut ours = ours;
    ours.sort_unstable();
    let (mut missing, mut extra) = (0u64, 0u64);
    let (mut i, mut j) = (0usize, 0usize);
    while i < theirs.len() && j < ours.len() {
        match theirs[i].cmp(&ours[j]) {
            std::cmp::Ordering::Less => {
                extra += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                missing += 1;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
        }
    }
    extra += (theirs.len() - i) as u64;
    missing += (ours.len() - j) as u64;
    if missing != 0 || extra != 0 {
        tally(DISAGREED, 1);
        tally(ONLY_LAYER, missing);
        tally(ONLY_S1, extra);
    }
    // The 64 KiB pages those 4 KiB pages fall in: the unit the first layer
    // copies, against S1's 4 KiB one.
    let mut folded = 0u64;
    let mut last = usize::MAX;
    for &at in &theirs {
        if at / PAGE != last {
            folded += 1;
            last = at / PAGE;
        }
    }
    tally(PAGE64, folded);
    BOOK[COMPARE].fetch_add(ns_since(began), Ordering::Relaxed);
}

/// The frame line's S1 line, or `None` when the switch is off (or nothing
/// was asked this frame, so that the line does not open with zeros). Takes
/// the counters, as the other frame lines do.
pub(crate) fn line(frames: f64) -> Option<String> {
    // Decision B's gate, if it was asked for: its own line, and none of S1's
    // counters are touched by it.
    if desc_on() {
        desc_line();
    }
    if !on() {
        return None;
    }
    let c: Vec<f64> = COUNTS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
    if c[ASKS] == 0.0 && c[SERVED] == 0.0 && c[SPANS] == 0.0 {
        return None;
    }
    let (book, sizes, first, warm) = (
        [0, 1, 2, 3, 4, 5].map(|i| BOOK[i].swap(0, Ordering::Relaxed) as f64),
        [0, 1, 2, 3, 4, 5, 6].map(|i| {
            (
                SIZE_N[i].swap(0, Ordering::Relaxed),
                SIZE_NS[i].swap(0, Ordering::Relaxed),
                SIZE_PAGES[i].swap(0, Ordering::Relaxed),
                SIZE_KIB[i].swap(0, Ordering::Relaxed),
            )
        }),
        [0, 1].map(|i| (FIRST_N[i].swap(0, Ordering::Relaxed), FIRST_NS[i].swap(0, Ordering::Relaxed))),
        [0, 1, 2].map(|i| (WARM_N[i].swap(0, Ordering::Relaxed), WARM_NS[i].swap(0, Ordering::Relaxed))),
    );
    let code = c[FIRST_CODE] as u32;
    let per = |n: f64| n / frames;
    let mut text = format!(
        "S1's own watch (`victory2-s1`, {} = 1) over the first layer's ranges, per frame, all threads: {:.0} peeks over {:.0} MB ({:.0} \
         refused by the kernel, first {} {}) which named {:.0} pages of 4 KiB = {:.1} MB, and those pages are {:.0} pages of 64 KiB = {:.1} \
         MB in the unit the layer copies; the layer's own ask named {:.0} pages of 4 KiB for the same ranges, {:.0} peeks disagreed ({:.0} \
         pages only the layer named, {:.0} only S1); peeking {:.1} ms ({:.1} µs a peek, longest {:.0} µs)",
        WATCH_SWITCH,
        per(c[ASKS]),
        per(c[KIB]) / 1024.0,
        per(c[REFUSED]),
        code,
        named(code),
        per(c[S1_PAGES]),
        per(c[S1_PAGES]) * KERNEL_PAGE as f64 / 1048576.0,
        per(c[PAGE64]),
        per(c[PAGE64]) * PAGE as f64 / 1048576.0,
        per(c[LAYER_PAGES]),
        per(c[DISAGREED]),
        per(c[ONLY_LAYER]),
        per(c[ONLY_S1]),
        per(c[PEEK_NS]) / 1e6,
        // Per frame divided by per frame: `c[ASKS]` is the window's total, and dividing a frame's
        // nanoseconds by it would price a peek as one `frames`th of what it costs (t62, §2.1).
        per(c[PEEK_NS]) / per(c[ASKS]).max(1.0) / 1e3,
        c[LONGEST_NS] / 1e3,
    );
    if join() {
        text.push_str(&format!(
            "; one ask a reservation ({} = 1, at most {} MiB one): {:.0} joined asks over {:.0} MB, {:.0} ranges answered from them \
             ({:.0} µs of lag each), {:.0} pages of 4 KiB named outside the ranges that asked, {:.0} ranges asked apart (no reservation, \
             two, or above the cap)",
            JOIN_SWITCH,
            join_max() * PAGE / 1048576,
            per(c[JOINED_ASKS]),
            per(c[JOIN_KIB]) / 1024.0,
            per(c[SERVED]),
            c[LAG_NS] / c[SERVED].max(1.0) / 1e3,
            per(c[OUTSIDE_PAGES]),
            per(c[UNJOINED]),
        ));
    }
    if shape() != Shape::Span {
        // What the frame reads against what the layer's spans walk: the bytes
        // the shape stops asking for, and what it asks them as.
        let span_kib = c[KIB] + c[SKIPPED_KIB];
        text.push_str(&format!(
            "; {ASK_SWITCH} = {} asks only what the frame reads: the asking line noted {:.0} ranges of {:.0} MB a frame, and the \
             {:.0} spans it made of them were {:.0} MB, of which {:.0} MB was asked in {:.0} asks ({:.0} MB, {:+.0}% of the spans' bytes) \
             and {:.0} MB was not asked (not read: {:+.0}%), {:.0} peeks skipped whole, {:.0} asked as the layer's span (no note yet or \
             none of it read), {:.0} pages of 4 KiB the layer named outside the read set (not compared)",
            match shape() {
                Shape::ReadSet => "read-set",
                Shape::Chunk => "chunk",
                Shape::Span => "off",
            },
            per(c[READ_RANGES]),
            per(c[READ_KIB]) / 1024.0,
            per(c[SPANS]),
            span_kib / frames / 1024.0,
            per(c[NARROWED_KIB]) / 1024.0,
            per(c[ASKS]),
            per(c[KIB]) / 1024.0,
            (per(c[KIB]) / (span_kib / frames).max(1.0)) * 100.0 - 100.0,
            per(c[SKIPPED_KIB]) / 1024.0,
            (per(c[SKIPPED_KIB]) / (span_kib / frames).max(1.0)) * 100.0 - 100.0,
            per(c[SKIPPED]),
            per(c[FALLBACK]),
            per(c[OUTSIDE_READ]),
        ));
    }
    let bucket_text: Vec<String> = sizes
        .iter()
        .enumerate()
        .filter(|(_, (n, _, _, _))| *n != 0)
        .map(|(i, &(n, ns, pages, kib))| {
            let name = ["≤16 KiB", "17-64 KiB", "65-256 KiB", "257-1024 KiB", "1-8 MiB", "8-64 MiB", ">64 MiB"][i];
            format!(
                "{name} {:.0} × {:.2} µs ({:.2} ns a KiB, {:.0} ns a page)",
                n as f64 / frames,
                ns as f64 / n as f64 / 1e3,
                ns as f64 / kib.max(1) as f64,
                ns as f64 / pages.max(1) as f64,
            )
        })
        .collect();
    // The task's two buckets: under 1 MiB (the first four) and 1 MiB and over (the rest).
    let under = sizes[..4].iter().fold((0.0, 0.0, 0.0), |a, s| (a.0 + s.0 as f64, a.1 + s.1 as f64, a.2 + s.3 as f64));
    let over = sizes[4..].iter().fold((0.0, 0.0, 0.0), |a, s| (a.0 + s.0 as f64, a.1 + s.1 as f64, a.2 + s.3 as f64));
    let two = format!(
        "the two buckets a frame: under 1 MiB {:.0} asks of {:.0} MB in {:.2} ms ({:.2} µs an ask), 1 MiB and over {:.0} asks of {:.0} MB \
         in {:.2} ms ({:.2} µs an ask), so the big ones are {:.0}% of the peek time",
        under.0 / frames,
        under.2 / frames / 1024.0,
        under.1 / frames / 1e6,
        under.1 / under.0.max(1.0) / 1e3,
        over.0 / frames,
        over.2 / frames / 1024.0,
        over.1 / frames / 1e6,
        over.1 / over.0.max(1.0) / 1e3,
        (over.1 / (under.1 + over.1).max(1.0)) * 100.0,
    );
    // The window's joined answers stand for this window only.
    joined_cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
    // So does the read set: a span whose ranges were not noted in this window
    // is asked as the layer asks it (`FALLBACK`, counted).
    {
        let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
        reads.ranges.clear();
        reads.sorted = true;
    }
    let census = {
        let mut seen = WINDOW_SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let taken = std::mem::take(&mut *seen);
        drop(seen);
        let mut taken = taken;
        taken.sort_unstable();
        taken.dedup_by_key(|e| e.0);
        let bytes: f64 = taken.iter().map(|&(b, e)| ((e - b) * PAGE) as f64).sum();
        (taken.len(), bytes)
    };
    let sizes_line = format!(
        "S1's peek priced, per frame, all threads: by the range it walked ({}); by the window's first ask about a reservation {:.0} × {:.2} \
         µs against {:.0} × {:.2} µs for the rest; by the peek's number since the run began: the first 100 {:.0} × {:.2} µs, the next 900 \
         {:.0} × {:.2} µs, the rest {:.0} × {:.2} µs; its bookkeeping a frame: {:.2} ms growing the answer buffer, {:.2} ms naming the pages \
         absolutely, {:.2} ms comparing the two answers, {:.2} ms finding the reservation, {:.2} ms reading thread times, {:.2} ms slicing a \
         joined answer to its range",
        if bucket_text.is_empty() { "nothing".to_string() } else { bucket_text.join(", ") },
        first[0].0 as f64 / frames,
        first[0].1 as f64 / first[0].0.max(1) as f64 / 1e3,
        first[1].0 as f64 / frames,
        first[1].1 as f64 / first[1].0.max(1) as f64 / 1e3,
        warm[0].0 as f64 / frames,
        warm[0].1 as f64 / warm[0].0.max(1) as f64 / 1e3,
        warm[1].0 as f64 / frames,
        warm[1].1 as f64 / warm[1].0.max(1) as f64 / 1e3,
        warm[2].0 as f64 / frames,
        warm[2].1 as f64 / warm[2].0.max(1) as f64 / 1e3,
        per(book[SETUP]) / 1e6,
        per(book[CONVERT]) / 1e6,
        per(book[COMPARE]) / 1e6,
        per(book[FINDING]) / 1e6,
        per(book[CPU]) / 1e6,
        per(book[SERVE]) / 1e6,
    );
    // The census is a window's set, not a frame's: a range is part of the reservation it is asked
    // in, so an ask a reservation over one frame's ranges walks at least those ranges' bytes and at
    // most every reservation they fall in. Both figures are printed whole, with the frames the
    // window covered, so the reader never has to divide a set by a frame count (t62, §2.1).
    let census_line = format!(
        "the ranges S1 peeked fell in {:.0} reservations of {:.0} MB over this window's {:.0} frames ({:.1} ranges each, {:.0} of the \
         peeks found one), so an ask a reservation a frame walks at least the {:.0} MB the ranges cover and at most {:.0} MB ({:+.0}%), \
         a range being part of the reservation it is asked in",
        census.0 as f64,
        census.1 / 1048576.0,
        frames,
        per(c[SEEN]) / (census.0 as f64).max(1.0),
        per(c[SEEN]),
        per(c[KIB]) / 1024.0,
        census.1 / 1048576.0,
        (census.1 / 1048576.0) / (per(c[KIB]) / 1024.0).max(1.0) * 100.0 - 100.0,
    );
    Some(format!("{text}\n{two}; {sizes_line}\n{census_line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision-B probe reads a watched reservation the way it reads the
    /// title's heap: `VirtualQuery` says private and committed, and the same
    /// `GetWriteWatch` the gate uses answers. A range without the watch is
    /// refused, which is the code the gate reports for view memory.
    #[test]
    fn the_gate_reads_private_memory_as_private_and_watchable() {
        let mut watched = Watch::allocate(4 * PAGE).expect("a watched reservation");
        let base = watched.base() as usize;
        let regions = desc_regions(base, base + 4 * PAGE);
        assert!(!regions.is_empty(), "VirtualQuery answers for the reservation");
        assert!(
            regions.iter().all(|r| r.state == 0x1000 && r.kind == 0x20000),
            "a VirtualAlloc reservation is MEM_COMMIT and MEM_PRIVATE"
        );
        watched.bytes_mut()[KERNEL_PAGE] = 3;
        assert_eq!(desc_ask(base, 4 * PAGE), Ok(1), "the page the test wrote");
        let plain = vec![0u8; 4 * PAGE];
        assert!(desc_ask(plain.as_ptr() as usize, 4 * PAGE).is_err(), "a range without MEM_WRITE_WATCH is refused");
    }

    /// A range S1 allocated with the watch answers a peek with the page the
    /// test wrote, at the address the layer's ask would name it at, and the
    /// peek leaves the bits for the layer's resetting ask to take.
    #[test]
    fn a_peek_names_the_page_written_and_leaves_it_for_the_layers_ask() {
        let mut watched = Watch::allocate(2 * PAGE).expect("a watched reservation");
        let base = watched.base() as usize;
        assert_eq!(base % PAGE, 0, "VirtualAlloc's granularity is the 64 KiB page");
        watched.bytes_mut()[KERNEL_PAGE] = 7;
        let (first, last) = (base / PAGE, base / PAGE + 2);
        let peeked = per_range(first, last).expect("the kernel answers a watched range");
        assert_eq!(peeked.at, vec![base + KERNEL_PAGE], "the page the test wrote, at its address");
        // Peeking does not clear the bits: the same page comes again, which
        // is what lets the layer's resetting ask follow it.
        let again = per_range(first, last).expect("the second peek answers the same page");
        assert_eq!(again.at, vec![base + KERNEL_PAGE]);
    }

    /// The reservation the kernel reports for a watched range is the range's
    /// own allocation, and one joined ask over it serves each range in it —
    /// the pages the layer's ask would name for that range, no more.
    #[test]
    fn one_joined_ask_serves_each_range_of_its_reservation() {
        let mut watched = Watch::allocate(4 * PAGE).expect("a watched reservation");
        let base = watched.base() as usize;
        // One 4 KiB page written in each of the first two 64 KiB pages: the
        // pages are 4 KiB, the ranges are 64 KiB, and the layer asks by range.
        watched.bytes_mut()[KERNEL_PAGE] = 1;
        watched.bytes_mut()[PAGE + KERNEL_PAGE] = 2;
        let (base_page, end_page) = reservation_of(base / PAGE).expect("the kernel knows the reservation");
        assert_eq!((base_page * PAGE, end_page * PAGE), (base, base + 4 * PAGE), "its whole allocation");
        // One ask over the reservation, as `joined` makes it.
        let (answered, _) = ask_kernel(base, (end_page - base_page) * PAGE);
        let at: Vec<usize> = answered.expect("the joined ask").iter().map(|&p| base + p as usize * KERNEL_PAGE).collect();
        let entry = Joined { answer: Answer::Pages(at), taken: Instant::now() };
        let first = serve(&entry, base_page, base_page + 1).expect("the first range");
        let second = serve(&entry, base_page + 1, base_page + 2).expect("the second range");
        println!("one ask over 4 pages served [{:?}] and [{:?}]", first.at, second.at);
        assert_eq!(first.at, vec![base + KERNEL_PAGE], "the page written in the first range");
        assert_eq!(second.at, vec![base + PAGE + KERNEL_PAGE], "the page written in the second range");
    }

    /// A range that is not one watched reservation (a plain allocation) is
    /// still found by `VirtualQuery`, and the kernel refuses the ask over it:
    /// what makes `joined` count it apart and fall back to a per-range ask.
    #[test]
    fn a_plain_reservation_is_found_and_the_ask_over_it_refused() {
        let mut plain = vec![0u8; 2 * PAGE];
        let base = plain.as_mut_ptr() as usize;
        let found = reservation_of(base / PAGE).expect("a heap allocation is a reservation too");
        assert!(found.0 * PAGE <= base && base < found.1 * PAGE, "the range is inside what was found");
        let (answered, _) = ask_kernel(base, 2 * PAGE);
        assert!(answered.is_err(), "a range without MEM_WRITE_WATCH is refused");
        plain[0] = 1;
    }

    /// The tests note read sets in one process: they take this one at a time.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Forgets the read set the other tests noted.
    fn reset_reads() {
        let mut reads = READS.lock().unwrap_or_else(|e| e.into_inner());
        reads.ranges.clear();
        reads.sorted = true;
    }

    /// The read set cuts the layer's span to the ranges the frame reads, and
    /// the chunk shape rounds those out to the chunks the first layer counts
    /// dirt in (16 pages, 1 MiB by default).
    #[test]
    fn the_read_set_cuts_the_span_to_what_the_frame_reads() {
        let mut reads = Reads { ranges: vec![(10, 12), (20, 21), (11, 13)], sorted: false };
        assert_eq!(reads.parts(0, 100, Shape::ReadSet), vec![(10, 13), (20, 21)], "merged, still two parts");
        assert_eq!(reads.parts(11, 20, Shape::ReadSet), vec![(11, 13)], "cut to the span it is asked in");
        assert_eq!(reads.parts(21, 30, Shape::ReadSet), Vec::new(), "nothing of the span is read");
        assert_eq!(reads.parts(0, 100, Shape::Chunk), vec![(0, 32)], "the chunks of both parts, merged");
        // A read range wider than a chunk keeps its chunks apart only where they are not adjacent.
        let mut wide = Reads { ranges: vec![(0, 17), (70, 71)], sorted: false };
        assert_eq!(wide.parts(0, 100, Shape::Chunk), vec![(0, 32), (64, 80)]);
        assert_eq!(ask_chunk(), 16, "1 MiB of 64 KiB pages");
    }

    /// A peek over a read set names the pages of the ranges it asked, and the
    /// layer's pages outside them are counted apart — not as pages S1 missed.
    #[test]
    fn a_read_set_peek_names_only_the_pages_the_frame_reads() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut watched = Watch::allocate(8 * PAGE).expect("a watched reservation");
        let base = watched.base() as usize;
        watched.bytes_mut()[KERNEL_PAGE] = 1;
        watched.bytes_mut()[4 * PAGE + KERNEL_PAGE] = 2;
        let (first, last) = (base / PAGE, base / PAGE + 8);
        reset_reads();
        // The frame reads the first 64 KiB page of the eight and nothing else.
        note_reads_always(&[(first, first + 1)]);
        let peeked = narrowed(first, last, Shape::ReadSet).expect("the kernel answers the read part");
        assert_eq!(peeked.at, vec![base + KERNEL_PAGE], "only the page inside the read set");
        assert_eq!(peeked.scope, Some(vec![(first, first + 1)]), "what it asked, for the comparison");
        // The layer asks the whole span and names both pages.
        let (answered, _) = ask_kernel(base, 8 * PAGE);
        let found: Vec<usize> = answered.expect("the layer's ask").iter().map(|&p| base + p as usize * KERNEL_PAGE).collect();
        assert_eq!(found, vec![base + KERNEL_PAGE, base + 4 * PAGE + KERNEL_PAGE], "the layer's answer over the span");
        let before = [DISAGREED, ONLY_LAYER, ONLY_S1, OUTSIDE_READ, LAYER_PAGES].map(|i| COUNTS[i].load(Ordering::Relaxed));
        compare(peeked, &found);
        let after = [DISAGREED, ONLY_LAYER, ONLY_S1, OUTSIDE_READ, LAYER_PAGES].map(|i| COUNTS[i].load(Ordering::Relaxed));
        let got: Vec<u64> = after.iter().zip(before).map(|(a, b)| a - b).collect();
        assert_eq!(got, vec![0, 0, 0, 1, 1], "no disagreement, one page outside the read set, one page compared");
        reset_reads();
    }

    /// A span the read set says nothing about is asked as the layer asks it
    /// (the note may come after the ask), and one nothing of which is read is
    /// skipped whole — never asked over a guess.
    #[test]
    fn a_span_the_read_set_says_nothing_about_is_asked_as_the_layer_asks_it() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut watched = Watch::allocate(4 * PAGE).expect("a watched reservation");
        let base = watched.base() as usize;
        watched.bytes_mut()[KERNEL_PAGE] = 3;
        let (first, last) = (base / PAGE, base / PAGE + 4);
        reset_reads();
        let nothing_noted = narrowed(first, last, Shape::ReadSet).expect("no read set: the span, as the layer asks it");
        assert_eq!(nothing_noted.at, vec![base + KERNEL_PAGE], "the page the test wrote");
        assert_eq!(nothing_noted.scope, None, "the whole span was asked");
        // Noted elsewhere: nothing of this span is read this frame.
        note_reads_always(&[(first + 100, first + 101)]);
        assert!(narrowed(first, last, Shape::ReadSet).is_none(), "no ask over memory the frame does not read");
        reset_reads();
    }

    /// What asking only the read set costs against the layer's span, on
    /// watched memory this process made itself: a device-free figure, printed
    /// and not asserted (a busy machine must not fail the suite).
    #[test]
    fn a_read_set_peek_is_priced_by_the_bytes_it_asks() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        const MIB: usize = 1 << 20;
        let mut watched = Watch::allocate(32 * MIB).expect("a watched reservation");
        let base = watched.base() as usize;
        // Ten pages written, 3 MiB apart: what a title leaves in a range of
        // this size, and the shape t62 priced at 0.6-0.8 ns a KiB walked.
        for i in 0..10 {
            watched.bytes_mut()[i * 3 * MIB + KERNEL_PAGE] = 1;
        }
        let (first, last) = (base / PAGE, base / PAGE + 32 * MIB / PAGE);
        // One ask first, so neither figure pays for the answer buffer's growth.
        let _ = per_range(first, last);
        let began = Instant::now();
        let whole = per_range(first, last).expect("the kernel answers the span");
        let whole_ns = began.elapsed().as_nanos();
        reset_reads();
        let reads: Vec<(usize, usize)> = (0..10).map(|i| (first + i * 3 * MIB / PAGE, first + i * 3 * MIB / PAGE + 1)).collect();
        note_reads_always(&reads);
        let began = Instant::now();
        let narrow = narrowed(first, last, Shape::ReadSet).expect("the kernel answers the read parts");
        let narrow_ns = began.elapsed().as_nanos();
        let mut sorted = narrow.at.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, whole.at, "the same pages, asked as ten parts instead of one span");
        let (whole_kib, narrow_kib) = (32.0 * 1024.0, (reads.len() * (PAGE >> 10)) as f64);
        println!(
            "a 32 MiB span written in ten pages: {whole_ns} ns over {whole_kib:.0} KiB as the layer asks it, {narrow_ns} ns over \
             {narrow_kib:.0} KiB as the read set asks it ({:.2} ns a KiB against {:.2} ns a KiB), 10 parts against 1",
            whole_ns as f64 / whole_kib,
            narrow_ns as f64 / narrow_kib,
        );
        reset_reads();
    }
}
