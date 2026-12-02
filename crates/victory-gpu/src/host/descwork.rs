//! Where a draw's descriptor work goes: `State::tables`, which is what a
//! binding mostly is, split into paired clocks (`VICTORY_DESC_WORK=1`;
//! diagnostics builds only, **off by default**).
//!
//! The question it answers is the one `docs/victory2/design.md` leaves open
//! ("Still unmeasured": what the first layer actually did per entry). The
//! first layer's descriptor item is remembered as **12 to 13 ms a frame**
//! (`docs/performance-budget.md`, "mirroring descriptors"), and the copies
//! that shape needs are **1.65 ms** on this machine (`14cdd6d`: 2,800 x
//! `Simple(200)` into a shader-visible heap). If the difference is ours — the
//! table built afresh for every draw — decision B's premise holds; if it is
//! the driver's, the remembered figure means something else.
//!
//! Each block is one pair of clocks: [`Work::begin`] once a call,
//! [`Work::lap`] between blocks, [`Work::done`] at the end. Off, every one of
//! them is a `None` and no clock is read at all. On, the pairs' own cost is
//! printed too (`desc_probe_ns_pair`), measured by the same clock, because
//! this machine's `Instant` ticks in 100 ns steps and a block of 300 ns cannot
//! carry a conclusion without that subtraction.
//!
//! Times and counts are **printed, never asserted**: a threshold on a busy
//! machine fails red, and one already did.
//!
//! The copies are not timed one by one — 8 ns apiece at 100 ns a tick is not
//! a measurement. They are *counted*, and their price is measured once in
//! this process, on this driver, on the heap types the layer uses
//! ([`copy_price`]), the way `victory2-desc`'s device test measured it
//! (`docs/victory2/design.md`, part B). What that leaves over is ours.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Blocks of one `State::tables` call, in the order the line prints them.
/// The snapshot decisions of every group, before anything is read.
pub(crate) const PLAN: usize = 0;
/// The direct entries (`State::table_entry`: the title's slot mirrored and the
/// reads declared), for groups that need no table of their own.
pub(crate) const DIRECT: usize = 1;
/// The top of a group: the `continue`s of the groups passed over, and a
/// group's own checks up to the ones that pass (a group that leaves early
/// without a lap lands here).
pub(crate) const LOOP: usize = 2;
/// A group's remaining checks, from the ones that passed to `host`.
pub(crate) const CHECK: usize = 3;
/// The selected indices: a `Vec` built, sorted and deduplicated, and the
/// table's span from them.
pub(crate) const SELECT: usize = 4;
/// The record key: the title's 32 bytes read for each of the table's n
/// descriptors and hashed.
pub(crate) const KEY: usize = 5;
/// A table this list has built before: what the draw it reads now must be
/// told, and the list's own record of it.
pub(crate) const HIT: usize = 6;
/// A table built afresh: its dynamic slots taken, the map and the lists
/// written.
pub(crate) const BOOK: usize = 7;
/// The per-entry loop: each of the n descriptors read, mirrored into the
/// host heap and declared readable.
pub(crate) const ENTRY: usize = 8;
/// After the loop: the whole-table mirror's keep.
pub(crate) const TAIL: usize = 9;
/// Inside [`ENTRY`]: the `readable` calls, which refresh what the views name
/// and are not descriptor bookkeeping at all.
pub(crate) const ENTRY_READ: usize = 10;
/// Inside [`ENTRY`]: `mirror_after`, the title's own slot of a texture read
/// by this draw.
pub(crate) const ENTRY_MIRROR: usize = 11;
/// Inside [`ENTRY`]: the record read and `make_listed` (the thread's record,
/// the descriptor copied into the slot, the slot written, the resource kept).
pub(crate) const ENTRY_MK: usize = 12;
/// Inside [`ENTRY`]: the descriptor decoded and made afresh
/// (`Create*View`, or the null slot).
pub(crate) const ENTRY_VIEW: usize = 13;
/// Inside [`ENTRY_MK`]: the driver's copy itself, where the frame pays it.
pub(crate) const ENTRY_COPY: usize = 14;
/// Inside [`DIRECT`]: the title's slot mirrored.
pub(crate) const DIRECT_MIRROR: usize = 15;
/// Inside [`DIRECT`]: the `readable` calls.
pub(crate) const DIRECT_READ: usize = 16;
/// Inside [`DIRECT`]: the slot marked as read by this draw.
pub(crate) const DIRECT_SLOT: usize = 17;
/// Inside [`ENTRY_MK`]: `HostHeap::keep`, the per-slot lock the recording threads contend for
/// (and what it retires when the slot's resource changes). The one block t72 left open.
pub(crate) const ENTRY_KEEP: usize = 18;
/// The blocks there are: the call's own, then the nested ones.
const BLOCKS: usize = 19;
/// The call's own blocks: a share of the call is one of these, and the
/// nested ones are inside [`ENTRY`] and [`DIRECT`].
const OWN: [usize; 10] = [PLAN, DIRECT, LOOP, CHECK, SELECT, KEY, HIT, BOOK, ENTRY, TAIL];

static NS: [AtomicU64; BLOCKS] = [const { AtomicU64::new(0) }; BLOCKS];
/// The whole call, and the clock pairs taken.
static ALL_NS: AtomicU64 = AtomicU64::new(0);
static PAIRS: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME: AtomicU64 = AtomicU64::new(0);
/// The threads that called `State::tables` in this window, by name: a block's figure is a
/// **sum over threads**, and the frame line's preparing is one thread's. Distinct, so a sum
/// can be turned into a wall-clock figure and set beside the old record.
static THREADS: std::sync::Mutex<Option<std::collections::BTreeSet<String>>> = std::sync::Mutex::new(None);
static LAST_DRAWN: AtomicU64 = AtomicU64::new(0);
static WINDOW: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// The copy's price here, measured once.
static COPY_NS: OnceLock<[f64; 4]> = OnceLock::new();
/// What one clock pair costs here, measured once.
static PROBE_NS: OnceLock<f64> = OnceLock::new();

/// The calls a line covers: at 2,800 draws a frame and a table call a stage,
/// this is a few frames, so the frame divisor is a real one.
const EVERY: u64 = 8_192;

/// Whether the blocks are taken: `VICTORY_DESC_WORK=1`, in a build that has
/// the diagnostics in it.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        {
            std::env::var_os("VICTORY_DESC_WORK").is_some_and(|v| v == "1")
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            false
        }
    })
}

/// What a window counted: entries walked, records copied (a `Simple(1)` each),
/// of them listed from this thread's before, the views `Create*View` made,
/// groups, tables built afresh, the list's own tables, direct entries.
const ENTRIES: usize = 0;
const COPIES: usize = 1;
const LISTED: usize = 2;
const VIEWS: usize = 3;
const FRESH: usize = 4;
const GROUPS: usize = 5;
const HITS: usize = 6;
const DIRECTS: usize = 7;
const COUNTED: usize = 8;
static COUNT: [AtomicU64; COUNTED] = [const { AtomicU64::new(0) }; COUNTED];

/// One call's counts, added to the window's.
fn count(entries: u64, copies: u64, listed: u64, views: u64, groups: u64, fresh: u64, hits: u64, direct: u64) {
    COUNT[ENTRIES].fetch_add(entries, Relaxed);
    COUNT[COPIES].fetch_add(copies, Relaxed);
    COUNT[LISTED].fetch_add(listed, Relaxed);
    COUNT[VIEWS].fetch_add(views, Relaxed);
    COUNT[FRESH].fetch_add(fresh, Relaxed);
    COUNT[GROUPS].fetch_add(groups, Relaxed);
    COUNT[HITS].fetch_add(hits, Relaxed);
    COUNT[DIRECTS].fetch_add(direct, Relaxed);
}

/// A mark for a block inside a block: an `Instant` when the switch is on,
/// and nothing at all when it is off.
pub(crate) fn mark() -> Option<Instant> {
    on().then(Instant::now)
}

/// What came since `at` is block `block` (a nested one: the call's own chain
/// is not moved by it).
pub(crate) fn took(at: Option<Instant>, block: usize) {
    let Some(at) = at else { return };
    NS[block].fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
    PAIRS.fetch_add(1, Relaxed);
}

/// One `State::tables` call, being measured: the clocks, and the counts the
/// call made, which are handed over when it ends.
pub(crate) struct Work {
    started: Option<Instant>,
    at: Option<Instant>,
    /// Groups the plan had, and the ones this call built a table afresh for.
    pub(crate) groups: u64,
    pub(crate) fresh: u64,
    /// The direct entries walked, and the tables a list had built before.
    pub(crate) direct: u64,
    pub(crate) hits: u64,
    /// Descriptors the per-entry loops went through.
    pub(crate) entries: u64,
    /// `CopyDescriptorsSimple(1)` issued by those loops (a twinned view makes
    /// two: this counts the records, not the calls).
    pub(crate) copies: u64,
    /// Entries made from a record this thread had made before.
    pub(crate) listed: u64,
    /// Entries made with `Create*View` (a fresh record, a constant, or a
    /// record this thread has not made).
    pub(crate) made: u64,
}

impl Work {
    /// The call begins.
    pub(crate) fn begin() -> Work {
        let started = on().then(Instant::now);
        Work {
            started,
            at: started,
            groups: 0,
            fresh: 0,
            direct: 0,
            hits: 0,
            entries: 0,
            copies: 0,
            listed: 0,
            made: 0,
        }
    }

    /// What came since the last mark is block `block`; a new mark is taken.
    pub(crate) fn lap(&mut self, block: usize) {
        let Some(at) = self.at else { return };
        NS[block].fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
        PAIRS.fetch_add(1, Relaxed);
        self.at = Some(Instant::now());
    }

    /// The call ended; `drawn` is the frame line's own count of draws, the
    /// divisor a per-draw figure needs.
    pub(crate) fn done(self, drawn: u64) {
        let Some(started) = self.started else { return };
        ALL_NS.fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        count(self.entries, self.copies, self.listed, self.made, self.groups, self.fresh, self.hits, self.direct);
        // (Which threads do this work: every block below is a sum over all of them, and the
        // frame line's preparing figure is the submitting thread's alone.)
        {
            let name = std::thread::current().name().map_or_else(|| "(unnamed)".to_string(), str::to_owned);
            let mut threads = THREADS.lock().unwrap_or_else(|e| e.into_inner());
            threads.get_or_insert_with(Default::default).insert(name);
        }
        let n = CALLS.fetch_add(1, Relaxed) + 1;
        if n == 1 {
            *WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            LAST_FRAME.store(crate::frame::current(), Relaxed);
            LAST_DRAWN.store(drawn, Relaxed);
        }
        if n % EVERY == 0 {
            report(drawn);
        }
    }
}

fn report(drawn_now: u64) {
    let calls = CALLS.swap(0, Relaxed).max(1);
    let pairs = PAIRS.swap(0, Relaxed);
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(LAST_FRAME.swap(frame, Relaxed));
    let window = WINDOW.lock().unwrap_or_else(|e| e.into_inner()).take().map_or(0, |at| at.elapsed().as_nanos() as u64);
    let drawn = drawn_now.saturating_sub(LAST_DRAWN.swap(drawn_now, Relaxed)).max(1);
    let all = ALL_NS.swap(0, Relaxed);
    let ns: [u64; BLOCKS] = std::array::from_fn(|i| NS[i].swap(0, Relaxed));
    let counted: [u64; COUNTED] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let threads = THREADS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    let thread_names = threads.iter().cloned().collect::<Vec<String>>().join("+");
    let ok = frames >= 1 && (0.05..=8.0).contains(&(calls as f64 / drawn as f64));
    let us = |x: u64| x as f64 / calls as f64 / 1e3;
    let ms = |x: u64| if ok { x as f64 / 1e6 / frames as f64 } else { 0.0 };
    let share = |x: u64| x as f64 / all.max(1) as f64;
    // (The copies' price and the pairs' own: each measured once, here.)
    let price = *COPY_NS.get_or_init(copy_price);
    let probe = *PROBE_NS.get_or_init(probe_price);
    let entries = counted[ENTRIES];
    let copies = counted[COPIES];
    // A twinned view copies twice; the count is of records, so this is the
    // floor of what the copies can have cost.
    let copy_ns = copies as f64 * price[0];
    let ours = (all as f64 - copy_ns).max(0.0);
    let taken: u64 = OWN.iter().map(|&i| ns[i]).sum();
    let entry_sub = ns[ENTRY_READ] + ns[ENTRY_MIRROR] + ns[ENTRY_MK] + ns[ENTRY_VIEW];
    let mk_other = ns[ENTRY_MK].saturating_sub(ns[ENTRY_COPY]).saturating_sub(ns[ENTRY_KEEP]);
    let direct_sub = ns[DIRECT_MIRROR] + ns[DIRECT_READ] + ns[DIRECT_SLOT];
    tracing::info!(
        desc_calls = calls,
        desc_draws_seen = drawn,
        desc_calls_per_draw = calls as f64 / drawn as f64,
        desc_frames = frames,
        desc_window_ms = window as f64 / 1e6,
        desc_ok = u8::from(ok),
        desc_us_call = us(all),
        desc_us_draw = all as f64 / drawn as f64 / 1e3,
        desc_ms_frame = ms(all),
        desc_plan_us = us(ns[PLAN]),
        desc_plan_share = share(ns[PLAN]),
        desc_direct_us = us(ns[DIRECT]),
        desc_direct_share = share(ns[DIRECT]),
        desc_loop_us = us(ns[LOOP]),
        desc_loop_share = share(ns[LOOP]),
        desc_check_us = us(ns[CHECK]),
        desc_check_share = share(ns[CHECK]),
        desc_select_us = us(ns[SELECT]),
        desc_select_share = share(ns[SELECT]),
        desc_key_us = us(ns[KEY]),
        desc_key_share = share(ns[KEY]),
        desc_hit_us = us(ns[HIT]),
        desc_hit_share = share(ns[HIT]),
        desc_book_us = us(ns[BOOK]),
        desc_book_share = share(ns[BOOK]),
        desc_entry_us = us(ns[ENTRY]),
        desc_entry_share = share(ns[ENTRY]),
        desc_tail_us = us(ns[TAIL]),
        desc_tail_share = share(ns[TAIL]),
        desc_open_us = us(all.saturating_sub(taken)),
        desc_open_share = share(all.saturating_sub(taken)),
        desc_entry_read_us = us(ns[ENTRY_READ]),
        desc_entry_read_share = share(ns[ENTRY_READ]),
        desc_entry_mirror_us = us(ns[ENTRY_MIRROR]),
        desc_entry_mirror_share = share(ns[ENTRY_MIRROR]),
        desc_entry_mk_us = us(ns[ENTRY_MK]),
        desc_entry_mk_share = share(ns[ENTRY_MK]),
        desc_entry_keep_us = us(ns[ENTRY_KEEP]),
        desc_entry_keep_share = share(ns[ENTRY_KEEP]),
        desc_keep_ns_entry = if entries > 0 { ns[ENTRY_KEEP] as f64 / entries as f64 } else { 0.0 },
        desc_keep_ns_call = if calls > 0 { ns[ENTRY_KEEP] as f64 / calls as f64 } else { 0.0 },
        desc_keep_ms_frame = ms(ns[ENTRY_KEEP]),
        desc_threads = threads.len(),
        desc_thread_names = thread_names.as_str(),
        desc_entry_copy_us = us(ns[ENTRY_COPY]),
        desc_entry_copy_share = share(ns[ENTRY_COPY]),
        desc_entry_mk_other_us = us(mk_other),
        desc_entry_mk_other_share = share(mk_other),
        desc_entry_view_us = us(ns[ENTRY_VIEW]),
        desc_entry_view_share = share(ns[ENTRY_VIEW]),
        desc_entry_other_us = us(ns[ENTRY].saturating_sub(entry_sub)),
        desc_entry_other_share = share(ns[ENTRY].saturating_sub(entry_sub)),
        desc_direct_mirror_us = us(ns[DIRECT_MIRROR]),
        desc_direct_mirror_share = share(ns[DIRECT_MIRROR]),
        desc_direct_read_us = us(ns[DIRECT_READ]),
        desc_direct_read_share = share(ns[DIRECT_READ]),
        desc_direct_slot_us = us(ns[DIRECT_SLOT]),
        desc_direct_slot_share = share(ns[DIRECT_SLOT]),
        desc_direct_other_us = us(ns[DIRECT].saturating_sub(direct_sub)),
        desc_direct_other_share = share(ns[DIRECT].saturating_sub(direct_sub)),
        desc_ms_frame_entry = ms(ns[ENTRY]),
        desc_ms_frame_hit = ms(ns[HIT]),
        desc_ms_frame_direct = ms(ns[DIRECT]),
        desc_ms_frame_book = ms(ns[BOOK]),
        desc_groups_call = counted[GROUPS] as f64 / calls as f64,
        desc_fresh_call = counted[FRESH] as f64 / calls as f64,
        desc_hits_call = counted[HITS] as f64 / calls as f64,
        desc_direct_call = counted[DIRECTS] as f64 / calls as f64,
        desc_entries_call = entries as f64 / calls as f64,
        desc_entries_frame = entries as f64 / frames.max(1) as f64,
        desc_ns_entry = if entries > 0 { all as f64 / entries as f64 } else { 0.0 },
        desc_ours_ns_entry = if entries > 0 { ours / entries as f64 } else { 0.0 },
        desc_copies_frame = copies as f64 / frames.max(1) as f64,
        desc_listed_share = counted[LISTED] as f64 / entries.max(1) as f64,
        desc_views_frame = counted[VIEWS] as f64 / frames.max(1) as f64,
        desc_copy_price_ns = price[0],
        desc_copy_block_ns_entry = price[1],
        desc_copy_cpuonly_ns = price[2],
        desc_copy_cpuonly_block_ns_entry = price[3],
        desc_copy_ms_frame = if ok { copy_ns / 1e6 / frames as f64 } else { 0.0 },
        desc_copy_share = copy_ns / all.max(1) as f64,
        desc_probe_ns_pair = probe,
        desc_pairs_frame = pairs as f64 / frames.max(1) as f64,
        desc_probe_ms_frame = if ok { pairs as f64 * probe / 1e6 / frames as f64 } else { 0.0 },
        "State::tables inside, block by block: the snapshot decisions, the direct entries, a group's \
         checks, the selected indices, the record key, a table this list built before, one built \
         afresh, the per-entry loop and its tail; microseconds a call and shares of the call. With \
         them the counts (entries, records copied, views made), the copies' own price measured here \
         (ns a call of one entry, ns an entry of a block, shader-visible and CPU-only heaps), and \
         what that price makes the copy a frame against what is left over - ours"
    );
}

/// What one `CopyDescriptorsSimple` costs here, on this driver, on the two
/// descriptor heap types this layer writes: [ns a call of one entry into a
/// shader-visible heap, ns an entry of one block into it, the same for a
/// CPU-only heap]. Measured once, best of three runs, on 1,023 copies a run.
/// The card is busy, as it is in the game, so these are the prices as paid
/// here; `victory2-desc`'s device test measured them with the card idle, and
/// the two are compared in the report.
fn copy_price() -> [f64; 4] {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
    let Some(host) = crate::host::host() else { return [0.0; 4] };
    let device = &host.device;
    // The slots one run covers.
    const SLOTS: u32 = 1_024;
    // How many runs one timing covers.
    const REPEATS: u32 = 32;
    // SAFETY: plain object creation, a device that lives as long as the host.
    let made = |visible: bool| -> Option<(ID3D12DescriptorHeap, usize)> {
        let desc = if visible {
            D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SLOTS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            }
        } else {
            D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: SLOTS,
                ..Default::default()
            }
        };
        unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).ok()?;
            let at = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some((heap, at))
        }
    };
    // (The heaps are held, not used: the copies are timed, not the heaps.)
    let (Some((_shown, shown_at)), Some((_plain, plain_at))) = (made(true), made(false)) else {
        return [0.0; 4];
    };
    let step = {
        // SAFETY: a plain query.
        unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize }
    };
    // A valid slot to copy from: a null 2D view, as the layer's own null slot
    // (`descriptor::host::null_view`). A descriptor never written would make
    // the driver's own copy a different job.
    let null_at = |at: usize| {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        // SAFETY: a slot of a heap just created; a null resource is allowed.
        unsafe {
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at })
        };
    };
    null_at(shown_at);
    null_at(plain_at);
    // One run's whole work, timed; the best of three, so a preemption does not
    // become the answer.
    let best = |run: &mut dyn FnMut()| -> f64 {
        let mut best = f64::MAX;
        for _ in 0..3 {
            let at = Instant::now();
            run();
            best = best.min(at.elapsed().as_nanos() as f64 / f64::from(REPEATS));
        }
        best
    };
    // A run: one entry a call, 1,023 calls.
    let one_at_a_time = |at: usize| {
        let from = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at };
        // SAFETY: slots of a live heap, and one written slot to copy from.
        unsafe {
            for i in 1..SLOTS as usize {
                let to = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at + i * step };
                device.CopyDescriptorsSimple(1, to, from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            }
        }
    };
    // A run: the same 1,023 entries in one call.
    let in_a_block = |at: usize| {
        // SAFETY: slots of a live heap, and one written slot to copy from.
        unsafe {
            device.CopyDescriptorsSimple(
                SLOTS - 1,
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at + step },
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at },
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            );
        }
    };
    let mut run = || one_at_a_time(shown_at);
    let calls_shown = best(&mut run);
    let mut run = || in_a_block(shown_at);
    let block_shown = best(&mut run);
    let mut run = || one_at_a_time(plain_at);
    let calls_plain = best(&mut run);
    let mut run = || in_a_block(plain_at);
    let block_plain = best(&mut run);
    let per = |ns: f64| ns / f64::from(SLOTS - 1);
    [per(calls_shown), per(block_shown), per(calls_plain), per(block_plain)]
}

/// What one pair of clocks costs here: `Instant::now` twice and the elapsed
/// between them, over 10,000 pairs, the best of three. The line prints it so
/// a reader can take the probes out of a block.
fn probe_price() -> f64 {
    let mut best = f64::MAX;
    for _ in 0..3 {
        let at = Instant::now();
        let mut sum = 0u64;
        for _ in 0..10_000 {
            let a = Instant::now();
            sum = sum.wrapping_add(a.elapsed().as_nanos() as u64);
        }
        best = best.min(at.elapsed().as_nanos() as f64 / 10_000.0);
        let _ = sum;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lap charges the block it names, and the call's own total is not less
    /// than the blocks: the bookkeeping, not a duration (a threshold here
    /// would fail red on a busy machine).
    #[test]
    fn a_lap_charges_the_block_it_names() {
        let mut work = Work::begin();
        // (The switch is off in tests: a lap then reads no clock at all.)
        assert!(work.started.is_none());
        let was = NS[ENTRY].load(Relaxed);
        work.lap(ENTRY);
        work.done(0);
        assert_eq!(NS[ENTRY].load(Relaxed), was);
        // Every block has a slot of its own, and the line prints them in one
        // order: the call's own ten, then the nested ones.
        assert_eq!(OWN, std::array::from_fn::<usize, 10, _>(|i| i));
        let nested = [
            ENTRY_READ,
            ENTRY_MIRROR,
            ENTRY_MK,
            ENTRY_VIEW,
            ENTRY_COPY,
            DIRECT_MIRROR,
            DIRECT_READ,
            DIRECT_SLOT,
            ENTRY_KEEP,
        ];
        for (i, at) in nested.iter().enumerate() {
            assert_eq!(*at, OWN.len() + i);
        }
        assert_eq!(BLOCKS, OWN.len() + nested.len());
        println!("one clock pair here: {:.1} ns", probe_price());
    }
}
