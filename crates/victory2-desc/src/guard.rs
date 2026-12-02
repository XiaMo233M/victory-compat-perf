//! Guards as B's dirty source: the pages a heap's stores touched, at the
//! granularity the kernel actually has, and what reading them costs.
//!
//! Decision B keeps one heap and rewrites only the entries whose bytes changed
//! (`heap`). "Which entries changed" has to come from somewhere. On this title
//! it cannot come from the kernel's page watch: the descriptor heap is a view
//! of a section, and `GetWriteWatch` refuses it — the whole heap and the first
//! page of each of its regions answer `87 ERROR_INVALID_PARAMETER`, 231 asks a
//! frame and not one page (measured, `docs/victory2/design.md`, B's gate). What
//! is left is the guard: a page made not-writable, and the store's fault as the
//! notice.
//!
//! That fixes the unit. A guard is a **4 KiB page**, not a 64 KiB block: the
//! first layer guards in blocks because that is its bookkeeping unit, and it
//! pays for it by reading 13.1 MB a frame to look at 244,672 slots. B needs
//! only the pages that faulted, so the dirty set here is a bitmap of pages and
//! the bytes read are the sum of those pages, however they fall inside a block.
//!
//! Everything here is accounting with no Windows call in it, so the rules can
//! be held still in a test: which pages are armed, which faulted, the runs a
//! re-arm is one `VirtualProtect` each, and the spread of a frame's pages. The
//! calls themselves are `victory-gpu`'s probe (`VICTORY2_DESC_GUARD=1`,
//! diagnostics builds, off by default), which measures on the title's own heap.

/// The kernel's guard granularity: one page.
pub const PAGE: usize = 4 * 1024;

/// The first layer's bookkeeping unit, kept here only to say how many blocks a
/// frame's pages fall in (its own figure is pages a frame).
pub const BLOCK: usize = 64 * 1024;

/// The pages of one heap: armed (a store there faults), and touched by a store
/// since the last take.
///
/// Two bitmaps and no allocation after [`Pages::new`], because the faulting
/// handler is the one that writes them: it takes one bit, with one atomic
/// operation, and never holds a lock a thread could fault while holding.
#[derive(Clone, Debug)]
pub struct Pages {
    armed: Vec<u64>,
    dirty: Vec<u64>,
    pages: usize,
}

impl Pages {
    /// The pages of `bytes` bytes of heap. The last page is included even when
    /// it is partial: a store into it faults like any other.
    pub fn new(bytes: usize) -> Pages {
        let pages = bytes.div_ceil(PAGE);
        Pages { armed: vec![0; pages.div_ceil(64)], dirty: vec![0; pages.div_ceil(64)], pages }
    }

    /// How many pages the heap has.
    pub fn len(&self) -> usize {
        self.pages
    }

    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }

    /// Arms `page`: a store there faults. Answers whether it was armed before.
    pub fn arm(&mut self, page: usize) -> bool {
        let (word, bit) = (page / 64, 1u64 << (page % 64));
        let was = self.armed[word] & bit != 0;
        self.armed[word] |= bit;
        was
    }

    /// Disarms `page`: the store that took it is about to be let through.
    pub fn disarm(&mut self, page: usize) -> bool {
        let (word, bit) = (page / 64, 1u64 << (page % 64));
        let was = self.armed[word] & bit != 0;
        self.armed[word] &= !bit;
        was
    }

    /// Whether `page` is armed now.
    pub fn is_armed(&self, page: usize) -> bool {
        self.armed[page / 64] & (1u64 << (page % 64)) != 0
    }

    /// Notes a store's fault on `page`: it is dirty from now on and no longer
    /// armed (the kernel cleared the guard when the fault was delivered).
    pub fn note_write(&mut self, page: usize) -> bool {
        let armed = self.disarm(page);
        self.dirty[page / 64] |= 1u64 << (page % 64);
        armed
    }

    /// Whether `page` has taken a store since the last [`Pages::take`].
    pub fn is_dirty(&self, page: usize) -> bool {
        self.dirty[page / 64] & (1u64 << (page % 64)) != 0
    }

    /// How many pages took a store since the last take.
    pub fn dirty_len(&self) -> usize {
        self.dirty.iter().map(|word| word.count_ones() as usize).sum()
    }

    /// Takes the pages that took a store since the last take, ascending, and
    /// forgets them: the caller reads them now, and arms them again.
    pub fn take(&mut self) -> Vec<u32> {
        let mut pages = Vec::with_capacity(self.dirty_len());
        for (word, bits) in self.dirty.iter_mut().enumerate() {
            let mut bits = std::mem::take(bits);
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                pages.push((word * 64 + bit) as u32);
                bits &= bits - 1;
            }
        }
        pages
    }

    /// The armed pages, ascending (the first arming's list).
    pub fn armed_pages(&self) -> Vec<u32> {
        let mut pages = Vec::new();
        for (word, bits) in self.armed.iter().enumerate() {
            let mut bits = *bits;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                pages.push((word * 64 + bit) as u32);
                bits &= bits - 1;
            }
        }
        pages
    }
}

/// Merged runs of `pages` (ascending, no repeats) as `(first, past the last)`:
/// one `VirtualProtect` an arm or a disarm.
///
/// `gap` pages of room are closed. A page costs a kernel call of its own
/// otherwise, and a frame's pages come in runs of ordinary slots (a table is
/// written in order), so a few pages of slack trades a slightly wider range for
/// fewer calls. `0` arms every page on its own.
pub fn runs(pages: &[u32], gap: u32) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &page in pages {
        match runs.last_mut() {
            Some(last) if page <= last.1.saturating_add(gap) => last.1 = page + 1,
            _ => runs.push((page, page + 1)),
        }
    }
    runs
}

/// What one re-arm of `pages` makes: the calls, and the bytes each covers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rearm {
    /// Pages the runs cover (a gap between them included).
    pub pages: u32,
    /// Calls: one an arm.
    pub calls: u32,
}

/// The runs of `pages` as the re-arm a caller makes, over a heap of `total`
/// pages (a run is clamped to it).
pub fn rearm(pages: &[u32], gap: u32, total: usize) -> Rearm {
    let mut out = Rearm::default();
    for (first, past) in runs(pages, gap) {
        out.calls += 1;
        out.pages += past.min(total as u32).saturating_sub(first);
    }
    out
}

/// How a frame's dirty pages are spread: the thing that decides whether a
/// dirty source is worth having. A hundred pages in one block is a table
/// written in order; a hundred pages one per block is a title rewriting
/// everywhere, and its compare is a hundred times the bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spread {
    /// Pages.
    pub pages: usize,
    /// The 64 KiB blocks they fall in.
    pub blocks: usize,
    /// Blocks with only one page of theirs dirty.
    pub single: usize,
    /// The most pages of one block.
    pub most: usize,
    /// Pages per dirty block, sorted: the median is the middle one.
    pub per_block: Vec<u32>,
}

impl Spread {
    /// The median of [`Spread::per_block`] (0 for none).
    pub fn median(&self) -> u32 {
        match self.per_block.len() {
            0 => 0,
            n => self.per_block[n / 2],
        }
    }

    /// The share of the pages the block with the most of them holds (0 for
    /// none): 1.0 is a single block, 1/blocks is perfectly even.
    pub fn top_share(&self) -> f64 {
        match self.pages {
            0 => 0.0,
            pages => self.most as f64 / pages as f64,
        }
    }
}

/// The spread of `pages` (ascending) over 64 KiB blocks.
pub fn spread(pages: &[u32]) -> Spread {
    const PER_BLOCK: u32 = (BLOCK / PAGE) as u32;
    // (Blocks in page order, since the pages are ascending.)
    let mut counts: Vec<u32> = Vec::new();
    let mut last: Option<u32> = None;
    for &page in pages {
        let block = page / PER_BLOCK;
        if last == Some(block) {
            if let Some(count) = counts.last_mut() {
                *count += 1;
            }
        } else {
            counts.push(1);
            last = Some(block);
        }
    }
    let mut sorted = counts.clone();
    sorted.sort_unstable();
    Spread {
        pages: pages.len(),
        blocks: counts.len(),
        single: counts.iter().filter(|&&count| count == 1).count(),
        most: sorted.last().copied().unwrap_or(0) as usize,
        per_block: sorted,
    }
}

/// What B calls a plan of `dirty` entries of `slots`: the driver calls, and
/// the entries they write. The shape is [`crate::plan`]'s — a whole-table copy
/// when nearly everything changed — with its calls counted by [`runs`].
///
/// The production planner is [`crate::heap::plan`], which also carries a heap's
/// history and its flights; this is the count without them, so that a frame's
/// calls can be priced from the dirty set alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Calls {
    /// Nothing changed: no call.
    Nothing,
    /// One range copy of the whole table.
    Whole,
    /// Runs of entries, one call a run.
    Entries { calls: u32, entries: u32 },
}

/// The calls [`Calls`] makes for `dirty` entries of a table of `slots` entries,
/// a run ending when the gap to the next entry is more than `gap`.
pub fn calls(slots: u32, dirty: &[u32], gap: u32) -> Calls {
    match crate::plan(slots, dirty) {
        crate::Plan::Nothing => Calls::Nothing,
        crate::Plan::Whole => Calls::Whole,
        crate::Plan::Entries(entries) => {
            let runs = runs(&entries, gap);
            Calls::Entries { calls: runs.len() as u32, entries: entries.len() as u32 }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heap_is_pages_and_its_last_partial_one_counts() {
        assert_eq!(Pages::new(0).len(), 0);
        assert_eq!(Pages::new(1).len(), 1);
        assert_eq!(Pages::new(PAGE).len(), 1);
        assert_eq!(Pages::new(PAGE + 1).len(), 2);
        // The title's descriptor heap: 38.0 MiB, 1,245,184 slots of 32 bytes.
        assert_eq!(Pages::new(1_245_184 * 32).len(), 9_728);
    }

    #[test]
    fn arming_a_page_twice_is_said_and_a_store_takes_it() {
        let mut pages = Pages::new(4 * PAGE);
        assert!(!pages.arm(2), "the first arming is new");
        assert!(pages.is_armed(2));
        assert!(pages.arm(2), "the second is not");
        assert!(pages.note_write(2), "the store found the page armed");
        assert!(!pages.is_armed(2), "and the kernel cleared the guard");
        assert!(pages.is_dirty(2));
        assert!(!pages.note_write(2), "a second store to the same page is not news");
        assert_eq!(pages.dirty_len(), 1);
    }

    #[test]
    fn a_take_answers_the_pages_once_and_forgets_them() {
        let mut pages = Pages::new(130 * PAGE);
        for page in [0, 1, 64, 65, 129] {
            pages.arm(page);
            pages.note_write(page);
        }
        pages.arm(7);
        assert_eq!(pages.take(), vec![0, 1, 64, 65, 129]);
        assert_eq!(pages.dirty_len(), 0, "a take is the frame's answer, not a peek");
        assert_eq!(pages.take(), Vec::<u32>::new());
        // The armed bitmap is not touched by the take: what is not dirty is
        // still watched.
        assert!(pages.is_armed(7), "a page never taken a store stays armed");
        assert!(!pages.is_armed(0), "a page that took one is not, until the re-arm");
    }

    #[test]
    fn armed_pages_lists_what_the_next_store_would_report() {
        let mut pages = Pages::new(200 * PAGE);
        for page in [3, 70, 199] {
            pages.arm(page);
        }
        assert_eq!(pages.armed_pages(), vec![3, 70, 199]);
        pages.note_write(70);
        assert_eq!(pages.armed_pages(), vec![3, 199]);
    }

    #[test]
    fn runs_merge_contiguous_pages_and_close_a_gap_when_asked() {
        let pages = [10u32, 11, 12, 20, 21, 30];
        assert_eq!(runs(&pages, 0), vec![(10, 13), (20, 22), (30, 31)]);
        assert_eq!(runs(&pages, 1), vec![(10, 13), (20, 22), (30, 31)], "a gap of seven pages is not one of room");
        // A gap of eight pages of room closes both: 13→20 and 22→30.
        assert_eq!(runs(&pages, 8), vec![(10, 31)]);
        assert_eq!(runs(&[10, 18], 8), vec![(10, 19)], "exactly eight pages of room is still one run");
        assert_eq!(runs(&[10, 20], 8), vec![(10, 11), (20, 21)], "nine pages of room is two");
        assert_eq!(runs(&[42], 0), vec![(42, 43)]);
        assert_eq!(runs(&[], 8), Vec::<(u32, u32)>::new());
    }

    #[test]
    fn a_rearm_is_one_call_a_run_and_is_clamped_to_the_heap() {
        let pages = [0u32, 1, 2, 63, 95, 96];
        let made = rearm(&pages, 0, 96);
        assert_eq!(made, Rearm { pages: 5, calls: 3 }, "0, 1, 2, 63, 95, and 96 is past the heap");
        assert_eq!(rearm(&[96], 0, 96), Rearm { pages: 0, calls: 1 }, "a page past the heap covers no byte");
        // A gap of eight pages is worth one call that covers eleven pages to
        // protect four: what a re-arm trades when it joins.
        assert_eq!(rearm(&[0, 1, 2, 10], 8, 96), Rearm { pages: 11, calls: 1 });
        assert_eq!(rearm(&[0, 1, 2, 10], 0, 96), Rearm { pages: 4, calls: 2 });
        assert_eq!(rearm(&[], 8, 96), Rearm::default());
    }

    #[test]
    fn the_spread_of_a_frame_says_clustered_or_everywhere() {
        // A table written in order: 16 pages of one block.
        let clustered: Vec<u32> = (0..16).collect();
        let one = spread(&clustered);
        assert_eq!((one.pages, one.blocks, one.single), (16, 1, 0));
        assert_eq!(one.most, 16);
        assert_eq!(one.median(), 16);
        assert_eq!(one.top_share(), 1.0);

        // One page in each of sixteen blocks: the same page count, sixteen
        // times the bytes to compare.
        let scattered: Vec<u32> = (0..16).map(|block| block * 16).collect();
        let many = spread(&scattered);
        assert_eq!((many.pages, many.blocks, many.single), (16, 16, 16));
        assert_eq!(many.most, 1);
        assert_eq!(many.median(), 1);
        assert!((many.top_share() - 1.0 / 16.0).abs() < 1e-12);

        let none = spread(&[]);
        assert_eq!((none.pages, none.blocks, none.most), (0, 0, 0));
        assert_eq!(none.top_share(), 0.0);
    }

    #[test]
    fn a_plan_of_entries_counts_its_calls() {
        assert_eq!(calls(200, &[], 8), Calls::Nothing);
        // Nine of two hundred, every second entry: one run at a gap of eight.
        assert_eq!(calls(200, &[1, 3, 5, 7, 9, 11, 13, 15, 17], 8), Calls::Entries { calls: 1, entries: 9 });
        // Entries thirty apart: three calls at a gap of eight, one at forty.
        assert_eq!(calls(200, &[1, 31, 61], 8), Calls::Entries { calls: 3, entries: 3 });
        assert_eq!(calls(200, &[1, 31, 61], 40), Calls::Entries { calls: 1, entries: 3 });
        // Nearly everything: one whole-table copy.
        assert_eq!(calls(200, &(0..200).collect::<Vec<u32>>(), 8), Calls::Whole);
        // An index past the table is not the table's (`heap::plan`'s rule).
        assert_eq!(calls(200, &[200, 201], 8), Calls::Nothing);
    }
}
