//! v0 of B v1: **this layer places the title's descriptor heap itself**, watches it with the
//! kernel's page watch, and keeps one shader-visible mirror of it.
//!
//! `docs/victory2/b-v1-design.md` §6 is the shape built here, and §1.2 is why it is built this
//! way rather than by taking over the title's mapping: in this layer `CreateDescriptorHeap` is a
//! title call we implement, so the memory behind the handle we give back is ours to place. A
//! private, committed, `MEM_WRITE_WATCH` reservation can then be asked "which pages were written
//! since my last ask", which is the one thing the title's own heap cannot answer — it is a view
//! of a section, and `GetWriteWatch` refuses it (`dcd8f1a`: 231 asks a frame, 231 refusals,
//! 0 pages).
//!
//! ## What is here, and what v0 can and cannot show
//!
//! | the piece | where |
//! |---|---|
//! | one private, committed, write-watched reservation of [`HEAP_SLOTS`] entries | `Reservation` |
//! | the pages an ask names, turned into runs of entries (`GAP` = 0, §4.3) | [`segments`] |
//! | what one frame does with them: fill, copy, or nothing | [`plan_from_pages`] |
//! | the counts an acceptance reads, and the timers a report prints | [`Frame`], [`Us`] |
//! | the two switches: ownership, and the falsifying drop | [`own_on`], [`drop_run`] |
//!
//! **A descriptor heap cannot be read back.** `GetCPUDescriptorHandleForHeapStart` returns a
//! handle for `CopyDescriptors`, not an address (`heap.rs:24-29`), so "the mirror holds the right
//! bytes" cannot be asked of the mirror. What the test asks instead is the *effect*: the card
//! reads the resource the descriptor at that slot names. The byte claim is made on the one array
//! this layer can read — its own reservation — and there it is a **sample**: the bytes of a page
//! the ask named, against a shadow ([`Shadow`]), which is what [`Shadow::diff`] answers. That is
//! the honest split, and it is the same split §6.3 draws.
//!
//! ## The reservation is not in `SHADER_HEAPS`
//!
//! §1.3, contract 1. A heap in the first layer's registry is one its `sync_heaps` walks and
//! mirrors; a heap that is also ours would be taken twice, and **each ask resets the kernel's
//! bitmap**, so the second asker steals the first one's pages. One owner per reservation is what
//! makes the page set correct rather than a style rule. v0's reservation is owned by this module
//! and registered nowhere.
//!
//! ## Nothing here is compared before it is copied
//!
//! §4.3 and §4.4: a byte compare that buys the exact entry set costs 3,794 µs for 9.66 MiB,
//! six and a half times the 577 µs of page inflation it saves. So the pages the ask names go
//! straight into the copy, and the entries the pages did not name are the price. `GAP` = 0 for
//! the same reason in the other direction: between two runs of whole pages there is at least one
//! page nobody wrote, so the gap is at least 128 entries — sixteen times the `GAP` = 8 a joined
//! entry set uses — and the join can never fire. Joining across one missing page would add 128
//! entries (320 ns) to save one range (25 ns).
//!
//! ## Switches, both off by default
//!
//! - [`own_on`] — `VICTORY2_DESC_OWN=1`. Whether this layer takes the heap as its own. **Nothing
//!   in the product reads it yet**: v0 is a device test, so with the switch off there is no code
//!   path that behaves differently. The switch exists so that the shape has a name and a default
//!   before it has a caller.
//! - [`drop_run`] — `VICTORY2_DESC_DROP=n` leaves the frame's n-th run out of the copy on
//!   purpose (§7). It is how the acceptance proves its own check is live: with the one run of the
//!   second frame dropped, the card must read the *first* buffer's bytes instead of the second's,
//!   and the test must fail. A check that has never failed is decoration.

use crate::WHOLE_ABOVE;
use crate::heap::{Reason, Segment};

/// One descriptor entry, in bytes. Measured on the device, not assumed:
/// `docs/victory2/design.md`, "the slot is 32 bytes".
pub const SLOT_BYTES: usize = 32;

/// One **sampler** entry, in bytes: a sampler descriptor is half a view's, and a heap of them is
/// a heap of its own type (16 bytes, `descriptor.rs`'s `increment`). Measured by the acceptance
/// with `GetDescriptorHandleIncrementSize`, not assumed.
pub const SAMPLER_BYTES: usize = 16;

/// Samplers in one 4 KiB page: 4 KiB / 16 B.
pub const SAMPLER_SLOTS_PER_PAGE: u32 = (PAGE_BYTES / SAMPLER_BYTES) as u32;

/// The kernel's watch granularity: one page. `GetWriteWatch` reports whole pages of this size,
/// and the demonstration test asserts the granularity it is told.
pub const PAGE_BYTES: usize = 4 * 1024;

/// Entries in one page: 4 KiB / 32 B. One shift, no table (§4.1).
pub const SLOTS_PER_PAGE: u32 = (PAGE_BYTES / SLOT_BYTES) as u32;

/// v0's heap: **128 KiB**, 4,096 entries, 32 pages. Small enough to be a test and the same shape
/// as the title's heap in everything that matters to the arithmetic (slots, pages, runs).
pub const HEAP_SLOTS: u32 = 4_096;

/// The reservation's size in bytes: 4,096 × 32.
pub const HEAP_BYTES: usize = HEAP_SLOTS as usize * SLOT_BYTES;

/// The pages of a v0 heap.
pub const HEAP_PAGES: u32 = HEAP_SLOTS / SLOTS_PER_PAGE;

/// The page gap this path closes, and §4.3's answer: none.
///
/// Two runs made of whole pages are at least a page apart, which is 128 entries — sixteen times
/// the `GAP` of a joined entry set — so the entry-level join can never fire here and the page gap
/// is the constant that decides the run count. One missing page costs 128 entries (320 ns) to
/// save one range (25 ns), so the gap is 0 and the runs are exactly the pages.
pub const PAGE_GAP: u32 = 0;

/// The runs of entries the ask's `pages` name, ascending and disjoint.
///
/// The page's slots come from one multiplication (§4.1): page `p` names entries
/// `p × 128 ..= p × 128 + 127`, and a run of pages names `128 × pages` of them. Pages past the
/// heap's own page range are dropped — a reservation may be larger than the heap it holds, and a
/// page beyond the heap would name entries that do not exist. A run that would cross the last
/// entry is clipped, so a partial page at the end of a heap is still copied correctly.
pub fn segments(pages: &[u32], slots: u32) -> Vec<Segment> {
    let last_page = slots.div_ceil(SLOTS_PER_PAGE);
    let kept: Vec<u32> = pages.iter().copied().filter(|page| *page < last_page).collect();
    // (`guard::runs` merges the rising pages into half-open page runs, one `VirtualProtect` or one
    // range each; the gap it is given is 0 and the next line is why that constant cannot be a
    // tuning knob here.)
    crate::guard::runs(&kept, PAGE_GAP)
        .into_iter()
        .map(|(first_page, past_page)| {
            let first = first_page * SLOTS_PER_PAGE;
            let past = (past_page * SLOTS_PER_PAGE).min(slots);
            Segment::new(first, past.saturating_sub(first))
        })
        .filter(|segment| segment.count > 0)
        .collect()
}

/// What a frame does with its page set — the decision §4.4 leaves in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageCall {
    /// Nothing to copy: no call at all.
    None,
    /// The whole table in one `CopyDescriptorsSimple`, which is the first fill and the
    /// mostly-changed answer.
    Whole,
    /// The runs in one `CopyDescriptors`, which is what a page set of a few pages makes.
    Runs(Vec<Segment>),
}

/// One frame's plan, made from the pages the ask named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagePlan {
    /// The runs of entries to copy: empty when nothing is.
    pub segments: Vec<Segment>,
    /// The call for them.
    pub call: PageCall,
    /// Why this is the answer.
    pub reason: Reason,
}

impl PagePlan {
    /// How many calls the plan makes: zero or one, and the number is the point.
    pub fn calls(&self) -> u32 {
        match self.call {
            PageCall::None => 0,
            PageCall::Whole | PageCall::Runs(_) => 1,
        }
    }

    /// How many runs the call carries.
    pub fn runs(&self) -> u32 {
        match &self.call {
            PageCall::None => 0,
            PageCall::Whole => 1,
            PageCall::Runs(segments) => segments.len() as u32,
        }
    }

    /// How many entries the copy moves.
    pub fn entries(&self) -> u64 {
        match &self.call {
            PageCall::None => 0,
            PageCall::Whole => u64::from(self.segments.first().map_or(0, |s| s.count)),
            PageCall::Runs(segments) => segments.iter().map(|s| u64::from(s.count)).sum(),
        }
    }
}

/// The plan for one frame of one heap.
///
/// `filled` is what our record says about the mirror: whether it has ever been filled. An
/// unfilled mirror bound by a draw reads whatever was there, which is not the title's bytes, so
/// the first frame of a heap is one whole-table copy whatever the pages say — that is
/// [`Reason::FirstFill`], and it is why frame 0 of the acceptance copies 4,096 entries when the
/// pages name all 32 of them anyway.
///
/// After that the pages decide: nothing named is [`Reason::NothingChanged`] and no call; a set
/// that the runs carry past [`WHOLE_ABOVE`](crate::WHOLE_ABOVE) of the table is one whole-table
/// copy ([`Reason::MostlyChanged`]) because the runs have become the table; anything else is the
/// runs ([`Reason::Entries`]).
///
/// Note what is *not* here: a comparison against the last frame's writes. §4.3 and the planner's
/// own note (`heap::plan`) say why — subtracting what we copied last frame from what changed this
/// frame drops writes that really happened.
pub fn plan_from_pages(slots: u32, pages: &[u32], filled: bool) -> PagePlan {
    if slots == 0 {
        return PagePlan { segments: Vec::new(), call: PageCall::None, reason: Reason::NothingChanged };
    }
    if !filled {
        let segment = Segment::new(0, slots);
        return PagePlan {
            segments: vec![segment],
            call: PageCall::Whole,
            reason: Reason::FirstFill,
        };
    }
    let runs = segments(pages, slots);
    if runs.is_empty() {
        return PagePlan { segments: Vec::new(), call: PageCall::None, reason: Reason::NothingChanged };
    }
    let carried: u64 = runs.iter().map(|segment| u64::from(segment.count)).sum();
    if carried as f64 >= f64::from(slots) * WHOLE_ABOVE {
        let segment = Segment::new(0, slots);
        return PagePlan {
            segments: vec![segment],
            call: PageCall::Whole,
            reason: Reason::MostlyChanged,
        };
    }
    PagePlan { segments: runs.clone(), call: PageCall::Runs(runs), reason: Reason::Entries }
}

/// What one frame of the loop did, as numbers rather than as time.
///
/// These are the counts the acceptance asserts — one copy on the fill, one on the frame that
/// wrote a slot, none on the frame that wrote nothing — and the structure of each: how many
/// calls, how many runs, how many entries, from how many pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// The asks this frame made of the kernel: always one, and never more for a heap (§2.2).
    pub asks: u32,
    /// The pages the ask named, after the heap's own range clipped them.
    pub pages: u32,
    /// The runs the plan made.
    pub runs: u32,
    /// The copy calls made: `CopyDescriptorsSimple` or `CopyDescriptors`.
    pub copies: u32,
    /// The entries there are now, gap-filled ones included.
    pub entries: u64,
    /// The plan's own reason, as the word the frame line prints.
    pub reason: &'static str,
    /// The slots the CPU-side sample found changed inside the pages the ask named (§6.3's byte
    /// claim, made on the one array this layer can read).
    pub sample: Vec<u32>,
}

/// The word a [`Reason`] prints as. The frame line uses these, so two runs compare rather than
/// two vocabularies.
pub fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::NothingChanged => "nothing-changed",
        Reason::FirstFill => "first-fill",
        Reason::Rebuilt => "rebuilt",
        Reason::Entries => "entries",
        Reason::MostlyChanged => "mostly-changed",
    }
}

/// One frame's five timers, in microseconds. **Printed, never asserted**: a threshold on a busy
/// machine is a red test that means nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Us {
    /// The kernel's ask: one `GetWriteWatch` over the reservation.
    pub ask: f64,
    /// The page set turned into runs, and the call chosen.
    pub plan: f64,
    /// The copy calls themselves.
    pub copy: f64,
    /// The CPU-side recording: the shadow's sample, and the counts.
    pub record: f64,
    /// The frame's submission and its fence.
    pub execute: f64,
}

/// Whether the switch's text turns the shape on: `1` or `on`, and nothing else.
///
/// Taking the text rather than reading the environment is what makes this answer testable without
/// a test that races every other test in the binary over one process-wide variable.
pub fn switched_on(value: Option<&str>) -> bool {
    matches!(value, Some("1") | Some("on"))
}

/// Whether this layer owns the title's heap — `VICTORY2_DESC_OWN`, off unless it says `1`.
///
/// **Nothing in the product reads this yet** (v0 is a device test), so "off" means the repository
/// behaves exactly as it did before this module existed.
pub fn own_on() -> bool {
    switched_on(std::env::var("VICTORY2_DESC_OWN").ok().as_deref())
}

/// The 1-based run `VICTORY2_DESC_DROP` tells this frame to leave out of the **page-driven**
/// copy; `0` for none.
///
/// §7's switch, and it exists to prove the check is live: a run that is not copied leaves the
/// old descriptor in the mirror, so the card reads the resource the *previous* record named, and
/// a test that compares what the card read must fail.
///
/// The first fill is deliberately outside the switch. Dropping it would empty the whole mirror
/// and every later comparison would fail for a reason that says nothing — the falsified run has
/// to fail at the claim it was built for, which is "the store in slot 7 reached the card".
///
/// A value that is not a number, or is 0, drops nothing: the switch has to be loud to be useful
/// and quiet to be safe.
pub fn dropped_run(value: Option<&str>) -> u32 {
    value.and_then(|text| text.trim().parse::<u32>().ok()).unwrap_or(0)
}

/// The run `VICTORY2_DESC_DROP` names, or 0. See [`dropped_run`].
pub fn drop_run() -> u32 {
    dropped_run(std::env::var("VICTORY2_DESC_DROP").ok().as_deref())
}

/// The shadow of one page this layer keeps, so that the page an ask named can be checked on the
/// CPU side.
///
/// This is a sample and it is said so: the descriptor heap the card reads is not readable, so the
/// only bytes that can be compared are the ones in this layer's own reservation. What the compare
/// is good for is the complement of what the card proves: the card proves the descriptor it read
/// named the right resource, and this proves that the page the watch named is the page whose
/// bytes really changed — and that inside it, only the slot that was stored changed.
///
/// **It is evidence for a test, not part of a frame.** Nothing here filters the copy or decides a
/// run: the pages the ask names go into the plan whole (§4.2's "do not compare"), and a build that
/// put this in the frame path would be re-adding the 3,794 µs the design deleted. It runs on the
/// pages the ask *did* name, which is the cheap half of §7's sampling; the complement sample —
/// pages the ask called clean — is the one that catches a missed write, and it is not v0.
#[derive(Clone, Debug)]
pub struct Shadow {
    bytes: Vec<u8>,
}

impl Shadow {
    /// A shadow of `bytes` bytes that has seen nothing yet.
    pub fn new(bytes: usize) -> Self {
        Self { bytes: vec![0; bytes] }
    }

    /// The page `page` of the shadow, as bytes.
    pub fn page(&self, page: u32) -> &[u8] {
        let first = page as usize * PAGE_BYTES;
        let past = (first + PAGE_BYTES).min(self.bytes.len());
        &self.bytes[first.min(self.bytes.len())..past]
    }

    /// The slots of `page` whose live bytes differ from the shadow, ascending, and the shadow
    /// brought up to date — the whole slot's bytes, because a descriptor record is one unit.
    pub fn diff(&mut self, page: u32, live: &[u8]) -> Vec<u32> {
        let at = page as usize * PAGE_BYTES;
        let len = live.len().min(self.bytes.len().saturating_sub(at));
        let mut changed = Vec::new();
        let mut offset = 0;
        while offset + SLOT_BYTES <= len {
            let slot = page * SLOTS_PER_PAGE + (offset / SLOT_BYTES) as u32;
            let now = &live[offset..offset + SLOT_BYTES];
            let was = &self.bytes[at + offset..at + offset + SLOT_BYTES];
            if now != was {
                changed.push(slot);
                self.bytes[at + offset..at + offset + SLOT_BYTES].copy_from_slice(now);
            }
            offset += SLOT_BYTES;
        }
        changed
    }

    /// Take the whole of `live` as what the shadow has seen.
    pub fn rewrite(&mut self, live: &[u8]) {
        let len = live.len().min(self.bytes.len());
        self.bytes[..len].copy_from_slice(&live[..len]);
    }
}

#[cfg(feature = "device")]
mod reserve {
    //! The reservation itself: private, committed, `MEM_WRITE_WATCH`, and ours.
    //!
    //! §1.2: no placeholder, no section, no second view. The heap is CPU memory nothing on the
    //! card points at — the card reads the mirror — so the address arithmetic the title needs
    //! (a CPU handle it adds an increment to) and the write watch's unit (a 4 KiB page) both
    //! work on it, and `GetWriteWatch` answers rather than refusing.

    use windows::Win32::Foundation::{E_FAIL, HANDLE};
    use windows::Win32::Graphics::Direct3D12::D3D12_CPU_DESCRIPTOR_HANDLE;
    use windows::Win32::System::Memory::{
        GetWriteWatch, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VIRTUAL_ALLOCATION_TYPE,
        VirtualAlloc2, VirtualFree,
    };
    use windows::Win32::System::SystemServices::{MEM_WRITE_WATCH, WRITE_WATCH_FLAG_RESET};
    use windows::core::{Error, Result};

    use super::{PAGE_BYTES, SAMPLER_BYTES, SLOT_BYTES};

    /// One private, committed, write-watched reservation, holding a descriptor heap's entries.
    ///
    /// The CPU descriptor handle of slot `n` is `base() + n × step`: this memory *is* the title's
    /// heap under B v1 (§1.2), so the handle the title adds an increment to is an address here,
    /// and every one of its stores is a store the kernel's page watch can see.
    ///
    /// `step` is 32 bytes for a heap of views and **16 for a heap of samplers** — the driver's own
    /// increment, measured by the acceptance rather than assumed
    /// (`GetDescriptorHandleIncrementSize`), and the reason [`Reservation::samplers`] exists.
    pub struct Reservation {
        at: *mut u8,
        bytes: usize,
        slots: u32,
        step: usize,
    }

    // SAFETY: the reservation is a plain allocation with no interior mutability of its own; the
    // methods that write take `&mut self` or are documented as the CPU store the title makes.
    // Moving it between threads moves an address, which is what a heap is.
    unsafe impl Send for Reservation {}

    impl Reservation {
        /// Reserve and commit `slots` entries with the write watch on, at an address of the
        /// system's choosing.
        ///
        /// `VirtualAlloc2` rather than `VirtualAlloc` because v1's placement takes the address
        /// requirements parameter (§1.2); v0 asks for no requirement, which is the same call with
        /// a null parameter list, so the shape a build moves to later is already the one used.
        pub fn new(slots: u32) -> Result<Self> {
            Self::with_step(slots, SLOT_BYTES)
        }

        /// The same for a heap of **samplers**, whose entries are half a view's: 16 bytes, and 256
        /// of them in a 4 KiB page.
        pub fn samplers(slots: u32) -> Result<Self> {
            Self::with_step(slots, SAMPLER_BYTES)
        }

        /// `slots` entries of `step` bytes each.
        pub fn with_step(slots: u32, step: usize) -> Result<Self> {
            let bytes = slots as usize * step;
            let flags = MEM_RESERVE | MEM_COMMIT | VIRTUAL_ALLOCATION_TYPE(MEM_WRITE_WATCH);
            // SAFETY: a fresh reservation; no base address and no extended parameters are asked
            // for, so nothing here outlives the call.
            let at = unsafe {
                VirtualAlloc2(
                    Some(HANDLE::default()),
                    None,
                    bytes,
                    flags,
                    PAGE_READWRITE.0,
                    None,
                )
            } as *mut u8;
            if at.is_null() {
                return Err(Error::from_thread());
            }
            Ok(Self { at, bytes, slots, step })
        }

        /// The bytes one entry of this reservation takes: 32 for views, 16 for samplers.
        pub fn step(&self) -> usize {
            self.step
        }

        /// How many entries the reservation holds.
        pub fn slots(&self) -> u32 {
            self.slots
        }

        /// The reservation's size in bytes.
        pub fn bytes(&self) -> usize {
            self.bytes
        }

        /// The pages of the reservation.
        pub fn pages(&self) -> u32 {
            (self.bytes / PAGE_BYTES) as u32
        }

        /// The address the reservation starts at: slot 0's CPU descriptor handle.
        pub fn base(&self) -> usize {
            self.at as usize
        }

        /// The CPU descriptor handle of `slot`, which is an address in this reservation.
        pub fn cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
            D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.base() + slot as usize * self.step }
        }

        /// A null descriptor in every slot, which is how a heap the title has not filled yet
        /// reads: nothing bound, and a draw that names one reads nothing.
        ///
        /// (This is a plain store, not `CreateShaderResourceView(NULL, NULL, slot)`: this machine
        /// refuses a null view with a null description, and the debug layer is the only thing that
        /// says so — see `tests/device.rs`'s note on the same mistake.)
        pub fn null_fill(&mut self) {
            // SAFETY: the whole reservation is this object's, and zero is a null descriptor's
            // value in every field D3D12 reads.
            unsafe { std::ptr::write_bytes(self.at, 0, self.bytes) };
        }

        /// Store `record` at `slot` with a plain CPU store — the store the title makes when it
        /// copies a descriptor it built into the heap it was given.
        pub fn store(&self, slot: u32, record: &[u8]) {
            assert_eq!(record.len(), self.step, "one descriptor record");
            let at = self.base() + slot as usize * self.step;
            // SAFETY: `slot` is inside the reservation and `record` is one entry long.
            unsafe { std::ptr::copy_nonoverlapping(record.as_ptr(), at as *mut u8, self.step) };
        }

        /// The bytes of `slot`, read from this reservation's own memory.
        ///
        /// Only correct because this memory is ours: a heap the runtime made has no address a
        /// CPU may read, which is the honest boundary §6.3 draws.
        pub fn record(&self, slot: u32) -> &[u8] {
            let at = self.base() + slot as usize * self.step;
            // SAFETY: `slot` is inside the reservation, and the mirror never outlives it.
            unsafe { std::slice::from_raw_parts(at as *const u8, self.step) }
        }

        /// One page's bytes, read from this reservation's own memory.
        pub fn page(&self, page: u32) -> &[u8] {
            assert!(page < self.pages(), "page {page} of {}", self.pages());
            let at = page as usize * PAGE_BYTES;
            // SAFETY: the page is inside the reservation.
            unsafe { std::slice::from_raw_parts(self.at.add(at), PAGE_BYTES) }
        }

        /// Every page the kernel says was written since the last ask, ascending, and the kernel's
        /// own granularity beside them.
        ///
        /// One `GetWriteWatch` with `WRITE_WATCH_FLAG_RESET` over the reservation is the whole of
        /// this frame's dirty source (§2.2): the call reports the pages and clears them, so there
        /// is no arming, no handler, and no re-arm step.
        ///
        /// The answer is clipped to the reservation's own pages. In v0 the reservation *is* the
        /// heap, so the clip costs nothing; a v1 placement keeps a reservation larger than the
        /// heap it holds (§2.2 step 2), and then this is the line that stops a page of slack from
        /// naming entries past the table.
        pub fn take(&self) -> Result<(Vec<u32>, u32)> {
            let wanted = self.pages() as usize;
            let mut found: Vec<*mut std::ffi::c_void> = vec![std::ptr::null_mut(); wanted];
            let mut count = found.len();
            let mut granularity = 0u32;
            // SAFETY: the range is this reservation's own; `found` holds `count` address slots and
            // is only read back up to the count the kernel writes.
            let answer = unsafe {
                GetWriteWatch(
                    WRITE_WATCH_FLAG_RESET,
                    self.at.cast(),
                    self.bytes,
                    Some(found.as_mut_ptr()),
                    Some(&mut count),
                    Some(&mut granularity),
                )
            };
            if answer != 0 {
                return Err(Error::new(
                    E_FAIL,
                    format!("GetWriteWatch answered {answer} over {} bytes at {:p}", self.bytes, self.at),
                ));
            }
            let pages = found
                .iter()
                .take(count.min(found.len()))
                .map(|at| ((*at as usize).saturating_sub(self.base()) / PAGE_BYTES) as u32)
                .filter(|page| *page < wanted as u32)
                .collect();
            Ok((pages, granularity))
        }
    }

    impl Drop for Reservation {
        fn drop(&mut self) {
            // SAFETY: the reservation is this object's, is given back once, and no handle to it
            // is kept: `MEM_RELEASE` with a zero size releases the whole of it.
            unsafe { _ = VirtualFree(self.at.cast(), 0, MEM_RELEASE) };
        }
    }
}

#[cfg(feature = "device")]
pub use reserve::Reservation;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_names_one_hundred_and_twenty_eight_entries() {
        assert_eq!(PAGE_BYTES / SLOT_BYTES, 128);
        assert_eq!(SLOTS_PER_PAGE, 128);
        assert_eq!(HEAP_SLOTS, 4_096);
        assert_eq!(HEAP_BYTES, 128 * 1024);
        assert_eq!(HEAP_PAGES, 32);
    }

    /// A sampler heap is the same kind of array with half the stride: 16 bytes an entry and 256 of
    /// them in a page, which is the arithmetic the sampler arm of the acceptance copies by.
    #[test]
    fn a_sampler_page_names_two_hundred_and_fifty_six_entries() {
        assert_eq!(SAMPLER_BYTES, 16);
        assert_eq!(SLOT_BYTES / SAMPLER_BYTES, 2);
        assert_eq!(SAMPLER_SLOTS_PER_PAGE, 256);
        assert_eq!(PAGE_BYTES / SAMPLER_BYTES, 256);
    }

    #[test]
    fn one_page_is_one_run_of_its_own_entries() {
        // The acceptance's frame 1: one slot stored in page 0, and the run is page 0.
        let segments = segments(&[0], HEAP_SLOTS);
        assert_eq!(segments, vec![Segment::new(0, 128)]);
    }

    #[test]
    fn adjacent_pages_are_one_run_and_a_gap_of_one_page_is_two() {
        assert_eq!(segments(&[3, 4, 5], HEAP_SLOTS), vec![Segment::new(384, 384)]);
        // (§4.3: a page gap of 128 entries is sixteen times the entry-level `GAP`, so nothing is
        // ever joined across it — this is the assertion that `GAP` is inert here.)
        assert_eq!(
            segments(&[3, 5], HEAP_SLOTS),
            vec![Segment::new(384, 128), Segment::new(640, 128)]
        );
        assert_eq!(PAGE_GAP, 0);
    }

    #[test]
    fn pages_past_the_heap_are_dropped_and_the_last_run_is_clipped() {
        // A 4,096-slot heap has 32 pages; page 32 is past it, and is dropped rather than naming
        // entries that do not exist.
        assert!(segments(&[HEAP_PAGES], HEAP_SLOTS).is_empty());
        // A heap that ends inside a page copies only the entries it has.
        let odd = 4_000u32;
        assert_eq!(segments(&[31], odd), vec![Segment::new(3_968, 32)]);
    }

    #[test]
    fn an_unfilled_mirror_is_filled_whole_whatever_the_pages_say() {
        let planned = plan_from_pages(HEAP_SLOTS, &[0], false);
        assert_eq!(planned.reason, Reason::FirstFill);
        assert_eq!(planned.call, PageCall::Whole);
        assert_eq!(planned.segments, vec![Segment::new(0, HEAP_SLOTS)]);
        assert_eq!(planned.calls(), 1);
        assert_eq!(planned.entries(), 4_096);
        // (Even with nothing to copy at all: an unfilled mirror bound by a draw reads garbage.)
        assert_eq!(plan_from_pages(HEAP_SLOTS, &[], false).reason, Reason::FirstFill);
    }

    #[test]
    fn a_filled_mirror_with_no_pages_makes_no_call() {
        let planned = plan_from_pages(HEAP_SLOTS, &[], true);
        assert_eq!(planned.reason, Reason::NothingChanged);
        assert_eq!(planned.call, PageCall::None);
        assert_eq!(planned.calls(), 0);
        assert_eq!(planned.runs(), 0);
        assert_eq!(planned.entries(), 0);
    }

    #[test]
    fn a_filled_mirror_with_one_page_makes_one_call_of_one_run() {
        let planned = plan_from_pages(HEAP_SLOTS, &[0], true);
        assert_eq!(planned.reason, Reason::Entries);
        assert_eq!(planned.calls(), 1);
        assert_eq!(planned.runs(), 1);
        assert_eq!(planned.segments, vec![Segment::new(0, 128)]);
        assert_eq!(planned.entries(), 128);
    }

    #[test]
    fn pages_that_carry_most_of_the_table_become_one_whole_copy() {
        // 24 of 32 pages is three quarters of the table, which is the planner's own ceiling.
        let pages: Vec<u32> = (0..24).collect();
        let planned = plan_from_pages(HEAP_SLOTS, &pages, true);
        assert_eq!(planned.reason, Reason::MostlyChanged);
        assert_eq!(planned.call, PageCall::Whole);
        assert_eq!(planned.entries(), 4_096);
        // 23 pages is under it and stays the runs.
        let pages: Vec<u32> = (0..23).collect();
        let planned = plan_from_pages(HEAP_SLOTS, &pages, true);
        assert_eq!(planned.reason, Reason::Entries);
        assert_eq!(planned.runs(), 1);
        assert_eq!(planned.entries(), 23 * 128);
    }

    #[test]
    fn an_empty_heap_plans_nothing() {
        assert_eq!(plan_from_pages(0, &[0], false).calls(), 0);
    }

    #[test]
    fn the_switch_is_off_unless_it_says_on() {
        assert!(!switched_on(None));
        assert!(!switched_on(Some("0")));
        assert!(!switched_on(Some("")));
        assert!(switched_on(Some("1")));
        assert!(switched_on(Some("on")));
    }

    #[test]
    fn the_drop_switch_names_a_run_or_nothing() {
        assert_eq!(dropped_run(None), 0);
        assert_eq!(dropped_run(Some("0")), 0);
        assert_eq!(dropped_run(Some("1")), 1);
        assert_eq!(dropped_run(Some(" 2 ")), 2);
        // (Anything that is not a number drops nothing: a quiet switch is a safe switch.)
        assert_eq!(dropped_run(Some("yes")), 0);
        assert_eq!(dropped_run(Some("-1")), 0);
    }

    #[test]
    fn the_shadow_names_the_slot_that_changed_and_leaves_the_others() {
        let mut shadow = Shadow::new(HEAP_BYTES);
        let mut live = vec![0u8; PAGE_BYTES];
        live[7 * SLOT_BYTES..8 * SLOT_BYTES].fill(9);
        live[12 * SLOT_BYTES..13 * SLOT_BYTES].fill(4);
        assert_eq!(shadow.diff(0, &live), vec![7, 12]);
        // (The same page again, unchanged, names nothing: the diff is against what was seen.)
        assert!(shadow.diff(0, &live).is_empty());
        // (And page 1 is not page 0's business.)
        let other = vec![0u8; PAGE_BYTES];
        assert!(shadow.diff(1, &other).is_empty());
    }
}
