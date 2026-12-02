//! A page's worth of descriptor entries, planned: which of a title heap's entries one
//! frame copies into our heap, and in how many calls.
//!
//! [`crate::plan`] answers the entry-level question — this table changed here, here and
//! here, so either write those or copy the whole thing. That answer is right and it is not
//! enough to build on, for the three things a real binding has to know:
//!
//! 1. **A copy is a call, not an entry.** `CopyDescriptorsSimple` moves one run of entries
//!    and `CopyDescriptors` moves a list of runs; each is one call the caller pays once,
//!    whatever it carries. So the runs have to be joined before a call is chosen, and where
//!    the joining stops is a number ([`GAP`]), not a feeling.
//! 2. **A heap has a history.** The first frame of a heap, a heap the title has built again,
//!    and a heap that already mirrors the title each need a different answer, and the only
//!    record of what ours holds is the record we kept ([`Written`]) — a D3D12 descriptor heap
//!    is not memory the CPU may read, so "is our entry right" cannot be asked of the device.
//! 3. **The heap the card reads cannot be written while it is read.** With a frame in flight
//!    behind this one, an entry the card may still be reading must go into the heap of this
//!    frame, not into the one it is reading. [`heaps`] and [`base`] are that rule as
//!    arithmetic: one heap a flight, and the identity mapping kept by adding a flight's
//!    worth of slots, so a binding still allocates nothing.
//!
//! ## Where the dirty set comes from, and where it cannot come from
//!
//! Not from comparing descriptor bytes, ever. A D3D12 descriptor heap holds opaque,
//! driver-private bytes, is not mapped into the CPU's address space, and gives the CPU no
//! readable pointer: `GetCPUDescriptorHandleForHeapStart` returns a handle for
//! `CopyDescriptors`, not an address. (The first hour of this layer's life was spent on the
//! four variants of `from_raw_parts(dest as *const u8, n * 32)`, none of which can work.)
//!
//! So "which entries changed" comes from our own writing down of the title's writes: the
//! title fills its heap by writing addresses *we* placed, and the page-level watch that
//! decision A already keeps for the memory path reports the pages those writes landed in.
//! One mechanism for both, which is the whole of decision B's argument.
//!
//! ## The plan, as a table
//!
//! | the frame | [`Reason`] | the copy |
//! |---|---|---|
//! | nothing changed, and our heap already mirrors the title | `NothingChanged` | none |
//! | nothing changed, and nobody has filled our heap yet | `FirstFill` | one run, the whole table |
//! | the title built its heap again | `Rebuilt` | one run, the whole table |
//! | a few entries changed | `Entries` | one run a group of entries ([`GAP`] joins them) |
//! | more than [`crate::WHOLE_ABOVE`] of the table changed | `MostlyChanged` | one run, the whole table |

/// The most unchanged entries a joined run may carry before a second run is cheaper.
///
/// Copying an entry our heap already holds the right bytes of is free to be *wrong* in a
/// way it is not: the source is the title's heap and our heap is its mirror, so copying an
/// unchanged entry again writes the same bytes it already held. That is what lets two runs
/// be joined across the gap between them. The gap is not free either, so it is bounded, and
/// the bound has to be small: a wasted entry is cheap bytes inside the driver's own loop,
/// while a second run is another range for it to decode.
///
/// **Measured** (`crates/victory2-desc/tests/device.rs`, RTX 5070 Ti, three runs): an entry
/// costs 2.5 ns copied into the shader-visible mirror this layer writes (0.4 ns into a heap the
/// card never reads), and one more run in a `CopyDescriptors` costs 25 ns (7 ns into a CPU-only
/// heap). Joining a gap of `g` entries is therefore the cheaper answer up to `g` ≈ 6 on the
/// mirror and ≈ 24–32 on a CPU-only heap. Eight is inside that bracket and two or three entries
/// on the generous side of the mirror's crossing, which is worth about 5 ns a gap decision — the
/// choice of a constant, not a frame. See design.md, "B, measured".
pub const GAP: u32 = 8;

/// The shape of one of the title's heaps, as a plan needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    /// How many entries the heap has.
    pub slots: u32,
    /// Does the card read our copy of it? That is `D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE`
    /// on our heap, and it decides how many copies of our heap a pipelined frame needs.
    pub shader_visible: bool,
    /// Which build of the title's heap this is. A title that frees a heap and makes another
    /// one bumps this, and a mirror is not carried across the bump: the new heap's entries
    /// may all be different, and nothing about the old one was kept.
    pub generation: u64,
}

/// What our copy of a heap holds, as far as our own records go.
///
/// This is the whole of our knowledge about our own heap, and it is deliberately a record
/// rather than a test: descriptor bytes cannot be read back, so there is nothing to compare
/// against. What it is *not* is a way to skip work — see [`plan`]'s note on why subtracting
/// last frame's writes from this frame's dirty set would drop writes that really happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    /// The generation of the title's heap this record is about.
    pub generation: u64,
    /// The entries our copy holds correctly: ascending, free of repeats, below the shape's
    /// slot count.
    pub slots: Vec<u32>,
}

impl Written {
    /// A heap of ours that holds nothing yet: it must be filled before it is bound.
    pub fn nothing(generation: u64) -> Self {
        Self { generation, slots: Vec::new() }
    }

    /// A heap of ours that mirrors the title's exactly — what a whole-table copy leaves.
    pub fn all(shape: Shape) -> Self {
        Self { generation: shape.generation, slots: (0..shape.slots).collect() }
    }

    /// Whether every entry of the shape is covered.
    ///
    /// By length, which is enough because `slots` is ascending, distinct and in range; a
    /// caller holding a partly written heap simply answers `false` and gets a fill.
    pub fn is_full(&self, shape: Shape) -> bool {
        self.slots.len() as u64 >= u64::from(shape.slots)
    }
}

/// Why a plan is the plan it is — the line a report prints beside the counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Nothing changed and our heap already mirrors the title's: no copy at all.
    NothingChanged,
    /// Nothing changed, but our heap has never been filled: fill it once.
    FirstFill,
    /// The title built its heap again: everything is new, so everything is copied.
    Rebuilt,
    /// A few entries changed: copy those, in as few runs as [`GAP`] allows.
    Entries,
    /// Most of the table changed: one run over the whole table beats the runs.
    MostlyChanged,
}

/// One run of entries, taken at the same offset on both sides.
///
/// The source and the destination offsets are the same number because of the identity
/// mapping ([`crate::host_slot`]): the title's entry `i` lives at our entry `i`. That is
/// what lets one list serve the destination and the source arguments of `CopyDescriptors`,
/// which otherwise want two lists of equal length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The first entry of the run.
    pub first: u32,
    /// How many entries the run carries. Never zero.
    pub count: u32,
}

impl Segment {
    /// The run of `count` entries starting at `first`.
    pub const fn new(first: u32, count: u32) -> Self {
        Self { first, count }
    }

    /// One past the last entry of the run.
    pub const fn end(&self) -> u32 {
        self.first.saturating_add(self.count)
    }

    /// Whether `entry` is inside the run.
    pub const fn contains(&self, entry: u32) -> bool {
        entry >= self.first && entry < self.end()
    }
}

/// The copy call a plan expects, which is at most one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Call {
    /// Nothing to copy.
    None,
    /// One `ID3D12Device::CopyDescriptorsSimple`: one run, one source, one destination.
    Simple(Segment),
    /// One `ID3D12Device::CopyDescriptors`: the runs, paired one for one with themselves.
    ///
    /// The arrays are the same values on both sides, so a caller with a preallocated
    /// destination array and a preallocated source array fills both from `segments` — or
    /// passes the one slice twice, if its bindings allow that.
    Ranges(Vec<Segment>),
}

impl Call {
    /// How many calls the plan makes: zero or one. The number is the point.
    pub fn calls(&self) -> u32 {
        match self {
            Self::None => 0,
            Self::Simple(_) | Self::Ranges(_) => 1,
        }
    }

    /// The runs the call carries.
    pub fn segments(&self) -> &[Segment] {
        match self {
            Self::None => &[],
            Self::Simple(segment) => std::slice::from_ref(segment),
            Self::Ranges(segments) => segments,
        }
    }
}

/// What one frame must copy into one of our heaps, and what that leaves it holding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapPlan {
    /// The runs to copy, ascending and disjoint.
    pub segments: Vec<Segment>,
    /// The call to make for them.
    pub call: Call,
    /// True when the plan re-copies the whole table in one run.
    pub whole: bool,
    /// Why the plan came out this way.
    pub reason: Reason,
    /// What our heap holds once the plan has run: the [`Written`] for the next frame, with
    /// the shape's generation beside it.
    pub written: Vec<u32>,
}

impl HeapPlan {
    /// How many entries the copy moves, gap-filled ones included.
    pub fn entries(&self) -> u64 {
        self.segments.iter().map(|segment| u64::from(segment.count)).sum()
    }

    /// How many calls the plan makes.
    pub fn calls(&self) -> u32 {
        self.call.calls()
    }
}

/// The plan for one of our heaps this frame.
///
/// `dirty` is what the title changed in its heap since the last ask — the write watch's
/// answer, at page granularity, so it may name an entry twice or name one beyond the table
/// (a page can straddle the end). It is normalised here: out-of-range entries are dropped
/// and never counted towards the threshold, repeats go, and the order does not matter.
///
/// `last` is what our heap held before this plan. On the generation mismatch of a heap that
/// was built again, everything is copied. On a heap that has never been filled, everything
/// is copied once, even if nothing changed — an unfilled heap bound by a draw reads whatever
/// was there, which is not the title's bytes.
///
/// ## Why `last` is not subtracted from `dirty`
///
/// It looks like a saving and it is a lost write. The watch answers "written since my last
/// ask"; `last` says "we copied this entry last frame". Those are different events: an entry
/// changed in both frames appears in both lists, and skipping it because we copied it last
/// frame keeps its old bytes in our heap. What makes our heap right is the *dirtiness*, not
/// the copying, so the dirty set is written whole every time it is named. Checking any of
/// this against the device is not possible either — see [`Written`].
pub fn plan(shape: Shape, dirty: &[u32], last: &Written) -> HeapPlan {
    if shape.slots == 0 {
        return unchanged(shape, last, Reason::NothingChanged);
    }
    if last.generation != shape.generation {
        return whole(shape, Reason::Rebuilt);
    }
    let mut changed: Vec<u32> =
        dirty.iter().copied().filter(|entry| *entry < shape.slots).collect();
    changed.sort_unstable();
    changed.dedup();
    if changed.is_empty() {
        return if last.is_full(shape) {
            unchanged(shape, last, Reason::NothingChanged)
        } else {
            whole(shape, Reason::FirstFill)
        };
    }
    // The entry-level rule decides whole-table against entry-by-entry, so the threshold is
    // stated once in this crate and not twice.
    match crate::plan(shape.slots, &changed) {
        crate::Plan::Whole => whole(shape, Reason::MostlyChanged),
        crate::Plan::Nothing => unchanged(shape, last, Reason::NothingChanged),
        crate::Plan::Entries(entries) => {
            let segments = join(&entries);
            let copied: u64 = segments.iter().map(|segment| u64::from(segment.count)).sum();
            // Joining fills gaps, so a set that was under the threshold can come out over
            // it. Then the runs have become the table, and one run over the table is what
            // the entry-level rule would have said in the first place.
            if copied as f64 >= f64::from(shape.slots) * crate::WHOLE_ABOVE {
                return whole(shape, Reason::MostlyChanged);
            }
            let call = match segments.as_slice() {
                [segment] => Call::Simple(*segment),
                _ => Call::Ranges(segments.clone()),
            };
            let written = covered(shape, &last.slots, &segments);
            HeapPlan { segments, call, whole: false, reason: Reason::Entries, written }
        }
    }
}

/// How many of our heaps a title heap needs when this many frames may be in flight.
///
/// One when the card never reads ours: nothing outside our own thread can be looking at it,
/// so the single heap is written in place. Otherwise one a flight, because entry `i` of the
/// heap bound by a frame still being executed cannot be rewritten under it — the frame would
/// draw from bytes that are no longer its own.
pub fn heaps(shape: Shape, in_flight: u32) -> u32 {
    if shape.shader_visible { in_flight.max(1) } else { 1 }
}

/// The entry our heap's flight `flight` uses for a title entry.
///
/// Identity, plus a flight's worth of slots — no allocation, no lookup, and a binding can
/// still be handed a base address and index from it, which is what the draw path needs.
pub fn base(shape: Shape, flight: u32) -> u32 {
    flight.saturating_mul(shape.slots)
}

/// A heap that is already right, and the record that says so.
fn unchanged(shape: Shape, last: &Written, reason: Reason) -> HeapPlan {
    let written = last.slots.iter().copied().filter(|entry| *entry < shape.slots).collect();
    HeapPlan { segments: Vec::new(), call: Call::None, whole: false, reason, written }
}

/// The whole table in one run.
fn whole(shape: Shape, reason: Reason) -> HeapPlan {
    let segment = Segment::new(0, shape.slots);
    HeapPlan {
        segments: vec![segment],
        call: Call::Simple(segment),
        whole: true,
        reason,
        written: (0..shape.slots).collect(),
    }
}

/// Join ascending entries into runs, bridging gaps of at most [`GAP`] unchanged entries.
fn join(entries: &[u32]) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::with_capacity(entries.len().min(8));
    for &entry in entries {
        match segments.last_mut() {
            // The gap between the last run and this entry, as a count of unchanged entries.
            Some(run) if entry.saturating_sub(run.end()) <= GAP => {
                run.count = entry.saturating_add(1).saturating_sub(run.first);
            }
            _ => segments.push(Segment::new(entry, 1)),
        }
    }
    segments
}

/// What the heap holds after copying `segments`, beside what it already held.
fn covered(shape: Shape, held: &[u32], segments: &[Segment]) -> Vec<u32> {
    if held.len() as u64 >= u64::from(shape.slots) {
        return (0..shape.slots).collect();
    }
    let mut written = Vec::with_capacity(held.len() + 8);
    written.extend(held.iter().copied().filter(|entry| *entry < shape.slots));
    for segment in segments {
        written.extend(segment.first..segment.end());
    }
    written.sort_unstable();
    written.dedup();
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape_of(slots: u32) -> Shape {
        Shape { slots, shader_visible: true, generation: 7 }
    }

    fn filled(slots: u32) -> Written {
        Written::all(shape_of(slots))
    }

    #[test]
    fn a_heap_that_already_mirrors_its_title_is_not_written() {
        let planned = plan(shape_of(200), &[], &filled(200));
        assert_eq!(planned.reason, Reason::NothingChanged);
        assert_eq!(planned.call, Call::None);
        assert!(planned.segments.is_empty());
        assert_eq!(planned.calls(), 0);
        assert_eq!(planned.entries(), 0);
        // (Nothing written is not the same as nothing held: the record survives the plan,
        // so the next frame's answer is the same one and the heap is not filled again.)
        assert!(planned.written.len() == 200);
        let held = Written { generation: 7, slots: planned.written.clone() };
        assert_eq!(plan(shape_of(200), &[], &held), planned);
    }

    #[test]
    fn a_heap_nobody_has_filled_yet_is_filled_once() {
        let planned = plan(shape_of(64), &[], &Written::nothing(7));
        assert_eq!(planned.reason, Reason::FirstFill);
        assert!(planned.whole);
        assert_eq!(planned.call, Call::Simple(Segment::new(0, 64)));
        assert_eq!(planned.written.len(), 64);
    }

    #[test]
    fn an_empty_heap_has_nothing_to_copy() {
        let planned = plan(shape_of(0), &[3, 4], &Written::nothing(7));
        assert_eq!(planned.reason, Reason::NothingChanged);
        assert_eq!(planned.call, Call::None);
        assert!(planned.written.is_empty());
    }

    #[test]
    fn a_few_changed_entries_are_copied_in_their_own_runs() {
        let planned = plan(shape_of(200), &[3, 4, 5, 90], &filled(200));
        assert_eq!(planned.reason, Reason::Entries);
        assert!(!planned.whole);
        assert_eq!(planned.segments, vec![Segment::new(3, 3), Segment::new(90, 1)]);
        assert_eq!(planned.call, Call::Ranges(vec![Segment::new(3, 3), Segment::new(90, 1)]));
        assert_eq!(planned.calls(), 1);
        assert_eq!(planned.entries(), 4);
    }

    #[test]
    fn one_run_is_one_simple_call() {
        let planned = plan(shape_of(200), &[3, 4, 5], &filled(200));
        assert_eq!(planned.call, Call::Simple(Segment::new(3, 3)));
        assert_eq!(planned.calls(), 1);
        assert_eq!(planned.entries(), 3);
    }

    #[test]
    fn entries_apart_by_a_small_gap_are_one_run() {
        // Three entries and one five entries away: one call, one run of seven.
        let planned = plan(shape_of(200), &[10, 12, 17], &filled(200));
        assert_eq!(planned.segments, vec![Segment::new(10, 8)]);
        assert_eq!(planned.calls(), 1);
        // (The five unchanged entries in between are copied again, to nobody's harm: the
        // copy is title-to-mirror, so an unchanged entry is written with the bytes it holds.)
        assert_eq!(planned.entries(), 8);
    }

    #[test]
    fn entries_apart_by_more_than_a_gap_are_two_runs() {
        let far = 10 + GAP + 2;
        let planned = plan(shape_of(200), &[10, far], &filled(200));
        assert_eq!(planned.segments, vec![Segment::new(10, 1), Segment::new(far, 1)]);
    }

    #[test]
    fn a_table_that_mostly_changed_is_one_run_over_all_of_it() {
        let entries: Vec<u32> = (0..150).collect();
        let planned = plan(shape_of(200), &entries, &filled(200));
        assert_eq!(planned.reason, Reason::MostlyChanged);
        assert!(planned.whole);
        assert_eq!(planned.call, Call::Simple(Segment::new(0, 200)));
        assert_eq!(planned.entries(), 200);
        assert_eq!(planned.written.len(), 200);
    }

    #[test]
    fn joining_can_take_a_sparse_set_over_the_threshold() {
        // Every other entry: half the table by count, all of it once the runs are joined.
        let entries: Vec<u32> = (0..200).step_by(2).collect();
        let planned = plan(shape_of(200), &entries, &filled(200));
        assert_eq!(planned.reason, Reason::MostlyChanged);
        assert!(planned.whole);
    }

    #[test]
    fn an_entry_beyond_the_heap_is_dropped_and_not_counted() {
        let planned = plan(shape_of(4), &[0, 9], &filled(4));
        assert_eq!(planned.call, Call::Simple(Segment::new(0, 1)));
        // (The three out-of-range entries must not make the table look mostly changed.)
        let planned = plan(shape_of(4), &[9, 10, 11], &filled(4));
        assert_eq!(planned.reason, Reason::NothingChanged);
        assert_eq!(planned.call, Call::None);
        // (Nor into a fill of a heap nobody has written.)
        let planned = plan(shape_of(4), &[9, 10, 11], &Written::nothing(7));
        assert_eq!(planned.reason, Reason::FirstFill);
    }

    #[test]
    fn a_heap_built_again_is_copied_whole() {
        let planned = plan(shape_of(200), &[], &filled(200));
        assert_eq!(planned.reason, Reason::NothingChanged);
        // The title built its heap again: same shape, new generation, nothing carried.
        let shape = Shape { generation: 8, ..shape_of(200) };
        let planned = plan(shape, &[], &Written::all(Shape { generation: 7, ..shape_of(200) }));
        assert_eq!(planned.reason, Reason::Rebuilt);
        assert_eq!(planned.call, Call::Simple(Segment::new(0, 200)));
        // A dirty set does not change that: the new heap's entries may all be different.
        let planned = plan(Shape { generation: 8, ..shape_of(200) }, &[5], &filled(200));
        assert_eq!(planned.reason, Reason::Rebuilt);
        assert!(planned.whole);
        assert_eq!(planned.written.len(), 200);
    }

    #[test]
    fn the_order_and_the_repeats_of_the_dirty_set_do_not_matter() {
        let one = plan(shape_of(200), &[40, 3, 3, 5, 41], &filled(200));
        let other = plan(shape_of(200), &[3, 5, 40, 41], &filled(200));
        assert_eq!(one.segments, vec![Segment::new(3, 3), Segment::new(40, 2)]);
        assert_eq!(one.segments, other.segments);
        assert_eq!(one.call, other.call);
    }

    #[test]
    fn what_the_plan_copied_is_held_after_it() {
        let planned = plan(shape_of(8), &[6], &Written { generation: 7, slots: vec![0, 1, 2] });
        assert_eq!(planned.written, vec![0, 1, 2, 6]);
        // The next frame, with nothing changed, still has to fill: three entries of eight.
        let next = plan(shape_of(8), &[], &Written { generation: 7, slots: planned.written });
        assert_eq!(next.reason, Reason::FirstFill);
    }

    #[test]
    fn a_shader_visible_heap_needs_a_heap_a_flight_and_a_cpu_side_one_does_not() {
        let visible = shape_of(1_000);
        assert_eq!(heaps(visible, 1), 1);
        assert_eq!(heaps(visible, 3), 3);
        assert_eq!(heaps(Shape { shader_visible: false, ..visible }, 3), 1);
        // (No frames in flight is still one heap, not none.)
        assert_eq!(heaps(visible, 0), 1);
        assert_eq!(base(visible, 0), 0);
        assert_eq!(base(visible, 2), 2_000);
        assert_eq!(base(visible, 3) + 7, 3_007);
    }

    #[test]
    fn a_frame_of_the_title_s_writing_is_a_call_where_the_first_layer_had_thousands() {
        // The first layer mirrored a table of about 200 entries for each draw: 2,800 draws
        // a frame at 25 ns an entry is the 12–13 ms this module exists to remove.
        let first_layer_entries = 2_800u64 * 200;
        let shape = shape_of(4_096);
        // One frame of the title's own writing: one entry in twenty of a large heap.
        let dirty: Vec<u32> = (0..4_096).filter(|entry| entry % 20 == 0).collect();
        let planned = plan(shape, &dirty, &Written::all(shape));
        assert_eq!(planned.reason, Reason::Entries);
        assert_eq!(planned.calls(), 1, "one CopyDescriptors, whatever the runs");
        assert_eq!(planned.entries(), u64::try_from(dirty.len()).unwrap());
        assert!(planned.entries() * 100 < first_layer_entries);
        // And the floor: even a frame that changed every entry of the heap is one run.
        let busy = plan(shape, &(0..4_096).collect::<Vec<u32>>(), &Written::all(shape));
        assert_eq!(busy.calls(), 1);
        assert_eq!(busy.entries(), 4_096);
        assert!(busy.entries() * 100 < first_layer_entries);
    }

    #[test]
    fn a_run_covers_its_entries_and_none_past_them() {
        let run = Segment::new(10, 3);
        assert_eq!(run.end(), 13);
        assert!(run.contains(10) && run.contains(12));
        assert!(!run.contains(9) && !run.contains(13));
    }
}
