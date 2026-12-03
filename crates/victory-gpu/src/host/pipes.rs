//! Per-pipeline time on the card (`VICTORY_GPU_PIPES=1`, diagnostics builds).
//!
//! `VICTORY_GPU_TIMING` reports how long a submission ran on the card and
//! which pipelines it bound, as one number: it cannot say which pipeline the
//! milliseconds went to. Here a host list writes a card timestamp at every
//! change of the pipeline state it has bound, and one just before it closes,
//! so the time between two changes is what the card spent under the pipeline
//! bound between them. A dispatch or a draw recorded under a run is counted
//! in it with its size, so one pipeline gets its milliseconds, its
//! dispatches and their average size together.
//!
//! Nothing is made and no timestamp is asked for unless the switch is on.
//! The numbers go to the frame line every second (`docs/victory2/gpu-why.md`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicU64;

use super::*;

/// Whether pipeline runs are timed: `VICTORY_GPU_PIPES=1` (`0` or unset:
/// not), read once.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GPU_PIPES"))
}

/// Timestamps in a list's heap: 64 KiB of read-back memory for a list that
/// binds a pipeline. Runs past them are counted, not timed.
const SLOTS: u32 = 8192;

/// A run with no timestamp (the heap is full).
const UNTIMED: u32 = u32::MAX;

/// One bound pipeline state and what was recorded under it, until the next
/// one (or the list's close).
struct Run {
    /// The slot of its start timestamp, [`UNTIMED`] when the heap is full.
    slot: u32,
    /// The shaders it runs, as pipelines are named elsewhere
    /// (`[compute 058b0f6379a8e312]`, `[vertex …, pixel …]`).
    name: String,
    /// A compute pipeline (else graphics).
    compute: bool,
    /// The host pipeline state: two render states of one shader set differ
    /// here, and `Sum::states` counts them.
    pso: usize,
    /// Dispatches or draws recorded under it, and their size: groups for a
    /// compute pipeline, indices or vertices times instances for a draw.
    works: u64,
    units: u64,
}

/// What a list has recorded since it was last read.
struct Recorded {
    runs: Vec<Run>,
    /// The slot the next timestamp gets.
    next: u32,
    /// The slot of the close's timestamp, [`UNTIMED`] where the heap filled.
    close: u32,
    /// Runs that asked for a timestamp when there was none.
    past: u64,
}

impl Recorded {
    fn new() -> Recorded {
        Recorded {
            runs: Vec::new(),
            next: 0,
            close: UNTIMED,
            past: 0,
        }
    }
}

/// A list's timestamps and where they are read back.
pub(super) struct Pipes {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    recorded: Mutex<Recorded>,
}

// SAFETY: free-threaded D3D12 objects, and what is recorded behind a lock.
unsafe impl Send for Pipes {}

/// One pipeline's numbers since the last frame line.
#[derive(Default)]
struct Sum {
    /// It is a compute pipeline (else graphics).
    compute: bool,
    /// The pipeline states seen under these shaders: one shader set with two
    /// render states is one line naming two.
    states: HashSet<usize>,
    /// The runs it was bound for, the dispatches or draws in them, the size
    /// of those, the milliseconds the card spent in them, the longest one.
    runs: u64,
    works: u64,
    units: u64,
    ms: f64,
    longest: f64,
}

/// The pipelines the card ran since the last frame line, by name.
static BY_PIPE: Mutex<Option<HashMap<String, Sum>>> = Mutex::new(None);
/// Pipeline switches (binds of a pipeline state that differs from the one
/// bound) since the last frame line.
static SWITCHES: AtomicU64 = AtomicU64::new(0);
/// The title's barrier calls, its barrier groups, and the state transitions
/// our own commands record for it, since the last frame line.
static BARRIERS: AtomicU64 = AtomicU64::new(0);
static GROUPS: AtomicU64 = AtomicU64::new(0);
static TRANSITIONS: AtomicU64 = AtomicU64::new(0);
/// The card's time over the submissions, microseconds.
static CARD_US: AtomicU64 = AtomicU64::new(0);
/// Runs recorded past a list's timestamps since the last frame line.
static PAST: AtomicU64 = AtomicU64::new(0);

/// Makes a list's heap and read-back buffer.
fn make() -> Option<Pipes> {
    let device = &host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(SLOTS) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: SLOTS,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(
                &readback,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )
            .ok()?;
    }
    Some(Pipes {
        heap: heap?,
        back: back?,
        recorded: Mutex::new(Recorded::new()),
    })
}

/// The list's timestamps, if they are asked for.
fn of(list: &HostList) -> Option<&Pipes> {
    if !on() {
        return None;
    }
    list.pipes
        .get_or_init(|| {
            let made = make();
            if made.is_none() {
                tracing::warn!("no timestamps for the pipeline line (VICTORY_GPU_PIPES)");
            }
            made
        })
        .as_ref()
}

/// The pipeline state `pso`, whose shaders `name` names, is bound in `list`
/// now: a timestamp starts the run it gets.
pub(super) fn bound(list: &HostList, name: &str, pso: usize) {
    let Some(pipes) = of(list) else {
        return;
    };
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    let slot = recorded.next;
    let timed = slot < SLOTS;
    if timed {
        // SAFETY: an open list and our query heap.
        unsafe {
            list.list
                .EndQuery(&pipes.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot)
        };
        recorded.next += 1;
    } else {
        recorded.past += 1;
    }
    recorded.runs.push(Run {
        slot: if timed { slot } else { UNTIMED },
        compute: name.starts_with("[compute"),
        name: name.to_owned(),
        pso,
        works: 0,
        units: 0,
    });
}

/// A dispatch or a draw of `units` was recorded in `list` under the pipeline
/// bound last.
pub(crate) fn work(list: &HostList, units: u64) {
    let Some(pipes) = of(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(run) = recorded.runs.last_mut() {
        run.works += 1;
        run.units = run.units.saturating_add(units);
    }
}

/// The list is about to close: the last run's end timestamp, and the read of
/// all of them.
pub(super) fn close(list: &HostList) {
    let Some(pipes) = of(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    if recorded.next == 0 {
        return;
    }
    // SAFETY: an open list, our query heap and read-back buffer.
    unsafe {
        if recorded.next < SLOTS {
            list.list
                .EndQuery(&pipes.heap, D3D12_QUERY_TYPE_TIMESTAMP, recorded.next);
            recorded.close = recorded.next;
            recorded.next += 1;
        }
        list.list.ResolveQueryData(
            &pipes.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            0,
            recorded.next,
            &pipes.back,
            0,
        );
    }
}

/// The list was reset: what it recorded is done with (read, or never sent).
pub(super) fn reset(list: &HostList) {
    if let Some(Some(pipes)) = list.pipes.get() {
        *pipes.recorded.lock().unwrap_or_else(|e| e.into_inner()) = Recorded::new();
    }
}

/// A batch of timestamps read back from a list.
fn stamps(pipes: &Pipes, count: u32) -> Vec<u64> {
    let mut data = std::ptr::null_mut();
    let range = D3D12_RANGE {
        Begin: 0,
        End: count as usize * 8,
    };
    // SAFETY: a read-back buffer the finished list resolved into.
    unsafe {
        if pipes.back.Map(0, Some(&range), Some(&mut data)).is_err() {
            return Vec::new();
        }
        let read = std::slice::from_raw_parts(data.cast::<u64>(), count as usize).to_vec();
        pipes.back.Unmap(0, None);
        read
    }
}

/// The list was submitted and waited for: its runs go to the sums.
pub(super) fn read(list: &HostList) {
    let Some(pipes) = of(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    if recorded.runs.is_empty() {
        return;
    }
    let ticks = stamps(pipes, recorded.next);
    // SAFETY: a plain query on a live queue.
    let frequency = host()
        .and_then(|h| unsafe { h.queue.GetTimestampFrequency() }.ok())
        .unwrap_or(0) as f64
        / 1e3;
    let mut by = BY_PIPE.lock().unwrap_or_else(|e| e.into_inner());
    let by = by.get_or_insert_with(HashMap::new);
    PAST.fetch_add(recorded.past, Ordering::Relaxed);
    for (i, run) in recorded.runs.iter().enumerate() {
        let end = match recorded.runs.get(i + 1) {
            Some(next) if next.slot != UNTIMED => next.slot,
            _ => recorded.close,
        };
        let ms = match (ticks.get(end as usize), ticks.get(run.slot as usize)) {
            (Some(&end), Some(&start)) if frequency > 0.0 => {
                end.saturating_sub(start) as f64 / frequency
            }
            _ => 0.0,
        };
        let sum = by.entry(run.name.clone()).or_insert_with(|| Sum {
            compute: run.compute,
            ..Sum::default()
        });
        sum.states.insert(run.pso);
        sum.runs += 1;
        sum.works += run.works;
        sum.units = sum.units.saturating_add(run.units);
        sum.ms += ms;
        sum.longest = sum.longest.max(ms);
    }
    *recorded = Recorded::new();
}

/// The card's time over `us` for a submission: the denominator the pipeline
/// line gives each pipeline's share of.
pub(super) fn card_us(us: u64) {
    CARD_US.fetch_add(us, Ordering::Relaxed);
}

/// A barrier of the title's, one of its barrier groups, or a state
/// transition our own commands record: counted for [`line`].
pub(crate) fn barrier() {
    BARRIERS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn group() {
    GROUPS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn transition() {
    TRANSITIONS.fetch_add(1, Ordering::Relaxed);
}

/// Where a count of dispatches or draws over the frames of the line falls.
fn bucket(per_frame: f64) -> usize {
    match per_frame {
        n if n >= 1000.0 => 0,
        n if n >= 100.0 => 1,
        n if n >= 10.0 => 2,
        n if n >= 2.0 => 3,
        _ => 4,
    }
}

/// The pipeline line: which pipelines the card's time went to over the
/// frames since the last line, and the structural numbers around them.
pub(super) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let Some(by) = BY_PIPE.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let card = CARD_US.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
    let switches = SWITCHES.swap(0, Ordering::Relaxed) as f64 / frames;
    let barriers = BARRIERS.swap(0, Ordering::Relaxed) as f64 / frames;
    let groups = GROUPS.swap(0, Ordering::Relaxed) as f64 / frames;
    let transitions = TRANSITIONS.swap(0, Ordering::Relaxed) as f64 / frames;
    let past = PAST.swap(0, Ordering::Relaxed);
    let mut pipes: Vec<(String, Sum)> = by.into_iter().collect();
    pipes.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms));
    // Everything below is per frame, as the card's own total is.
    let timed: f64 = pipes.iter().map(|(_, s)| s.ms).sum::<f64>() / frames;
    let share = |ms: f64, of: f64| if of > 0.0 { 100.0 * ms / of } else { 0.0 };
    tracing::info!(
        "pipelines on the card per frame (VICTORY_GPU_PIPES): {timed:.1} ms timed of the card's {card:.1} ms \
         ({of_card:.0}%); {switches:.0} pipeline switches (binds) a frame; the title's barriers {barriers:.0} \
         calls and {groups:.0} groups, {transitions:.0} state transitions of ours; {past} runs had no timestamp",
        of_card = share(timed, card),
    );
    for (i, (name, s)) in pipes.iter().enumerate().take(10) {
        let ms = s.ms / frames;
        let works = s.works as f64 / frames;
        let runs = s.runs as f64 / frames;
        let kind = if s.compute { "compute" } else { "vertex+pixel" };
        let states = match s.states.len() {
            1 => String::new(),
            n => format!(", {n} pipeline states"),
        };
        tracing::info!(
            "  #{n} {ms:.2} ms a frame: {of_card:.0}% of the card, {of_timed:.0}% of the timed runs; {works:.0} \
             {what} in {runs:.0} runs ({each_run:.1} a run), {each:.4} ms each, {piece:.0} a piece; {kind}{states}; \
             {name}",
            n = i + 1,
            of_card = share(ms, card),
            of_timed = share(ms, timed),
            works = works,
            what = if s.compute { "dispatches" } else { "draws" },
            runs = runs,
            each_run = works / runs.max(1.0),
            each = if s.works > 0 { s.ms / s.works as f64 } else { 0.0 },
            piece = s.units as f64 / s.works.max(1) as f64,
        );
    }
    // Whether the work of one pipeline is in many pieces or in few.
    let mut dist = [0u32; 5];
    for (_, s) in &pipes {
        dist[bucket(s.works as f64 / frames)] += 1;
    }
    tracing::info!(
        "  one pipeline's dispatches or draws a frame, {} pipelines in all: {} at 1,000 or more, {} at 100-999, \
         {} at 10-99, {} at 2-9, {} at 1",
        pipes.len(),
        dist[0],
        dist[1],
        dist[2],
        dist[3],
        dist[4],
    );
    let longest: (f64, &str) = pipes
        .iter()
        .map(|(name, s)| (s.longest, name.as_str()))
        .fold((0.0, ""), |a, b| if b.0 > a.0 { b } else { a });
    if longest.0 > 0.0 {
        tracing::info!("  the longest run of one pipeline {:.2} ms: {}", longest.0, longest.1);
    }
}

#[cfg(test)]
mod tests {
    use super::bucket;

    /// The distribution line's buckets, at both sides of every edge.
    #[test]
    fn a_pipelines_dispatches_fall_into_a_bucket() {
        assert_eq!(bucket(0.0), 4);
        assert_eq!(bucket(1.0), 4);
        assert_eq!(bucket(1.9), 4);
        assert_eq!(bucket(2.0), 3);
        assert_eq!(bucket(9.9), 3);
        assert_eq!(bucket(10.0), 2);
        assert_eq!(bucket(99.0), 2);
        assert_eq!(bucket(100.0), 1);
        assert_eq!(bucket(999.0), 1);
        assert_eq!(bucket(1000.0), 0);
    }
}

