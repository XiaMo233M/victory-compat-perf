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
//!
//! ## The runs from S1's page path (`VICTORY2_S1_UPLOAD=1`, off by default)
//!
//! A submission's sends up are one run a dirty range, and a range is what a dword diff left
//! (`joined_over`): thousands of small ones a frame. `victory2_s1` plans the same bytes in
//! its own unit — the 4 KiB page (§2.2 of `docs/victory2/s1-design.md`) — so with this
//! switch on, a copy's runs are `victory2_s1::Pages::from_ranges` of its ranges, planned by
//! `victory2_s1::plan` and recorded here in the same list as before: the page list is the
//! dirty source's answer, and the runs are what it becomes (§3.1).
//!
//! The page is coarser than a dword, so the bytes a copy sends up are a superset of its
//! ranges: the bytes between two ranges of one page go up with it. What the switch must not
//! do is lose a byte, and the counter printed below is the evidence that it does not: for
//! each frame it prints what the range path would have sent, what the page path sends, and
//! how many of those bytes the two have in common — which is every byte of the range path's
//! total unless something was left out. The difference between the two totals is the page
//! rounding's, and is printed beside them.
//!
//! A copy whose plan says the whole resident (§3.4's 3/4 rule) does not go up whole: what
//! the CPU's side holds is not the copy's bytes where a flight wrote them, so one range over
//! the copy could put back what the card has newer. It takes the range path, and the counter
//! counts it as one.

use super::*;
use crate::shadow::Shadow;
#[cfg(feature = "diagnostics")]
use victory2_lane::carry::Stats;
use victory2_lane::carry::{Carrier, Ticket};
// S1's dirty-page path, which plans a copy's sends when [`s1_upload`] is on (diagnostics
// builds only: `victory2-s1` is an optional dependency of this crate, and that feature is
// where it is linked).
#[cfg(feature = "diagnostics")]
use victory2_s1::{Pages, Upload};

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

// ---------------------------------------------------------------------------
// S1's dirty-page path decides a copy's runs (`VICTORY2_S1_UPLOAD=1`, off).
// ---------------------------------------------------------------------------

/// `victory2_s1::SWITCH`, as the environment spells it: upload the pages the title wrote
/// rather than the ranges a dword diff left. The name is S1's own, and a test pins the two
/// together — a reader who sets the crate's switch sets this one.
const S1_SWITCH: &str = "VICTORY2_S1_UPLOAD";

/// `=1`: leave the first page run of every copy out — the falsified run of the counter
/// [`note_s1`] prints, which must then report the bytes it carried as missed (off by
/// default; diagnostics builds only, and never with the switch it falsifies off).
#[cfg(feature = "diagnostics")]
const S1_DROP_SWITCH: &str = "VICTORY2_S1_UPLOAD_DROP";

/// Whether this submission's sends up are planned by S1's dirty-page path.
///
/// Off unless `VICTORY2_S1_UPLOAD=1` — unset, `0`, anything else, or a build without
/// `diagnostics` (which is where `victory2-s1` is linked) leaves [`take`] the code it was,
/// byte for byte. `=1` and nothing else is S1's own rule (`victory2_s1::Switches::from_env`),
/// and a switch named in `VICTORY_AB` changes while the title runs, as the lane's does.
pub(crate) fn s1_upload() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick(S1_SWITCH) {
        return on;
    }
    // (A build without `diagnostics` does not link `victory2-s1`: there is no page path in
    // it to plan with, and every copy takes the range path, whatever the variable says.)
    if !cfg!(feature = "diagnostics") {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| s1_from(std::env::var_os(S1_SWITCH).as_deref()))
}

/// [`s1_upload`]'s rule for a value a test gives: `1` is on, and nothing else.
fn s1_from(setting: Option<&std::ffi::OsStr>) -> bool {
    setting.is_some_and(|v| v == "1")
}

/// Whether the first page run of a copy is left out ([`S1_DROP_SWITCH`]).
#[cfg(feature = "diagnostics")]
fn dropped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(S1_DROP_SWITCH).is_some_and(|v| v == "1"))
}

#[cfg(test)]
mod s1_switch_tests {
    use super::S1_SWITCH;
    use std::ffi::OsStr;

    /// The default binary sends up the ranges it always did: the switch is on for `1` and
    /// for nothing else (S1's own rule, so that a value that crate reads as off cannot turn
    /// the page path on here).
    #[test]
    fn the_page_path_is_off_unless_the_switch_is_one() {
        assert!(!super::s1_from(None), "unset is off");
        assert!(!super::s1_from(Some(OsStr::new("0"))));
        assert!(!super::s1_from(Some(OsStr::new("true"))), "`1` and nothing else, as S1 reads it");
        assert!(!super::s1_from(Some(OsStr::new(""))));
        assert!(super::s1_from(Some(OsStr::new("1"))));
        // (The crate's own constant, so the two cannot drift apart: whoever sets
        // `victory2_s1::SWITCH` sets this switch.)
        #[cfg(feature = "diagnostics")]
        assert_eq!(S1_SWITCH, victory2_s1::SWITCH);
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

/// The bytes of `ranges` that lie in `runs`: both ascending and disjoint (a joined range
/// list, and a page plan), so one walk of the two.
///
/// This is the counter's own arithmetic and the reason it can fail: a run left out, a page
/// clipped away, a range read as the wrong pages — each shows up here as a byte of the range
/// path's total that no run holds.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn covered(ranges: &[(usize, usize)], runs: &[(u64, u64)]) -> u64 {
    let mut sum = 0u64;
    let mut j = 0usize;
    for &(from, to) in ranges {
        let (from, to) = (from as u64, to as u64);
        // (The runs before this range are behind it: the list is ascending, as a page plan
        // of ascending ranges is.)
        while j < runs.len() && runs[j].0 + runs[j].1 <= from {
            j += 1;
        }
        for &(at, bytes) in &runs[j..] {
            if at >= to {
                break;
            }
            let (lo, hi) = (at.max(from), (at + bytes).min(to));
            if hi > lo {
                sum += hi - lo;
            }
        }
    }
    sum
}

/// One frame's numbers of the two paths: what the range path would send, what the page path
/// sends, and how many of those bytes the two have in common.
///
/// It is the counter the switch is judged by, so it is a type of its own and is tested
/// without a device: `common` is the range path's total while no byte is left out, and
/// `missed` is the one number that must be 0.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
#[derive(Default)]
struct Bytes {
    /// The bytes the range path would send: every dirty range's length.
    old: u64,
    /// The bytes the page path sends: every page run's length (the pages are coarser, so
    /// this is the larger of the two, by the page rounding).
    new: u64,
    /// The bytes of the ranges that lie in the runs: `old` unless something was left out.
    common: u64,
    ranges: u64,
    runs: u64,
    /// The copies whose plan said the whole resident, which the range path sent instead.
    whole: u64,
    takes: u64,
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
impl Bytes {
    fn add(&mut self, old: u64, new: u64, common: u64, ranges: usize, runs: usize, whole: bool) {
        self.old += old;
        self.new += new;
        self.common += common;
        self.ranges += ranges as u64;
        self.runs += runs as u64;
        self.whole += u64::from(whole);
        self.takes += 1;
    }

    /// What the page path left out of the range path's bytes: 0 unless a byte the title
    /// wrote did not go up.
    fn missed(&self) -> u64 {
        self.old.saturating_sub(self.common)
    }

    /// The page rounding, as the page path's bytes against the range path's.
    fn ratio(&self) -> f64 {
        if self.old > 0 { self.new as f64 / self.old as f64 } else { 0.0 }
    }
}

/// The counter of the two paths' bytes, one set a frame: taken by [`take`] for every copy the
/// page path plans, printed when the frame's number changes, and never touched with the
/// switch off.
///
/// The line prints the numbers that decide whether the page path is a replacement or a loss:
/// the bytes the range path would send, the bytes the page path sends, the bytes they have in
/// common (which is the range path's total when no byte was left out), and how many copies
/// the plan said were whole. A loss is warned about at once, because it is what this switch
/// must never do.
#[cfg(feature = "diagnostics")]
fn note_s1(old: u64, new: u64, common: u64, ranges: usize, runs: usize, whole: bool) {
    // (The frame, and its numbers: a frame's takes come one after another, and the frame's
    // number changes at its own wait, so the line holds one frame's takes and no other's.
    // This take's numbers go in after the line, being the new frame's.)
    static SLOT: Mutex<(u64, Bytes)> = Mutex::new((0, Bytes { old: 0, new: 0, common: 0, ranges: 0, runs: 0, whole: 0, takes: 0 }));
    let frame = crate::frame::current();
    let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
    if slot.1.takes > 0 && slot.0 != frame {
        let b = std::mem::take(&mut slot.1);
        tracing::info!(
            "the upload's bytes ({} = 1), frame {}: the range path would send {} B in {} ranges; S1's page path \
             sends {} B in {} page runs ({:.3}x), of which {} B are the range path's bytes and {} B are missed \
             ({} copies planned whole and sent as ranges); {} takes",
            S1_SWITCH,
            slot.0,
            b.old,
            b.ranges,
            b.new,
            b.runs,
            b.ratio(),
            b.common,
            b.missed(),
            b.whole,
            b.takes,
        );
        if b.missed() != 0 {
            tracing::warn!(
                "the page path left out {} B of what the range path would have sent ({} = 1): a byte of a copy the \
                 title wrote did not go up, which is the one thing this switch must not do",
                b.missed(),
                S1_SWITCH
            );
        }
    }
    slot.0 = frame;
    slot.1.add(old, new, common, ranges, runs, whole);
}

/// One copy's sends as S1's dirty-page path plans them, in the shape the range path builds
/// ([`Copy`]): the page runs it will record, taken to the submission's own memory, and no
/// pairs — a page run is never a run of some words.
///
/// `None` when the switch is off, when the copy has no card side to clip the pages to, or
/// when the plan says the whole resident (§3.4's 3/4 rule): those copies take the range path
/// exactly as they did, and the counter counts the whole-resident ones.
///
/// The counter is taken on what this copy will actually record, so that the left-out run of
/// [`S1_DROP_SWITCH`] is visible in it — a check that cannot fail is not a check.
fn s1_copy(shadow: &Shadow, ranges: &[(usize, usize)], at: &mut u64) -> Option<Copy> {
    #[cfg(feature = "diagnostics")]
    {
        let (_, _, len) = shadow.card_sides()?;
        let mut runs = match victory2_s1::plan(len, &Pages::from_ranges(0, ranges)) {
            Upload::Runs(runs) => runs,
            // (One range over the copy is not this layer's to send: what the CPU's side
            // holds is not the copy's bytes where a flight wrote them, so a whole copy could
            // put back what the card has newer. The range path sends what changed only, and
            // its bytes are this copy's to the counter too: nothing is missed by it.)
            Upload::Whole => {
                let old: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                note_s1(old, old, old, ranges.len(), 0, true);
                return None;
            }
            Upload::Nothing => Vec::new(),
        };
        if dropped() && !runs.is_empty() {
            runs.remove(0);
        }
        let old: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
        let new: u64 = runs.iter().map(|&(_, bytes)| bytes).sum();
        let common = covered(ranges, &runs);
        let mut copy = Copy { runs: Vec::with_capacity(runs.len()), pairs: (0, 0) };
        for (offset, bytes) in runs {
            copy.runs.push((offset as usize, *at, bytes as usize));
            *at += bytes.next_multiple_of(16);
        }
        copy.pairs = (*at, 0);
        note_s1(old, new, common, ranges.len(), copy.runs.len(), false);
        Some(copy)
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        // (`victory2-s1` is linked only in diagnostics builds: this binary has no page path
        // to plan with, and the range path is what every copy uses.)
        let _ = (shadow, ranges, at);
        None
    }
}

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (shadow, ranges) in dirty {
        // (`VICTORY2_S1_UPLOAD=1`: the runs are the dirty pages' runs, planned by S1, and
        // the counter about the two shapes' bytes is taken there. Off: the ranges
        // themselves, as before.)
        if s1_upload() && let Some(copy) = s1_copy(shadow, ranges, &mut at) {
            copies.push(copy);
            continue;
        }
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
        // (80,000 runs of some words a frame: in pieces of work. A copy the page path
        // planned has no words — every run of a page is a copy — so its ranges are not
        // walked for them at all.)
        let mut to = memory.data + copy.pairs.0 as usize;
        if copy.pairs.1 > 0 {
            for ranges in ranges.chunks(RUNS_AT_A_TIME) {
                let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
                if words > 0 {
                    work.push((from, ranges, to));
                    to += words * 8;
                }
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

#[cfg(test)]
mod s1_tests {
    use super::covered;

    /// The counter's arithmetic: the bytes of the ranges that the runs hold, and nothing
    /// else. It is what says the page path lost no byte, so it has to be exact at the ends —
    /// a run that starts before a range, one that ends inside it, a run that holds nothing.
    #[test]
    fn the_bytes_the_two_shapes_have_in_common_are_the_runs_inside_the_ranges() {
        let ranges = [(100usize, 200usize), (4000, 5000), (9000, 9010)];
        // (The page plan of those ranges: page 0, pages 0-1, page 2.)
        let runs = [(0u64, 4096u64), (4096, 4096), (8192, 4096)];
        assert_eq!(covered(&ranges, &runs), 100 + 1000 + 10, "every byte of the ranges is in a run");
        // (A run clipped short, as a copy's last page is: the bytes past it are not in any
        // run, and the counter must not count them.)
        assert_eq!(covered(&ranges, &[(0, 4096), (4096, 4096), (8192, 100)]), 100 + 1000);
        // (A run left out, which is the falsified run's arithmetic.)
        assert_eq!(covered(&ranges[..1], &runs), 100);
        // (A range that is only part of a page.)
        assert_eq!(covered(&[(4100, 4104)], &runs), 4);
        assert_eq!(covered(&[(0, 4096)], &[]), 0, "no run, no byte");
    }

    /// One frame's counter: the two paths' totals, what they share, and the one number that
    /// must be 0 — which it is not when a run is left out (the falsified switch's shape).
    #[test]
    fn the_counter_of_a_frame_is_both_paths_bytes_and_what_they_have_in_common() {
        let mut frame = super::Bytes::default();
        frame.add(100, 4096, 100, 2, 1, false);
        frame.add(50, 4096, 50, 1, 1, false);
        assert_eq!((frame.old, frame.new, frame.common), (150, 8192, 150));
        assert_eq!((frame.ranges, frame.runs, frame.takes), (3, 2, 2));
        assert_eq!(frame.missed(), 0, "the page path carried every byte the ranges held");
        assert_eq!(frame.ratio(), 8192.0 / 150.0);
        // (A copy the plan called whole goes up as its ranges: its bytes count on both
        // sides, no run of the page path's, and nothing missed.)
        frame.add(1200, 1200, 1200, 4, 0, true);
        assert_eq!((frame.old, frame.new, frame.common), (1350, 9392, 1350));
        assert_eq!((frame.whole, frame.takes, frame.missed()), (1, 3, 0));
        // (A run left out: the bytes it held are missed, and the counter says so.)
        frame.add(30, 0, 0, 1, 0, false);
        assert_eq!(frame.missed(), 30, "the counter can fail");
    }
}

/// S1's plan of a dirty range list, without a device: the page runs, and the counter's
/// `common` equal to the range path's total — the evidence that the page path is a
/// replacement and not a loss.
#[cfg(all(test, feature = "diagnostics"))]
mod s1_plan_tests {
    use super::covered;
    use victory2_s1::{PAGE, Pages, Upload, plan};

    #[test]
    fn the_page_plan_of_a_dirty_range_list_covers_all_of_it() {
        let len = 1u64 << 20;
        let ranges = [(0usize, 1usize), (4090, 4100), (8192, 12000), (len as usize - 3, len as usize)];
        let runs = match plan(len, &Pages::from_ranges(0, &ranges)) {
            Upload::Runs(runs) => runs,
            other => panic!("a page plan of a few ranges was {other:?}"),
        };
        let old: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
        assert_eq!(covered(&ranges, &runs), old, "every byte the range path would send is in a run");
        // (The runs are pages: page-aligned, inside the copy, and adjacent pages merged.)
        for &(at, bytes) in &runs {
            assert_eq!(at % PAGE, 0, "a run starts at a page");
            assert!(at + bytes <= len, "and stays inside the copy");
        }
        assert!(runs.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0), "adjacent pages are one run");
        // (The page unit is coarser than the ranges: the runs hold more bytes than they
        // send, which is the rounding the line prints beside the two totals.)
        assert!(runs.iter().map(|&(_, bytes)| bytes).sum::<u64>() > old);
        // (A run left out, as the falsified switch leaves one: the counter must see it.)
        assert!(covered(&ranges, &runs[1..]) < old, "the counter can fail");
    }
}
