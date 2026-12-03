//! The kernel's page watch standing in for the page walk at a refresh's
//! decision (`VICTORY_REFRESH_KERNEL`, **off**).
//!
//! A refresh is dropped when `Shadow::nothing_new` says the copy already holds
//! every page of the range. That answer is a walk: the journal's writes of the
//! range against the copy's per-page takes (`crate::watch::nothing_new`), with
//! the copy's `pending`, `copied` and `ranged` locks taken on the way. The
//! kernel knows the same thing a page at a time — title memory is reserved
//! with `MEM_WRITE_WATCH`, and `GetWriteWatch` answers which pages were written
//! since it was last asked — so this asks it once for a whole flush's ranges
//! and answers each check from the answer, with no lock and no walk.
//!
//! What the switch does:
//!
//! - `VICTORY_REFRESH_KERNEL=1`: one kernel ask a flush (flags 0 — a peek, so
//!   the layer's own resetting asks still get their pages), over the pages of
//!   all the ranges that flush will check; a check whose range lies inside it
//!   and whose copy was taken whole at least once (`Shadow::taken_whole`) is
//!   answered `no page of it was written` / `some were`. Every other check
//!   walks, as it did: a range outside the ask, a copy no whole take has, a
//!   flush whose pages the kernel refuses (87 — the 64 KiB pool placeholders
//!   that are section views cannot be watched), and the checks of
//!   `Batch::refresh_ahead` and `update_free`, which run on the threads and
//!   have no ask of their own.
//! - `VICTORY_REFRESH_KERNEL=2`: the same, and every check the kernel answers
//!   also walks, the two page sets compared page by page: `missed` (the walk
//!   judges dirty, the kernel does not name) and `extra` (the kernel names,
//!   the walk does not judge dirty). The kernel's answer still decides; the
//!   counts are printed every [`EVERY`] asks. **The gate is `missed` = 0**;
//!   `extra` is not an error, it is a copy the walk would have put off a
//!   flush (`watch::writes`' last ask has already taken those pages from the
//!   journal, so the walk cannot see them yet).
//!
//! Nothing here time-asserts: the numbers are printed, and the switch is off
//! unless given, so a build without it answers exactly as it did.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;

use crate::watch::PAGE;

/// The switch: unset (or anything but `1`/`2`) the walk decides, as it always
/// did.
const SWITCH: &str = "VICTORY_REFRESH_KERNEL";

/// What a value of the switch says: 0 the walk, 1 the kernel decides, 2 both
/// are worked out and compared. Anything else is 0 — the switch is off unless
/// it is given exactly.
fn parse(value: Option<&str>) -> u8 {
    match value.map(str::trim) {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    }
}

/// What the switch said, once read (`u8::MAX`: not read yet).
static MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

/// With `cfg(test)`: what the tests of this module hold the switch to, on their
/// own threads — the mechanism is measured without the switch's value reaching
/// the other tests running beside them (`set_mode_for_test`).
#[cfg(test)]
thread_local! {
    static MODE_FOR_TEST: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// What the switch says, read once.
pub(crate) fn mode() -> u8 {
    #[cfg(test)]
    if let Some(mode) = MODE_FOR_TEST.with(|m| m.get()) {
        return mode;
    }
    let read = MODE.load(Relaxed);
    if read != u8::MAX {
        return read;
    }
    let mode = parse(std::env::var(SWITCH).ok().as_deref());
    MODE.store(mode, Relaxed);
    mode
}

/// With `cfg(test)`: what the switch says for this thread's checks.
#[cfg(test)]
fn set_mode_for_test(mode: u8) {
    MODE_FOR_TEST.with(|m| m.set(Some(mode)));
}

/// Whether every check the kernel answers is walked beside it and the two page
/// sets compared (`VICTORY_REFRESH_KERNEL=2`).
pub(crate) fn comparing() -> bool {
    mode() >= 2
}

/// The kernel's answer for one flush's checks: the 64 KiB pages of
/// `[start, end)` it named, as offsets in pages from `start`, ascending.
struct Asked {
    start: usize,
    end: usize,
    pages: Vec<u32>,
}

impl Asked {
    /// Whether the ask covers the pages `[first, last)`.
    fn covers(&self, first: usize, last: usize) -> bool {
        self.start <= first && last <= self.end
    }

    /// Where in `pages` the first page at or past `first` lies.
    fn from(&self, first: usize) -> usize {
        self.pages.partition_point(|&off| (self.start + off as usize) < first)
    }

    /// Whether any page of `[first, last)` is one it named.
    fn any(&self, first: usize, last: usize) -> bool {
        self.pages.get(self.from(first)).is_some_and(|&off| (self.start + off as usize) < last)
    }
}

thread_local! {
    /// The flush's ask, for the checks of the thread that made it.
    static ASKED: RefCell<Option<Asked>> = const { RefCell::new(None) };
    /// Room for the kernel's answer, kept between asks.
    static FOUND: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// The walk's pages, for the comparison (`=2`).
    static WALKED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Since the last line.
struct Tally {
    asks: AtomicU64,
    ask_ns: AtomicU64,
    /// Pages the kernel named, and pages the ask covered.
    named: AtomicU64,
    asked_pages: AtomicU64,
    /// Flushes the kernel refused, and the code it refused with the first time.
    refused: AtomicU64,
    refused_code: AtomicU64,
    /// Checks answered by the kernel (any answer), of them those that found no
    /// page written, and those it could not answer (outside the ask, a copy no
    /// whole take has).
    answered: AtomicU64,
    nothing: AtomicU64,
    outside: AtomicU64,
    not_whole: AtomicU64,
    /// Checks walked beside the kernel's answer (`=2`), and the pages the two
    /// disagree on: `missed` the walk judges dirty and the kernel does not name
    /// (the gate's number), `extra` the kernel names and the walk does not
    /// judge dirty.
    compared: AtomicU64,
    missed: AtomicU64,
    extra: AtomicU64,
    differing: AtomicU64,
}

static TALLY: Tally = Tally {
    asks: AtomicU64::new(0),
    ask_ns: AtomicU64::new(0),
    named: AtomicU64::new(0),
    asked_pages: AtomicU64::new(0),
    refused: AtomicU64::new(0),
    refused_code: AtomicU64::new(0),
    answered: AtomicU64::new(0),
    nothing: AtomicU64::new(0),
    outside: AtomicU64::new(0),
    not_whole: AtomicU64::new(0),
    compared: AtomicU64::new(0),
    missed: AtomicU64::new(0),
    extra: AtomicU64::new(0),
    differing: AtomicU64::new(0),
};

/// The asks a line covers.
const EVERY: u64 = 2_000;

/// The pages the first few differences were at, for the line: which kind, the
/// page, and the range asked about.
static SAMPLES: Mutex<Vec<(u8, usize, usize, usize)>> = Mutex::new(Vec::new());
/// Samples kept a line.
const SAMPLES_KEPT: usize = 8;

/// Asks the kernel about the pages of `ranges` — the ranges one flush is about
/// to check — and keeps its answer for the checks of this thread until
/// [`end`]. The nanoseconds the ask took (0 when the switch is off, there was
/// nothing to ask, or the kernel refused).
pub(crate) fn begin(ranges: &[(usize, usize)]) -> u64 {
    if mode() == 0 {
        return 0;
    }
    ASKED.with(|a| a.borrow_mut().take());
    let (mut lo, mut hi) = (usize::MAX, 0usize);
    for &(from, to) in ranges {
        if from < to {
            lo = lo.min(from);
            hi = hi.max(to);
        }
    }
    if lo >= hi {
        return 0;
    }
    let (start, end) = (lo / PAGE, hi.div_ceil(PAGE));
    let len = (end - start) * PAGE;
    let began = Instant::now();
    let mut found = FOUND.with(|f| std::mem::take(&mut *f.borrow_mut()));
    found.clear();
    let asked = crate::watch::ask_kernel(start * PAGE, len, false, &mut found);
    let ns = began.elapsed().as_nanos() as u64;
    let pages = match asked {
        Ok(count) => {
            let mut pages: Vec<u32> = Vec::with_capacity(count.min(1 << 16));
            for &at in &found[..count] {
                let page = at / PAGE;
                if (start..end).contains(&page) {
                    pages.push((page - start) as u32);
                }
            }
            pages.sort_unstable();
            pages.dedup();
            TALLY.asks.fetch_add(1, Relaxed);
            TALLY.ask_ns.fetch_add(ns, Relaxed);
            TALLY.named.fetch_add(pages.len() as u64, Relaxed);
            TALLY.asked_pages.fetch_add((end - start) as u64, Relaxed);
            ASKED.with(|a| *a.borrow_mut() = Some(Asked { start, end, pages }));
            true
        }
        Err(code) => {
            TALLY.refused.fetch_add(1, Relaxed);
            TALLY.refused_code.compare_exchange(0, u64::from(code), Relaxed, Relaxed).ok();
            false
        }
    };
    FOUND.with(|f| *f.borrow_mut() = found);
    let _ = pages;
    report();
    ns
}

/// The flush's checks are done: the ask is not this thread's any more.
pub(crate) fn end() {
    ASKED.with(|a| a.borrow_mut().take());
}

/// The kernel's answer for `[from, to)` of a copy `whole_taken` taken whole at
/// least once: `Some(true)` nothing of it was written (the refresh may be
/// dropped), `Some(false)` some of it was, `None` when the switch is off, the
/// range lies outside this thread's ask, or no whole take of the copy is known
/// (then the walk answers, as it did).
pub(crate) fn fast(from: usize, to: usize, whole_taken: bool) -> Option<bool> {
    if mode() == 0 {
        return None;
    }
    let (first, last) = (from / PAGE, to.div_ceil(PAGE));
    ASKED.with(|a| {
        let asked = a.borrow();
        let asked = asked.as_ref()?;
        if !asked.covers(first, last) {
            TALLY.outside.fetch_add(1, Relaxed);
            return None;
        }
        if !whole_taken {
            TALLY.not_whole.fetch_add(1, Relaxed);
            return None;
        }
        let written = asked.any(first, last);
        TALLY.answered.fetch_add(1, Relaxed);
        if !written {
            TALLY.nothing.fetch_add(1, Relaxed);
        }
        Some(!written)
    })
}

/// Works out the walk's answer beside the kernel's (`=2`) and compares the two
/// page sets, page by page: the walk's dirty pages (`crate::watch::dirt`) and
/// the pages the kernel named. Counted, never asserted — the line says what
/// differs and where.
pub(crate) fn compare(start: usize, end: usize, base: usize, taken: &[u64], ranged: u64) {
    if !comparing() {
        return;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let mut walked = WALKED.with(|w| std::mem::take(&mut *w.borrow_mut()));
    walked.clear();
    let answer = crate::watch::dirt(start, end, base, taken, ranged, &mut walked);
    let Some(nothing) = answer else {
        // (The walk would have to ask, or has a page never taken: no page set
        // of its own to compare with.)
        WALKED.with(|w| *w.borrow_mut() = walked);
        return;
    };
    let mut missed = 0u64;
    let mut extra = 0u64;
    ASKED.with(|a| {
        let asked = a.borrow();
        let Some(asked) = asked.as_ref() else { return };
        if !asked.covers(first, last) {
            return;
        }
        // The kernel's pages of the range, as page numbers.
        let mut at = asked.from(first);
        let mut kernel = Vec::new();
        while let Some(&off) = asked.pages.get(at) {
            let page = asked.start + off as usize;
            if page >= last {
                break;
            }
            kernel.push(page);
            at += 1;
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < walked.len() || j < kernel.len() {
            let (w, k) = (walked.get(i).copied(), kernel.get(j).copied());
            match (w, k) {
                (Some(w), Some(k)) if w == k => {
                    i += 1;
                    j += 1;
                }
                (Some(w), Some(k)) if w < k => {
                    missed += 1;
                    sample(0, w, start, end);
                    i += 1;
                }
                (Some(_), Some(_)) => {
                    extra += 1;
                    sample(1, kernel[j], start, end);
                    j += 1;
                }
                (Some(w), None) => {
                    missed += 1;
                    sample(0, w, start, end);
                    i += 1;
                }
                (None, Some(k)) => {
                    extra += 1;
                    sample(1, k, start, end);
                    j += 1;
                }
                (None, None) => break,
            }
        }
        TALLY.compared.fetch_add(1, Relaxed);
        let kernel_nothing = kernel.is_empty();
        if kernel_nothing != nothing {
            TALLY.differing.fetch_add(1, Relaxed);
        }
    });
    TALLY.missed.fetch_add(missed, Relaxed);
    TALLY.extra.fetch_add(extra, Relaxed);
    WALKED.with(|w| *w.borrow_mut() = walked);
}

/// Notes a page the two answers disagree on (`kind` 0 the walk's, 1 the
/// kernel's), the first [`SAMPLES_KEPT`] of the run.
fn sample(kind: u8, page: usize, from: usize, to: usize) {
    let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    if samples.len() < SAMPLES_KEPT {
        samples.push((kind, page, from, to));
    }
}

/// One line every [`EVERY`] asks (and, with `=2`, every [`EVERY`] comparisons),
/// the counters taken. Nothing here is asserted: the numbers are the point.
#[cfg(feature = "diagnostics")]
fn report() {
    let asks = TALLY.asks.load(Relaxed);
    if asks % EVERY != 0 {
        return;
    }
    line();
}

#[cfg(not(feature = "diagnostics"))]
fn report() {}

/// [`report`]'s line, its counters spent.
#[cfg(feature = "diagnostics")]
pub(crate) fn line() {
    let take = |cell: &AtomicU64| cell.swap(0, Relaxed);
    let asks = take(&TALLY.asks);
    let ns = take(&TALLY.ask_ns);
    let asked = take(&TALLY.asked_pages);
    let named = take(&TALLY.named);
    let refused = take(&TALLY.refused);
    let code = take(&TALLY.refused_code);
    let answered = take(&TALLY.answered);
    let nothing = take(&TALLY.nothing);
    let outside = take(&TALLY.outside);
    let not_whole = take(&TALLY.not_whole);
    let compared = take(&TALLY.compared);
    let missed = take(&TALLY.missed);
    let extra = take(&TALLY.extra);
    let differing = take(&TALLY.differing);
    let samples: Vec<(u8, usize, usize, usize)> = std::mem::take(&mut *SAMPLES.lock().unwrap_or_else(|e| e.into_inner()));
    let where_: String = samples
        .iter()
        .map(|&(kind, page, from, to)| {
            format!("{}{:#x} of {:#x}..{:#x}", if kind == 0 { "walk " } else { "kernel " }, page * PAGE, from, to)
        })
        .collect::<Vec<_>>()
        .join("; ");
    tracing::info!(
        kernel_refresh_asks = asks,
        kernel_refresh_ask_us = ns as f64 / asks.max(1) as f64 / 1e3,
        kernel_refresh_asked_pages = asked,
        kernel_refresh_named_pages = named,
        kernel_refresh_refused = refused,
        kernel_refresh_refused_code = code,
        kernel_refresh_answered = answered,
        kernel_refresh_nothing = nothing,
        kernel_refresh_outside = outside,
        kernel_refresh_not_whole = not_whole,
        kernel_refresh_compared = compared,
        kernel_refresh_missed_pages = missed,
        kernel_refresh_extra_pages = extra,
        kernel_refresh_differing = differing,
        kernel_refresh_samples = %where_,
        "the kernel's page watch at a refresh's decision ({}): asks over a flush's ranges (microseconds \
         each, the pages they covered and the pages they named), flushes the kernel refused, checks it \
         answered (of them those that found nothing written) and those it could not (outside the ask, a \
         copy no whole take has) — and with =2 the checks walked beside it, the pages the two disagree \
         on (missed: the walk's only) and the pages the kernel named the walk did not judge dirty",
        SWITCH
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The switch is off unless it is given exactly, and holds one value for
    /// the run.
    #[test]
    fn the_switch_is_off_unless_asked() {
        assert_eq!(parse(None), 0);
        assert_eq!(parse(Some("")), 0);
        assert_eq!(parse(Some("0")), 0);
        assert_eq!(parse(Some("yes")), 0);
        assert_eq!(parse(Some("11")), 0);
        assert_eq!(parse(Some(" 1 ")), 1);
        assert_eq!(parse(Some("2")), 2);
    }

    /// A copy's pages, a range of them, and what the kernel says about a
    /// reservation we write to ourselves: the ask names the pages written, and
    /// a range outside the ask is answered by the walk, not guessed.
    #[test]
    fn the_ask_names_the_pages_written() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 8;
        set_mode_for_test(1);
        // SAFETY: a plain reservation of our own.
        let at = unsafe { VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0, "a watched reservation");
        assert!(begin(&[(at + PAGE, at + 3 * PAGE)]) > 0, "the ask happened");
        assert_eq!(fast(at + PAGE, at + 3 * PAGE, true), Some(true), "nothing written yet");
        // Two pages written: one inside the range checked next, one outside it.
        // SAFETY: inside the reservation.
        unsafe {
            std::ptr::write_volatile((at + PAGE) as *mut u8, 7);
            std::ptr::write_volatile((at + 5 * PAGE + 4096) as *mut u8, 7);
        }
        end();
        begin(&[(at, at + PAGES * PAGE)]);
        assert_eq!(fast(at, at + PAGES * PAGE, true), Some(false), "some page of it was written");
        assert_eq!(fast(at + PAGE, at + 2 * PAGE, true), Some(false), "that page");
        assert_eq!(fast(at + 3 * PAGE, at + 4 * PAGE, true), Some(true), "not this one");
        assert_eq!(fast(at + 5 * PAGE, at + 6 * PAGE, true), Some(false), "the other one, 4 KiB in");
        // A copy no whole take has walks.
        assert_eq!(fast(at, at + PAGE, false), None);
        // Outside the ask: no answer, so the walk's.
        end();
        begin(&[(at, at + 2 * PAGE)]);
        assert_eq!(fast(at + 3 * PAGE, at + 4 * PAGE, true), None, "outside the ask");
        end();
        assert!(ASKED.with(|a| a.borrow().is_none()), "the ask is let go with the flush");
        // SAFETY: our own reservation, released once.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// A range the kernel will not answer about (memory reserved without the
    /// watch) is refused, and the checks of that flush walk: the mixed shape
    /// the design allows.
    #[test]
    fn a_range_without_the_watch_is_refused() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        set_mode_for_test(1);
        // SAFETY: a plain reservation of our own, without `MEM_WRITE_WATCH`.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0, "a reservation");
        begin(&[(at, at + 4 * PAGE)]);
        assert_eq!(fast(at, at + PAGE, true), None, "refused: the walk answers");
        end();
        // SAFETY: our own reservation, released once.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// What the kernel's answer saves a check: the same ranges walked
    /// (`crate::watch::nothing_new`, the journal naming exactly the pages the
    /// kernel names) and answered from the ask. The ask itself is measured
    /// apart (`watch::bench_nothing_new::what_a_kernel_ask_costs`): here it is
    /// one a flush, not one a check.
    ///
    /// `cargo test -p victory-gpu --features diagnostics --release -- kernelrefresh::tests::what_the_answer_saves -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn what_the_answer_saves() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 600;
        set_mode_for_test(1);
        // SAFETY: a plain reservation of our own.
        let at = unsafe { VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0, "a watched reservation");
        // 1.3 % of the pages written, one byte each, as a frame changes a heap.
        for page in (0..PAGES).step_by(77) {
            // SAFETY: inside the reservation.
            unsafe { std::ptr::write_volatile((at + page * PAGE) as *mut u8, 1) };
        }
        begin(&[(at, at + PAGES * PAGE)]);
        let named: Vec<usize> = ASKED.with(|a| {
            let asked = a.borrow();
            let asked = asked.as_ref().expect("the ask answered");
            asked.pages.iter().map(|&off| asked.start + off as usize).collect()
        });
        assert_eq!(named.len(), PAGES.div_ceil(77), "the pages written");
        // The journal the layer's own asking leaves: those pages, named.
        let base = at / PAGE;
        crate::watch::bench_journal(&named, base, base + PAGES, 1);
        let copied = vec![5u64; PAGES];
        let n = 200_000usize;
        println!("{:>5} {:>12} {:>12} {:>10}", "width", "the walk", "the kernel", "saved");
        for width in [1usize, 4, 7, 16, 64, 256] {
            let from = at + 100 * PAGE;
            let to = from + width * PAGE;
            let t = Instant::now();
            let mut said = 0usize;
            for _ in 0..n {
                if crate::watch::nothing_new(from, to, base, &copied, 5) {
                    said += 1;
                }
            }
            let walk = t.elapsed().as_nanos() as f64 / n as f64;
            let t = Instant::now();
            let mut answered = 0usize;
            for _ in 0..n {
                if fast(from, to, true) == Some(true) {
                    answered += 1;
                }
            }
            let kernel = t.elapsed().as_nanos() as f64 / n as f64;
            println!("{width:>5} {walk:>9.0} ns {kernel:>9.0} ns {:>7.0} ns  ({said} / {answered} said nothing new)", walk - kernel);
        }
        end();
        // SAFETY: our own reservation, released once.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}
