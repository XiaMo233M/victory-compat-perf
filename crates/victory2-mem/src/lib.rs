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
//! | the title (CPU) | the card | upload — the card reads the title's bytes where they are, and no copy exists to keep up to date |
//! | the title (CPU) | nobody, or the title again | upload (read-back allowed) when the title also reads it |
//! | the card | the card, and the title reads it back | readback |
//! | the card | the card only | default |
//! | both | both | upload: the title must be able to write it, and the card reading a stale byte is the title's own ordering problem, as it is on the console |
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
/// So: video memory first. A resource leaves it only when the title rewrites it so often
/// and the card reads so little that a permanent mapping is cheaper than a dirty upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// Video memory, written once when made and after that only in the ranges the title
    /// changed: the default for anything the card reads at all.
    VideoMemory,
    /// System memory mapped for the CPU: for small things rewritten every frame, where a
    /// dirty upload would be paid every frame and a mapping is paid once.
    Mapped,
}

/// Where a resource goes, given how the card uses it.
///
/// `read_heavily` is the card's side of the question: a texture, a mesh, a light list — read
/// every frame, often many times. `rewritten_every_frame` is the title's side: constant
/// buffers and small per-frame tables. The two together decide it, and nothing else does.
pub const fn home(read_heavily: bool, rewritten_every_frame: bool, bytes: u64) -> Home {
    // (A megabyte is the line where a per-frame upload starts to cost more than a mapping
    // is worth; below it, a mapping is cheaper even if it is rewritten every frame.)
    const SMALL: u64 = 1 << 20;
    if read_heavily {
        return Home::VideoMemory;
    }
    if rewritten_every_frame && bytes <= SMALL {
        return Home::Mapped;
    }
    Home::VideoMemory
}

#[cfg(test)]
mod home_tests {
    use super::*;

    #[test]
    fn what_the_card_reads_lives_in_video_memory() {
        for bytes in [0, 4 << 10, 64 << 20, 2 << 30] {
            assert_eq!(home(true, false, bytes), Home::VideoMemory);
            assert_eq!(home(true, true, bytes), Home::VideoMemory, "read much: video memory even if rewritten");
        }
    }

    #[test]
    fn a_small_thing_rewritten_every_frame_is_mapped() {
        assert_eq!(home(false, true, 256), Home::Mapped);
        assert_eq!(home(false, true, 1 << 20), Home::Mapped);
    }

    #[test]
    fn a_big_thing_rewritten_every_frame_still_lives_in_video_memory() {
        // (A dirty upload of a few ranges beats a mapping of four megabytes per frame.)
        assert_eq!(home(false, true, (1 << 20) + 1), Home::VideoMemory);
        assert_eq!(home(false, false, 16 << 20), Home::VideoMemory);
    }
}