# The descriptor tables: what a bind moves, and where its microseconds go

`t10`, 2026-12-04. Question the `t1` result left open: the 160.5 ms a frame of
"working" list calls is 71–91 % `State::tables`, and `tables` is ~20.9 µs an
`EXECUTE_INDIRECT` and ~11.2 µs a `DISPATCH` — but two bookkeeping experiments
inside it were worth −1.2 % each (`f724607`). Before a sampling profiler, this
splits the call into **entry traffic × unit price + fixed cost**, so that
"sync the whole table every time" and "the write path is expensive" can be told
apart.

Short answer: **it is not the entries.** A bind copies 4–6 descriptors
(≈250–430 bytes): at the price this machine was measured at (2.5 ns an entry in
a mirrored heap, `bandwidth.md`) that is **10–15 ns of the 11–13 µs, 0.1 %**.
Almost all of the call is per-bind work — making ~4 descriptor views, and the
list work of ~4 `ensure_state`, ~4 `twin_use`, ~5 refresh declarations — which
does not scale with the table's size at all. So: **neither "sync the whole
table" nor "raise the copy price" — the cost is the per-bind descriptor
materialisation and texture-state path.**

## Method

One switch, `VICTORY_DESC_TRAFFIC=1`, diagnostics builds only, **off by
default** (`crates/victory-gpu/src/descriptor/traffic.rs`). Per
`State::tables` call it counts, on the calling thread:

| counter | what it is |
|---|---|
| `slots` | descriptor entries walked: the entry loop's `n` for a table built afresh, the used entries for a table this list had already built (the direct entries are counted apart) |
| `copies` | `CopyDescriptorsSimple` calls into the shader-visible host heap (`copy_from`, `copy_to`) |
| `bytes` | `slots × 32` (one view descriptor is 32 bytes) |
| `views` | `Create*View` calls (`make_twinned`, 1 + 1 when the record also needs a raw twin) |
| `ensure` | `crate::list::ensure_state` calls from `readable` |
| `upload` | `crate::texture::upload_from` calls from `readable` |
| `refresh` | buffer ranges `readable` declares for the list's refresh (deduped per list) |
| `twin` | `HostList::twin_use` calls from `readable` |
| `groups`, `fresh`, `hits` | table groups in the plan, tables built afresh, tables the list already had |

and it times the call with one pair of `Instant`s. Every 8,192 calls it prints
a line per kind of call (`indirect`, `dispatch`, `other`) with the per-call
means and an ordinary least-squares fit of the call's time against `slots`:

```text
t = fixed + unit_price × slots
```

with the sums of `n`, `n²`, `t`, `n·t`, `t²` kept per kind, so both
coefficients and `r²` come out of the same window.

The run: `E:\vt\t1\traffic1.err`, 240 s, real machine, the `t88`/`t72`
settings, scene fingerprint `first world frame 8348 draws, world median 1850`.
1,840 traffic windows, 165 `VICTORY_THIN_SPLIT` lines.

## Data (medians over the run's windows)

Per `State::tables` call:

| | indirect | dispatch | other (draws) |
|---|---:|---:|---:|
| µs a call (in-call clock) | **12.91** | **11.11** | 10.15 |
| slots walked | 13.48 | 7.78 | 8.49 |
| bytes (`slots × 32`) | 431 | 249 | 272 |
| **descriptor copies** | **5.66** | **4.12** | 4.32 |
| descriptor views made | 4.10 | 3.87 | 3.63 |
| `ensure_state` | 4.23 | 3.12 | 1.80 |
| `upload_from` | 1.46 | 0.51 | 0.69 |
| refresh declarations | 5.36 | 3.86 | 3.51 |
| `twin_use` | 4.23 | 3.12 | 1.80 |
| groups / fresh / hits | 2.13 / 0.90 / 0.53 | 1.35 / 0.54 / 0.20 | 1.91 / 0.62 / 0.52 |
| **fit: unit price** | **1,084 ns/slot** | 1,635 ns/slot | 1,573 ns/slot |
| **fit: fixed cost** | **−1.5 µs** | −2.2 µs | −3.6 µs |
| **fit: r²** | **0.10** | 0.07 | 0.17 |

The entry loop's span and the direct entries are counted apart; `slots` is
their sum, because both are per-slot work.

### What the numbers say

1. **The copy traffic is negligible.** 4–6 copies and 250–430 bytes a call.
   At the measured 2.5 ns an entry that is **10–15 ns a call, 0.1 % of the
   11–13 µs**; at DRAM bandwidth the 431 bytes are ~40 ns. The t10 premise —
   "19.5 µs at 2.5 ns an entry is ~7,800 entries" — is false in the other
   direction: there are only 13.5 entries, and they cost nanoseconds.
2. **The linear model is rejected.** A unit price of 1.1–1.6 µs a slot is
   400–600× the known copy price, the intercept is *negative* (a fit artefact:
   slot count and time are almost uncorrelated), and `r²` is 0.07–0.17. The
   call's time is not explained by the number of descriptors it walks.
3. **The call is per-bind work, not per-entry work.** What is per call and
   nearly constant is the *materialisation*: ~4 descriptor views created
   (each `Create*View` at ~1 µs, `descwork`'s `ENTRY_VIEW` across 0.56 views a
   call), ~4 texture `ensure_state` + ~4 `twin_use` + ~5 refresh declarations
   from `readable`, and ~2.4–3.8 µs of direct-entry mirroring (`descwork`,
   `DIRECT`). Those are per *bind*: a table of 4 entries and a table of 400
   pay the same, because the titles' tables are small (13.5 slots across 2.1
   groups a call) and the work is dominated by the per-view path.

## The two candidate actions, judged

**"Sync the whole table every time."** True as a statement about the code — the
entry loop walks `0..n` and copies every slot — but it is not where the money
is: the whole sync is 0.1 % of the call. It must walk `0..n` for correctness
(a shader may index past the entries its used-resource list names: descriptor
arrays, `State::tables`' own comment), but that walk is cheap.

**"Only sync the entries that changed."** The saving on the copy path is
~0.1 % of the stage: nothing. The saving worth having would be in the *view and
state* work — and that is exactly what the two `t1` switches tried to skip:

- `VICTORY_READY_ONCE_UAV` skips a whole table when the list's epoch has not
  changed since it was brought up to date: **−1.15 % on EXECUTE_INDIRECT**.
- `VICTORY_LIST_VIEWS_KEPT` keeps a thread's descriptors across lists (the
  ~20 % of entries that are re-made per list): **+0.02 %**.

Both are coarse (per group, per list). The per-entry readiness memo they imply
— keyed on `(view, list epoch)`, so that `readable`'s `ensure_state`/`twin_use`
and the view creation are skipped for an entry whose texture has not changed —
was not built here; the numbers above are what say it is the right next
target, not the copy path.

## Caveats

- **The instrument inflates what the split line sees.** The in-call clock is
  read before the window's atomics, but the atomics themselves (16 shared
  counters × 8 translating threads) cost several µs a call: in this run
  `VICTORY_THIN_SPLIT` reads **26.8 µs** an `EXECUTE_INDIRECT` (median) against
  **20.4–20.9 µs** in the clean build. So use the *counts* and the in-call
  clock, not the split line, from this run; the share of the call that is
  `tables` is taken from the clean runs (`bind_work`: 71–91 % of `bind`,
  `bind` 70–98 % of an indirect execution).
- `r²` on `slots` is low partly because the instrument's own contention noise
  is large and partly because the call genuinely does not scale with slots.
- `views` counts a twinned view as two; `bytes` counts the copied records, not
  the twin descriptors created in place.

## What is still open

1. A **sampling profile** of a clean build would name the per-bind items
   (`Create*View` vs `ensure_state` vs `twin_use` vs `make_listed`'s per-slot
   lock) without the pair-clock tax; the counters here say *which call sites
   run*, not what they cost one by one.
2. **Per-entry readiness** (as above) is the one lever the data supports;
   its ceiling is the sum of `ensure`/`twin`/`upload`/`views` shares, i.e. most
   of the per-bind path — but the two coarse versions of it measured ~1 %.
3. Making the **write path itself** cheaper (one range copy per table instead
   of per-entry `CopyDescriptorsSimple`, `VICTORY_TABLE_MIRROR`, already
   written and off by default) cannot pay more than the 0.1 % the copies are.

## Reproduce

```powershell
# build (shared tree, greened 2026-12-04 08:26)
cd E:\destop\test\gt6\cool_fox
$env:CARGO_TARGET_DIR='E:\vt-cfd'
$env:RUSTC='D:\SysCache\rustup\toolchains\stable-x86_64-pc-windows-msvc\bin\rustc.exe'
$env:RUSTC_BOOTSTRAP='1'
cargo build --profile diag -p victory --features diagnostics

# run (240 s, the t72 settings, the traffic switch on)
powershell -NoProfile -File E:\vt\t1\one.ps1 -Tag traffic1 -Seconds 240 -Switch1 VICTORY_DESC_TRAFFIC=1
```

Machine: used 08:30:38–08:34:57 (+08:00), `Get-Process victory = 0` at the end
(`E:\vt\t1\traffic1.out.meta`, `left=0`).
