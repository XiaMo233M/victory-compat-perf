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
//! `VICTORY2_S1_WATCH=1` (`victory2_s1::WATCH_SWITCH`), and off unless
//! given: with it off nothing here runs, no `Watch` is made and the frame
//! line says nothing new.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use victory2_s1::watch::KERNEL_PAGE;
use victory2_s1::{WATCH_SWITCH, Watch};

use crate::watch::PAGE;

/// Whether S1's watch is asked alongside the first layer's (`VICTORY2_S1_WATCH=1`; off otherwise).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(WATCH_SWITCH).is_ok_and(|v| v.trim() == "1"))
}

/// What the kernel answered S1's peek: the absolute addresses of the written
/// 4 KiB pages, as the layer's own ask reports them (ascending after
/// [`compare`] sorts them; the kernel's answer comes in its own order).
pub(crate) struct Peek {
    at: Vec<usize>,
}

/// Since the last frame line: what one range's two askings found, and what
/// the peeks cost.
///
/// 0 the peeks made, 1 the 4 KiB pages S1 named, 2 the 4 KiB pages the
/// layer's own ask named for those same ranges, 3 the peeks whose two
/// answers named different pages, 4 the pages only the layer named, 5 the
/// pages only S1 named, 6 the peeks the kernel refused, 7 the nanoseconds in
/// peeks, 8 the longest peek in nanoseconds, 9 the 64 KiB pages those 4 KiB
/// pages fall in (what the layer copies), 10 the first refusal's code, 11 the
/// KiB of title memory the peeks covered.
static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

fn tally(what: usize, n: u64) {
    COUNTS[what].fetch_add(n, Ordering::Relaxed);
}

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

/// S1's peek over the 64 KiB pages `[first, last)`, before the layer's own
/// resetting ask of the same range; `None` when the switch is off or the
/// kernel refused (the layer then falls back as it did). The `Watch` keeps a
/// buffer `len / 4 KiB` entries wide, as S1's does for a reservation it asks
/// every frame; the ask itself is what is timed.
pub(crate) fn peek(first: usize, last: usize) -> Option<Peek> {
    if !on() {
        return None;
    }
    ask(first, last)
}

/// [`peek`] without the switch, so the test can ask a range of its own.
fn ask(first: usize, last: usize) -> Option<Peek> {
    if first >= last {
        return None;
    }
    let (base, len) = (first * PAGE, (last - first) * PAGE);
    // SAFETY: `base` is a page-aligned address inside the title's memory and
    // `len` bytes of it are the range the layer is about to ask about; a
    // range that is not one watch reservation is answered with a code by the
    // kernel, not read, and a `Watch` made this way releases nothing.
    let mut watch = unsafe { Watch::of(base as *mut u8, len) };
    let began = std::time::Instant::now();
    let answered = watch.peek_result();
    let ns = began.elapsed().as_nanos() as u64;
    tally(7, ns);
    COUNTS[8].fetch_max(ns, Ordering::Relaxed);
    tally(0, 1);
    tally(11, (len >> 10) as u64);
    match answered {
        Ok(pages) => {
            tally(1, pages.len() as u64);
            let at = pages.iter().map(|page| base + *page as usize * KERNEL_PAGE).collect();
            Some(Peek { at })
        }
        Err(code) => {
            tally(6, 1);
            let _ = COUNTS[10].compare_exchange(0, u64::from(code), Ordering::Relaxed, Ordering::Relaxed);
            None
        }
    }
}

/// The layer's own ask of the same range answered `found` (absolute
/// addresses of written 4 KiB pages): counts the two answers against each
/// other. Pages a write between the two askings marked are a disagreement,
/// which is what the counter is for.
pub(crate) fn compare(peeked: Peek, found: &[usize]) {
    tally(2, found.len() as u64);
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
        tally(3, 1);
        tally(4, missing);
        tally(5, extra);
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
    tally(9, folded);
}

/// The frame line's S1 line, or `None` when the switch is off (or nothing
/// was asked this frame, so that the line does not open with zeros). Takes
/// the counters, as the other frame lines do.
pub(crate) fn line(frames: f64) -> Option<String> {
    if !on() {
        return None;
    }
    let c: Vec<f64> = COUNTS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
    if c[0] == 0.0 {
        return None;
    }
    let code = c[10] as u32;
    let per = |n: f64| n / frames;
    Some(format!(
        "S1's own watch (`victory2-s1`, {} = 1) over the first layer's ranges, per frame, all threads: {:.0} peeks over {:.0} MB ({:.0} \
         refused by the kernel, first {} {}) which named {:.0} pages of 4 KiB = {:.1} MB, and those pages are {:.0} pages of 64 KiB = {:.1} \
         MB in the unit the layer copies; the layer's own ask named {:.0} pages of 4 KiB for the same ranges, {:.0} peeks disagreed ({:.0} \
         pages only the layer named, {:.0} only S1); peeking {:.1} ms ({:.1} µs a peek, longest {:.0} µs)",
        WATCH_SWITCH,
        per(c[0]),
        per(c[11]) / 1024.0,
        per(c[6]),
        code,
        named(code),
        per(c[1]),
        per(c[1]) * KERNEL_PAGE as f64 / 1048576.0,
        per(c[9]),
        per(c[9]) * PAGE as f64 / 1048576.0,
        per(c[2]),
        per(c[3]),
        per(c[4]),
        per(c[5]),
        per(c[7]) / 1e6,
        c[7] / c[0] / 1e3,
        c[8] / 1e3,
    ))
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
        let peeked = ask(first, last).expect("the kernel answers a watched range");
        assert_eq!(peeked.at, vec![base + KERNEL_PAGE], "the page the test wrote, at its address");
        // Peeking does not clear the bits: the same page comes again, which
        // is what lets the layer's resetting ask follow it.
        let again = ask(first, last).expect("the second peek answers the same page");
        assert_eq!(again.at, vec![base + KERNEL_PAGE]);
    }
}
