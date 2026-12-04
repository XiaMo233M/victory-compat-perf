//! What one `State::tables` call moves, and what it costs: the descriptor
//! entries it walks, the bytes and CPU-to-card writes that go with them, the
//! list work `readable` does for them, and a least-squares fit of the call's
//! time against its entry count (`VICTORY_DESC_TRAFFIC=1`, diagnostics builds
//! only, **off by default**).
//!
//! `crate::descwork` says where the microseconds of a bind go, block by block;
//! this says what they are spent on, and answers the question the block shares
//! cannot: is a table bind priced by the entries it moves or by what every
//! call pays anyway? The two are told apart by fitting
//!
//! ```text
//! t(call) = fixed + unit_price x slots
//! ```
//!
//! over every call in a window, `slots` being the descriptor entries the call
//! walks (the entry loop's `n`, plus the direct entries), with the sums of
//! `n`, `n^2`, `t`, `n t` and `t^2` kept per kind of call, so the fit is the
//! ordinary least squares one. `docs/victory2/bandwidth.md` measured the price
//! of one entry copied in a CPU-only heap (0.4 ns) and in a mirrored one
//! (2.5 ns); a unit price well above those says the call is not paying for
//! copies.
//!
//! The counters are thread-local cells, bumped only when the switch is on; the
//! timing is one pair of `Instant`s around the call. Called as a switch that
//! is off, every hook is a load of a `OnceLock` and a branch.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// What a table bind serves: an `EXECUTE_INDIRECT` record, a `Dispatch`, or
/// anything else (a draw's stages).
pub(crate) const INDIRECT: usize = 0;
pub(crate) const DISPATCH: usize = 1;
pub(crate) const OTHER: usize = 2;
const KINDS: usize = 3;
const NAMES: [&str; KINDS] = ["indirect", "dispatch", "other"];

/// The sums a window keeps per kind of call.
const CALLS: usize = 0;
const NS: usize = 1;
const N: usize = 2;
const N2: usize = 3;
const NT: usize = 4;
const T2: usize = 5;
const GROUPS: usize = 6;
const FRESH: usize = 7;
const HITS: usize = 8;
const DIRECT: usize = 9;
const COPIES: usize = 10;
const VIEWS: usize = 11;
const ENSURE: usize = 12;
const UPLOAD: usize = 13;
const REFRESH: usize = 14;
const TWIN: usize = 15;
const FIELDS: usize = 16;

static SUM: [[AtomicU64; FIELDS]; KINDS] = [const { [const { AtomicU64::new(0) }; FIELDS] }; KINDS];

/// One call's counters, this thread's, reset by [`begin`].
struct Counts {
    groups: std::cell::Cell<u64>,
    entries: std::cell::Cell<u64>,
    direct: std::cell::Cell<u64>,
    fresh: std::cell::Cell<u64>,
    hits: std::cell::Cell<u64>,
    copies: std::cell::Cell<u64>,
    views: std::cell::Cell<u64>,
    ensure: std::cell::Cell<u64>,
    upload: std::cell::Cell<u64>,
    refresh: std::cell::Cell<u64>,
    twin: std::cell::Cell<u64>,
}

impl Counts {
    const fn new() -> Counts {
        Counts {
            groups: std::cell::Cell::new(0),
            entries: std::cell::Cell::new(0),
            direct: std::cell::Cell::new(0),
            fresh: std::cell::Cell::new(0),
            hits: std::cell::Cell::new(0),
            copies: std::cell::Cell::new(0),
            views: std::cell::Cell::new(0),
            ensure: std::cell::Cell::new(0),
            upload: std::cell::Cell::new(0),
            refresh: std::cell::Cell::new(0),
            twin: std::cell::Cell::new(0),
        }
    }

    fn clear(&self) {
        for c in [
            &self.groups,
            &self.entries,
            &self.direct,
            &self.fresh,
            &self.hits,
            &self.copies,
            &self.views,
            &self.ensure,
            &self.upload,
            &self.refresh,
            &self.twin,
        ] {
            c.set(0);
        }
    }
}

thread_local! {
    static COUNTS: Counts = const { Counts::new() };
    /// The kind of call the tables of this thread are serving now.
    static KIND: std::cell::Cell<usize> = const { std::cell::Cell::new(OTHER) };
}

/// Whether the traffic is taken: `VICTORY_DESC_TRAFFIC=1`.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        {
            std::env::var_os("VICTORY_DESC_TRAFFIC").is_some_and(|v| v == "1")
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            false
        }
    })
}

/// What a call serves, for as long as the guard lives: the tables a
/// `State::bind` opens inside `EXECUTE_INDIRECT` are the record's, not a
/// draw's.
pub(crate) struct Served(Option<usize>);

pub(crate) fn enter(kind: usize) -> Served {
    if !on() {
        return Served(None);
    }
    Served(Some(KIND.with(|k| k.replace(kind))))
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(was) = self.0 {
            KIND.with(|k| k.set(was));
        }
    }
}

/// The kind of call this thread serves now.
fn kind() -> usize {
    KIND.with(std::cell::Cell::get)
}

/// A table bind begins: the counters are cleared and the clock read.
pub(crate) fn begin() -> Option<Instant> {
    if !on() {
        return None;
    }
    COUNTS.with(Counts::clear);
    Some(Instant::now())
}

/// The call's clock and counters are folded into the window's sums.
pub(crate) fn end(at: Option<Instant>) {
    let Some(at) = at else { return };
    let ns = at.elapsed().as_nanos() as u64;
    let (entries, groups, fresh, hits, direct, copies, views, ensure, upload, refresh, twin) =
        COUNTS.with(|c| {
            (
                c.entries.get(),
                c.groups.get(),
                c.fresh.get(),
                c.hits.get(),
                c.direct.get(),
                c.copies.get(),
                c.views.get(),
                c.ensure.get(),
                c.upload.get(),
                c.refresh.get(),
                c.twin.get(),
            )
        });
    let k = kind();
    let slots = entries + direct;
    let add = |field: usize, v: u64| SUM[k][field].fetch_add(v, Relaxed);
    add(CALLS, 1);
    add(NS, ns);
    add(N, slots);
    add(N2, slots.wrapping_mul(slots));
    add(NT, slots.wrapping_mul(ns));
    add(T2, ns.wrapping_mul(ns));
    add(GROUPS, groups);
    add(FRESH, fresh);
    add(HITS, hits);
    add(DIRECT, direct);
    add(COPIES, copies);
    add(VIEWS, views);
    add(ENSURE, ensure);
    add(UPLOAD, upload);
    add(REFRESH, refresh);
    add(TWIN, twin);
    if SUM[k][CALLS].load(Relaxed) % 8192 == 0 {
        line(k);
    }
}

/// One entry of the entry loop (a descriptor slot of the dynamic table).
pub(crate) fn entries(n: u64) {
    if on() {
        COUNTS.with(|c| c.entries.set(c.entries.get() + n));
    }
}

/// The direct entries the call walks.
pub(crate) fn direct(n: u64) {
    if on() {
        COUNTS.with(|c| c.direct.set(c.direct.get() + n));
    }
}

pub(crate) fn group() {
    if on() {
        COUNTS.with(|c| c.groups.set(c.groups.get() + 1));
    }
}

pub(crate) fn fresh() {
    if on() {
        COUNTS.with(|c| c.fresh.set(c.fresh.get() + 1));
    }
}

pub(crate) fn hit() {
    if on() {
        COUNTS.with(|c| c.hits.set(c.hits.get() + 1));
    }
}

/// A descriptor copied into a host heap slot (`CopyDescriptorsSimple`).
pub(crate) fn copy() {
    if on() {
        COUNTS.with(|c| c.copies.set(c.copies.get() + 1));
    }
}

/// A descriptor view made (`Create*View`), and its raw twin if it has one.
pub(crate) fn view(twin: bool) {
    if on() {
        COUNTS.with(|c| c.views.set(c.views.get() + 1 + u64::from(twin)));
    }
}

/// A texture's colour twin asked for by the draw (`HostList::twin_use`).
pub(crate) fn twin() {
    if on() {
        COUNTS.with(|c| c.twin.set(c.twin.get() + 1));
    }
}

/// A texture moved to the state the draw needs it in (`ensure_state`).
pub(crate) fn ensure() {
    if on() {
        COUNTS.with(|c| c.ensure.set(c.ensure.get() + 1));
    }
}

/// A texture's levels uploaded for the draw (`upload_from`).
pub(crate) fn upload() {
    if on() {
        COUNTS.with(|c| c.upload.set(c.upload.get() + 1));
    }
}

/// A buffer range of title memory declared to be refreshed at submission.
pub(crate) fn refresh() {
    if on() {
        COUNTS.with(|c| c.refresh.set(c.refresh.get() + 1));
    }
}

/// The window's sums for one kind of call: means, the fit, and the share of
/// the call the entries explain.
fn line(k: usize) {
    let n = SUM[k][CALLS].swap(0, Relaxed);
    if n == 0 {
        return;
    }
    let ns = SUM[k][NS].swap(0, Relaxed) as f64;
    let sn = SUM[k][N].swap(0, Relaxed) as f64;
    let sn2 = SUM[k][N2].swap(0, Relaxed) as f64;
    let snt = SUM[k][NT].swap(0, Relaxed) as f64;
    let st2 = SUM[k][T2].swap(0, Relaxed) as f64;
    let groups = SUM[k][GROUPS].swap(0, Relaxed);
    let fresh = SUM[k][FRESH].swap(0, Relaxed);
    let hits = SUM[k][HITS].swap(0, Relaxed);
    let direct = SUM[k][DIRECT].swap(0, Relaxed);
    let copies = SUM[k][COPIES].swap(0, Relaxed);
    let views = SUM[k][VIEWS].swap(0, Relaxed);
    let ensure = SUM[k][ENSURE].swap(0, Relaxed);
    let upload = SUM[k][UPLOAD].swap(0, Relaxed);
    let refresh = SUM[k][REFRESH].swap(0, Relaxed);
    let twin = SUM[k][TWIN].swap(0, Relaxed);
    let calls = n as f64;
    // Least squares of t against n: b = (Σnt - ΣnΣt/calls) / (Σn² - (Σn)²/calls).
    let var_n = sn2 - sn * sn / calls;
    let cov = snt - sn * ns / calls;
    let unit = if var_n > 0.0 { cov / var_n } else { 0.0 };
    let fixed = (ns - unit * sn) / calls;
    let var_t = st2 - ns * ns / calls;
    let r2 = if var_n > 0.0 && var_t > 0.0 { cov * cov / (var_n * var_t) } else { 0.0 };
    let us = |x: f64| x / calls / 1e3;
    let each = |x: u64| x as f64 / calls;
    tracing::info!(
        desc_traffic_kind = NAMES[k],
        desc_traffic_calls = n,
        desc_us_call = us(ns),
        desc_slots_call = sn / calls,
        desc_groups_call = each(groups),
        desc_fresh_call = each(fresh),
        desc_hits_call = each(hits),
        desc_direct_call = each(direct),
        desc_copies_call = each(copies),
        desc_views_call = each(views),
        desc_ensure_call = each(ensure),
        desc_upload_call = each(upload),
        desc_refresh_call = each(refresh),
        desc_twin_call = each(twin),
        desc_bytes_call = sn / calls * 32.0,
        desc_unit_ns_slot = unit,
        desc_fixed_us_call = fixed / 1e3,
        desc_r2 = r2,
        "descriptor traffic: what one table bind moves and what it costs, by kind of call \
         (VICTORY_DESC_TRAFFIC): slots call the entry loop and the direct entries together, \
         unit_ns_slot and fixed_us_call are the least-squares fit of the call's time against \
         its slots, r2 how much of the call's variance the slots explain"
    );
}
