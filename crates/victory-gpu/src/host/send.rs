//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.
//!
//! ## The bytes move on a lane's thread (`VICTORY2_LANE=1`, off by default)
//!
//! Taking the bytes out of the CPU sides is a memcpy of the whole frame — 42 MB over 24
//! submissions, 121 µs each and 2.9 ms a frame, all of it on the submitting thread — and it
//! is the one part of this stage that is not accounting. `victory2_lane::carry` is S2's rule
//! for it: the ranges are handed over (raw addresses and a length, no device object), our own
//! thread moves them while the title records the list and the compare, and the title waits
//! for them only where it must, just before the list that copies them goes to the queue.
//!
//! Off is what this file did before: the copy runs here, in `take`, and the list goes to the
//! queue where it always did (`super::Host::card_before`). What the switch does **not** move
//! is the list's recording: a command list's recording is driver work on the thread that owns
//! the allocator, the list must be executed on the frame's queue just before the frame's own
//! lists, and after the dirty ranges are known the title has the compare's plan to make
//! anyway — so recording it elsewhere would be the same wait with a hand-over added.

use super::*;
use crate::shadow::Shadow;
#[cfg(feature = "diagnostics")]
use victory2_lane::carry::Stats;
use victory2_lane::carry::{Carrier, Ticket};

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Whether the bytes are carried by a thread of the lane's (`VICTORY2_LANE=1`;
/// unset or `0`: the submitting thread copies them, as before).
///
/// A switch named in `VICTORY_AB` changes while the title runs, and then this is asked anew
/// every time: the A/B is the only way to compare the two sides in the same scene, because
/// the walk the game is driven by is a clock and a faster frame goes further in it.
pub(crate) fn lane_on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY2_LANE") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| lane_from(std::env::var_os("VICTORY2_LANE").as_deref()))
}

/// [`lane_on`], for a value a test gives: unset is off, and so is `0` — the
/// same rule as every other switch (`crate::switch::on`).
fn lane_from(setting: Option<&std::ffi::OsStr>) -> bool {
    crate::switch::value_is_on(setting)
}

/// The lane, made at its first ask and kept: the thread outlives every window the switch is
/// on in. `None` when the switch is off *now*, or when the thread cannot be made (and then
/// the copy stays here, which is correct).
fn lane() -> Option<&'static Carrier> {
    if !lane_on() {
        return None;
    }
    carrier().as_ref()
}

/// The lane's thread and its bookkeeping, made once.
fn carrier() -> &'static Option<Carrier> {
    static LANE: OnceLock<Option<Carrier>> = OnceLock::new();
    LANE.get_or_init(|| {
        match Carrier::spawn("victory2-carry", 1, |name| crate::cores::keep_helper_on_fast_cores(name)) {
            Some(lane) => {
                tracing::info!(
                    "the upload's bytes are carried by a thread of the lane's (VICTORY2_LANE): the title hands the \
                     ranges over and waits only where the list that copies them goes to the queue"
                );
                Some(lane)
            }
            None => {
                tracing::warn!("no thread for the lane: the upload's bytes are copied on the submitting thread");
                None
            }
        }
    })
}

/// What the lane carried since the last ask, for the copies line.
#[cfg(feature = "diagnostics")]
pub(super) fn lane_stats() -> Option<Stats> {
    lane().map(Carrier::take_stats)
}

/// Whether this build's copies line reads the lane's counters (which it does
/// only when the switch is on).
#[cfg(feature = "diagnostics")]
pub(super) fn lane_is_on() -> bool {
    lane().is_some()
}

#[cfg(test)]
mod lane_tests {
    use super::lane_from;
    use std::ffi::OsStr;

    /// The switch is off unless it is set to something but `0`: the default
    /// binary copies the bytes where it always did.
    #[test]
    fn the_lane_is_off_unless_the_switch_says_otherwise() {
        assert!(!lane_from(None), "unset is off");
        assert!(!lane_from(Some(OsStr::new("0"))));
        assert!(lane_from(Some(OsStr::new("1"))));
        // (As every other switch in this layer: anything but `0` keeps its old
        // meaning, which for a switch that did not exist before is on.)
        assert!(lane_from(Some(OsStr::new("true"))));
    }
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at % 4 == 0 && len % 4 == 0
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// The run of changed bytes a copy in the card's memory sends up comes as
/// thousands of pieces of a few hundred bytes (`crate::shadow::joined` joins
/// those that touch): a frame's 42.1 MB went up in 97,853 of them, 451 bytes
/// each, and each is walked where they are taken, copied or recorded. Pieces
/// that lie this many bytes apart are sent as one: the bytes between them go
/// up too, which is what the bound costs (at most this many bytes for each
/// join it makes) and why it is small.
///
/// `VICTORY_SEND_GAP=0`: as before, pieces that touch only. `=256`: the
/// other trade (see [`SHORT`] for the other cost it is weighed against).
const SEND_GAP: usize = 32;

/// [`SEND_GAP`], read once.
pub(crate) fn send_gap() -> usize {
    static GAP: OnceLock<usize> = OnceLock::new();
    *GAP.get_or_init(|| gap_from(std::env::var("VICTORY_SEND_GAP").ok().as_deref()))
}

fn gap_from(setting: Option<&str>) -> usize {
    match setting {
        Some(v) => v.trim().parse().unwrap_or(SEND_GAP),
        None => SEND_GAP,
    }
}

#[cfg(test)]
mod gap_tests {
    use super::{SEND_GAP, SHORT, gap_from};

    /// The bound is 32 bytes, and it is the same trade that puts runs of up
    /// to 256 bytes in pairs instead of a copy each: a merge adds at most its
    /// gap in bytes, and takes one piece of work (and one walk of the list it
    /// is in) away.
    #[test]
    fn the_gap_sent_up_over_is_32_bytes_and_may_be_set() {
        assert_eq!(SEND_GAP, 32);
        assert_eq!(gap_from(None), 32);
        assert_eq!(gap_from(Some("0")), 0);
        assert_eq!(gap_from(Some("256")), 256);
        assert_eq!(gap_from(Some("not a number")), 32);
        // (The two bounds are separate: joining over a gap does not change
        // where a run stops being taken as pairs.)
        assert_eq!(SHORT, 256);
    }
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { 256 << 20 } else { 768 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    let size = size.max(8 << 20).next_power_of_two();
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
    /// The frame the lane is moving those bytes in, when it is the lane's to
    /// move (`VICTORY2_LANE=1`). `None` is the copy already done here.
    carried: Option<Ticket>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        for &(a, b) in ranges.iter().filter(|r| !short(r)) {
            runs.push((a, at, b - a));
            at += ((b - a) as u64).next_multiple_of(16);
        }
        let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    let mut moves: Vec<(usize, usize, usize)> = Vec::new();
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((from, ranges, to));
                to += words * 8;
            }
        }
    }
    // The whole-word runs: the lane's to move, or this thread's. Handed over
    // here, before the pairs are built, so that everything the title still has
    // to do in this submission — the pairs, the list's recording, the
    // compare's plan and its recording — is time the copy has to finish in.
    let (carried, here) = match lane() {
        Some(lane) => {
            // SAFETY: the sources are the copies' CPU sides, which no thread
            // writes in these ranges until the submission has taken them (the
            // refreshes of a later submission are not made yet, and
            // `card_before` turns the frame in before it lets go of anything
            // else); the destinations are this submission's own memory, which
            // nothing reads on the CPU side and which the card reads only
            // after the list that copies it has gone to the queue.
            (Some(unsafe { lane.hand_over(moves) }), None)
        }
        None => (None, Some(moves)),
    };
    let one = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    crate::land::each_under(work.len(), &one);
    STATS[0].fetch_add(copies.iter().flat_map(|c| c.runs.iter()).map(|r| r.2 as u64).sum(), Ordering::Relaxed);
    STATS[1].fetch_add(copies.iter().map(|c| c.runs.len() as u64).sum(), Ordering::Relaxed);
    STATS[2].fetch_add(copies.iter().map(|c| u64::from(c.pairs.1)).sum(), Ordering::Relaxed);
    if let Some(moves) = here {
        crate::shadow::copy_all(moves);
    }
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    // (What the taking costs and what it is made of: whole-word runs memcpy'd against the pairs
    // built one word at a time. With the lane the runs are not in that time — they are the
    // lane's, and what the title paid for them is the wait `Own::wait` reports.)
    #[cfg(feature = "diagnostics")]
    {
        static LINES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if LINES.fetch_add(1, Ordering::Relaxed) % 128 == 127 {
            tracing::info!(
                send_bytes = STATS[0].load(Ordering::Relaxed),
                send_runs = STATS[1].load(Ordering::Relaxed),
                send_pairs = STATS[2].load(Ordering::Relaxed),
                send_us = STATS[3].load(Ordering::Relaxed),
                "sending dirty ranges to the card, over the last window (the counters are read and cleared elsewhere): bytes, runs, word pairs, microseconds"
            );
        }
    }
    Some(Own { memory, copies, carried })
}

impl Own {
    /// Whether the lane is moving this submission's bytes: what `card_before`
    /// asks before it puts the list's execution where the lane's wait can be.
    pub(super) fn carried(&self) -> bool {
        self.carried.is_some()
    }

    /// The bytes the list will copy must be in place before that list goes to
    /// the queue: this is where the title pays what its own work between the
    /// hand-over and here did not hide. Idempotent (the ticket is taken once).
    pub(super) fn wait(&mut self) {
        let Some(ticket) = self.carried.take() else {
            return;
        };
        if let Some(lane) = lane() {
            lane.turn_in(ticket);
        }
    }

    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}
