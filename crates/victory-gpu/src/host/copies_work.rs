//! What a submission's "copies in the card's memory" (`Host::card_before`) spends
//! its time on, and what each block worked on: one line every 120 submissions.

    // B's dirty source, measured on the title's own descriptor heap
    // (`VICTORY2_DESC_GUARD=1`; diagnostics builds only, off by default). Its own
    // file, because it is its own question: where "which entries changed" can
    // come from when the kernel's page watch refuses the heap.
    mod descguard;

    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// The blocks, in the order a submission runs them (of `Host::card_before`, then the
    /// stage's picked, declared writes and placed copies).
    pub(super) const WHAT_CHANGED: usize = 0;
    pub(super) const WHOLE_BUFFERS: usize = 1;
    pub(super) const TAKEN: usize = 2;
    pub(super) const THE_LIST: usize = 3;
    pub(super) const COMPARE: usize = 4;
    /// `picked::declare` and the `Shadow::writing` calls of what it found.
    pub(super) const PICKED: usize = 5;
    /// `declared_writes`: every step of every list of the submission walked.
    pub(super) const DECLARED: usize = 6;
    /// The placed copies drained (`Shadow::placed_copy`, shadow.rs:4243).
    pub(super) const PLACED: usize = 7;
    /// The part no other block covers: the declared Vec and `picked::with`, the looked Vec, and
    /// the queue's order lock, from a submission's start to its first block.
    pub(super) const PRE: usize = 8;
    /// All of `card_before`, from its first line to the plan it returns: what the blocks
    /// between them add up to is the part they do not cover.
    pub(super) const TOTAL: usize = 9;
    /// The upload list's deferred execution and the lane's wait before it
    /// (`VICTORY2_LANE=1`): the time the title still pays for the bytes the lane moved.
    /// Zero without the lane, where that list goes to the queue inside [`THE_LIST`].
    pub(super) const UPLOAD: usize = 10;
    /// The lane's `turn_in` where it happens *inside* [`THE_LIST`] — the shape the
    /// relay's submissions take (`deferring` is false there): the upload list must go to
    /// the queue right where it always did, so the wait for the bytes lands inside the
    /// recording's own block instead of [`UPLOAD`]. What the copy costs shows up here.
    pub(super) const WAIT: usize = 11;

    /// How many submissions one line covers.
    pub(super) const EVERY: u64 = 120;

    /// Nanoseconds a submission in each block; the line's submissions. (A window is 119
    /// submissions' blocks and one start.)
    static NS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
    static SUBMISSIONS: AtomicU64 = AtomicU64::new(0);
    /// The frame of the last line, for the frames a line covers.
    static LAST_FRAME: AtomicU64 = AtomicU64::new(0);

    /// What the blocks worked on, summed over a line's submissions.
    struct Counts {
        /// Shader-written ranges a copy, and ranges only looked at.
        declared_copies: AtomicU64,
        declared_ranges: AtomicU64,
        looked: AtomicU64,
        /// The copies walked (`card_dirty`), their dirty ranges, their bytes.
        dirty_copies: AtomicU64,
        dirty_ranges: AtomicU64,
        dirty_bytes: AtomicU64,
        /// Copies sent whole, and submissions that took their bytes (`send`).
        whole: AtomicU64,
        own: AtomicU64,
        /// Copies the sending list recorded one by one, and its passes.
        up_regions: AtomicU64,
        up_passes: AtomicU64,
        /// The compare's plan: spans, compared, pieces, passes, checks.
        spans: AtomicU64,
        compared: AtomicU64,
        pieces: AtomicU64,
        compare_passes: AtomicU64,
        checks: AtomicU64,
    }

    static COUNTS: Counts = Counts {
        declared_copies: AtomicU64::new(0),
        declared_ranges: AtomicU64::new(0),
        looked: AtomicU64::new(0),
        dirty_copies: AtomicU64::new(0),
        dirty_ranges: AtomicU64::new(0),
        dirty_bytes: AtomicU64::new(0),
        whole: AtomicU64::new(0),
        own: AtomicU64::new(0),
        up_regions: AtomicU64::new(0),
        up_passes: AtomicU64::new(0),
        spans: AtomicU64::new(0),
        compared: AtomicU64::new(0),
        pieces: AtomicU64::new(0),
        compare_passes: AtomicU64::new(0),
        checks: AtomicU64::new(0),
    };

    /// A submission of copies in the card's memory begins.
    pub(super) fn submission() {
        // B's dirty source, when asked for: guards on the title's descriptor
        // heap, taken once a frame (`VICTORY2_DESC_GUARD=1`, off by default).
        descguard::tick();
        if (SUBMISSIONS.fetch_add(1, Relaxed) + 1) % EVERY == 0 {
            report();
        }
    }

    /// Block `which` ended; `since` is when it began.
    pub(super) fn block(which: usize, since: std::time::Instant) {
        NS[which].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }

    /// The ranges this submission declares, and those it only looks at.
    pub(super) fn declared(copies: usize, ranges: usize, looked: usize) {
        COUNTS.declared_copies.fetch_add(copies as u64, Relaxed);
        COUNTS.declared_ranges.fetch_add(ranges as u64, Relaxed);
        COUNTS.looked.fetch_add(looked as u64, Relaxed);
    }

    /// The copies walked for what changed, their ranges, their bytes.
    pub(super) fn dirty(copies: usize, ranges: usize, bytes: u64) {
        COUNTS.dirty_copies.fetch_add(copies as u64, Relaxed);
        COUNTS.dirty_ranges.fetch_add(ranges as u64, Relaxed);
        COUNTS.dirty_bytes.fetch_add(bytes, Relaxed);
    }

    /// Copies sent whole.
    pub(super) fn whole(copies: usize) {
        COUNTS.whole.fetch_add(copies as u64, Relaxed);
    }

    /// Whether the submission took its bytes into a memory of its own.
    pub(super) fn own(used: bool) {
        COUNTS.own.fetch_add(u64::from(used), Relaxed);
    }

    /// Copies the sending list was recorded for one by one.
    pub(super) fn regions(count: usize) {
        COUNTS.up_regions.fetch_add(count as u64, Relaxed);
    }

    /// Passes over copies the sending list has.
    pub(super) fn passes_up(count: usize) {
        COUNTS.up_passes.fetch_add(count as u64, Relaxed);
    }

    /// The compare's plan and the recording of it.
    pub(super) fn compare(spans: usize, compared: usize, pieces: u64, passes: usize, checks: usize) {
        COUNTS.spans.fetch_add(spans as u64, Relaxed);
        COUNTS.compared.fetch_add(compared as u64, Relaxed);
        COUNTS.pieces.fetch_add(pieces, Relaxed);
        COUNTS.compare_passes.fetch_add(passes as u64, Relaxed);
        COUNTS.checks.fetch_add(checks as u64, Relaxed);
    }

    /// The submitting thread waited `waited` for a round of the heaps' records (the guard's
    /// own interval, which the preparing line reports too: they must agree).
    pub(super) fn heaps(waited: std::time::Duration) {
        HEAPS[0].fetch_add(1, Relaxed);
        HEAPS[1].fetch_add(waited.as_nanos() as u64, Relaxed);
    }
    static HEAPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

    /// The line, and the counters start again.
    fn report() {
        let submissions = SUBMISSIONS.swap(0, Relaxed).max(1);
        let frame = crate::frame::current();
        let frames = frame.saturating_sub(LAST_FRAME.swap(frame, Relaxed));
        let ns: [u64; 12] = std::array::from_fn(|i| NS[i].swap(0, Relaxed));
        // What the lane carried in this window (`VICTORY2_LANE=1`), and what the title paid
        // for it: the hand-overs it made, the bytes, the waits — and of those waits, the
        // ones that were a hand-over finding the window full, which is the only wait the
        // lane's own shape can add.
        let lane = super::send::lane_stats();
        let each = |n: u64| n as f64 / submissions as f64;
        let us = |nanos: u64| each(nanos) / 1e3;
        // (At the submissions a frame has: what the blocks come to a frame,
        // where the bytes and the driver's calls are, not the submissions. Nanoseconds
        // over a thousand is microseconds, so these are **microseconds a frame** — the
        // fields said `_ms_frame` until t67 while holding microseconds, which read as a
        // thousand times the cost. `us()` above is the same unit a submission.)
        let us_frame = |nanos: u64| (nanos as f64 / 1e3) / frames.max(1) as f64;
        let count = |cell: &AtomicU64| each(cell.swap(0, Relaxed));
        tracing::info!(
            copies_submissions = submissions,
            copies_frames = frames,
            copies_what_changed_us = us(ns[WHAT_CHANGED]),
            copies_whole_us = us(ns[WHOLE_BUFFERS]),
            copies_taken_us = us(ns[TAKEN]),
            copies_the_list_us = us(ns[THE_LIST]),
            copies_compare_us = us(ns[COMPARE]),
            copies_upload_us = us(ns[UPLOAD]),
            copies_wait_in_list_us = us(ns[WAIT]),
            copies_what_changed_us_frame = us_frame(ns[WHAT_CHANGED]),
            copies_whole_us_frame = us_frame(ns[WHOLE_BUFFERS]),
            copies_taken_us_frame = us_frame(ns[TAKEN]),
            copies_the_list_us_frame = us_frame(ns[THE_LIST]),
            copies_compare_us_frame = us_frame(ns[COMPARE]),
            copies_upload_us_frame = us_frame(ns[UPLOAD]),
            copies_wait_in_list_us_frame = us_frame(ns[WAIT]),
            copies_picked_us = us(ns[PICKED]),
            copies_declared_us = us(ns[DECLARED]),
            copies_placed_us = us(ns[PLACED]),
            copies_picked_us_frame = us_frame(ns[PICKED]),
            copies_declared_us_frame = us_frame(ns[DECLARED]),
            copies_placed_us_frame = us_frame(ns[PLACED]),
            copies_pre_us = us(ns[PRE]),
            copies_pre_us_frame = us_frame(ns[PRE]),
            copies_total_us = us(ns[TOTAL]),
            copies_total_us_frame = us_frame(ns[TOTAL]),
            // (The lane: whether it is on, and what it did in this window. `waited_*` is the
            // title's own clock — a turn-in that had to wait, and a hand-over that found the
            // window full; `full_waits` should be 0, since the title turns one frame in
            // before it hands the next over.)
            copies_lane_on = u8::from(super::send::lane_is_on()),
            copies_lane_handed_over = lane.map_or(0, |l| l.handed_over),
            copies_lane_turned_in = lane.map_or(0, |l| l.turned_in),
            copies_lane_carried = lane.map_or(0, |l| l.carried),
            copies_lane_bytes = lane.map_or(0, |l| l.bytes),
            copies_lane_waits = lane.map_or(0, |l| l.waited_times),
            copies_lane_wait_us = lane.map_or(0.0, |l| each(l.waited_us)),
            copies_lane_full_waits = lane.map_or(0, |l| l.full_waits),
            // (What the lane spent copying, a frame carried, and a frame — so that the
            // bytes' own cost can be read beside the wait the title paid for them.)
            copies_lane_carry_us = lane.map_or(0.0, |l| l.carried_us as f64 / l.carried.max(1) as f64),
            copies_lane_carried_us_frame = lane.map_or(0.0, |l| us_frame(l.carried_us)),
            // (Not of this stage: what one title copy into a copy in the
            // card's memory costs it, `shadow::send_copied` walking every
            // copy there is — 0.04 ms a call on 3,442 copies.)
            copies_send_copied = crate::shadow::take_send_copied() as f64 / submissions as f64,
            copies_declared_copies = count(&COUNTS.declared_copies),
            copies_declared_ranges = count(&COUNTS.declared_ranges),
            copies_looked = count(&COUNTS.looked),
            copies_dirty_copies = count(&COUNTS.dirty_copies),
            copies_dirty_ranges = count(&COUNTS.dirty_ranges),
            copies_dirty_bytes = count(&COUNTS.dirty_bytes),
            copies_whole = count(&COUNTS.whole),
            copies_own = count(&COUNTS.own),
            copies_up_regions = count(&COUNTS.up_regions),
            copies_up_passes = count(&COUNTS.up_passes),
            copies_spans = count(&COUNTS.spans),
            copies_compared = count(&COUNTS.compared),
            copies_compare_pieces = count(&COUNTS.pieces),
            copies_compare_passes = count(&COUNTS.compare_passes),
            copies_checks = count(&COUNTS.checks),
            copies_heaps_waits = count(&HEAPS[0]),
            copies_heaps_wait_us = us(HEAPS[1].swap(0, Relaxed)),
            "copies in the card's memory: microseconds a submission and microseconds a frame in its \
             blocks (what changed, the before buffers, taken, the list, compare, upload; upload and the wait \
             inside the list are the lane's, `VICTORY2_LANE`, and the second is the shape the relay's \
             submissions take; then the stage's picked, declared and placed), and what the blocks worked \
             on in a submission (one line per 120 submissions)"
        );
    }
