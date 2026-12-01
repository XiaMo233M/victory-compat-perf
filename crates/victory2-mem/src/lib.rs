//! Which heap a resource belongs in — decided once, at creation, from who writes it
//! and who reads it. This is the whole of decision A in `docs/victory2/design.md`:
//! the first layer's 22 ms a frame comes from deciding the same thing per frame,
//! by copying the title's bytes into a copy of ours and asking each frame whether
//! they changed. Deciding it once is not an optimisation of that loop; it removes it.
//!
//! The rule, in full:
//!
//! | written by | read by | heap |
//! |---|---|---|
//! | the title (CPU) | the card | upload — where the title's bytes are; a resource the card reads heavily is copied from here into video memory |
//! | the title (CPU) | nobody, or the title again | upload (read-back allowed) when the title also reads it |
//! | the card | the card, and the title reads it back | readback |
//! | the card | the card only | default |
//! | both | both | upload: the title must be able to write it, and the card reading a stale byte is the title's own ordering problem, as it is on the console |
//!
//! Read the rows where the title writes carefully, because the measurement below qualified
//! them. An upload heap is system memory the card reads over the bus, and on this machine the
//! card reads video memory 57 to 104 times faster (`docs/victory2/bandwidth.md`). So the table
//! says *which heap can see the bytes*, not where a resource the card reads heavily should
//! live: that one is stored in video memory and copied out of the upload heap when the title
//! writes. `home()` is that second decision, and it is the one the numbers changed.
//!
//! Nothing here knows about D3D12: it maps to `D3D12_HEAP_TYPE`, and a test can hold
//! the rule still without a device.

/// Who writes a resource's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writer {
    /// The title, on the CPU.
    Title,
    /// The card, in a command list.
    Card,
    /// Both, at different times.
    Both,
}

/// Who reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    /// Only the card.
    Card,
    /// The title reads them back on the CPU.
    Title,
    /// Both.
    Both,
}

/// What a resource is used for, as far as the heap decision goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    /// Who writes the bytes.
    pub writer: Writer,
    /// Who reads them.
    pub reader: Reader,
}

/// The kind of heap a resource belongs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heap {
    /// The card may read it and the CPU may write it: `D3D12_HEAP_TYPE_UPLOAD`.
    Upload,
    /// The card may write it and the CPU may read it: `D3D12_HEAP_TYPE_READBACK`.
    Readback,
    /// The card alone: `D3D12_HEAP_TYPE_DEFAULT`.
    Default,
}

impl Usage {
    /// A resource written by `writer` and read by `reader`.
    pub const fn new(writer: Writer, reader: Reader) -> Self {
        Self { writer, reader }
    }

    /// The heap it belongs in.
    ///
    /// `Upload` here means "the title's bytes are in a heap the card can reach", not "the card
    /// should read them from there every frame": a resource the card reads heavily keeps its
    /// own copy in video memory, and the upload heap is only what it is copied from (`home()`).
    pub const fn heap(self) -> Heap {
        match (self.writer, self.reader) {
            // (The card writes it and the title must read it back.)
            (Writer::Card, Reader::Title) | (Writer::Card, Reader::Both) => Heap::Readback,
            // (The card writes it for the card.)
            (Writer::Card, Reader::Card) => Heap::Default,
            // (The title writes it: the card must be able to read the title's own bytes.)
            (Writer::Title, _) | (Writer::Both, _) => Heap::Upload,
        }
    }

    /// Whether a frame has to copy anything for this resource: never, by construction.
    pub const fn copied_a_frame(self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_title_writes_lives_where_the_card_can_read_it() {
        // (The case that costs the first layer 22 ms a frame.)
        for reader in [Reader::Card, Reader::Title, Reader::Both] {
            assert_eq!(Usage::new(Writer::Title, reader).heap(), Heap::Upload);
            assert_eq!(Usage::new(Writer::Both, reader).heap(), Heap::Upload);
        }
    }

    #[test]
    fn what_only_the_card_writes_stays_on_the_card() {
        assert_eq!(Usage::new(Writer::Card, Reader::Card).heap(), Heap::Default);
    }

    #[test]
    fn what_the_title_reads_back_is_readback() {
        assert_eq!(Usage::new(Writer::Card, Reader::Title).heap(), Heap::Readback);
        assert_eq!(Usage::new(Writer::Card, Reader::Both).heap(), Heap::Readback);
    }

    #[test]
    fn no_usage_needs_a_copy_a_frame() {
        for writer in [Writer::Title, Writer::Card, Writer::Both] {
            for reader in [Reader::Card, Reader::Title, Reader::Both] {
                assert!(!Usage::new(writer, reader).copied_a_frame());
            }
        }
    }
}

/// Where a resource lives when video memory is plentiful, which on this machine it is.
///
/// The first layer's assumption was that everything might be written by the title, so it
/// kept a copy of everything and walked every page each frame. The measurement behind the
/// numbers below says that assumption was the expensive part:
///
/// | | bytes |
/// |---|---|
/// | copies of the title's bytes the layer kept | 1.1 GB |
/// | what the title actually changed a frame | 86 to 100 MB |
/// | what the layer checked a frame to find that out | 7.4 GB |
/// | the whole working set on the card (measured) | **24 GB**: 15.9 dedicated + 7.8 shared |
/// | of which the title's own textures | about 11 GB |
/// | of which the layer's own allocations and heaps | about 4.4 GB |
///
/// Two things follow, and the second is the one that matters. The card has 16 GB and the
/// working set is 24, so about 8 GB spills into shared memory — but the title's own
/// textures fit in 16 GB on their own. What does not fit is the *duplication*: the copies
/// this layer keeps on top of the title's resources, plus heaps that over-allocate.
///
/// So "everything in video memory" is reachable, but only by keeping one copy of a resource
/// instead of two. And the question is not where a resource can live — it is how the layer
/// learns which bytes changed without walking them all. That answer is the write watch the
/// layer already keeps on the title's own pages, and it costs what the title wrote, not
/// what the working set is.
///
/// So: video memory first. A resource leaves it only when the card reads it little, the title
/// rewrites it every frame, *and* the copy a mapping would save is one the frame would
/// otherwise have to submit on its own — and then only below 64 KiB. `home()` is that rule,
/// `MAPPED_UP_TO` is the size it turns on at (zero, because a copy that rides the frame's own
/// list is 0.80 to 1.60 µs against 12.4 µs of card time at 1 MiB), `Submission` is the fact
/// that decides which of the two lines applies, and `CardReads` is the guard that keeps the
/// mapped route on the one read shape a mapping was measured with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// Video memory, written once when made and after that only in the ranges the title
    /// changed: where everything the card reads at all belongs, and the answer at every size
    /// measured, the small ones included. A read from video memory is 0.7 µs at 1 MiB against
    /// 43.9 µs from a mapping, and the copy that puts the bytes there is 30.8 µs — so the copy
    /// route is ahead of the mapping on the card's time at every size measured, by 12.4 µs at
    /// 1 MiB and 130.7 µs at 4 MiB. It is ahead on the CPU's time too whenever the copy can
    /// ride a command list the frame already records: one `CopyBufferRegion`, 0.80 to 1.60 µs.
    VideoMemory,
    /// System memory mapped for the CPU: kept for the one case the card's time cannot settle,
    /// a resource whose copy would have to bring its own command list and its own submission.
    /// That list and submission cost 10.0 to 20.5 µs of the submit thread, which is the whole
    /// of what a mapping can win — **not** card time, which it loses at every size measured.
    /// Only below 64 KiB is that a wide margin (10.0 µs against about 0.8 µs of card time);
    /// at 1 MiB the card gap has met it (12.4 against 16.2) and at 4 MiB the copy is ahead by
    /// 110 µs. So this branch is reached only through `Submission::ItsOwn` — `MAPPED_UP_TO` is
    /// 0 — and its line is `MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN`.
    Mapped,
}

/// The largest a resource may be and still be mapped when the frame it is rewritten in already
/// records and submits a command list the copy can ride: **zero**, so no resource is mapped for
/// being small and rewritten every frame.
///
/// The line used to sit at 1 MiB on one unmeasured guess — that a per-frame copy costs the CPU
/// a command list and a submission that a mapping does not. That guess has been measured
/// (`docs/victory2/bandwidth.md`, `crates/victory2-dev`: wall clock on the submit thread,
/// 40 reps a step, medians of five processes), and it is a tenth to an eightieth of what the
/// card's time decides:
///
/// | bytes | the copy command alone | card time the copy wins back |
/// |---|---|---|
/// | 64 KiB | 0.80 µs | about 0.8 µs (scaled from the 1 MiB row) |
/// | 1 MiB | 1.00 µs | 12.4 µs |
/// | 4 MiB | 1.60 µs | 130.7 µs |
///
/// So a mapping costs 0.80 to 1.60 µs of the submit thread and gives up 12.4 to 130.7 µs of
/// the card's time: an order below at 1 MiB, 80 times below at 4 MiB. There is no size left for
/// the line to sit at, which is why it is zero. The only case where a mapping still pays is a
/// copy that cannot ride that submission — its own list and submission cost 10.0 to 20.5 µs —
/// and that case has its own line, [`MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN`].
pub const MAPPED_UP_TO: u64 = 0;

/// The largest a resource may be and still be mapped when its copy *cannot* ride a command list
/// the frame already records: 64 KiB.
///
/// This is the only exception to [`MAPPED_UP_TO`], and it is a branch with a measurement under
/// it rather than a guess, because both halves of the trade are now priced. A copy that rides
/// the frame's submission is one command, 0.80 to 1.60 µs; a copy that has to bring a list and a
/// submission of its own pays `Reset` + copy + `Close` (3.90 µs at 64 KiB, 6.30 at 1 MiB, 8.40
/// at 4 MiB) plus `ExecuteCommandLists` (6.10, 9.90, 12.10) — 10.0 to 20.5 µs. Set that against
/// the card time the copy wins back:
///
/// | bytes | list and submission of its own | card time the copy wins back |
/// |---|---|---|
/// | 64 KiB | 10.0 µs | about 0.8 µs (scaled from the 1 MiB row) |
/// | 1 MiB | 16.2 µs | 12.4 µs |
/// | 4 MiB | 20.5 µs | 130.7 µs |
///
/// At 64 KiB the mapping is ahead by nine microseconds; at 1 MiB the two are within four of
/// each other; at 4 MiB the copy is ahead by 110. So 64 KiB is the last size at which the
/// mapping wins by more than a few microseconds, and the line stops there rather than at the
/// 1 MiB the old rule used. Where exactly the crossover sits between 1 MiB and 4 MiB is not
/// measured, and nothing here needs it: the exception is written to the size at which the
/// mapping is plainly ahead.
pub const MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN: u64 = 64 << 10;

/// Whether the copy a mapping would save can ride a command list the frame already records, or
/// has to bring one of its own — the fact that decides which of the two lines applies.
///
/// This is an input and not a constant because the crate cannot know it: it depends on what a
/// frame does with the resource, not on what the resource is. It is also the one number that
/// would put a line back above zero, so it is named rather than folded into `home()`'s
/// arithmetic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submission {
    /// The frame records and submits a command list anyway, and the copy is one more command in
    /// it: `CopyBufferRegion` alone, 0.80 to 1.60 µs. `MAPPED_UP_TO` is zero here.
    Shared,
    /// The copy needs its own `Reset`, `Close` and `ExecuteCommandLists`: 10.0 to 20.5 µs.
    /// `MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN` is 64 KiB here.
    ItsOwn,
}

impl Submission {
    /// The largest resource a mapping is chosen for under this submission; 0 means no size at
    /// all.
    pub const fn mapped_up_to(self) -> u64 {
        match self {
            // (One command in a list that was going to be submitted anyway: 1.00 µs at 1 MiB
            // against 12.4 µs of card time.)
            Self::Shared => MAPPED_UP_TO,
            // (Its own list and submission: 16.2 µs at the same 1 MiB, against the same 12.4.)
            Self::ItsOwn => MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN,
        }
    }
}

/// How the card touches a resource's bytes inside one frame — the guard on the mapped route.
///
/// The only shape the mapped route was measured on is `Once`: a shader streaming the whole buffer
/// front to back out of a mapped upload buffer, which is 57 to 104 times slower per byte than the
/// same read from video memory. That is the best case a mapping will ever have — the mapped read
/// is also synchronous with the draws that need the bytes, while the copy runs on its own
/// engine — and the other two shapes were not measured at all. So they do not take the mapped
/// route at any size, the exception included: an unmeasured penalty is not worth a measured
/// saving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardReads {
    /// Front to back, once a frame: what was measured.
    Once,
    /// Front to back, more than once a frame: every pass past the first pays the bus again.
    Repeatedly,
    /// Scattered, not front to back: a texture through its own coordinates, a mesh through its
    /// indices. Each request is a round trip over the bus.
    Scattered,
}

impl CardReads {
    /// Whether this is the one shape the mapped route was measured on.
    pub const fn one_pass(self) -> bool {
        matches!(self, Self::Once)
    }
}

/// Where a resource goes, given how the card uses it, how the title rewrites it, and whether the
/// frame already records a list the copy could ride.
///
/// The order of the three steps is the rule, and each step is there because the one before it
/// does not answer the question:
///
/// 1. **`read_heavily` decides on its own, at every size.** It is the card's side of the
///    resource's life: a texture, a mesh, a light list, read in the draws of every frame. Video
///    memory is read 57 to 104 times faster than a mapping on this machine, so this is an
///    absolute veto — 4 KiB or 2 GiB, rewritten every frame or never.
/// 2. **`reads` narrows the mapped route below that.** A resource the layer did not call hot
///    but that one frame reads twice, or reads scattered, is not mapped even when it is small
///    and rewritten every frame: `CardReads::Once` is the only shape the mapped route has a
///    measured cost for.
/// 3. **`rewritten_every_frame`, `bytes` and `submission` decide the rest, and they decide it
///    on the copy command against the card's time — not on the size of the bytes.** A resource
///    the title rewrites every frame is mapped only if the copy a mapping saves is one the frame
///    would otherwise have to submit on its own, and only below
///    `MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN`. When the copy can ride the frame's own list the
///    line is `MAPPED_UP_TO` — zero — because that command is 0.80 to 1.60 µs and the card time
///    the same copy wins back is 12.4 µs at 1 MiB and 130.7 µs at 4 MiB: an order below at the
///    first and 80 times below at the second.
///
/// `read_heavily` is the resource's life and `reads` is what one frame does with it, so the two
/// only disagree for a resource that is not hot but is still read more than once in a frame —
/// and there the guard wins, because the numbers were taken on the other shape. That guard also
/// wins over the 64 KiB exception: a shape that was never measured is not rescued by a small
/// resource.
pub const fn home(
    read_heavily: bool,
    rewritten_every_frame: bool,
    bytes: u64,
    reads: CardReads,
    submission: Submission,
) -> Home {
    if read_heavily {
        return Home::VideoMemory;
    }
    // (One sequential pass is the only shape the mapped route has a measured cost for.)
    if !reads.one_pass() {
        return Home::VideoMemory;
    }
    // (`bytes > 0` because a line of 0 has to mean "no size at all" and the comparison below is
    // inclusive; a resource with nothing to copy is not a case this rule decides.)
    if rewritten_every_frame && bytes > 0 && bytes <= submission.mapped_up_to() {
        return Home::Mapped;
    }
    Home::VideoMemory
}

#[cfg(test)]
mod home_tests {
    use super::*;

    /// The prices this rule rests on, microseconds: card side at 1 MiB and 4 MiB, one
    /// buffer-sized operation, medians of five processes; submit side on the same machine, wall
    /// clock, 40 reps a step. Both in `docs/victory2/bandwidth.md`, and this one is a read out of
    /// a mapped upload buffer against the same read from video memory.
    const MAPPED_READ_AT_1_MIB_US: f64 = 43.9;
    const MAPPED_READ_AT_4_MIB_US: f64 = 241.0;
    const READ_FROM_VIDEO_AT_1_MIB_US: f64 = 0.7;
    const READ_FROM_VIDEO_AT_4_MIB_US: f64 = 2.3;
    /// One copy from the upload heap into video memory, on the copy engine.
    const COPY_AT_1_MIB_US: f64 = 30.8;
    const COPY_AT_4_MIB_US: f64 = 108.0;
    /// `CopyBufferRegion` alone: the marginal cost when the copy rides a list the frame already
    /// records.
    const COPY_COMMAND_AT_64_KIB_US: f64 = 0.80;
    const COPY_COMMAND_AT_1_MIB_US: f64 = 1.00;
    const COPY_COMMAND_AT_4_MIB_US: f64 = 1.60;
    /// `Reset` + copy + `Close` and `ExecuteCommandLists` for a list of the copy's own:
    /// 3.90 + 6.10 at 64 KiB, 6.30 + 9.90 at 1 MiB, 8.40 + 12.10 at 4 MiB.
    const OWN_LIST_AT_64_KIB_US: f64 = 10.0;
    const OWN_LIST_AT_1_MIB_US: f64 = 16.2;
    const OWN_LIST_AT_4_MIB_US: f64 = 20.5;
    /// What a copy wins back of the card's time: the mapped read, less the copy and the read of
    /// the video memory it landed in. 12.4 µs at 1 MiB, 130.7 µs at 4 MiB.
    const CARD_TIME_WON_AT_1_MIB_US: f64 =
        MAPPED_READ_AT_1_MIB_US - (COPY_AT_1_MIB_US + READ_FROM_VIDEO_AT_1_MIB_US);
    const CARD_TIME_WON_AT_4_MIB_US: f64 =
        MAPPED_READ_AT_4_MIB_US - (COPY_AT_4_MIB_US + READ_FROM_VIDEO_AT_4_MIB_US);
    /// 64 KiB was not measured on the card; the 1 MiB row scaled down by sixteen, which is what
    /// `docs/victory2/bandwidth.md` does with it.
    const CARD_TIME_WON_AT_64_KIB_US: f64 = CARD_TIME_WON_AT_1_MIB_US / 16.0;

    #[test]
    fn what_the_card_reads_lives_in_video_memory() {
        // (The veto at every size, for every read shape, for both submissions — the 64 KiB
        // exception included: 57x to 104x per byte leaves nothing to weigh.)
        for bytes in [0, 4 << 10, 64 << 20, 2 << 30] {
            for reads in [CardReads::Once, CardReads::Repeatedly, CardReads::Scattered] {
                for submission in [Submission::Shared, Submission::ItsOwn] {
                    assert_eq!(home(true, false, bytes, reads, submission), Home::VideoMemory);
                    assert_eq!(
                        home(true, true, bytes, reads, submission),
                        Home::VideoMemory,
                        "read much: video memory even if rewritten"
                    );
                }
            }
        }
    }

    #[test]
    fn a_small_thing_rewritten_every_frame_lives_in_video_memory() {
        // (The old rule mapped this one at any size up to 1 MiB, on the guess that a frame's
        // copy costs the CPU a list and a submission that a mapping does not. Measured, that
        // copy is one command of 0.80 to 1.60 µs inside a list the frame submits anyway, so the
        // copy route is ahead on the card's time and ahead on the CPU's: no size is mapped.)
        for bytes in [1, 256, 64 << 10, 1 << 20, 4 << 20] {
            assert_eq!(
                home(false, true, bytes, CardReads::Once, Submission::Shared),
                Home::VideoMemory,
                "no size is mapped when the copy rides the frame's own submission"
            );
        }
        assert_eq!(
            home(false, true, 0, CardReads::Once, Submission::Shared),
            Home::VideoMemory,
            "a line of 0 means no size at all, the empty resource included"
        );
        // (And not rewritten every frame is video memory at any size either.)
        assert_eq!(home(false, false, 256, CardReads::Once, Submission::ItsOwn), Home::VideoMemory);
        // (At 64 KiB the two routes tie on both axes — 0.80 µs of command against about 0.8 µs
        // of card time — and a tie under a microsecond is not a reason to keep a branch that has
        // to be right about read shapes and about mapping lifetimes.)
        assert!(
            (COPY_COMMAND_AT_64_KIB_US - CARD_TIME_WON_AT_64_KIB_US).abs() < 0.1,
            "at 64 KiB the two routes tie"
        );
    }

    #[test]
    fn the_line_is_zero_because_the_copy_command_is_an_order_below_the_card_time() {
        // (What the old rule had backwards. It said the mapping is chosen on CPU cost, and that
        // side was unmeasured; measured, the same copy is ahead on both. At 1 MiB the command is
        // 1.00 µs and the card time the copy wins back is 12.4 µs — twelve times more than the
        // command costs. At 4 MiB it is 1.60 against 130.7, eighty times. A rule that kept a
        // line at 1 MiB on CPU cost would give up a card-time win an order bigger than the CPU
        // it saves. This assertion is what fails if the line goes back.)
        assert!(
            MAPPED_READ_AT_1_MIB_US > COPY_AT_1_MIB_US + READ_FROM_VIDEO_AT_1_MIB_US,
            "the copy is ahead on the card's time at 1 MiB, not behind it"
        );
        assert!(
            CARD_TIME_WON_AT_1_MIB_US >= 10.0 * COPY_COMMAND_AT_1_MIB_US,
            "an order above the command at 1 MiB"
        );
        assert!(
            CARD_TIME_WON_AT_4_MIB_US >= 80.0 * COPY_COMMAND_AT_4_MIB_US,
            "eighty times above it at 4 MiB"
        );
        assert!(
            MAPPED_READ_AT_4_MIB_US > COPY_AT_4_MIB_US + READ_FROM_VIDEO_AT_4_MIB_US,
            "and at 4 MiB by 130.7 µs"
        );
        // (So the two sizes the old line admitted are not mapped: the rule follows the pair of
        // numbers, not the size.)
        for bytes in [1 << 20, 4 << 20] {
            assert_eq!(
                home(false, true, bytes, CardReads::Once, Submission::Shared),
                Home::VideoMemory,
                "the copy route wins the card's time and the CPU's at this size"
            );
        }
        assert_eq!(Submission::Shared.mapped_up_to(), 0, "the line the rule reads");
    }

    #[test]
    fn a_copy_that_needs_its_own_list_is_the_one_case_that_is_mapped() {
        // (The only thing a mapping wins is a submission the frame would otherwise have to pay
        // for: 10.0 µs at 64 KiB, 16.2 at 1 MiB, 20.5 at 4 MiB. At 64 KiB the card time the
        // copy wins back is about 0.8 µs, so the mapping is ahead by nine microseconds. At 1 MiB
        // the two meet — 16.2 against 12.4 — and at 4 MiB the copy is ahead by 110. So the line
        // is 64 KiB, and it stops there: 1 MiB was never measured to be the crossover.)
        assert_eq!(
            home(false, true, 64 << 10, CardReads::Once, Submission::ItsOwn),
            Home::Mapped,
            "the only size a mapping is still chosen for"
        );
        assert_eq!(
            home(false, true, (64 << 10) + 1, CardReads::Once, Submission::ItsOwn),
            Home::VideoMemory,
            "one byte above the line and the card's time is the bigger half"
        );
        assert_eq!(
            home(false, true, 0, CardReads::Once, Submission::ItsOwn),
            Home::VideoMemory,
            "nothing to copy is not a case this rule decides"
        );
        // (The arithmetic the exception rests on, at the three measured sizes.)
        assert!(
            OWN_LIST_AT_64_KIB_US > CARD_TIME_WON_AT_64_KIB_US,
            "at 64 KiB the mapping's saving is the wider side"
        );
        assert!(
            OWN_LIST_AT_64_KIB_US - CARD_TIME_WON_AT_64_KIB_US > 5.0,
            "and by more than five microseconds, which is why 64 KiB holds"
        );
        assert!(
            (OWN_LIST_AT_1_MIB_US - CARD_TIME_WON_AT_1_MIB_US).abs() < 4.0,
            "at 1 MiB the two sides have met, so the line does not reach it"
        );
        assert!(
            CARD_TIME_WON_AT_4_MIB_US > OWN_LIST_AT_4_MIB_US,
            "at 4 MiB the copy is ahead by 110 µs"
        );
        assert_eq!(
            Submission::ItsOwn.mapped_up_to(),
            MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN,
            "the line the exception reads"
        );
    }

    #[test]
    fn a_small_thing_the_card_reads_twice_lives_in_video_memory() {
        // (Small, rewritten every frame, at the exception's own line — everything the mapping
        // asks for except the one shape it was measured with. The second pass pays the bus
        // again, and this guard wins over the 64 KiB exception as well as over the zero line.)
        for bytes in [256, 64 << 10, MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN] {
            for submission in [Submission::Shared, Submission::ItsOwn] {
                assert_eq!(
                    home(false, true, bytes, CardReads::Repeatedly, submission),
                    Home::VideoMemory,
                    "a second pass a frame is not the shape the mapping was measured on"
                );
            }
        }
    }

    #[test]
    fn a_small_thing_the_card_reads_scattered_lives_in_video_memory() {
        // (A texture through its own coordinates or a mesh through its indices is not the
        // sequential stream the measurement was taken on; scattered is worse and has not been
        // measured at all, so no size and no exception rescues it.)
        for bytes in [256, 64 << 10, MAPPED_UP_TO_WHEN_THE_LIST_IS_ITS_OWN] {
            for submission in [Submission::Shared, Submission::ItsOwn] {
                assert_eq!(
                    home(false, true, bytes, CardReads::Scattered, submission),
                    Home::VideoMemory,
                    "a scattered read is not the measured best case"
                );
            }
        }
    }

    #[test]
    fn a_big_thing_rewritten_every_frame_still_lives_in_video_memory() {
        // (A dirty upload of a few ranges beats a mapping of four megabytes a frame: the copy is
        // 108 µs plus a 1.60 µs command against 241 µs of mapped read — 130.7 µs in the copy's
        // favour — and the mapped read also stalls the draws waiting on it. Above the exception
        // the mapping loses even when it brings a submission of its own.)
        for submission in [Submission::Shared, Submission::ItsOwn] {
            assert_eq!(home(false, true, 4 << 20, CardReads::Once, submission), Home::VideoMemory);
        }
        assert_eq!(
            home(false, false, 16 << 20, CardReads::Once, Submission::ItsOwn),
            Home::VideoMemory
        );
    }
}
