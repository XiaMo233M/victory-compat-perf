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

/// Since the last frame line: what one range's two askings found, and what
/// the peeks cost — all threads, taken by [`line`].
static COUNTS: [AtomicU64; 19] = [const { AtomicU64::new(0) }; 19];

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
    if join() { joined(first, last) } else { per_range(first, last) }
}

/// One ask a range: the shape t58 measured.
fn per_range(first: usize, last: usize) -> Option<Peek> {
    let kib = ((last - first) * (PAGE >> 10)) as u64;
    let where_ = where_(first);
    let (answered, ns) = ask_kernel(first * PAGE, (last - first) * PAGE);
    tally(KIB, kib);
    finish(first, last, first * PAGE, kib, where_, answered, ns, false).ok().map(|at| Peek { at })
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
            let served = Peek { at: inside.to_vec() };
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
/// which is what the counter is for.
pub(crate) fn compare(peeked: Peek, found: &[usize]) {
    let began = Instant::now();
    tally(LAYER_PAGES, found.len() as u64);
    let mut theirs = peeked.at;
    theirs.sort_unstable();
    let mut ours = found.to_vec();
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
    if !on() {
        return None;
    }
    let c: Vec<f64> = COUNTS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
    if c[ASKS] == 0.0 && c[SERVED] == 0.0 {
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
    // The window's joined answers stand for this window only.
    joined_cache().lock().unwrap_or_else(|e| e.into_inner()).clear();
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
    Some(format!("{text}\n{sizes_line}\n{census_line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
