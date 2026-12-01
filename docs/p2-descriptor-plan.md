# P2 — a persistent descriptor heap with dirty tracking

The largest item left in the submission path: **12–13 ms a frame** mirroring descriptors,
about 200 entries a draw at 25 ns each. This note is the plan, written so that it can be
carried out without re-deriving anything. Nothing here is implemented yet.

## Why the two earlier attempts failed

- **t28, caching construction across lists** (81 % hit): no time saved, and the picture broke.
  Caching which descriptors a list *builds* does not reach the per-entry work.
- **t33, keeping whole tables and copying one range**: once its dead-code guard was fixed it
  really ran and measured **preparing +86 %, frame +272 %**. Every table had to be kept —
  three `Vec`s and one `CopyDescriptors` each, 3.2 million tables in 100 seconds. The cache
  cost more to fill than it saved.

Both failures point the same way: **anything that copies a whole table per binding loses.**

## What to do instead: identity slots, dirty entries only

The title's slot `i` maps to our slot `i` — `first = i`, no `host.dynamic(n)`, no per-table
`keep`, no per-table `CopyDescriptors`. Per table the only work is the entries whose bytes the
title really changed.

Dirty tracking reuses the write watch, **non-destructively**:

- `watch::writes(start, end, guarded) -> Option<(u64, Vec<(usize, u64)>)>` — page generations;
- `watch::nothing_new(start, end, base, copied, ranged) -> bool` — the O(1) whole-table fast path;
- `watch::chunk_last(chunk)`, `watch::chunk_dirt`, `watch::parts_written` — for the coarse cut.

**Do not use `Tracked::take`**: it is destructive and `sync_heaps` consumes it; two lists binding
the same table would eat each other's dirty information.

Watermark: one `Vec<AtomicU64>` per `HostHeap`, advanced under the `made` lock after a table is
mirrored. The fast path reads no page at all — it asks `nothing_new`.

## Order of work in a binding

1. `nothing_new` → if true, nothing to write (fast path);
2. read page generations → build the union of dirty entries;
3. `mirror` each dirty entry;
4. **note every entry** — `readable`, `slot_tabled`, `texture_slot_tabled`, `note_listed`
   (this is the step t33 skipped, and the reason its hit path was unsafe);
5. advance the watermark;
6. `made.push(...)`.

Groups with `has_cbv` do not go through this path.

## The prerequisite this repository still lacks

`State::tables`'s fresh-table loop is one block: the bookkeeping and the descriptor write are
interleaved, and the mirror hit path `continue`s before both. Step 4 above needs the bookkeeping
alone, so the loop has to be split into two calls:

- `table_note(...)` — the bookkeeping (lines about `readable`/`TESTED_DEPTH`/`listed.ready`/
  `listed.tabled`/`texture_slot_tabled`/`mirror_after`/`note_listed`);
- `table_write(...)` — `make_listed` and the write.

Cold path calls both; the hit path calls only `table_note`. Five subagent attempts at this
failed on budget, not on design — the split itself is mechanical.

## Risks, each with its check

| Risk | Check |
|---|---|
| A page says dirty but no entry changed | only lost gain: count `pages_rechecked` against `entries_remirrored` |
| A change the page-level watch cannot see | `VICTORY_VERIFY_TABLE=1` must show `tables_differing = 0`; fallback `VICTORY_TABLE_DIRTY_STRICT=1` compares `record_at` entry by entry |
| The heap is rebuilt | the watermark lives on `HostHeap` and dies with it |
| A resource is released | `retire_resource` bumps the page generation, forcing the entry dirty |
| Two lists bind the same table at once | non-destructive reads and a monotonic watermark under the lock; fallback `VICTORY_TABLE_DIRTY=0` |

## Gate

Off by default (`VICTORY_TABLE_DIRTY=1` turns it on). Acceptance:

1. `cargo test --workspace` exits 0; every file under 655,360 B;
2. `VICTORY_VERIFY_TABLE=1` on the machine: `tables_differing = 0`;
3. A/B, three runs a side, `µs/draw`, draws within 5 %: `bind_tables_share`, `bind_us_draw` and
   `ms/frame`; a gain counts only above 5 %;
4. the same still frames (128, 192, 256) compared pixel by pixel, no change allowed.
