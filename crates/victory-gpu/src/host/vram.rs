//! The card's memory as the system accounts it, once a second, beside our own
//! account of what we hold of it (`VICTORY_VRAM=1`; off by default; diagnostics
//! builds only).
//!
//! Why: the layer's own memory has been the suspect for a card that is 98 %
//! busy while its memory bus is 3 % busy, and for dispatches whose time has
//! nothing to do with their work (18 groups, 3,890 µs). Two questions are
//! asked here, and only measured:
//!
//! - **Is the card's local budget overspent, and by how much?** The local
//!   group's budget, use and what is still free to reserve, and the same of
//!   the PC's memory shared with the card — where the system moves what does
//!   not fit on the card. Once a second, with the seconds spent over the
//!   budget and the most by which, so a run ends with a verdict rather than a
//!   series of samples.
//! - **What of ours is where?** Host copies of title memory, of textures,
//!   staging buffers, shaders and their translations (the PC's memory), and
//!   blocks of textures, copies of title memory and views (the card's), with
//!   what the system counts as committed beside them, so the classes can be
//!   added up against the process's own number.
//!
//! It changes nothing: every call is a query, `MakeResident` is one we make
//! anyway (its bytes and time are only noted), and the layer never calls
//! `Evict` — so the evictions counted here are always none, which is itself
//! part of the answer.
//!
//! The numbers that were already there: `Host::video_memory_groups` is the
//! same query the end-of-run memory line uses, and every class below is a
//! counter the memory line already prints once, at the end. This module is
//! only their timeline.

use super::*;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether the line is told (`VICTORY_VRAM=1` or `VICTORY_MEM_LEDGER=1`;
/// anything else, and it is not).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_VRAM") || crate::switch::on("VICTORY_MEM_LEDGER"))
}

/// Calls of `MakeResident` and their bytes, microseconds and longest; calls
/// whose bytes could not be named (a texture's size is not in its
/// description); and resources made asking to be not resident, since the
/// last line was told.
static RESIDENT: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Waits for new memory to be mapped into the card's address space (the
/// aside queue of [`resident::mapped`]) and their microseconds.
static MAPPED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A `MakeResident` of `object` came back, in `us` microseconds: noted with
/// the bytes its description names, when it names them.
pub(super) fn resident_returned(device: &ID3D12Device, object: &impl Interface, us: u64) {
    if !on() {
        return;
    }
    resident_called(us, pageable_bytes(device, object));
}

/// A `MakeResident` came back: `us` it took, and its bytes when the object's
/// description names them.
fn resident_called(us: u64, bytes: Option<u64>) {
    RESIDENT[0].fetch_add(1, Ordering::Relaxed);
    RESIDENT[2].fetch_add(us, Ordering::Relaxed);
    RESIDENT[3].fetch_max(us, Ordering::Relaxed);
    match bytes {
        Some(bytes) => {
            RESIDENT[1].fetch_add(bytes, Ordering::Relaxed);
        }
        None => {
            RESIDENT[4].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A resource or heap was made asking to be not resident
/// ([`resident::not_resident`]): the system maps it into the card's address
/// space later, and [`resident_returned`] waits for that.
pub(super) fn made_not_resident() {
    RESIDENT[5].fetch_add(1, Ordering::Relaxed);
}

/// The aside queue waited `us` for new memory to be mapped.
pub(super) fn mapped_waited(us: u64) {
    MAPPED[0].fetch_add(1, Ordering::Relaxed);
    MAPPED[1].fetch_add(us, Ordering::Relaxed);
}

/// With `VICTORY_RESIDENT_BATCH` (t29): the objects asked to be made resident
/// since the last flush (by kind: buffers, textures, heaps), the flushes
/// themselves, and the threads that asked and that flushed. Counts of what
/// already happened; nothing is changed here.
static BATCH: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static KIND: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static ASKED_ON: [std::sync::atomic::AtomicU32; 4] = [const { std::sync::atomic::AtomicU32::new(0) }; 4];
static ASKED_THREADS: AtomicU64 = AtomicU64::new(0);
static FLUSHED_ON: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A resource was made not resident and will go with the next submission's
/// flush, on the calling thread (which may not be the one that flushes).
pub(super) fn resident_pending(kind: usize) {
    BATCH[0].fetch_add(1, Ordering::Relaxed);
    KIND[kind.min(2)].fetch_add(1, Ordering::Relaxed);
    let id = super::thread_id();
    let n = ASKED_THREADS.load(Ordering::Relaxed) as usize;
    if ASKED_ON.iter().take(n).any(|slot| slot.load(Ordering::Relaxed) == id) {
        return;
    }
    if n < ASKED_ON.len() {
        ASKED_ON[n].store(id, Ordering::Relaxed);
        ASKED_THREADS.fetch_add(1, Ordering::Relaxed);
    }
}

/// One batched `MakeResident` made `objects` objects resident in `us`
/// microseconds, on the flushing thread.
pub(super) fn resident_batch(objects: usize, us: u64) {
    BATCH[1].fetch_add(1, Ordering::Relaxed);
    BATCH[2].fetch_add(objects as u64, Ordering::Relaxed);
    BATCH[3].fetch_add(us, Ordering::Relaxed);
    FLUSHED_ON.store(super::thread_id(), Ordering::Relaxed);
}

/// Seconds of a run and what the card's own memory did in them: how many
/// seconds its use was over its budget, the most bytes it was over, and the
/// range the budget itself moved in (the system lowers it when the PC's memory
/// gets short, and the layer reserves none).
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Budget {
    seconds: u64,
    over_seconds: u64,
    most_over: u64,
    most_used: u64,
    least_budget: u64,
    most_budget: u64,
}

impl Budget {
    /// A second with `budget` of the card's own memory and `used` of it in use.
    fn note(&mut self, budget: u64, used: u64) {
        self.seconds += 1;
        self.most_used = self.most_used.max(used);
        if budget == 0 {
            // The system did not answer: nothing is claimed of this second.
            return;
        }
        self.least_budget = if self.least_budget == 0 { budget } else { self.least_budget.min(budget) };
        self.most_budget = self.most_budget.max(budget);
        let over = used.saturating_sub(budget);
        if over > 0 {
            self.over_seconds += 1;
            self.most_over = self.most_over.max(over);
        }
    }

    /// Of these seconds, the share the use was over the budget in, in whole
    /// percent; and the most it was over, in bytes.
    fn over(&self) -> (u64, u64) {
        let pct = if self.seconds > 0 { 100 * self.over_seconds / self.seconds } else { 0 };
        (pct, self.most_over)
    }
}

/// The process's memory: bytes in it now and the most they ever were,
/// bytes committed, and pages faulted since it began.
fn process_memory() -> (u64, u64, u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a structure sized as the call is told.
    let told = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    if !told {
        return (0, 0, 0, 0);
    }
    (
        c.WorkingSetSize as u64,
        c.PeakWorkingSetSize as u64,
        c.PagefileUsage as u64,
        c.PageFaultCount as u64,
    )
}

/// What the card's memory did over the run so far (the timeline the line adds
/// up), and the pages faulted at the last line.
static BUDGET: Mutex<Budget> = Mutex::new(Budget {
    seconds: 0,
    over_seconds: 0,
    most_over: 0,
    most_used: 0,
    least_budget: 0,
    most_budget: 0,
});
static LAST_FAULTS: AtomicU64 = AtomicU64::new(0);
/// Lines told, so that the ledger is only told every fifth.
static LINES: AtomicU64 = AtomicU64::new(0);

/// The bytes of a pageable object when its description names them: a heap's
/// size, a buffer's width, a texture's allocation from the device (which is
/// what the system counts). `None`: nothing is asked of the device for it.
fn pageable_bytes(device: &ID3D12Device, object: &impl Interface) -> Option<u64> {
    if let Ok(heap) = object.cast::<ID3D12Heap>() {
        // SAFETY: a live heap of this device.
        return Some(unsafe { heap.GetDesc() }.SizeInBytes);
    }
    let resource = object.cast::<ID3D12Resource>().ok()?;
    // SAFETY: a live resource of this device; the query only reads its
    // description and asks the device how much memory it would take.
    let bytes = unsafe {
        let desc = resource.GetDesc();
        device.GetResourceAllocationInfo(0, &[desc]).SizeInBytes
    };
    (bytes > 0).then_some(bytes)
}

/// What one kind of our memory holds, in bytes, summed over the counters that
/// already exist for the run's memory line.
#[derive(Default, Clone, Copy, Debug)]
struct Ledger {
    /// Host (PC) memory, of ours.
    copies: u64,
    copies_count: u64,
    windows: u64,
    windows_count: u64,
    snapshots: u64,
    snapshots_count: u64,
    textures: u64,
    textures_count: u64,
    filled: u64,
    filled_count: u64,
    staging: u64,
    staging_count: u64,
    shaders: u64,
    shaders_count: u64,
    translations: u64,
    translations_count: u64,
    /// The card's memory, of ours.
    blocks: u64,
    blocks_free: u64,
    card_copies: u64,
    views: u64,
}

impl Ledger {
    /// Adds up what the layer holds now, from the counters the memory line
    /// prints once at the end of a run.
    fn now() -> Ledger {
        let copies = crate::shadow::memory();
        let staged = crate::texture::memory();
        let textures = crate::resource::census();
        let shaders = crate::pipeline::kept();
        let [blocks, _] = crate::pool::memory();
        let view = crate::descriptor::views_kept();
        Ledger {
            copies: copies[1],
            copies_count: copies[0],
            windows: copies[3],
            windows_count: copies[2],
            snapshots: copies[5],
            snapshots_count: copies[4],
            textures: textures[1] + textures[5],
            textures_count: textures[0] + textures[4],
            filled: textures[5],
            filled_count: textures[4],
            staging: staged[1],
            staging_count: staged[0],
            shaders: shaders[1],
            shaders_count: shaders[0],
            translations: shaders[3],
            translations_count: shaders[2],
            blocks: blocks << 20,
            blocks_free: crate::pool::texture_room(),
            card_copies: crate::shadow::live_span_bytes(),
            views: view[2],
        }
    }

    /// What of it is the PC's memory: the classes that are summed against the
    /// process's own committed bytes. (The blocks and the card copies are the
    /// card's, and the views' own bytes are small.)
    fn host_bytes(&self) -> u64 {
        self.copies + self.snapshots + self.textures + self.staging + self.shaders + self.translations
    }

    /// One line naming every class (bytes in MB, counts as counts).
    fn text(&self) -> String {
        format!(
            "in the PC's memory: host copies of title memory {:.0} MB in {} (of them windows outside buffers \
             {:.0} MB in {}), snapshot buffers kept {:.0} MB in {}; host copies of textures {:.0} MB in {} \
             (copies of textures the title fills {:.0} MB in {}); staging of textures {:.0} MB in {}; shaders \
             {:.0} MB in {} containers, their translations {:.0} MB in {}; on the card: blocks of textures \
             {:.0} MB ({:.0} MB of them free), our copies of title memory {:.0} MB, views kept {:.0} MB",
            mb(self.copies),
            self.copies_count,
            mb(self.windows),
            self.windows_count,
            mb(self.snapshots),
            self.snapshots_count,
            mb(self.textures),
            self.textures_count,
            mb(self.filled),
            self.filled_count,
            mb(self.staging),
            self.staging_count,
            mb(self.shaders),
            self.shaders_count,
            mb(self.translations),
            self.translations_count,
            mb(self.blocks),
            mb(self.blocks_free),
            mb(self.card_copies),
            mb(self.views),
        )
    }
}

/// Bytes in MB, to a tenth below a gigabyte and whole above it: the numbers a
/// memory question is answered with.
fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 20) as f64
}

/// A share of `of`, in whole percent.
fn share(part: u64, of: u64) -> u64 {
    if of == 0 { 0 } else { (u128::from(part) * 100 / u128::from(of)) as u64 }
}

/// The line: the card's memory, the process's, what of ours is where, and the
/// residency calls since the last line. Told once a second from the frame
/// line, after the per-pipeline line, so the two can be read together.
pub(super) fn line(frames: f64) {
    if !on() {
        return;
    }
    let groups = host().and_then(|h| h.video_memory_groups());
    let (working, peak, private, faults) = process_memory();
    let frames = frames.max(1.0);
    let count = |i: usize| RESIDENT[i].swap(0, Ordering::Relaxed);
    let calls = count(0);
    let bytes = count(1);
    let us = count(2);
    let longest = count(3);
    let unnamed = count(4);
    let not_resident = count(5);
    let maps = MAPPED[0].swap(0, Ordering::Relaxed);
    let map_us = MAPPED[1].swap(0, Ordering::Relaxed);
    let was = LAST_FAULTS.swap(faults, Ordering::Relaxed);
    let faulted = faults.saturating_sub(was);
    let seconds = crate::host::now_us() / 1_000_000;
    let (local, shared) = match groups {
        Some([local, shared]) => (local, shared),
        None => ([0; 4], [0; 4]),
    };
    {
        let mut budget = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        budget.note(local[0], local[1]);
    }
    let (over_pct, most_over) = {
        let budget = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        let (pct, most) = budget.over();
        (pct, most)
    };
    let (least, most_budget, most_used, seen) = {
        let budget = BUDGET.lock().unwrap_or_else(|e| e.into_inner());
        (budget.least_budget, budget.most_budget, budget.most_used, budget.seconds)
    };
    // With `VICTORY_RESIDENT_BATCH`: one call for all a submission brought,
    // and the threads that asked and that flushed.
    let (batches, batched_objects, batch_us) = if crate::host::resident_batch() {
        (BATCH[1].swap(0, Ordering::Relaxed), BATCH[2].swap(0, Ordering::Relaxed), BATCH[3].swap(0, Ordering::Relaxed))
    } else {
        (0, 0, 0)
    };
    let kinds = if crate::host::resident_batch() {
        (KIND[0].swap(0, Ordering::Relaxed), KIND[1].swap(0, Ordering::Relaxed), KIND[2].swap(0, Ordering::Relaxed))
    } else {
        (0, 0, 0)
    };
    let batched = if crate::host::resident_batch() {
        let asked: Vec<String> = ASKED_ON
            .iter()
            .take(ASKED_THREADS.load(Ordering::Relaxed) as usize)
            .map(|slot| slot.load(Ordering::Relaxed).to_string())
            .collect();
        format!(
            "; batched (VICTORY_RESIDENT_BATCH=1): {batches} MakeResident calls for {batched_objects} objects \
             ({objects_frame:.1} a frame; {} buffers, {} textures, {} heaps), {batch_us} µs ({batch_frame:.0} µs a frame), \
             asked on thread(s) {}, flushed on thread {}",
            kinds.0,
            kinds.1,
            kinds.2,
            asked.join(","),
            FLUSHED_ON.load(Ordering::Relaxed),
            objects_frame = batched_objects as f64 / frames,
            batch_frame = batch_us as f64 / frames,
        )
    } else {
        String::new()
    };
    tracing::info!(
        "VRAM at {seconds} s (VICTORY_VRAM=1): the card's own memory: budget {local_budget:.0} MB, in use \
         {local_used:.0} MB ({pct}% of it), {local_free:.0} MB could still be reserved, {local_res:.0} MB \
         reserved; the PC's memory shared with the card: budget {shared_budget:.0} MB, in use {shared_used:.0} MB \
         ({shared_pct}%); over the budget: {over_pct}% of the {seen} seconds the line ran, the most \
         {most_over:.0} MB over; the budget moved {least:.0}..{most_budget:.0} MB, the use \
         {most_used:.0} MB at the most; process: {working:.0} MB in memory (the most {peak:.0} MB), \
         {private:.0} MB committed, {faulted} pages faulted since the last line ({faults_frame:.0} a frame); \
         since the last line: {calls} MakeResident ({calls_frame:.1} a frame), {resident_mb:.0} MB in all, \
         {us} µs (the longest {longest} µs), {unnamed} of them whose size we did not ask; {not_resident} \
         resources made not resident; {maps} waits for new memory to be mapped, {map_us} µs; evictions by \
         us: 0 (the layer never calls Evict){batched}",
        pct = share(local[1], local[0]),
        local_budget = mb(local[0]),
        local_used = mb(local[1]),
        local_free = mb(local[2]),
        local_res = mb(local[3]),
        shared_budget = mb(shared[0]),
        shared_used = mb(shared[1]),
        shared_pct = share(shared[1], shared[0]),
        most_over = mb(most_over),
        most_used = mb(most_used),
        working = mb(working),
        peak = mb(peak),
        private = mb(private),
        faults_frame = faulted as f64 / frames,
        calls_frame = calls as f64 / frames,
        resident_mb = mb(bytes),
    );
    let n = LINES.fetch_add(1, Ordering::Relaxed);
    // Every half minute: the classes below are counted by walking what the
    // layer holds (every texture's host copy among them, some 67,000), which
    // costs a few milliseconds — not something to put in every second's
    // frame.
    if n.is_multiple_of(30) {
        let ledger = Ledger::now();
        tracing::info!(
            "VRAM ledger at {seconds} s, of ours ({} MB of the PC's memory in all): {}; the {:.0} MB committed \
             above is the process's, of which these are the classes we keep",
            mb(ledger.host_bytes()).round(),
            ledger.text(),
            mb(private)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Budget, share};

    /// A second over the budget counts once, and the most over is kept.
    #[test]
    fn a_budget_that_is_overspent_is_counted() {
        let mut budget = Budget::default();
        budget.note(1_000, 900);
        budget.note(1_000, 1_200);
        budget.note(1_000, 1_050);
        assert_eq!(budget.seconds, 3);
        assert_eq!(budget.over_seconds, 2);
        assert_eq!(budget.most_over, 200);
        assert_eq!(budget.most_used, 1_200);
        assert_eq!(budget.least_budget, 1_000);
        assert_eq!(budget.over(), (66, 200));
    }

    /// A budget that moved is named by its ends, and going under it later
    /// does not undo the seconds that were over.
    #[test]
    fn a_budget_that_moves_is_named_by_its_ends() {
        let mut budget = Budget::default();
        budget.note(2_000, 10);
        budget.note(1_500, 1_600);
        budget.note(1_500, 1_400);
        assert_eq!((budget.least_budget, budget.most_budget), (1_500, 2_000));
        assert_eq!(budget.over_seconds, 1);
        assert_eq!(budget.over(), (33, 100));
    }

    /// A second the system does not answer for (no adapter, a failed query)
    /// claims nothing but is still a second.
    #[test]
    fn a_second_without_a_budget_claims_nothing() {
        let mut budget = Budget::default();
        budget.note(0, 5_000);
        assert_eq!(budget.seconds, 1);
        assert_eq!(budget.over_seconds, 0);
        assert_eq!((budget.least_budget, budget.most_budget), (0, 0));
        assert_eq!(budget.over(), (0, 0));
        budget.note(4_000, 5_000);
        assert_eq!(budget.over(), (50, 1_000));
    }

    #[test]
    fn a_share_of_nothing_is_nothing() {
        assert_eq!(share(10, 0), 0);
        assert_eq!(share(0, 10), 0);
        assert_eq!(share(10, 10), 100);
        assert_eq!(share(1, 3), 33);
    }
}
