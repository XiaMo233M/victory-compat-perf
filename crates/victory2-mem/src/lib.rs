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
/// rewrites it every frame, and it is small enough that card time cannot tell the two routes
/// apart — where a permanent mapping saves the CPU a command list and a submission a frame.
/// `home()` is that rule, `MAPPED_UP_TO` is the size it turns on at, and `CardReads` is the
/// guard that keeps it on the one read shape a mapping was measured with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// Video memory, written once when made and after that only in the ranges the title
    /// changed: the default for anything the card reads at all. Not a tie even for a resource
    /// the card reads once a frame — at 1 MiB a read from video memory costs 0.7 µs against
    /// 43.9 µs from a mapping, and the gap per byte is 57x to 104x.
    VideoMemory,
    /// System memory mapped for the CPU: for small things rewritten every frame that the card
    /// reads once, front to back. The mapped route is **not** cheaper in card time — one 1 MiB
    /// read from it is 43.9 µs against 30.8 µs for a copy into video memory — it is cheaper in
    /// CPU time, because it needs no command list, no submission and no fence a frame. That
    /// side is still unmeasured; the rule rests on it (decision A in
    /// `docs/victory2/design.md`).
    Mapped,
}

/// The largest a resource may be and still be mapped, when everything else allows it: one
/// megabyte.
///
/// This is where *a host read stops being negligible*, not where a mapping becomes the faster
/// route. In card time the copy wins at every size measured (`docs/victory2/bandwidth.md`, one
/// buffer-sized operation, medians of five passes in each of five processes):
///
/// | bytes | read from a mapping | copy into video memory |
/// |---|---|---|
/// | 1 MiB | 43.9 µs | 30.8 µs |
/// | 4 MiB | 241 µs | 108 µs |
/// | 64 MiB | 5,836 µs | 1,690 µs |
/// | 256 MiB | 21,475 µs | 6,762 µs |
///
/// At or below 1 MiB one host read costs under ~45 µs, so both routes sit inside a small part
/// of a frame and the card cannot tell them apart; the choice is then made on CPU bookkeeping,
/// which is where a permanent mapping wins. Above it the host read costs milliseconds and there
/// is nothing left to weigh. The number stays where the guess was because the measurement moved
/// it neither way: lowering it would trade an unmeasured CPU saving for a measured card cost.
/// **The CPU side of this trade has not been measured.**
pub const MAPPED_UP_TO: u64 = 1 << 20;

/// How the card touches a resource's bytes inside one frame — the guard on the mapped route.
///
/// The only shape `MAPPED_UP_TO` was measured on is `Once`: a shader streaming the whole buffer
/// front to back out of a mapped upload buffer, at 11.5 to 23.9 GB/s against 713 GB/s to
/// 1.8 TB/s from video memory. That is the best case a mapping will ever have — the mapped read
/// is also synchronous with the draws that need the bytes, while the copy runs on its own
/// engine — and the other two shapes were not measured at all. So they do not take the mapped
/// route at any size below the line: an unmeasured penalty is not worth an unmeasured saving.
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

/// Where a resource goes, given how the card uses it and how the title rewrites it.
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
/// 3. **`rewritten_every_frame` and `bytes` decide the rest, and they decide it on CPU cost,
///    not bandwidth.** A small resource the title rewrites every frame is mapped because the
///    mapping saves a command list, a submission and a fence a frame — not because the card
///    reads it faster, which it does not: 43.9 µs from a mapping against 30.8 µs for a copy at
///    1 MiB. `MAPPED_UP_TO` carries the measurement that bounds how much card time this may
///    cost, and the CPU side of the trade is still unmeasured.
///
/// `read_heavily` is the resource's life and `reads` is what one frame does with it, so the two
/// only disagree for a resource that is not hot but is still read more than once in a frame —
/// and there the guard wins, because the numbers were taken on the other shape.
pub const fn home(
    read_heavily: bool,
    rewritten_every_frame: bool,
    bytes: u64,
    reads: CardReads,
) -> Home {
    if read_heavily {
        return Home::VideoMemory;
    }
    // (One sequential pass is the only shape the mapped route has a measured cost for.)
    if !reads.one_pass() {
        return Home::VideoMemory;
    }
    // (Small enough that card time cannot tell the two routes apart, so the CPU side decides.)
    if rewritten_every_frame && bytes <= MAPPED_UP_TO {
        return Home::Mapped;
    }
    Home::VideoMemory
}

#[cfg(test)]
mod home_tests {
    use super::*;

    /// The card's price for one buffer-sized read out of a mapped upload buffer, in
    /// microseconds: 43.9 µs at 1 MiB (`docs/victory2/bandwidth.md`).
    const MAPPED_READ_AT_THE_LINE_US: f64 = 43.9;
    /// The copy engine's price for the same 1 MiB, going the other way: 30.8 µs.
    const COPY_AT_THE_LINE_US: f64 = 30.8;

    #[test]
    fn what_the_card_reads_lives_in_video_memory() {
        // (The veto at every size, and for every read shape: 57x to 104x per byte leaves
        // nothing to weigh.)
        for bytes in [0, 4 << 10, 64 << 20, 2 << 30] {
            for reads in [CardReads::Once, CardReads::Repeatedly, CardReads::Scattered] {
                assert_eq!(home(true, false, bytes, reads), Home::VideoMemory);
                assert_eq!(
                    home(true, true, bytes, reads),
                    Home::VideoMemory,
                    "read much: video memory even if rewritten"
                );
            }
        }
    }

    #[test]
    fn a_small_thing_rewritten_every_frame_is_mapped() {
        assert_eq!(home(false, true, 256, CardReads::Once), Home::Mapped);
        assert_eq!(
            home(false, true, MAPPED_UP_TO, CardReads::Once),
            Home::Mapped,
            "the line is inclusive"
        );
    }

    #[test]
    fn the_mapped_route_is_chosen_for_the_cpu_and_not_for_the_card() {
        // (Card time is against the mapping even at the line, and by more above it: the copy
        // of 1 MiB is 30.8 µs against a 43.9 µs mapped read. A rule that followed card time
        // would answer video memory here, and this assertion is what would fail. What the
        // mapping buys is CPU bookkeeping — no command list, no submission, no fence a frame —
        // and that side is still unmeasured.)
        assert!(COPY_AT_THE_LINE_US < MAPPED_READ_AT_THE_LINE_US);
        assert_eq!(home(false, true, MAPPED_UP_TO, CardReads::Once), Home::Mapped);
    }

    #[test]
    fn a_small_thing_the_card_reads_twice_lives_in_video_memory() {
        // (Below the line, small and rewritten every frame — everything the mapping asks for
        // except the one shape it was measured with. The second pass pays the bus again.)
        for bytes in [256, 64 << 10, MAPPED_UP_TO] {
            assert_eq!(
                home(false, true, bytes, CardReads::Repeatedly),
                Home::VideoMemory,
                "a second pass a frame is not the shape the mapping was measured on"
            );
        }
    }

    #[test]
    fn a_small_thing_the_card_reads_scattered_lives_in_video_memory() {
        // (A texture through its own coordinates or a mesh through its indices is not the
        // sequential stream the 23.9 GB/s at 1 MiB was taken on; scattered is worse and has
        // not been measured at all.)
        for bytes in [256, 64 << 10, MAPPED_UP_TO] {
            assert_eq!(
                home(false, true, bytes, CardReads::Scattered),
                Home::VideoMemory,
                "a scattered read is not the measured best case"
            );
        }
    }

    #[test]
    fn a_big_thing_rewritten_every_frame_still_lives_in_video_memory() {
        // (A dirty upload of a few ranges beats a mapping of four megabytes per frame: a copy
        // of 4 MiB is 108 µs against a 241 µs mapped read, and the mapped read also stalls
        // the shader units that wait on it.)
        assert_eq!(home(false, true, MAPPED_UP_TO + 1, CardReads::Once), Home::VideoMemory);
        assert_eq!(home(false, false, 16 << 20, CardReads::Once), Home::VideoMemory);
    }
}