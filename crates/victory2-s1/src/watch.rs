//! The kernel's write watch, as S1 asks it (§2.1): the one source of dirty pages that costs no
//! per-byte work and runs no code of ours on the title's writes.
//!
//! The design's open item (§8 item 6) is whether **the title's own memory** can be watched. The
//! answer is not a matter of opinion — it is which of the kernel's allocation calls accept
//! `MEM_WRITE_WATCH`, and what `GetWriteWatch` returns for each. This module holds the seam
//! ([`Watch`]) and, under `mod probe`, the calls that answer it, with the codes the kernel gives.
//!
//! What the title's memory is, here: `XMemVirtualAlloc` (`crates/victory-hle/src/modules/xmem.rs`)
//! is the title's only way to get memory, and it already reserves private ranges with
//! `MEM_WRITE_WATCH` and never sets it on a placeholder (whose range is later shown physical
//! pages). So the question splits in two, and the probe answers both:
//!
//! - a private range the layer reserves (`VirtualAlloc2` with the address requirements) is
//!   watchable, including pages committed later in parts — the shape most title memory has;
//! - a range shown a section's pages (the 64 KiB pool's physical-page views) is not, and cannot
//!   be made watchable afterwards. Those ranges keep the first layer's guards path
//!   (`watch.rs:9-27`) or take the whole-resident upload.
//!
//! Nothing in this module is on by default: with [`crate::Switches::watch_pages`] off the crate
//! reads its declared pages as before, and a `Watch` is not made at all.

use windows_sys::Win32::System::Memory::{
    GetWriteWatch, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
};

/// The unit the kernel answers in, and the unit S1 copies (§2.2).
pub const KERNEL_PAGE: usize = 4096;

/// `MEM_WRITE_WATCH` (`winnt.h`): the reservation keeps a page bitmap that the kernel sets on
/// every write to it. Not in `windows-sys`'s memory module, so it is spelled here — the same
/// constant `xmem.rs:69` uses to give the title's memory its watch.
pub const MEM_WRITE_WATCH: u32 = 0x0020_0000;

/// `WRITE_WATCH_FLAG_RESET`: the ask clears the bits it reports, so the next ask answers only
/// what was written since this one (§2.4: "a write between the ask and the memcpy is caught next
/// frame (never lost)").
pub const WRITE_WATCH_FLAG_RESET: u32 = 1;

/// A range of title memory that can be asked about: the kernel's page bitmap for it, and the
/// answer buffer one ask needs.
///
/// One `Watch` is one reservation, because the kernel's bitmap is the reservation's. The pages a
/// [`Watch::take`] answers are reservation-relative, ascending and deduplicated — the shape
/// [`crate::Pages::new`] takes, so one ask serves every resident in the reservation (§2.1).
pub struct Watch {
    base: *mut u8,
    len: usize,
    /// The answer buffer: `len / 4096` entries, 8 bytes each, the most the kernel can return for
    /// this range. Sized once, so an ask allocates nothing.
    found: Vec<usize>,
    /// Did this `Watch` reserve the range, so that dropping it releases it?
    own: bool,
    /// When the last ask failed, what the kernel said (0: the last ask succeeded).
    failed: u32,
}

impl Watch {
    /// Reserve and commit `len` bytes of private memory **with the kernel's watch on**, the shape
    /// the title's own memory has when the layer places it for the title (`xmem.rs:126-139`: the
    /// same `MEM_RESERVE | MEM_WRITE_WATCH`, through `VirtualAlloc` rather than `VirtualAlloc2`
    /// with address requirements — the watch flag is the part that matters, and the probe in this
    /// file checks the `VirtualAlloc2` shape too).
    ///
    /// `Err` carries the kernel's error code: an operating system that refuses the flag has no
    /// watch at all, and S1 takes its whole-resident fallback (§2.4).
    pub fn allocate(len: usize) -> Result<Self, u32> {
        if len == 0 {
            return Err(87);
        }
        // SAFETY: a fresh reservation of `len` bytes at an address of the kernel's choosing; the
        // returned base is the whole allocation and is released exactly once, in `Drop`.
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        }
        .cast::<u8>();
        if base.is_null() {
            return Err(last_error());
        }
        Ok(Self::from_raw(base, len, true))
    }

    /// Watch a range somebody else reserved with `MEM_WRITE_WATCH`: the first layer's shape, and
    /// the shape this crate takes over from `xmem`. The range is **not** released on drop.
    ///
    /// # Safety
    ///
    /// `base` must be the base of a live reservation of at least `len` bytes that was made with
    /// `MEM_WRITE_WATCH`, and it must stay live for as long as this `Watch` is asked.
    pub unsafe fn of(base: *mut u8, len: usize) -> Self {
        Self::from_raw(base, len, false)
    }

    /// [`Watch::of`] with the caller's answer buffer, grown only if it is too small: the shape a
    /// caller that asks **many ranges a frame** wants, so the buffer is made once and only the
    /// entries it has never held are cleared (`s1watch` in `victory-gpu` asks a few hundred
    /// ranges a frame, and making a zeroed buffer for each was several megabytes a frame).
    ///
    /// The buffer may be longer than `len / 4096`; the ask is told the length it holds.
    ///
    /// # Safety
    ///
    /// As [`Watch::of`], and `found` must not be shared with another live `Watch`.
    pub unsafe fn of_with(base: *mut u8, len: usize, found: Vec<usize>) -> Self {
        Self::from_raw_with(base, len, false, found)
    }

    /// The answer buffer, to hand to the next [`Watch::of_with`] — the way a caller that asks
    /// range after range keeps one buffer instead of making one an ask.
    pub fn into_buffer(mut self) -> Vec<usize> {
        std::mem::take(&mut self.found)
    }

    fn from_raw(base: *mut u8, len: usize, own: bool) -> Self {
        Self::from_raw_with(base, len, own, Vec::new())
    }

    fn from_raw_with(base: *mut u8, len: usize, own: bool, mut found: Vec<usize>) -> Self {
        // The kernel's answer is one entry per 4 KiB page of the range at most.
        let entries = len.div_ceil(KERNEL_PAGE).max(1);
        if found.len() < entries {
            found.resize(entries, 0);
        }
        Self { base, len, found, own, failed: 0 }
    }

    /// The first byte of the watched range.
    pub fn base(&self) -> *mut u8 {
        self.base
    }

    /// How many bytes are watched.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Is the range empty? (Never, for an allocated one; here so that the length has its pair.)
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The title's bytes, as the title left them.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: the range is live, writable and wholly ours (or the title's) for this borrow;
        // no other reference to it exists while `&self` is held.
        unsafe { std::slice::from_raw_parts(self.base, self.len) }
    }

    /// The title's bytes, to be written: what the title's own stores do, and what v0's test does
    /// in its place.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `bytes`, and `&mut self` keeps any other borrow away.
        unsafe { std::slice::from_raw_parts_mut(self.base, self.len) }
    }

    /// One ask (§2.1): the reservation-relative numbers of the 4 KiB pages written since the last
    /// ask, ascending, the bits cleared as they are reported. `None`: the ask failed and the
    /// caller takes the whole-resident fallback.
    pub fn take(&mut self) -> Option<Vec<u64>> {
        self.take_result().ok()
    }

    /// [`Watch::take`], with the kernel's error code when it fails — the number the design's
    /// §8 item 6 asks for.
    pub fn take_result(&mut self) -> Result<Vec<u64>, u32> {
        self.ask(WRITE_WATCH_FLAG_RESET)
    }

    /// The same answer **without clearing the bits**: what was written since the last ask that
    /// reset them. Reading it disturbs nothing, so an observer can look at a range another asker
    /// owns (the first layer's path) without taking its pages away from it.
    pub fn peek(&mut self) -> Option<Vec<u64>> {
        self.ask(0).ok()
    }

    /// [`Watch::peek`], with the kernel's error code.
    pub fn peek_result(&mut self) -> Result<Vec<u64>, u32> {
        self.ask(0)
    }

    /// One `GetWriteWatch`, with the flags the caller wants.
    fn ask(&mut self, flags: u32) -> Result<Vec<u64>, u32> {
        // The count the kernel is told is **this range's** pages, never the answer buffer's
        // length: the kernel's work grows with the count it is given, not with the pages it
        // names (t60: the same 64 KiB ask cost 0.40 µs with a 16-entry buffer and 168 µs with a
        // 262,144-entry one, 40 samples each), and a buffer kept across asks (`Watch::of_with`)
        // is as long as the largest range ever asked with it.
        let mut count = self.len.div_ceil(KERNEL_PAGE).max(1).min(self.found.len());
        let mut granularity = 0u32;
        // SAFETY: the range is live and watched; `found` holds `count` entries, which is the most
        // pages the range can have, and the kernel writes at most `count` of them.
        let failed = unsafe {
            GetWriteWatch(
                flags,
                self.base.cast(),
                self.len,
                self.found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        if failed != 0 {
            self.failed = last_error();
            return Err(self.failed);
        }
        self.failed = 0;
        debug_assert_eq!(granularity as usize, KERNEL_PAGE, "the kernel's unit is the 4 KiB page");
        // The kernel answers **addresses** of the first byte of each written page, so the page
        // number a resident is clipped by is the address's distance from this range's base. (The
        // first layer asks by absolute addresses and divides by its own page size for the same
        // reason; `watch.rs:302-310`.)
        let base = self.base as usize;
        let pages = self.found[..count.min(self.found.len())]
            .iter()
            .filter_map(|&at| at.checked_sub(base).map(|offset| (offset / KERNEL_PAGE) as u64))
            .collect();
        Ok(pages)
    }

    /// What the last ask answered: 0 for none, else the kernel's error code.
    pub fn last_error(&self) -> u32 {
        self.failed
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.own && !self.base.is_null() {
            // SAFETY: the base this `Watch` got from `VirtualAlloc`, released once, with the
            // length argument a whole-allocation release wants (0).
            unsafe {
                VirtualFree(self.base.cast(), 0, MEM_RELEASE);
            }
        }
    }
}

/// The kernel's last error as a number, for the printing and the fallback decision.
fn last_error() -> u32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}

/// The calls behind the design's §8 item 6, and the cost §8 item 2 asks for.
///
/// Each test prints what it called and what came back — the codes are the evidence, so they are
/// printed whether the test passes or fails, and `cargo test -p victory2-s1 -- --nocapture` is how
/// the numbers in `docs/victory2/s1-design.md` were taken. The assertions are on the *outcomes*
/// the design depends on (a watched range answers, an unwatched one does not, and no later call
/// makes an unwatched one answer), not on a particular code, so a different Windows build that
/// spells a failure differently still reports it.
#[cfg(test)]
mod probe {
    use super::*;
    use std::ffi::c_void;

    use windows_sys::Win32::System::Memory::PAGE_NOACCESS;

    /// The kernel's codes this file prints, named so a log reads.
    fn named(code: u32) -> &'static str {
        match code {
            0 => "no error",
            5 => "ERROR_ACCESS_DENIED",
            87 => "ERROR_INVALID_PARAMETER",
            122 => "ERROR_INSUFFICIENT_BUFFER",
            234 => "ERROR_MORE_DATA",
            487 => "ERROR_INVALID_ADDRESS",
            1450 => "ERROR_NO_SYSTEM_RESOURCES",
            _ => "another code",
        }
    }

    /// Store one byte in a page: what asks whether the kernel noticed, and cheap enough that the
    /// write is not what the sample costs. (`write_page` leaves a pattern a byte comparison can
    /// read; this is the same page made dirty for the cost sample.)
    fn poke(bytes: &mut [u8], page: u64, salt: u8) {
        bytes[page as usize * KERNEL_PAGE] = salt;
    }

    /// The buffer a many-range caller keeps: [`Watch::of_with`] grows it once, the answer is the
    /// same as a fresh `Watch`'s, and [`Watch::into_buffer`] hands it back so the next ask clears
    /// nothing but the entries it has never held. This is what `victory-gpu`'s `s1watch` asks a
    /// few hundred ranges a frame with: one zeroed buffer a frame, not one an ask.
    #[test]
    fn a_reused_buffer_answers_the_same_as_a_fresh_one() {
        let mut watched = Watch::allocate(1 << 20).expect("a watched reservation");
        let (base, len) = (watched.base(), watched.len());
        watched.bytes_mut()[3 * KERNEL_PAGE + 7] = 1;
        // SAFETY: the range is the watched reservation made above, live for both asks.
        let mut first = unsafe { Watch::of_with(base, len, Vec::new()) };
        let a = first.take_result().expect("the ask");
        println!("a 1 MiB watch asked twice with one buffer: first {a:?}");
        assert_eq!(a, vec![3], "the page the test wrote, reservation-relative");
        let kept = first.into_buffer();
        watched.bytes_mut()[5 * KERNEL_PAGE + 7] = 2;
        // SAFETY: as above.
        let mut second = unsafe { Watch::of_with(base, len, kept) };
        let b = second.take_result().expect("the ask with the buffer the first kept");
        println!("  second {b:?}, the buffer {} entries", second.into_buffer().len());
        assert_eq!(b, vec![5], "the page written since the first ask");
    }

    /// The median of samples: one sample a frame is a shape, not a number.
    fn median(samples: &[f64]) -> f64 {
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        sorted[(sorted.len() - 1) / 2]
    }

    /// The 95th percentile: the ask one frame in twenty pays more than. With a reservation this
    /// size the samples are tight, so p95 guards against a mean that hides a tail, it is not a
    /// second median.
    fn p95(samples: &[f64]) -> f64 {
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let at = ((sorted.len() as f64 * 0.95).ceil() as usize).clamp(1, sorted.len()) - 1;
        sorted[at]
    }

    /// Write one 4 KiB page of the title's memory with a pattern that changes per call, so that a
    /// page the watch missed would hold a byte the title no longer has.
    fn write_page(bytes: &mut [u8], page: u64, salt: u8) {
        let at = page as usize * KERNEL_PAGE;
        for (k, byte) in bytes[at..at + KERNEL_PAGE].iter_mut().enumerate() {
            *byte = (k as u8) ^ 0xA5 ^ salt;
        }
    }

    /// §8 item 6, the first half: the title's allocation shape, watchable and exact.
    ///
    /// The call is `xmem.rs`'s: `VirtualAlloc2` with `MEM_RESERVE | MEM_WRITE_WATCH` and an
    /// address requirement (the console's titles ask for memory in a particular range, so the
    /// resolver's parameter is part of the shape). The ask then returns exactly the pages written
    /// and nothing else, and the reset means the next ask returns none.
    #[test]
    fn the_titles_allocation_shape_is_watchable_and_answers_exactly() {
        use windows_sys::Win32::System::Memory::{
            MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER, MemExtendedParameterAddressRequirements,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let len = 64 << 20;
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: (1usize << 32) as *mut c_void,
            HighestEndingAddress: ((1usize << 46) - 1) as *mut c_void,
            Alignment: 0,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
        parameter.Anonymous2.Pointer = (&raw mut requirements).cast();
        // SAFETY: a fresh reservation of `len` bytes, in the range the title's memory lives in;
        // the parameter points at `requirements`, which outlives the call.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
                &raw mut parameter,
                1,
            )
        }
        .cast::<u8>();
        println!(
            "VirtualAlloc2(null, {len}, MEM_RESERVE|MEM_COMMIT|MEM_WRITE_WATCH, PAGE_READWRITE, \
             address requirements, 1) -> {base:p}, error {} ({})",
            last_error(),
            named(last_error())
        );
        assert!(!base.is_null(), "a reservation with the kernel's watch, at the title's address shape");
        // SAFETY: the base just reserved; one watch over all of it; released once, at the end.
        let mut watch = unsafe { Watch::of(base, len) };

        write_page(watch.bytes_mut(), 5, 1);
        write_page(watch.bytes_mut(), 6, 2);
        write_page(watch.bytes_mut(), 1000, 3);
        let first = watch.take().expect("the pages written");
        println!("one ask over 64 MiB after writing pages 5, 6, 1000 -> {first:?}");
        assert_eq!(first, vec![5, 6, 1000], "exactly the pages the title wrote, ascending");
        let second = watch.take().expect("the second ask");
        println!("the next ask, with nothing written since -> {second:?}");
        assert!(second.is_empty(), "the reset clears what it reports");

        // SAFETY: the base is the one reserved above, released once, after the last watch is gone.
        let released = unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
        assert_ne!(released, 0, "the reservation is released, error {}", last_error());
    }

    /// §8 item 6, the second half of the private-memory case: a reservation watched, then
    /// committed in parts — which is how the title gets most of its memory (`XMemVirtualAlloc`
    /// commits later with an address, and the commit does **not** pass the watch flag).
    #[test]
    fn a_watched_reservation_committed_later_in_parts_is_still_watched() {
        let len = 256 << 20;
        // SAFETY: a fresh reservation, committed in part below; released once, at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_NOACCESS)
        }
        .cast::<u8>();
        assert!(!base.is_null(), "reserve-only with the watch, error {} ({})", last_error(), named(last_error()));
        let offset = 64 << 20;
        // SAFETY: committing a part of the reservation above, with the address, as xmem does.
        let at = unsafe { VirtualAlloc(base.add(offset).cast(), KERNEL_PAGE, MEM_COMMIT, PAGE_READWRITE) };
        assert_eq!(at.cast::<u8>(), unsafe { base.add(offset) }, "the part commits at its address, error {}", last_error());
        // SAFETY: the reservation is live and watched; the watch does not own it.
        let mut watch = unsafe { Watch::of(base, len) };
        write_page(watch.bytes_mut(), (offset / KERNEL_PAGE) as u64, 7);
        let pages = watch.take().expect("the page committed later");
        println!("reserve(+watch) then commit one page at +64 MiB, one ask -> {pages:?}");
        assert_eq!(pages, vec![(offset / KERNEL_PAGE) as u64], "the part committed later is watched too");
        // SAFETY: the base reserved above, released once.
        assert_ne!(unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) }, 0);
    }

    /// The other side: memory reserved **without** the watch cannot be asked about, and no later
    /// `VirtualAlloc` on it turns the watch on. This is what makes the design's "the layer must
    /// allocate the memory it watches" a rule and not a preference.
    #[test]
    fn memory_reserved_without_the_watch_cannot_be_watched_afterwards() {
        let len = 8 << 20;
        // SAFETY: a fresh, plain reservation; released once, at the end.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }
            .cast::<u8>();
        assert!(!base.is_null(), "a plain reservation, error {}", last_error());
        // SAFETY: the reservation is live and writable for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, len) };
        write_page(bytes, 3, 9);

        let ask = |found: &mut Vec<usize>| -> (u32, u32) {
            let mut count = found.len();
            let mut granularity = 0u32;
            // SAFETY: `found` holds `count` entries.
            let failed = unsafe {
                GetWriteWatch(
                    WRITE_WATCH_FLAG_RESET,
                    base.cast(),
                    len,
                    found.as_mut_ptr().cast(),
                    &mut count,
                    &mut granularity,
                )
            };
            (failed, last_error())
        };
        let mut found = vec![0usize; len / KERNEL_PAGE];
        let (failed, code) = ask(&mut found);
        println!("GetWriteWatch over a plain (no MEM_WRITE_WATCH) range -> {failed}, error {code} ({})", named(code));
        assert_ne!(failed, 0, "an unwatched range is refused");

        // The two ways one might hope to add the watch afterwards: a commit with the flag, and a
        // re-reserve with it. Both are printed, and neither may make the ask answer.
        // SAFETY: both act on the live reservation above; a failing call changes nothing.
        let commit_watch = unsafe { VirtualAlloc(base.cast(), len, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
        println!(
            "VirtualAlloc(base, {len}, MEM_COMMIT|MEM_WRITE_WATCH) on it -> {commit_watch:p}, error {} ({})",
            last_error(),
            named(last_error())
        );
        // SAFETY: as above.
        let reserve_watch = unsafe { VirtualAlloc(base.cast(), len, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_NOACCESS) };
        println!(
            "VirtualAlloc(base, {len}, MEM_RESERVE|MEM_WRITE_WATCH) on it -> {reserve_watch:p}, error {} ({})",
            last_error(),
            named(last_error())
        );
        let (failed, code) = ask(&mut found);
        println!("the ask again, after both attempts -> {failed}, error {code} ({})", named(code));
        assert_ne!(failed, 0, "no later VirtualAlloc turns the watch on for a reservation made without it");

        // What one **refused** asking costs: the first layer makes a few hundred of them a frame
        // (a heavy run's line: 248 refused askings a frame, over the physical-page views), so
        // whether those are noise or the whole ask cost is a number, not a guess.
        const REFUSED: usize = 1_000;
        let mut refused_us: Vec<f64> = Vec::with_capacity(REFUSED);
        for _ in 0..REFUSED {
            let started = std::time::Instant::now();
            let (failed, _) = ask(&mut found);
            refused_us.push(started.elapsed().as_secs_f64() * 1e6);
            assert_ne!(failed, 0);
        }
        println!(
            "a refused asking (a range without the watch) costs median {:.2} us, p95 {:.2} us over \
             {REFUSED} of them",
            median(&refused_us),
            p95(&refused_us),
        );
        // SAFETY: the base reserved above, released once.
        assert_ne!(unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) }, 0);
    }

    /// §8 item 2: what **one ask for a whole reservation** costs, in microseconds — median and
    /// p95 over 40 samples, which is what §8 item 2 asked for and what `s1-design.md` §2.1 now
    /// quotes.
    ///
    /// The reservation is 2 GiB — the layer's own asking line covers "over 1,800 MB" a frame — and
    /// the pages written before each ask are the shapes a heavy frame has: none, one, a thousand
    /// scattered, nine thousand scattered (t55 measured 7,300-9,800 pages written a frame), nine
    /// thousand adjacent, and a longer dense run. Only the ask is timed; the writes between asks
    /// are timed too, but only so that the log shows what the samples cost to set up.
    ///
    /// The two parts of the price show up as two slopes, and both matter to S1: the range's own
    /// walk (`nothing` — 524,288 pages at about 2 ns each) and the pages it names (about 70-120 ns
    /// each). So the ask is priced by **how much is watched**, not by how much was written, and
    /// "one ask a reservation" is only cheap for a bounded reservation.
    ///
    /// **A timing measurement, not a test**: it is `#[ignore]`d, because its bounds are about
    /// microseconds and this machine runs the title and builds at the same time (t60: it went
    /// red at 4,855 µs against the 5,000 µs guard while a run was in flight). Run it with
    /// `cargo test -p victory2-s1 -- --ignored --nocapture`.
    #[test]
    #[ignore = "a timing measurement: run it explicitly, cargo test -p victory2-s1 -- --ignored --nocapture"]
    fn one_ask_a_reservation_costs_this_much() {
        const SAMPLES: usize = 40;
        let len = 2usize << 30;
        let mut watch = Watch::allocate(len).expect("a watched 2 GiB reservation");
        let pages = (len / KERNEL_PAGE) as u64;
        // (what is written before each ask, how many pages, one run or spread over the whole range)
        let patterns: [(&str, u64, bool); 6] = [
            ("nothing", 0, true),
            ("one page", 1, true),
            ("1,000 scattered", 1_000, false),
            ("9,000 scattered", 9_000, false),
            ("9,000 adjacent", 9_000, true),
            ("32,000 adjacent", 32_000, true),
        ];
        println!(
            "one ask over {len} B ({pages} pages of 4 KiB), {SAMPLES} samples each, through \
             Watch::take_result (the kernel call and the page-number conversion):"
        );
        for (name, count, adjacent) in patterns {
            let mut ask_us: Vec<f64> = Vec::with_capacity(SAMPLES);
            let mut write_us: Vec<f64> = Vec::with_capacity(SAMPLES);
            // Where the pages are: the whole spread stays inside the reservation, so the ask
            // reports exactly `count` pages and no page is written twice.
            let stride = if count > 1 { pages / count } else { 1 };
            let span = if adjacent { count.max(1) } else { (count.saturating_sub(1)) * stride + 1 };
            for sample in 0..SAMPLES as u64 {
                let first = (sample.wrapping_mul(7919)) % (pages - span + 1);
                let started = std::time::Instant::now();
                let bytes = watch.bytes_mut();
                for k in 0..count {
                    let page = if adjacent { first + k } else { first + k * stride };
                    poke(bytes, page, sample as u8);
                }
                write_us.push(started.elapsed().as_secs_f64() * 1e6);
                let started = std::time::Instant::now();
                let found = watch.take_result().expect("the ask");
                ask_us.push(started.elapsed().as_secs_f64() * 1e6);
                assert_eq!(found.len() as u64, count, "exactly the pages written ({name}, sample {sample})");
            }
            let middle = median(&ask_us);
            println!(
                "  {name:>16}: ask median {middle:8.2} us, p95 {:8.2} us (min {:8.2}, max {:8.2}), \
                 {} B named; writes median {:8.2} us",
                p95(&ask_us),
                ask_us.iter().copied().fold(f64::INFINITY, f64::min),
                ask_us.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                count * KERNEL_PAGE as u64,
                median(&write_us),
            );
            // A guard, not a claim about the machine: one ask is microseconds, not milliseconds.
            assert!(middle < 5_000.0, "one ask over 2 GiB costs microseconds, not milliseconds");
            assert!(p95(&ask_us) < 8_000.0, "and its tail stays in the same order");
        }
        println!(
            "the design's budget: one ask a watched reservation, so the frame pays the range's walk \
             (~2 ns a 4 KiB page, 1.0 ms at 2 GiB empty) plus ~70-120 ns for each page it names — \
             the first layer's 4.5 ms a frame is 322 asks over 1,772 MB of its own shape"
        );
    }

    /// What an ask costs as the **range** grows, with the pages written held still: the walk of the
    /// reservation and the pages it reports are two parts of the price, and the two decide whether
    /// S1 asks a whole reservation or a piece of one (§2.1, §8 item 2). The smallest ranges are
    /// there for the other half of that question: a handful of small asks (what v0 does: one
    /// resident) is priced by the fixed cost, not by a walk.
    #[test]
    fn the_ask_scales_with_the_range_and_the_pages() {
        const SAMPLES: usize = 24;
        println!("one ask, 1,000 pages written scattered in the range, {SAMPLES} samples each:");
        for len in [64usize << 10, 4 << 20, 64 << 20, 256 << 20, 1 << 30, 2 << 30, 4 << 30] {
            let mut watch = Watch::allocate(len).expect("a watched reservation");
            let pages = (len / KERNEL_PAGE) as u64;
            let count = 1_000u64.min(pages);
            let stride = pages / count;
            let mut empty_us: Vec<f64> = Vec::with_capacity(SAMPLES);
            let mut dirty_us: Vec<f64> = Vec::with_capacity(SAMPLES);
            for sample in 0..SAMPLES as u64 {
                // Nothing written since the last ask: what the reservation's own walk costs.
                let started = std::time::Instant::now();
                let found = watch.take_result().expect("the empty ask");
                empty_us.push(started.elapsed().as_secs_f64() * 1e6);
                assert!(found.is_empty(), "nothing was written");
                let first = (sample.wrapping_mul(7919)) % (pages - (count - 1) * stride);
                let bytes = watch.bytes_mut();
                for k in 0..count {
                    poke(bytes, first + k * stride, sample as u8);
                }
                let started = std::time::Instant::now();
                let found = watch.take_result().expect("the ask");
                dirty_us.push(started.elapsed().as_secs_f64() * 1e6);
                assert_eq!(found.len() as u64, count, "exactly the pages written");
            }
            let (empty, dirty) = (median(&empty_us), median(&dirty_us));
            println!(
                "  {:>6}: nothing written {:8.2} us (p95 {:7.2}), {count} pages written {:8.2} us \
                 (p95 {:7.2}) ({:.3} us a page, {:.2} ns a KiB walked)",
                if len >= 1 << 20 { format!("{} MiB", len >> 20) } else { format!("{} KiB", len >> 10) },
                empty,
                p95(&empty_us),
                dirty,
                p95(&dirty_us),
                (dirty - empty) / count as f64,
                empty * 1e3 / (len as f64 / 1024.0),
            );
        }
    }

    /// The physical-page view half of §8 item 6, in the shape `xmem` makes them: a pagefile-backed
    /// section (`CreateFileMappingW(INVALID_HANDLE_VALUE, …, SEC_RESERVE)`) shown at an address by
    /// `MapViewOfFile`, its pages committed through `VirtualAlloc` (`xmem.rs:634-770`).
    #[test]
    fn a_section_view_is_not_watchable_and_cannot_be_made_one() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, SEC_RESERVE,
        };
        let len = 4 << 20;
        // SAFETY: a section of our own, closed once at the end.
        let section = unsafe {
            CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                len as u32,
                std::ptr::null(),
            )
        };
        assert!(!section.is_null(), "a reserved section, error {} ({})", last_error(), named(last_error()));
        // SAFETY: a view of that section, unmapped once at the end.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, len) };
        assert!(!view.Value.is_null(), "a view of it, error {}", last_error());
        let base = view.Value.cast::<u8>();
        // SAFETY: committing the view's pages, as xmem does before the title writes them.
        let committed = unsafe { VirtualAlloc(base.cast(), len, MEM_COMMIT, PAGE_READWRITE) };
        assert_eq!(committed.cast::<u8>(), base, "the view's pages commit, error {}", last_error());
        // SAFETY: the committed view is live and writable for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, len) };
        write_page(bytes, 7, 11);

        let mut found = vec![0usize; len / KERNEL_PAGE];
        let mut count = found.len();
        let mut granularity = 0u32;
        // SAFETY: `found` holds `count` entries.
        let failed = unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                base.cast(),
                len,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        };
        let code = last_error();
        println!("GetWriteWatch over a section view (xmem's physical pages) -> {failed}, error {code} ({})", named(code));
        assert_ne!(failed, 0, "a view is not watched, and the design must not ask it");

        // And the hope that a commit with the flag could add the watch to a view: printed, and it
        // must not make the ask answer either.
        // SAFETY: acts on the live view above.
        let commit_watch = unsafe { VirtualAlloc(base.cast(), len, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
        println!(
            "VirtualAlloc(view, {len}, MEM_COMMIT|MEM_WRITE_WATCH) -> {commit_watch:p}, error {} ({})",
            last_error(),
            named(last_error())
        );
        let mut count = found.len();
        // SAFETY: as above.
        let failed = unsafe {
            GetWriteWatch(WRITE_WATCH_FLAG_RESET, base.cast(), len, found.as_mut_ptr().cast(), &mut count, &mut granularity)
        };
        println!("the ask again, after that attempt -> {failed}, error {} ({})", last_error(), named(last_error()));
        assert_ne!(failed, 0, "a view stays unwatchable");

        // SAFETY: the view and the section made above, released once each.
        unsafe {
            use windows_sys::Win32::System::Memory::UnmapViewOfFile;
            use windows_sys::Win32::Foundation::CloseHandle;
            assert_ne!(UnmapViewOfFile(view), 0, "the view is unmapped");
            assert_ne!(CloseHandle(section), 0, "the section is closed");
        }
    }

    /// What an ask on a **piece** of a big reservation costs: the shape the game asks in.
    ///
    /// Every price above was taken on a reservation the range's own size. `s1watch` asks the first
    /// layer's ranges, which are pieces of the title's heap — t60's run showed a 64 KiB piece of
    /// it costing **7.4 µs**, where a 64 KiB reservation costs 0.30 µs, so the price is not the
    /// range's walk alone. This test holds the dirty pages still (7,000, a heavy frame's count) and
    /// asks pieces from 64 KiB to the whole 2 GiB reservation, then does the same on a reservation
    /// with nothing written: the two curves say whether the ask is priced by the piece, by the
    /// reservation, or by the dirty pages the reservation holds.
    #[test]
    fn a_piece_of_a_big_reservation_is_priced_by_the_piece_or_by_the_reservation() {
        const SAMPLES: usize = 40;
        let len = 2usize << 30;
        let mut watch = Watch::allocate(len).expect("a watched 2 GiB reservation");
        let base = watch.base();
        let pages = (len / KERNEL_PAGE) as u64;
        let dirty = 7_000u64;
        let stride = pages / dirty;
        for k in 0..dirty {
            poke(watch.bytes_mut(), k * stride, k as u8);
        }
        println!(
            "one ask on a piece of a 2 GiB watched reservation, {SAMPLES} samples each, the answer buffer kept as              `s1watch` keeps it (`Watch::of_with`), flags 0 so the dirty pages stay:"
        );
        let mut ask = |piece: usize, burst: &mut Vec<usize>| -> (f64, f64, usize) {
            let mut samples: Vec<f64> = Vec::with_capacity(SAMPLES);
            let mut named = 0;
            for _ in 0..SAMPLES {
                let began = std::time::Instant::now();
                // SAFETY: `piece` bytes from the watched reservation's start.
                let mut one = unsafe { Watch::of_with(base, piece, std::mem::take(burst)) };
                named = one.peek_result().expect("the ask").len();
                *burst = one.into_buffer();
                samples.push(began.elapsed().as_secs_f64() * 1e6);
            }
            (median(&samples), p95(&samples), named)
        };
        let mut burst: Vec<usize> = Vec::new();
        for piece in [64usize << 10, 4 << 20, 64 << 20, 256 << 20, 1 << 30, len] {
            let (middle, tail, named) = ask(piece, &mut burst);
            let label = if piece >= 1 << 20 { format!("{} MiB", piece >> 20) } else { format!("{} KiB", piece >> 10) };
            println!("  {label:>8} of it written pages: {named:>5}     ask median {middle:8.2} us, p95 {tail:8.2} us");
        }
        // And the same on a reservation nothing was written to: the piece's walk alone.
        let fresh = Watch::allocate(len).expect("a second watched 2 GiB reservation");
        let (base2, mut burst2) = (fresh.base(), Vec::new());
        println!("  the same on a reservation with nothing written:");
        for piece in [64usize << 10, 64 << 20, len] {
            let mut samples: Vec<f64> = Vec::with_capacity(SAMPLES);
            for _ in 0..SAMPLES {
                let began = std::time::Instant::now();
                // SAFETY: `piece` bytes from the second reservation's start.
                let mut one = unsafe { Watch::of_with(base2, piece, std::mem::take(&mut burst2)) };
                one.peek_result().expect("the ask");
                burst2 = one.into_buffer();
                samples.push(began.elapsed().as_secs_f64() * 1e6);
            }
            let label = if piece >= 1 << 20 { format!("{} MiB", piece >> 20) } else { format!("{} KiB", piece >> 10) };
            println!("  {label:>8} of it nothing written:  ask median {:8.2} us, p95 {:8.2} us", median(&samples), p95(&samples));
        }
    }

    /// Does the answer buffer's **capacity** price the ask? A buffer kept across asks (what
    /// `s1watch` does) is as long as the largest range a thread ever asked, so a 64 KiB piece may
    /// be asked with a buffer of 262,144 entries — 2 MiB — and the kernel's work does grow with
    /// the count it is told (t60: 168 µs against 0.40 µs for the same ask). What this test holds
    /// is the **answer** (the pages are the same whatever the buffer's length); the prices are
    /// printed, never asserted, since this is a timing measurement on a machine that also runs
    /// the title.
    #[test]
    fn the_answers_are_the_same_whatever_the_buffers_length() {
        const SAMPLES: usize = 40;
        let len = 2usize << 30;
        let mut watch = Watch::allocate(len).expect("a watched 2 GiB reservation");
        let base = watch.base();
        let (pages, dirty) = ((len / KERNEL_PAGE) as u64, 7_000u64);
        let stride = pages / dirty;
        for k in 0..dirty {
            poke(watch.bytes_mut(), k * stride, k as u8);
        }
        println!("a 64 KiB piece of a 2 GiB reservation with {dirty} pages written, {SAMPLES} samples, by the answer buffer's length:");
        let mut answer: Option<Vec<u64>> = None;
        for entries in [16usize, 1_024, 262_144, 1_048_576] {
            let mut samples: Vec<f64> = Vec::with_capacity(SAMPLES);
            let mut buffer = vec![0usize; entries];
            for _ in 0..SAMPLES {
                let began = std::time::Instant::now();
                // SAFETY: 64 KiB from the watched reservation's start.
                let mut one = unsafe { Watch::of_with(base, 64 << 10, std::mem::take(&mut buffer)) };
                let got = one.peek_result().expect("the ask");
                buffer = one.into_buffer();
                samples.push(began.elapsed().as_secs_f64() * 1e6);
                match &answer {
                    None => answer = Some(got),
                    Some(first) => assert_eq!(&got, first, "the answer does not depend on the buffer's length"),
                }
            }
            println!(
                "  {entries:>8} entries ({:>4} KiB): ask median {:6.2} us, p95 {:6.2} us",
                entries * 8 / 1024,
                median(&samples),
                p95(&samples)
            );
        }
    }

    /// The same for the 64 KiB pool's real shape: a placeholder (`MEM_RESERVE_PLACEHOLDER`), then
    /// a section's pages mapped over it with `MapViewOfFile3` (`xmem.rs:1631-1668`). A placeholder
    /// is exactly what `xmem.rs:136` withholds the watch from, and this is why.
    #[test]
    fn a_placeholder_showing_a_section_is_not_watchable() {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile3, UnmapViewOfFile2, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let len = 64 << 10;
        // SAFETY: a fresh placeholder, turned into a view below and released through it.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        }
        .cast::<u8>();
        assert!(!base.is_null(), "a placeholder, error {} ({})", last_error(), named(last_error()));
        // SAFETY: a section of our own, closed once at the end.
        let section = unsafe {
            use windows_sys::Win32::System::Memory::{CreateFileMappingW, SEC_RESERVE};
            CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                len as u32,
                std::ptr::null(),
            )
        };
        assert!(!section.is_null(), "a reserved section, error {}", last_error());
        // SAFETY: the section is mapped over the placeholder, which is what a placeholder is for.
        let view: MEMORY_MAPPED_VIEW_ADDRESS = unsafe {
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                base as *const c_void,
                0,
                len,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value, base as *mut c_void, "the section replaces the placeholder, error {}", last_error());
        // SAFETY: the view's pages, committed as xmem commits them.
        let committed = unsafe { VirtualAlloc(base.cast(), len, MEM_COMMIT, PAGE_READWRITE) };
        assert!(!committed.is_null(), "the view's page commits, error {}", last_error());
        // SAFETY: the committed view is live and writable for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, len) };
        write_page(bytes, 0, 13);

        let mut found = vec![0usize; 16];
        let mut count = found.len();
        let mut granularity = 0u32;
        // SAFETY: `found` holds `count` entries.
        let failed = unsafe {
            GetWriteWatch(WRITE_WATCH_FLAG_RESET, base.cast(), len, found.as_mut_ptr().cast(), &mut count, &mut granularity)
        };
        println!("GetWriteWatch over a placeholder showing a section -> {failed}, error {} ({})", last_error(), named(last_error()));
        assert_ne!(failed, 0, "the 64 KiB pool's pages are shown, not reserved, and cannot be watched");

        // SAFETY: the view and the section made above, released once each.
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            assert_ne!(UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER), 0, "the view is unmapped");
            assert_ne!(CloseHandle(section), 0);
        }
    }
}
