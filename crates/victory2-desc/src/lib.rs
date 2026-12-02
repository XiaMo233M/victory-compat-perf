//! Which descriptor entries a binding has to rewrite — the whole of decision B in
//! `docs/victory2/design.md`, as a rule that can be held still without a device.
//!
//! The first layer rewrites a table of about two hundred entries for each draw, at
//! 25 ns an entry: 12–13 ms a frame. Two attempts to cache that whole table failed
//! for the same reason — keeping a table meant three vectors and one range copy for
//! *every* table, which cost more than it saved (preparing +86 %, the frame +272 %).
//!
//! So the rule here is deliberately the opposite shape: a slot keeps its identity
//! (the title's slot `i` is our slot `i`, so a binding needs no allocation at all),
//! and a binding rewrites only the entries whose bytes changed. When almost everything
//! changed, one range copy is cheaper than that many single copies, and the rule says
//! so with a threshold rather than a guess.
//!
//! A table is not one plan, though: a heap has a shape, a history and a card that may be
//! reading it. [`heap`] takes this rule and answers what a real binding needs — which runs
//! of entries this frame copies, and in how many calls.
//!
//! [`guard`] is the other half of "only the entries whose bytes changed": where that
//! answer comes from when the kernel's page watch refuses the heap, what a page of
//! guards costs to read, and the spread that decides whether it is worth having.
//!
//! [`own`] is what both halves become when this layer places the heap itself: a private,
//! committed, write-watched reservation holding the title's entries, the pages an ask names
//! turned into runs of entries, and one shader-visible mirror filled from them —
//! `docs/victory2/b-v1-design.md` §6, built as v0 and exercised by a device test only.

pub mod guard;
pub mod heap;
pub mod own;

/// How many entries of a table a binding must write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing changed: no write at all.
    Nothing,
    /// These entries, each on its own.
    Entries(Vec<u32>),
    /// One range copy covering the whole table.
    Whole,
}

/// The fraction of a table above which one range copy beats writing the entries.
///
/// Not a measured constant: a range copy of `n` entries costs roughly what a few
/// dozen single copies cost, so the crossover is high. 3/4 is chosen to be safely
/// on the side of "the table really did change", and a run that reports `Whole`
/// often would be a title that rewrites its tables every frame — worth knowing.
pub const WHOLE_ABOVE: f64 = 0.75;

/// The plan for a table of `slots` entries of which `dirty` changed.
///
/// `dirty` must be ascending and free of repeats; the plan keeps that order, so a
/// caller can walk the table and the plan together.
pub fn plan(slots: u32, dirty: &[u32]) -> Plan {
    if dirty.is_empty() {
        return Plan::Nothing;
    }
    if slots == 0 {
        return Plan::Nothing;
    }
    // (An index beyond the table cannot be written; the caller has a bug, and this
    // rule keeps it from becoming a heap write out of range.)
    let usable = dirty.iter().copied().filter(|entry| *entry < slots).count();
    if usable == 0 {
        return Plan::Nothing;
    }
    if usable as f64 >= slots as f64 * WHOLE_ABOVE {
        return Plan::Whole;
    }
    Plan::Entries(dirty.iter().copied().filter(|entry| *entry < slots).collect())
}

/// The host slot a title slot is written to. Identity, by decision: no allocation,
/// no lookup table, and a binding cannot drift from the table it names.
pub const fn host_slot(title_slot: u32) -> u32 {
    title_slot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_keeps_its_number() {
        for slot in [0, 1, 7, 199, 4095, u32::MAX] {
            assert_eq!(host_slot(slot), slot);
        }
    }

    #[test]
    fn an_unchanged_table_is_not_written() {
        assert_eq!(plan(200, &[]), Plan::Nothing);
        assert_eq!(plan(0, &[1, 2]), Plan::Nothing);
    }

    #[test]
    fn a_few_changed_entries_are_written_one_by_one() {
        assert_eq!(plan(200, &[3, 9, 199]), Plan::Entries(vec![3, 9, 199]));
        // (Just under the threshold: still entries.)
        let entries: Vec<u32> = (0..149).collect();
        assert_eq!(plan(200, &entries), Plan::Entries(entries));
    }

    #[test]
    fn a_table_that_mostly_changed_is_copied_in_one_range() {
        let entries: Vec<u32> = (0..150).collect();
        assert_eq!(plan(200, &entries), Plan::Whole);
        let all: Vec<u32> = (0..200).collect();
        assert_eq!(plan(200, &all), Plan::Whole);
    }

    #[test]
    fn an_entry_beyond_the_table_is_never_written() {
        assert_eq!(plan(4, &[9]), Plan::Nothing);
        assert_eq!(plan(4, &[0, 9]), Plan::Entries(vec![0]));
        // (It must not count towards the threshold either.)
        assert_eq!(plan(4, &[9, 10, 11]), Plan::Nothing);
    }

    #[test]
    fn the_plan_keeps_the_order_it_was_given() {
        assert_eq!(plan(200, &[5, 2, 7]), Plan::Entries(vec![5, 2, 7]));
    }
}
