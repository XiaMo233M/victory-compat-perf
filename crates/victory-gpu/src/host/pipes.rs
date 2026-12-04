//! Per-pipeline time on the card, and the card's time around the pipelines
//! (`VICTORY_GPU_PIPES=1`, diagnostics builds).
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
//! The runs are not all of the card's time, and a run is not all of its
//! pipeline: the title's barriers, its barrier groups, its pipeline syncs,
//! the state transitions our commands record for it, its clears, resolves
//! and copies are timestamped two a stretch as well, so a run's milliseconds
//! come apart into the pipeline's own work and what was recorded between
//! them. Two timestamps stand around a whole list too (its first command and
//! its close), so the card's time that is in no run at all — our own lists of
//! copies, steps and uploads, the commands before a list's first bind, and
//! the submission's own overhead — is measured, not inferred.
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

/// The pipeline whose dispatch is repeated once (`VICTORY_REPEAT_PIPELINE`,
/// a 16-hex hash, **off by default**): the cold-cache test. The second
/// dispatch writes what the first one wrote, so a run with this on is for
/// timing only -- it is not a picture.
fn repeat_want() -> Option<&'static str> {
    static WANT: OnceLock<Option<String>> = OnceLock::new();
    WANT.get_or_init(|| {
        let value = std::env::var("VICTORY_REPEAT_PIPELINE").ok()?;
        let value = value.trim().to_ascii_lowercase();
        (value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit())).then_some(value)
    })
    .as_deref()
}

/// Whether `name` (a run's pipeline name) is the one to repeat.
pub(crate) fn repeat_this(name: &str) -> bool {
    repeat_want().is_some_and(|want| name.contains(want))
}

/// Whether a run that holds one draw or dispatch is split into its two
/// halves: `VICTORY_PIPE_FIRST=1` with `VICTORY_GPU_PIPES=1`, read once,
/// **off by default**. One more timestamp a run (a list's heap has room: a
/// list runs about five), so the half before a run's first work and the half
/// after it come apart.
fn first_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on() && crate::switch::on("VICTORY_PIPE_FIRST"))
}

/// Timestamps in a list's heap: 64 KiB of read-back memory for a list that
/// binds a pipeline. Runs past them are counted, not timed.
const SLOTS: u32 = 8192;

/// A slot that was never taken (the heap is full, or the list had no
/// timestamps at all).
const UNTIMED: u32 = u32::MAX;

/// The run a stretch of commands does not fall under: it was recorded before
/// the list's first bind.
const NO_RUN: u32 = u32::MAX;

/// A stretch of the card's work between two timestamps that is not a draw or
/// a dispatch: what a run's milliseconds hold besides its own work, and what
/// a list does before it binds a pipeline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Op {
    /// The title's `ResourceBarrier` calls.
    Barrier,
    /// Its barrier groups.
    Group,
    /// Its pipeline syncs: a wait and cache flushes at the top or bottom of
    /// the pipe.
    Sync,
    /// The state transitions our commands record for its textures.
    Transition,
    /// Render target and depth clears.
    Clear,
    /// Resolves.
    Resolve,
    /// Copies on the card.
    Copy,
}

/// How many kinds of [`Op`] there are.
const OPS: usize = 7;

impl Op {
    const ALL: [Op; OPS] = [
        Op::Group,
        Op::Barrier,
        Op::Sync,
        Op::Transition,
        Op::Clear,
        Op::Resolve,
        Op::Copy,
    ];

    fn at(self) -> usize {
        self as usize
    }

    /// What it is called on a line.
    fn name(self) -> &'static str {
        match self {
            Op::Barrier => "the title's ResourceBarrier calls",
            Op::Group => "barrier groups",
            Op::Sync => "the title's pipeline syncs",
            Op::Transition => "state transitions of ours",
            Op::Clear => "clears",
            Op::Resolve => "resolves",
            Op::Copy => "copies",
        }
    }
}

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
    /// The slot of the timestamp after its first work, taken only under
    /// `VICTORY_PIPE_FIRST`; [`UNTIMED`] otherwise. It is the line between
    /// the pipeline switch's set-up and the work itself.
    first: u32,
}

/// A stretch of commands recorded between two timestamps: a barrier, a
/// clear, a copy. `slot` and `slot + 1` are its two timestamps.
struct Span {
    slot: u32,
    op: Op,
    /// The run it falls under, [`NO_RUN`] before the list's first bind.
    run: u32,
}

/// What a list has recorded since it was last read.
struct Recorded {
    /// The slot of the timestamp before its first command, [`UNTIMED`] when
    /// there is none.
    open: u32,
    runs: Vec<Run>,
    spans: Vec<Span>,
    /// The slot the next timestamp gets.
    next: u32,
    /// The slot of the close's timestamp, [`UNTIMED`] where the heap filled.
    close: u32,
    /// Runs that asked for a timestamp when there was none.
    past: u64,
    /// The last tick read of this list: a cycle that was never sent leaves
    /// the one before it in the read-back buffer, and its ticks are no later
    /// than this.
    last: u64,
}

impl Recorded {
    fn new() -> Recorded {
        Recorded {
            open: UNTIMED,
            runs: Vec::new(),
            spans: Vec::new(),
            next: 0,
            close: UNTIMED,
            past: 0,
            last: 0,
        }
    }

    /// The same, but what was read of the list before is kept.
    fn restart(&self) -> Recorded {
        Recorded { last: self.last, ..Recorded::new() }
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
    /// of those, the milliseconds the card spent in them, and of those the
    /// ones the pipeline's own work took.
    runs: u64,
    works: u64,
    units: u64,
    ms: f64,
    own: f64,
    /// The longest of its runs.
    longest: f64,
    /// What was recorded between its runs, by kind: the barrier groups that
    /// follow a run of this pipeline.
    inside: [f64; OPS],
}

/// The runs of a size, and theirs.
#[derive(Default, Clone, Copy)]
struct Bucket {
    runs: u64,
    works: u64,
    ms: f64,
    own: f64,
}

/// The microseconds a single-work run's two halves fall in: the edge each
/// sample is under, so a median and a p90 come out of the same count.
const EDGES: [f64; 12] =
    [5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 60.0, 100.0, 200.0, 500.0, f64::INFINITY];

/// The band a stretch of microseconds falls in.
fn band(us: f64) -> usize {
    EDGES.iter().position(|edge| us < *edge).unwrap_or(EDGES.len() - 1)
}

/// The edge the `q`-th sample of `n` falls under: the quantile, to the band
/// the histogram can tell.
fn edge_at(counts: &[u64; EDGES.len()], n: u64, q: f64) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let want = (n as f64 * q).ceil().max(1.0) as u64;
    let mut seen = 0;
    for (i, count) in counts.iter().enumerate() {
        seen += count;
        if seen >= want {
            return EDGES[i];
        }
    }
    EDGES[EDGES.len() - 1]
}

/// A single-work run's two halves, by band: what the card spent from the
/// bind to the work, and from there to the next bind.
#[derive(Default)]
struct Split {
    n: u64,
    before: [u64; EDGES.len()],
    after: [u64; EDGES.len()],
    before_us: f64,
    after_us: f64,
}

impl Split {
    fn add(&mut self, before: f64, after: f64) {
        self.n += 1;
        self.before[band(before)] += 1;
        self.after[band(after)] += 1;
        self.before_us += before;
        self.after_us += after;
    }
}

/// A kind of stretch: how many, their milliseconds, and the part of either
/// that falls inside a run.
#[derive(Default, Clone, Copy)]
struct OpTime {
    n: u64,
    ms: f64,
    in_run_n: u64,
    in_run_ms: f64,
}

/// What one list's timestamps say.
struct Tally {
    /// Milliseconds from its first timestamp to its last, when it took both.
    span_ms: Option<f64>,
    /// Per run: its window, its own work, and what was recorded inside it.
    runs: Vec<RunTime>,
    /// Per kind of stretch.
    ops: [OpTime; OPS],
    /// Milliseconds before the first bind that no counted stretch covers.
    head_ms: f64,
    /// The runs of the pipeline `VICTORY_REPEAT_PIPELINE` names: the time to
    /// its first work and after it, in milliseconds.
    repeat: Vec<(f64, f64)>,
    past: u64,
}

/// One run's milliseconds.
#[derive(Default, Clone, Copy)]
struct RunTime {
    /// From its start timestamp to the next run's (or the close).
    window_ms: f64,
    /// From its start to the timestamp after its first work, when that was
    /// taken (`VICTORY_PIPE_FIRST`); negative when it was not.
    first_ms: f64,
    /// The same without what was recorded between them.
    own_ms: f64,
    /// What was recorded inside it, by kind.
    inside: [f64; OPS],
}

impl Default for Tally {
    fn default() -> Tally {
        Tally {
            span_ms: None,
            runs: Vec::new(),
            ops: [OpTime::default(); OPS],
            head_ms: 0.0,
            repeat: Vec::new(),
            past: 0,
        }
    }
}

/// What the lists read since the last frame line say.
struct Seen {
    by_pipe: HashMap<String, Sum>,
    buckets: [Bucket; 6],
    ops: [OpTime; OPS],
    /// The runs no draw or dispatch was recorded under, by pipeline: ours
    /// (a pass the host records itself) or the title's indirect ones.
    unnamed: HashMap<String, (u64, f64)>,
    /// The single-work runs' two halves (`VICTORY_PIPE_FIRST`).
    split: Split,
    /// The same two halves a pipeline at a time: its runs, the microseconds
    /// from its bind to its first work (what our recording puts there) and from
    /// there to the next bind (the work itself). `t28`.
    split_by_pipe: HashMap<String, (u64, f64, f64)>,
    /// The repeated pipeline's runs: to its first work and after it.
    repeat: Vec<(f64, f64)>,
    /// Lists that bound a pipeline: how many, their milliseconds, and the
    /// part of each that is before its first bind.
    with_runs: (u64, f64, f64),
    /// Lists that bound none: our own copies, steps, uploads, twins.
    without_runs: (u64, f64),
    past: u64,
}

impl Default for Seen {
    fn default() -> Seen {
        Seen {
            by_pipe: HashMap::new(),
            buckets: [Bucket::default(); 6],
            ops: [OpTime::default(); OPS],
            unnamed: HashMap::new(),
            split: Split::default(),
            split_by_pipe: HashMap::new(),
            repeat: Vec::new(),
            with_runs: (0, 0.0, 0.0),
            without_runs: (0, 0.0),
            past: 0,
        }
    }
}

impl Seen {
    fn add(&mut self, t: &Tally, runs: &[Run]) {
        self.past += t.past;
        self.repeat.extend_from_slice(&t.repeat);
        if runs.is_empty() {
            // A list that binds no pipeline is all of it our own work (its
            // copies, steps, uploads): its span is the whole of it, and what
            // it recorded is not counted twice.
            if let Some(span) = t.span_ms {
                self.without_runs.0 += 1;
                self.without_runs.1 += span;
            }
            return;
        }
        if let Some(span) = t.span_ms {
            self.with_runs.0 += 1;
            self.with_runs.1 += span;
            self.with_runs.2 += t.head_ms;
        }
        for (i, op) in t.ops.iter().enumerate() {
            let sum = &mut self.ops[i];
            sum.n += op.n;
            sum.ms += op.ms;
            sum.in_run_n += op.in_run_n;
            sum.in_run_ms += op.in_run_ms;
        }
        for (run, time) in runs.iter().zip(&t.runs) {
            let sum = self
                .by_pipe
                .entry(run.name.clone())
                .or_insert_with(|| Sum { compute: run.compute, ..Sum::default() });
            sum.states.insert(run.pso);
            sum.runs += 1;
            sum.works += run.works;
            sum.units = sum.units.saturating_add(run.units);
            sum.ms += time.window_ms;
            sum.own += time.own_ms;
            sum.longest = sum.longest.max(time.window_ms);
            for (i, ms) in time.inside.iter().enumerate() {
                sum.inside[i] += ms;
            }
            let bucket = &mut self.buckets[bucket_of(run.works)];
            bucket.runs += 1;
            bucket.works += run.works;
            bucket.ms += time.window_ms;
            bucket.own += time.own_ms;
            if run.works == 1 && time.first_ms >= 0.0 {
                let before = time.first_ms;
                let after = (time.own_ms - before).max(0.0);
                self.split.add(before * 1e3, after * 1e3);
                let one = self.split_by_pipe.entry(run.name.clone()).or_insert((0, 0.0, 0.0));
                one.0 += 1;
                one.1 += before;
                one.2 += after;
            }
            if run.works == 0 {
                let named = self.unnamed.entry(run.name.clone()).or_insert((0, 0.0));
                named.0 += 1;
                named.1 += time.window_ms;
            }
        }
    }
}
/// The pipelines the card ran since the last frame line, by name.
static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
/// Pipeline switches (binds of a pipeline state that differs from the one
/// bound) since the last frame line.
static SWITCHES: AtomicU64 = AtomicU64::new(0);
/// The card's time over the submissions, microseconds.
static CARD_US: AtomicU64 = AtomicU64::new(0);
/// The submissions they were, since the last frame line.
static SUBMITS: AtomicU64 = AtomicU64::new(0);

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

/// The list's timestamps, if they are asked for and it has them already.
fn made(list: &HostList) -> Option<&Pipes> {
    if !on() {
        return None;
    }
    list.pipes.get()?.as_ref()
}

/// The list's timestamps, made the first time anything is recorded.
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

/// Takes the next timestamp of `list` for `recorded`.
fn stamp(list: &HostList, pipes: &Pipes, recorded: &mut Recorded) -> Option<u32> {
    if recorded.next >= SLOTS {
        return None;
    }
    let slot = recorded.next;
    // SAFETY: an open list and our query heap.
    unsafe {
        list.list
            .EndQuery(&pipes.heap, D3D12_QUERY_TYPE_TIMESTAMP, slot)
    };
    recorded.next += 1;
    Some(slot)
}

/// The list was reset and this is its first command: the timestamp a span of
/// the whole list starts from.
pub(crate) fn opening(list: &HostList) {
    let Some(pipes) = of(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    let slot = stamp(list, pipes, &mut recorded);
    recorded.open = slot.unwrap_or(UNTIMED);
}

/// The pipeline state `pso`, whose shaders `name` names, is bound in `list`
/// now: a timestamp starts the run it gets.
pub(super) fn bound(list: &HostList, name: &str, pso: usize) {
    let Some(pipes) = of(list) else {
        return;
    };
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    let slot = stamp(list, pipes, &mut recorded);
    if slot.is_none() {
        recorded.past += 1;
    }
    recorded.runs.push(Run {
        slot: slot.unwrap_or(UNTIMED),
        compute: name.starts_with("[compute"),
        name: name.to_owned(),
        pso,
        works: 0,
        units: 0,
        first: UNTIMED,
    });
}

/// A dispatch or a draw of `units` was recorded in `list` under the pipeline
/// bound last.
pub(crate) fn work(list: &HostList, units: u64) {
    let Some(pipes) = made(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    // The work is recorded by now, so a timestamp here falls after it: the
    // run's first work and the set-up before it come apart (VICTORY_PIPE_FIRST).
    let want = first_on()
        && recorded
            .runs
            .last()
            .is_some_and(|run| run.works == 0 && run.first == UNTIMED);
    let first = if want { stamp(list, pipes, &mut recorded) } else { None };
    if let Some(run) = recorded.runs.last_mut() {
        if let Some(slot) = first {
            run.first = slot;
        }
        run.works += 1;
        run.units = run.units.saturating_add(units);
    }
}

/// The commands `f` records are a stretch of their own: one timestamp before
/// them and one after, so the milliseconds they cost the card come apart
/// from the run they fall under.
pub(crate) fn op<T>(list: &HostList, op: Op, f: impl FnOnce() -> T) -> T {
    let Some(pipes) = of(list) else {
        return f();
    };
    let (start, run) = {
        let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
        let run = match recorded.runs.len() {
            0 => NO_RUN,
            n => n as u32 - 1,
        };
        match stamp(list, pipes, &mut recorded) {
            Some(slot) => (slot, run),
            // The heap is full: the commands are recorded, not timed.
            None => return f(),
        }
    };
    let out = f();
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    if stamp(list, pipes, &mut recorded).is_some() {
        recorded.spans.push(Span { slot: start, op, run });
    }
    out
}

/// The list is about to close: the last run's end timestamp, and the read of
/// all of them.
pub(super) fn close(list: &HostList) {
    let Some(pipes) = made(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    if recorded.next == 0 {
        return;
    }
    let last = stamp(list, pipes, &mut recorded);
    if let Some(slot) = last {
        recorded.close = slot;
    }
    let count = recorded.next;
    // SAFETY: an open list, our query heap and read-back buffer.
    unsafe {
        list.list.ResolveQueryData(
            &pipes.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            0,
            count,
            &pipes.back,
            0,
        );
    }
}

/// The list was reset: what it recorded is done with (read, or never sent).
pub(super) fn reset(list: &HostList) {
    if let Some(Some(pipes)) = list.pipes.get() {
        let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
        *recorded = recorded.restart();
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

/// What a list's timestamps say (pure, for the tests).
fn tally(ticks: &[u64], frequency: f64, recorded: &Recorded) -> Tally {
    let mut t = Tally { past: recorded.past, ..Tally::default() };
    if frequency <= 0.0 || ticks.is_empty() {
        return t;
    }
    let ms = |from: u32, to: u32| -> Option<f64> {
        if from == UNTIMED || to == UNTIMED {
            return None;
        }
        let a = *ticks.get(from as usize)?;
        let b = *ticks.get(to as usize)?;
        Some(b.saturating_sub(a) as f64 / frequency)
    };
    // The runs first: each lasts until the next one starts, or the close.
    for (i, run) in recorded.runs.iter().enumerate() {
        let end = match recorded.runs.get(i + 1) {
            Some(next) => next.slot,
            None => recorded.close,
        };
        let window_ms = ms(run.slot, end).unwrap_or(0.0);
        // The stamp after a run's first work is only believed when it falls
        // inside the run's own window: the slots are one ring shared by every
        // list of a submission, and a stamp read a cycle late belongs to
        // another run (t28: whole classes of pipelines came out with "before
        // the work" longer than the run, and 0 after it). Runs that fail the
        // check are counted as untimed — fewer samples, none wrong.
        let first_ms = match ms(run.slot, run.first) {
            Some(before) if run.first != UNTIMED && run.first > run.slot && before <= window_ms => before,
            _ => -1.0,
        };
        t.runs.push(RunTime { window_ms, first_ms, own_ms: window_ms, inside: [0.0; OPS] });
        if let Some(want) = repeat_want()
            && run.name.contains(want)
            && run.first != UNTIMED
        {
            t.repeat.push((first_ms.max(0.0), (window_ms - first_ms).max(0.0)));
        }
    }
    // Then what was recorded between them, which a run's own time gives up.
    for span in &recorded.spans {
        let Some(span_ms) = ms(span.slot, span.slot + 1) else {
            continue;
        };
        let op = &mut t.ops[span.op.at()];
        op.n += 1;
        op.ms += span_ms;
        if span.run == NO_RUN {
            continue;
        }
        op.in_run_n += 1;
        op.in_run_ms += span_ms;
        if let Some(run) = t.runs.get_mut(span.run as usize) {
            run.own_ms -= span_ms;
            run.inside[span.op.at()] += span_ms;
        }
    }
    // The list as a whole, and the part of it before the first bind that no
    // counted stretch covers. With no list timestamp the first thing it
    // recorded stands in.
    let start = match (recorded.open, recorded.runs.first(), recorded.spans.first()) {
        (open, _, _) if open != UNTIMED => open,
        (_, Some(run), _) => run.slot,
        (_, None, Some(span)) => span.slot,
        _ => UNTIMED,
    };
    t.span_ms = ms(start, recorded.close);
    if let Some(first) = recorded.runs.first() {
        let before: f64 = recorded
            .spans
            .iter()
            .filter(|span| span.run == NO_RUN)
            .filter_map(|span| ms(span.slot, span.slot + 1))
            .sum();
        t.head_ms = ms(start, first.slot).unwrap_or(0.0) - before;
        t.head_ms = t.head_ms.max(0.0);
    }
    t
}

/// The last tick of a batch this list read, if the batch is a new one: a
/// cycle that was never sent leaves the one before it in the read-back
/// buffer, and its last tick is no later than `last`.
fn fresh(ticks: &[u64], last: u64) -> Option<u64> {
    let now = ticks.iter().copied().max().unwrap_or(0);
    (now > last).then_some(now)
}

/// The list was submitted and waited for: its runs go to the sums.
pub(super) fn read(list: &HostList) {
    let Some(pipes) = made(list) else {
        return;
    };
    let mut recorded = pipes.recorded.lock().unwrap_or_else(|e| e.into_inner());
    if recorded.next == 0 {
        return;
    }
    let ticks = stamps(pipes, recorded.next);
    let Some(last) = fresh(&ticks, recorded.last) else {
        // The list's timestamps were never written: this is what the buffer
        // held before it. Nothing was executed to tell.
        *recorded = recorded.restart();
        return;
    };
    // SAFETY: a plain query on a live queue.
    let frequency = host()
        .and_then(|h| unsafe { h.queue.GetTimestampFrequency() }.ok())
        .unwrap_or(0) as f64
        / 1e3;
    let t = tally(&ticks, frequency, &recorded);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_with(Seen::default).add(&t, &recorded.runs);
    let mut restarted = recorded.restart();
    restarted.last = last;
    *recorded = restarted;
}

/// The card's time over `us` for a submission: the denominator the pipeline
/// line gives each pipeline's share of, and the wait the lists' own spans are
/// taken out of.
pub(super) fn card_us(us: u64) {
    CARD_US.fetch_add(us, Ordering::Relaxed);
    SUBMITS.fetch_add(1, Ordering::Relaxed);
}

/// A submission the card's time is not known for (the late wait: this thread
/// hands the lists on and does not wait), counted all the same.
pub(super) fn submitted() {
    SUBMITS.fetch_add(1, Ordering::Relaxed);
}

/// Where a run of `works` dispatches or draws falls.
fn bucket_of(works: u64) -> usize {
    match works {
        0 => 0,
        1 => 1,
        2 => 2,
        3..=5 => 3,
        6..=20 => 4,
        _ => 5,
    }
}

/// Where a count of dispatches or draws over the frames of the line falls.
fn within(per_frame: f64) -> usize {
    match per_frame {
        n if n >= 1000.0 => 0,
        n if n >= 100.0 => 1,
        n if n >= 10.0 => 2,
        n if n >= 2.0 => 3,
        _ => 4,
    }
}

/// What each bucket is, for the line.
const BUCKETS: [&str; 6] = ["none counted", "1", "2", "3-5", "6-20", "more than 20"];

/// The bands a pipeline's price falls in, in microseconds a draw or dispatch.
const PRICE_BANDS: [(f64, &str); 5] =
    [(10.0, "under 10"), (50.0, "10-49"), (200.0, "50-199"), (1000.0, "200-999"), (f64::INFINITY, "1,000 and over")];

/// Where the pipelines' prices sit: the quartiles over every pipeline the
/// frame ran, and how many fall in each band with the part of the runs' time
/// each band holds. The ten lines above are the biggest by total, not the
/// dearest a draw, so a pipeline that is cheap in total and dear a draw is
/// only here. Made of the same timestamps, so nothing more is measured.
fn price_line(mut prices: Vec<(f64, f64)>, runs_ms: f64) -> String {
    if prices.is_empty() {
        return String::new();
    }
    let quartile = |q: f64| {
        let mut all: Vec<f64> = prices.iter().map(|p| p.0).collect();
        all.sort_by(f64::total_cmp);
        let i = ((all.len() as f64 - 1.0) * q).round() as usize;
        all[i]
    };
    let (p25, median, p75, p90) = (quartile(0.25), quartile(0.5), quartile(0.75), quartile(0.9));
    prices.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut count = [0usize; 5];
    let mut held = [0.0f64; 5];
    for (price, ms) in &prices {
        let band = PRICE_BANDS.iter().position(|(edge, _)| *price < *edge).unwrap_or(4);
        count[band] += 1;
        held[band] += *ms;
    }
    let mut bands = String::new();
    for (i, (_, name)) in PRICE_BANDS.iter().enumerate() {
        if count[i] == 0 {
            continue;
        }
        if !bands.is_empty() {
            bands.push_str("; ");
        }
        bands.push_str(&format!(
            "{name}: {} pipelines, {share:.0}% of the runs",
            count[i],
            share = if runs_ms > 0.0 { 100.0 * held[i] / runs_ms } else { 0.0 },
        ));
    }
    format!(
        "  the price of every pipeline the frame ran, a draw or dispatch (us): {} pipelines in all: p25 {p25:.1}, \
         median {median:.1}, p75 {p75:.1}, p90 {p90:.1}; {bands}",
        prices.len()
    )
}


/// The pipeline line: which pipelines the card's time went to over the
/// frames since the last line, and where the rest of the card's time went.
pub(super) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let card = CARD_US.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
    let submits = SUBMITS.swap(0, Ordering::Relaxed) as f64 / frames;
    let switches = SWITCHES.swap(0, Ordering::Relaxed) as f64 / frames;
    let per = |ms: f64| ms / frames;
    let mut pipes: Vec<(String, Sum)> = seen.by_pipe.into_iter().collect();
    pipes.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms));
    // Everything below is per frame, as the card's own total is.
    let runs_ms: f64 = pipes.iter().map(|(_, s)| s.ms).sum::<f64>() / frames;
    let own_ms: f64 = pipes.iter().map(|(_, s)| s.own).sum::<f64>() / frames;
    let inside_ms = runs_ms - own_ms;
    let head_ms = per(seen.with_runs.2);
    let lists = seen.with_runs.0 + seen.without_runs.0;
    let own_lists_ms = per(seen.without_runs.1);
    let before_ms: f64 = seen.ops.iter().map(|o| per(o.ms - o.in_run_ms)).sum();
    let in_lists = per(seen.with_runs.1 + seen.without_runs.1);
    // What no list's timestamps hold: the submission's own cost, the driver's
    // hand-over, the wake-up behind the last signal, and the gaps between
    // lists of one submission.
    let outside = (card - in_lists).max(0.0);
    // What the shares below are shares of: the card's time where this thread
    // waited for it, and the lists' own total where it did not (the clock is
    // not this shape's: see below).
    let (den, den_what) = if super::late() {
        (in_lists, "the lists' own time")
    } else {
        (card, "the card")
    };
    let share = |ms: f64, of: f64| if of > 0.0 { 100.0 * ms / of } else { 0.0 };
    let of_den = |ms: f64| share(ms, den);
    // With the late wait there is no wall clock to divide by: this thread does
    // not wait for the card, and the odd submission that is waited for here
    // would make a false total. The card's own stamps are then the only
    // denominator (`VICTORY_CARD_SPANS`), and the parts are printed all the
    // same, so what no list holds can be taken off them.
    if !super::late() {
        tracing::info!(
            "pipelines on the card per frame (VICTORY_GPU_PIPES): {runs_ms:.1} ms in the runs of the card's \
             {card:.1} ms ({of_card:.0}%); {switches:.0} pipeline switches (binds) a frame; {past} runs had no \
             timestamp",
            of_card = share(runs_ms, card),
            past = seen.past,
        );
        tracing::info!(
            "  the card's {card:.1} ms by where it was spent: {runs_ms:.1} in the runs ({own_ms:.1} their own \
             draws and dispatches, {inside_ms:.1} recorded between them); {own_lists_ms:.1} in {n:.0} of our lists \
             that bind no pipeline (copies, steps, uploads, twins); {head_ms:.1} before a list's first bind; \
             {outside:.1} in no list at all ({submits:.1} submissions and {lists:.0} lists a frame: hand-over, \
             wake-up and the gaps between lists)",
            n = per(seen.without_runs.0 as f64),
        );
    } else {
        tracing::info!(
            "pipelines on the card per frame (VICTORY_GPU_PIPES): {runs_ms:.1} ms in the runs, {switches:.0} \
             pipeline switches (binds) a frame, {submits:.1} submissions and {lists:.0} lists a frame; {past} runs \
             had no timestamp; no wall clock to divide by (the late wait: this thread does not wait for the card, \
             so take the parts off the card's own stamps, VICTORY_CARD_SPANS)",
            past = seen.past,
        );
        tracing::info!(
            "  in the lists' timestamps a frame: {in_lists:.1} ms in all: {runs_ms:.1} in the runs ({own_ms:.1} \
             their own draws and dispatches, {inside_ms:.1} recorded between them); {own_lists_ms:.1} in {n:.0} of \
             our lists that bind no pipeline; {head_ms:.1} before a list's first bind",
            n = per(seen.without_runs.0 as f64),
        );
    }
    // What a run's milliseconds hold besides its pipeline's own work, and
    // what a list records before it binds anything.
    let inside_of = |o: &OpTime| (o.in_run_n, per(o.in_run_ms));
    let before_of = |o: &OpTime| (o.n - o.in_run_n, per(o.ms - o.in_run_ms));
    let mut between = String::new();
    for op in Op::ALL {
        let (n, ms) = inside_of(&seen.ops[op.at()]);
        if n == 0 {
            continue;
        }
        if !between.is_empty() {
            between.push_str(", ");
        }
        between.push_str(&format!("{} {n} in {ms:.2} ms", op.name()));
    }
    if !between.is_empty() {
        tracing::info!(
            "  between the runs, by what was recorded there (a frame): {between}; {share:.0}% of {den_what}, \
             {of_runs:.0}% of the runs",
            share = of_den(inside_ms),
            of_runs = share(inside_ms, runs_ms),
        );
    }
    let mut before = String::new();
    for op in Op::ALL {
        let (n, ms) = before_of(&seen.ops[op.at()]);
        if n == 0 {
            continue;
        }
        if !before.is_empty() {
            before.push_str(", ");
        }
        before.push_str(&format!("{} {n} in {ms:.2} ms", op.name()));
    }
    if !before.is_empty() {
        tracing::info!("  before a list's first bind (a frame): {before}; {before_ms:.2} ms in all");
    }
    // The runs by how much work each holds: whether the card's time is in
    // many small drawers or few big ones.
    let mut buckets = String::new();
    for (i, b) in seen.buckets.iter().enumerate() {
        let (runs, works, ms, own) = (
            per(b.runs as f64),
            per(b.works as f64),
            per(b.ms),
            per(b.own),
        );
        if b.runs == 0 {
            continue;
        }
        if !buckets.is_empty() {
            buckets.push_str("; ");
        }
        buckets.push_str(&format!(
            "{}: {runs:.0} runs, {works:.0} dispatches or draws, {ms:.2} ms ({own:.2} their own), {share:.0}% of \
             {den_what}",
            BUCKETS[i],
            share = of_den(ms),
        ));
    }
    if !buckets.is_empty() {
        tracing::info!("  the runs by the draws or dispatches in them (a frame): {buckets}");
        let small: Bucket = [0, 1, 2].iter().fold(Bucket::default(), |mut all, &i| {
            let b = seen.buckets[i];
            all.runs += b.runs;
            all.works += b.works;
            all.ms += b.ms;
            all.own += b.own;
            all
        });
        let runs_all: u64 = seen.buckets.iter().map(|b| b.runs).sum();
        let ms = per(small.ms);
        tracing::info!(
            "  the runs of 2 draws or dispatches or fewer: {runs:.0} of {total:.0} ({of_all:.0}%), {ms:.2} ms a \
             frame ({share:.0}% of {den_what}), {own:.2} ms of it their own work",
            runs = per(small.runs as f64),
            total = per(runs_all as f64),
            of_all = share(small.runs as f64, runs_all as f64),
            own = per(small.own),
            share = of_den(ms),
        );
    }
    // Which pipelines the runs with nothing counted under them are: a pass
    // the host records itself (a mirror, a hash, a compare) or one the title
    // asked for indirectly, whose work the instrument cannot size.
    if !seen.unnamed.is_empty() {
        let mut unnamed: Vec<(&str, (u64, f64))> = seen.unnamed.iter().map(|(n, &v)| (n.as_str(), v)).collect();
        unnamed.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
        let mut text = String::new();
        for (name, (runs, ms)) in unnamed.iter().take(5) {
            if !text.is_empty() {
                text.push_str("; ");
            }
            text.push_str(&format!("{:.2} ms in {:.0} runs {name}", per(*ms), per(*runs as f64)));
        }
        tracing::info!(
            "  the runs with no draw or dispatch counted under them, the largest first (a frame): {named}",
            named = text,
        );
    }
    for (i, (name, s)) in pipes.iter().enumerate().take(10) {
        let ms = s.ms / frames;
        let works = s.works as f64 / frames;
        let runs = s.runs as f64 / frames;
        let kind = if s.compute { "compute" } else { "vertex+pixel" };
        let states = match s.states.len() {
            1 => String::new(),
            n => format!(", {n} pipeline states"),
        };
        // The barriers and other stretches that follow this pipeline's runs.
        let inside: f64 = s.inside.iter().sum::<f64>() / frames;
        let what_inside = if inside > 0.0 {
            let mut kinds = String::new();
            for op in Op::ALL {
                let part = s.inside[op.at()] / frames;
                if part <= 0.0 {
                    continue;
                }
                if !kinds.is_empty() {
                    kinds.push_str(", ");
                }
                kinds.push_str(&format!("{} {part:.2}", op.name()));
            }
            format!(", {inside:.2} ms of it between its runs ({kinds})")
        } else {
            String::new()
        };
        tracing::info!(
            "  #{n} {ms:.2} ms a frame: {of_card:.0}% of {den_what}, {of_timed:.0}% of the runs; {works:.0} \\
             {what} in {runs:.0} runs ({each_run:.1} a run), {each:.4} ms each, {piece:.0} a piece; {kind}{states}\
             {what_inside}; {name}",
            n = i + 1,
            of_card = of_den(ms),
            of_timed = share(ms, runs_ms),
            works = works,
            what = if s.compute { "dispatches" } else { "draws" },
            runs = runs,
            each_run = works / runs.max(1.0),
            each = if s.works > 0 { s.ms / s.works as f64 } else { 0.0 },
            piece = s.units as f64 / s.works.max(1) as f64,
        );
    }
    // Every pipeline's price, not only the ten with the most time: the table
    // above hides a pipeline that ran once and cost the card a millisecond.
    let priced: Vec<(f64, f64)> = pipes
        .iter()
        .filter(|(_, s)| s.works > 0)
        .map(|(_, s)| (s.ms / s.works as f64 * 1e3, per(s.ms)))
        .collect();
    let price_text = price_line(priced, runs_ms);
    if !price_text.is_empty() {
        tracing::info!("{price_text}");
    }
    // What the tens of microseconds of a one-work run are made of: the time
    // from its bind to its first draw or dispatch, and from there to the next
    // bind. The first half is the pipeline switch's set-up and the second is
    // the work (VICTORY_PIPE_FIRST).
    if first_on() && seen.split.n > 0 {
        let split = &seen.split;
        let both = split.before_us + split.after_us;
        tracing::info!(
            "  a run of one draw or dispatch, split at its own timestamp (VICTORY_PIPE_FIRST): {n:.0} a frame,              {b:.1} µs before the work and {a:.1} µs after it ({share:.0}% before); before: median {bm:.0}, p90              {b90:.0} µs; the work and after it: median {am:.0}, p90 {a90:.0} µs",
            n = split.n as f64 / frames,
            b = split.before_us / split.n as f64,
            a = split.after_us / split.n as f64,
            share = if both > 0.0 { 100.0 * split.before_us / both } else { 0.0 },
            bm = edge_at(&split.before, split.n, 0.5),
            b90 = edge_at(&split.before, split.n, 0.9),
            am = edge_at(&split.after, split.n, 0.5),
            a90 = edge_at(&split.after, split.n, 0.9),
        );
    }
    // The cold-cache test: the same dispatch twice in one run, split at the
    // timestamp after the first of them.
    if !seen.repeat.is_empty() {
        let n = seen.repeat.len() as f64;
        let first = seen.repeat.iter().map(|r| r.0).sum::<f64>() / n * 1e3;
        let second = seen.repeat.iter().map(|r| r.1).sum::<f64>() / n * 1e3;
        tracing::info!(
            "  the repeated pipeline (VICTORY_REPEAT_PIPELINE): {n:.0} runs this window, first dispatch {first:.1} µs, second {second:.1} µs, second/first {ratio:.2}",
            ratio = if first > 0.0 { second / first } else { 0.0 }
        );
    }
    // The same split a pipeline at a time (t28): which pipelines spend their
    // tens of microseconds before the work (our commands) and which after it
    // (the work itself).
    if first_on() && !seen.split_by_pipe.is_empty() {
        let mut theirs: Vec<(&String, &(u64, f64, f64))> = seen.split_by_pipe.iter().collect();
        theirs.sort_by(|a, b| (b.1.1 + b.1.2).total_cmp(&(a.1.1 + a.1.2)));
        for (name, (runs, before, after)) in theirs.into_iter().take(12) {
            tracing::info!(
                "    by pipeline: {runs:.0} runs a frame, before the work {b:.0} us a run ({bms:.2} ms a frame, {bshare:.0}% of the run), the work and after it {a:.0} us a run ({ams:.2} ms a frame); {name}",
                runs = *runs as f64 / frames,
                b = before / *runs as f64 * 1e3,
                bms = before * 1e3 / frames,
                bshare = 100.0 * before / (before + after).max(1e-9),
                a = after / *runs as f64 * 1e3,
                ams = after * 1e3 / frames,
            );
        }
    }
    // Which runs the barriers follow: the pipelines with the most recorded
    // between them.
    let mut after: Vec<(f64, &str, &Sum)> = pipes
        .iter()
        .map(|(name, s)| (s.inside.iter().sum::<f64>(), name.as_str(), s))
        .filter(|(inside, ..)| *inside > 0.0)
        .collect();
    after.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (k, (inside, name, s)) in after.iter().take(3).enumerate() {
        let mut kinds = String::new();
        for op in Op::ALL {
            let part = s.inside[op.at()] / frames;
            if part <= 0.0 {
                continue;
            }
            if !kinds.is_empty() {
                kinds.push_str(", ");
            }
            kinds.push_str(&format!("{} {part:.2} ms", op.name()));
        }
        tracing::info!(
            "  the card after one pipeline's run, #{n}: {ms:.2} ms a frame in {runs:.0} runs ({of_card:.0}% of \
             {den_what}): {kinds}; {name}",
            n = k + 1,
            ms = inside / frames,
            runs = s.runs as f64 / frames,
            of_card = of_den(inside / frames),
        );
    }
    // Whether the work of one pipeline is in many pieces or in few.
    let mut dist = [0u32; 5];
    for (_, s) in &pipes {
        dist[within(s.works as f64 / frames)] += 1;
    }
    tracing::info!(
        "  one pipeline's dispatches or draws a frame, {} pipelines in all: {} at 1,000 or more, {} at 100-999, \
         {} at 10-99, {} at 2-9, {} at 1; {:.1} runs a pipeline a frame",
        pipes.len(),
        dist[0],
        dist[1],
        dist[2],
        dist[3],
        dist[4],
        pipes.iter().map(|(_, s)| s.runs).sum::<u64>() as f64 / frames / pipes.len().max(1) as f64,
    );
    let longest: (f64, &str) = pipes
        .iter()
        .map(|(name, s)| (s.longest, name.as_str()))
        .fold((0.0, ""), |a, b| if b.0 > a.0 { b } else { a });
    if longest.0 > 0.0 {
        tracing::info!("  the longest run of one pipeline {:.2} ms: {}", longest.0 / frames, longest.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(slot: u32, works: u64) -> Run {
        Run {
            slot,
            name: "[compute 0123456789abcdef]".to_owned(),
            compute: true,
            pso: 1,
            works,
            units: 0,
            first: UNTIMED,
        }
    }

    /// The buckets, at both sides of every edge.

    /// A work stamp that falls outside its run's window belongs to another
    /// run: the slots are one ring shared by every list of a submission, so a
    /// stamp read a cycle late lands in the wrong window. It is dropped, not
    /// attributed (t28):
    #[test]
    fn a_first_stamp_outside_its_run_is_not_believed() {
        // Two runs of one list; b's work stamp says 1,200, past the close at
        // 1,000, so it cannot be b's.
        let ticks = [100u64, 160, 400, 1_200, 1_000];
        let mut a = run(0, 1);
        a.first = 1;
        let mut b = run(2, 1);
        b.first = 3;
        let recorded = Recorded {
            open: UNTIMED,
            runs: vec![a, b],
            spans: Vec::new(),
            next: 5,
            close: 4,
            past: 0,
            last: 0,
        };
        let t = tally(&ticks, 1.0, &recorded);
        // a: 100 → 400, its work at 160: 60 before the work, 240 after it.
        assert_eq!((t.runs[0].first_ms, t.runs[0].window_ms), (60.0, 300.0));
        // b: 400 → 1,000, and its stamp is past the close: not believed.
        assert_eq!((t.runs[1].first_ms, t.runs[1].window_ms), (-1.0, 600.0));
    }

    #[test]
    fn a_runs_work_falls_into_a_bucket() {
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(1), 1);
        assert_eq!(bucket_of(2), 2);
        assert_eq!(bucket_of(3), 3);
        assert_eq!(bucket_of(5), 3);
        assert_eq!(bucket_of(6), 4);
        assert_eq!(bucket_of(20), 4);
        assert_eq!(bucket_of(21), 5);
        assert_eq!(bucket_of(10_000), 5);
    }

    /// One list, a tick a microsecond: it is opened at 0, clears from 30 to
    /// 80, binds a pipeline at 100, records a barrier group from 140 to 240,
    /// binds another at 300 and closes at 500.
    fn a_list() -> (Recorded, Vec<u64>) {
        let recorded = Recorded {
            open: 0,
            runs: vec![run(3, 1), run(6, 4)],
            spans: vec![
                Span { slot: 1, op: Op::Clear, run: NO_RUN },
                Span { slot: 4, op: Op::Group, run: 0 },
            ],
            next: 8,
            close: 7,
            past: 0,
            last: 0,
        };
        let ticks = vec![0, 30, 80, 100, 140, 240, 300, 500];
        (recorded, ticks)
    }

    /// A run's window, its own work and what was recorded inside it, the
    /// list's head, and the stretches before the first bind.
    #[test]
    fn a_runs_milliseconds_come_apart() {
        let (recorded, ticks) = a_list();
        let t = tally(&ticks, 1.0, &recorded);
        assert_eq!(t.runs.len(), 2);
        // The first run: its bind to the next bind, 200 µs, of which the
        // barrier group that follows its work took 100.
        assert_eq!((t.runs[0].window_ms, t.runs[0].own_ms), (200.0, 100.0));
        assert_eq!(t.runs[0].inside[Op::Group.at()], 100.0);
        // The second: its bind to the close, 200 µs, nothing recorded in it.
        assert_eq!((t.runs[1].window_ms, t.runs[1].own_ms), (200.0, 200.0));
        // The group inside a run, the clear outside one.
        assert_eq!((t.ops[Op::Group.at()].n, t.ops[Op::Group.at()].ms), (1, 100.0));
        assert_eq!((t.ops[Op::Group.at()].in_run_n, t.ops[Op::Group.at()].in_run_ms), (1, 100.0));
        assert_eq!((t.ops[Op::Clear.at()].n, t.ops[Op::Clear.at()].in_run_n), (1, 0));
        // The head: the list's start to the first bind, 100 µs, less the 50
        // the clear took before it.
        assert_eq!(t.head_ms, 50.0);
        assert_eq!(t.span_ms, Some(500.0));
    }

    /// Every millisecond of a list is its head, a stretch before the first
    /// bind, or a run: they add up.
    #[test]
    fn a_lists_milliseconds_add_up() {
        let (recorded, ticks) = a_list();
        let t = tally(&ticks, 1.0, &recorded);
        let runs: f64 = t.runs.iter().map(|r| r.window_ms).sum();
        let before: f64 = t.ops.iter().map(|o| o.ms - o.in_run_ms).sum();
        assert_eq!(t.head_ms + before + runs, t.span_ms.unwrap());
        // And a run's own work plus what was recorded in it is its window.
        for r in &t.runs {
            let inside: f64 = r.inside.iter().sum();
            assert_eq!(r.own_ms + inside, r.window_ms);
        }
    }

    /// A list that binds no pipeline is all of it our own work, and has no
    /// head.
    #[test]
    fn a_list_without_a_bind_is_all_its_span() {
        let recorded = Recorded {
            open: 0,
            runs: Vec::new(),
            spans: vec![Span { slot: 1, op: Op::Copy, run: NO_RUN }],
            next: 4,
            close: 3,
            past: 0,
            last: 0,
        };
        let ticks = vec![0, 10, 60, 70];
        let t = tally(&ticks, 1.0, &recorded);
        assert_eq!(t.span_ms, Some(70.0));
        assert_eq!(t.head_ms, 0.0);
        assert_eq!(t.ops[Op::Copy.at()].in_run_n, 0);
        assert_eq!(t.ops[Op::Copy.at()].ms, 50.0);
    }

    /// Nonsense and missing timestamps cost nothing.
    #[test]
    fn a_broken_batch_tells_nothing() {
        let (recorded, mut ticks) = a_list();
        ticks[5] = 0; // the barrier group's end before its start
        let t = tally(&ticks, 1.0, &recorded);
        assert_eq!(t.ops[Op::Group.at()].ms, 0.0);
        assert_eq!(t.runs[0].own_ms, 200.0);
        // No frequency, no milliseconds.
        let t = tally(&ticks, 0.0, &recorded);
        assert!(t.span_ms.is_none() && t.runs.is_empty() && t.head_ms == 0.0);
        // An empty batch.
        let t = tally(&[], 1.0, &recorded);
        assert!(t.span_ms.is_none());
    }

    /// The split line's quantiles come off the bands: a median in the band it
    /// falls in, and the share before the work as the sums say.
    #[test]
    fn the_split_places_each_half_in_a_band() {
        let mut split = Split::default();
        split.add(4.0, 30.0);
        split.add(18.0, 12.0);
        split.add(240.0, 3.0);
        assert_eq!(split.n, 3);
        assert_eq!(edge_at(&split.before, split.n, 0.5), 20.0);
        assert!(edge_at(&split.before, split.n, 0.9) >= 240.0);
        // Its three samples are under 40, 15 and 5: the second falls under 15.
        assert_eq!(edge_at(&split.after, split.n, 0.5), 15.0);
        // 4 + 18 + 240 before, 30 + 12 + 3 after.
        assert_eq!(split.before_us, 262.0);
        assert_eq!(split.after_us, 45.0);
        assert_eq!(band(0.5), 0);
        assert_eq!(band(5.0).min(1), 1);
        assert_eq!(band(f64::INFINITY), EDGES.len() - 1);
    }

    /// A batch whose ticks are no later than the last one read is what the
    /// buffer held before: not a cycle that ran.
    #[test]
    fn an_old_batch_is_not_a_cycle() {
        assert_eq!(fresh(&[10, 20, 30], 0), Some(30));
        assert_eq!(fresh(&[10, 20, 30], 30), None);
        assert_eq!(fresh(&[10, 20, 30], 40), None);
        assert_eq!(fresh(&[], 0), None);
        assert_eq!(fresh(&[0, 0], 0), None);
    }

    /// The price line names the quartiles of every pipeline, and puts the part
    /// of the runs' time each band holds, so a pipeline dear a draw but small
    /// in total is seen.
    #[test]
    fn the_price_line_places_every_pipeline() {
        let prices = vec![(2.0, 4.0), (8.0, 2.0), (40.0, 1.0), (300.0, 1.0), (2000.0, 1.0)];
        let text = price_line(prices.clone(), 9.0);
        assert!(text.contains("5 pipelines in all"), "{text}");
        assert!(text.contains("p25 8.0, median 40.0, p75 300.0, p90 2000.0"), "{text}");
        // Two of the five are under 10 µs and hold 6 of the 9 ms of the runs.
        assert!(text.contains("under 10: 2 pipelines, 67% of the runs"), "{text}");
        assert!(text.contains("1,000 and over: 1 pipelines, 11% of the runs"), "{text}");
        // Nothing to place, no line.
        assert!(price_line(Vec::new(), 9.0).is_empty());
    }
}
