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
