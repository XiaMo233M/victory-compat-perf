//! Diagnostics: switches that change while the title runs, so that one run
//! measures both sides in the same scene. `VICTORY_AB=<seconds>,<switch>[,<switch>..]`:
//! every so many seconds, at a present, the next phase begins; switch number
//! n is on in the phases whose number has bit n, so that all combinations
//! come one after another, again and again. Each phase's frame times are
//! logged at its end (the frames of its first second left out). A switch
//! named here does not go by its own variable any more.
//!
//! Two more pieces make one run's numbers comparable with another run's
//! (`docs/victory2/measure-protocol.md`):
//!
//! - **The gate**, `VICTORY_AB_GATE=<k>`: no phase begins until `k` frames
//!   in a row drew the world — [`world_draws`] draws, 1,000 unless
//!   `VICTORY_AB_WORLD_DRAWS` says otherwise. The walk the title opens with
//!   is driven by a clock and loading one run is not loading the next, so
//!   phases counted in seconds from the first present do not line up; phases
//!   counted from the frame the world began do. While the gate waits, every
//!   switch is off and nothing is measured; the wait is logged (every ten
//!   seconds, and once when it ends), so a run that never reached the world
//!   says so instead of reporting menu frames as an arm.
//! - **The fingerprint**, printed every `VICTORY_AB_FINGERPRINT` seconds (60
//!   unless given, `0` turns it off): the draws of the first world frame, and
//!   the median and the nine tenths of the world frames' draws so far. Two
//!   runs whose fingerprints differ by more than 5 % are not the same scene
//!   and are not compared (`scripts/measure-pairs.ps1` makes that call).
//! - **The stop**, `VICTORY_AB_PAIRS=<n>`: the run ends itself once it holds
//!   `n` pairs of the kind the analysis tool keeps — an OFF phase and the ON
//!   phase right after it, both having drawn the world, both with frames
//!   enough to median, and the two within 5 % of the same draws a frame. How
//!   long a run must be is then answered by the scene's own pace and not by a
//!   number of seconds typed in advance; the harness keeps a ceiling beside
//!   it, because a scene that never holds still would otherwise never stop.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Asked {
    seconds: f64,
    switches: Vec<String>,
}

fn parse(text: &str) -> Option<Asked> {
    let mut parts = text.split(',').map(str::trim);
    let seconds = parts.next()?.parse::<f64>().ok().filter(|s| *s > 1.0)?;
    let switches: Vec<String> = parts.filter(|s| !s.is_empty()).map(str::to_string).collect();
    (!switches.is_empty() && switches.len() <= 8).then_some(Asked { seconds, switches })
}

fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED.get_or_init(|| parse(&std::env::var("VICTORY_AB").ok()?)).as_ref()
}

/// The frames in a row the gate waits for, read from its own text (`0`, or
/// anything that is not a number, is off).
fn parse_gate(text: Option<&str>) -> Option<u64> {
    text?.trim().parse::<u64>().ok().filter(|k| *k > 0)
}

/// The gate's frames in a row (`VICTORY_AB_GATE`; off when unset).
fn gate() -> Option<u64> {
    static GATE: OnceLock<Option<u64>> = OnceLock::new();
    *GATE.get_or_init(|| parse_gate(std::env::var("VICTORY_AB_GATE").ok().as_deref()))
}

/// The draws a frame needs to count as the world, read from its own text.
fn parse_world_draws(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse::<u64>().ok()).filter(|d| *d > 0).unwrap_or(1_000)
}

/// The draws a frame needs to count as the world (`VICTORY_AB_WORLD_DRAWS`,
/// 1,000 unless given). The gate and the fingerprint both go by it, so that
/// the run that is measured and the run it is compared with agree on what
/// the world is.
pub(crate) fn world_draws() -> u64 {
    static DRAWS: OnceLock<u64> = OnceLock::new();
    *DRAWS.get_or_init(|| parse_world_draws(std::env::var("VICTORY_AB_WORLD_DRAWS").ok().as_deref()))
}

/// How often the fingerprint is printed, in seconds, from its own text.
fn parse_fingerprint(text: Option<&str>) -> u64 {
    text.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60)
}

/// How often the scene's fingerprint is printed (`VICTORY_AB_FINGERPRINT`,
/// seconds; 60 unless given; `0`: never).
fn fingerprint_seconds() -> u64 {
    static SECONDS: OnceLock<u64> = OnceLock::new();
    *SECONDS.get_or_init(|| parse_fingerprint(std::env::var("VICTORY_AB_FINGERPRINT").ok().as_deref()))
}

/// How many pairs a run collects before it stops, from its own text.
fn parse_pairs(text: Option<&str>) -> Option<u64> {
    text?.trim().parse::<u64>().ok().filter(|p| *p > 0)
}

/// `VICTORY_AB_PAIRS=<n>`: the run stops itself once it holds `n` pairs that
/// pass the protocol's gate (off when unset). The run's length then answers
/// to how fast the scene lets pairs be taken, not to a number of seconds
/// typed in advance; the harness keeps a ceiling beside it.
fn pairs_wanted() -> Option<u64> {
    static PAIRS: OnceLock<Option<u64>> = OnceLock::new();
    *PAIRS.get_or_init(|| parse_pairs(std::env::var("VICTORY_AB_PAIRS").ok().as_deref()))
}

/// The switches that are on now, a bit each.
static BITS: AtomicU32 = AtomicU32::new(0);

/// Whether `switch` is on now, if it is one of those that change.
pub(crate) fn pick(switch: &str) -> Option<bool> {
    bit(switch).map(on)
}

/// The number of `switch` among those that change.
pub(crate) fn bit(switch: &str) -> Option<u32> {
    Some(asked()?.switches.iter().position(|s| s == switch)? as u32)
}

/// Whether the switch of that number is on now.
pub(crate) fn on(bit: u32) -> bool {
    BITS.load(Relaxed) >> bit & 1 != 0
}

/// The frames in a row that drew the world, after one more frame that drew
/// `draws` of them: a frame under the threshold breaks the run.
fn streak(after: u64, draws: u64, threshold: u64) -> u64 {
    if draws >= threshold { after + 1 } else { 0 }
}

/// What one phase measured, kept for the pair the run may stop on.
#[derive(Clone, Copy)]
struct Taken {
    bits: u32,
    frames: usize,
    median: f32,
    per_frame: f64,
}

/// The frames a phase needs before it is measured: the first second is left
/// out, so about three seconds of a four-second phase. Eight frames is what a
/// 400 ms frame gives in that time — this title's heavy part runs at two and a
/// half frames a second, and a phase of it holds seven to nine samples.
const PAIR_FRAMES: usize = 8;

/// Whether `off` and the `on` right after it make a pair the analysis tool
/// would keep: both phases drew the world, both have frames to median, and
/// the two drew no more than 5 % different draws a frame. The same three
/// rules as `scripts/measure-pairs.ps1`; a run that stops on this count stops
/// on pairs that tool will count too.
fn pair_counts(off: &Taken, on: &Taken, threshold: u64) -> bool {
    let world = threshold as f64;
    off.bits == 0
        && on.bits == 1
        && off.frames >= PAIR_FRAMES
        && on.frames >= PAIR_FRAMES
        && off.per_frame >= world
        && on.per_frame >= world
        && ((on.per_frame - off.per_frame) / off.per_frame * 100.0).abs() <= 5.0
}

/// The median and the nine tenths of a run's draws, the input left as it is.
fn tenths(draws: &[u32]) -> (u32, u32) {
    if draws.is_empty() {
        return (0, 0);
    }
    let mut sorted = draws.to_vec();
    sorted.sort_unstable();
    let n = sorted.len();
    let median = if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2 };
    (median, sorted[len9(n)])
}

/// What the run has seen of the phase under way.
struct Phase {
    /// The present the run's first frame ended on: seconds are counted from
    /// it, so that two runs' lines can be laid side by side.
    first: Instant,
    started: Instant,
    number: u64,
    began: Instant,
    last: Instant,
    drawn: u64,
    frames: Vec<f32>,
    draws: u64,
    /// Whether the gate has opened; until it does, nothing is measured.
    open: bool,
    /// The frames in a row that drew the world, and what the wait saw.
    run: u64,
    seen: u64,
    least: u64,
    most: u64,
    said: Instant,
    /// What the phase before this one measured, and how many pairs of them
    /// the run has that pass the gate (`VICTORY_AB_PAIRS`).
    taken: Option<Taken>,
    pairs: u64,
}

/// The frames' mean, median and nine tenths.
fn summary(frames: &mut [f32]) -> (f32, f32, f32) {
    if frames.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mean = frames.iter().sum::<f32>() / frames.len() as f32;
    frames.sort_by(f32::total_cmp);
    (mean, frames[frames.len() / 2], frames[len9(frames.len())])
}

/// The index of the nine tenths of `n` frames (the same one the phase line
/// has always used).
fn len9(n: usize) -> usize {
    n * 9 / 10
}

/// The title's present ends on this thread. `change`: called when another
/// phase begins, before any switch changes, with what `switch` is and what it
/// will be.
pub(crate) fn presented(change: impl Fn(&str, bool, bool)) {
    let now = Instant::now();
    let drawn = crate::draw::drawn();
    scene::note(now, drawn);
    let Some(asked) = asked() else {
        return;
    };
    static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
    let mut phase = PHASE.lock().unwrap_or_else(|e| e.into_inner());
    let p = phase.get_or_insert_with(|| Phase {
        first: now,
        started: now,
        number: 0,
        began: now,
        last: now,
        drawn,
        frames: Vec::new(),
        draws: 0,
        open: gate().is_none(),
        run: 0,
        seen: 0,
        least: u64::MAX,
        most: 0,
        said: now,
        taken: None,
        pairs: 0,
    });
    let drew = drawn.saturating_sub(p.drawn);
    // The frame that just ended, before `last` becomes this present: the
    // sample the phase's median is taken over.
    let since = now - p.last;
    (p.last, p.drawn) = (now, drawn);
    if !p.open {
        wait(p, now, drew, asked);
        return;
    }
    if (now - p.began).as_secs_f64() > 1.0 {
        p.frames.push(since.as_secs_f32() * 1000.0);
        p.draws += drew;
    }
    let number = ((now - p.started).as_secs_f64() / asked.seconds) as u64;
    if number == p.number {
        return;
    }
    let bits = |number: u64| (number % (1 << asked.switches.len())) as u32;
    let (was, will) = (bits(p.number), bits(number));
    let (mean, median, most) = summary(&mut p.frames);
    let on: Vec<&str> = asked.switches.iter().enumerate().filter(|(n, _)| was >> n & 1 != 0).map(|(_, s)| s.as_str()).collect();
    let frames = p.frames.len();
    tracing::info!(
        "A/B phase {} bits {was} on [{}]: {} frames, mean {mean:.1} ms, median {median:.1}, p90 {most:.1}, \
         {:.0} draws a frame, {} draws, from {:.2} s to {:.2} s",
        p.number,
        on.join(" "),
        frames,
        p.draws as f64 / frames.max(1) as f64,
        p.draws,
        (p.began - p.first).as_secs_f64(),
        (now - p.first).as_secs_f64()
    );
    for (n, switch) in asked.switches.iter().enumerate() {
        change(switch, was >> n & 1 != 0, will >> n & 1 != 0);
    }
    let took = Taken { bits: was, frames, median, per_frame: p.draws as f64 / frames.max(1) as f64 };
    let mut last = f32::NAN;
    if let Some(before) = p.taken {
        if pair_counts(&before, &took, world_draws()) {
            p.pairs += 1;
            last = median - before.median;
        }
    }
    p.taken = Some(took);
    if let Some(wanted) = pairs_wanted() {
        if p.pairs >= wanted {
            tracing::info!(
                "A/B enough: {} pairs taken at {:.2} s of the run (the last one ON - OFF {last:+.2} ms); the run stops \
                 here, at VICTORY_AB_PAIRS={wanted}",
                p.pairs,
                (now - p.first).as_secs_f64()
            );
            std::process::exit(0);
        }
    }
    BITS.store(will, Relaxed);
    (p.number, p.began, p.draws) = (number, now, 0);
    p.frames.clear();
}

/// One present while the gate is still waiting for the world: counts the run
/// of frames that drew it, and says so now and then. `open` says the wait is
/// over and the phases begin at this present.
fn wait(p: &mut Phase, now: Instant, drew: u64, asked: &Asked) {
    let k = gate().unwrap_or(0);
    let threshold = world_draws();
    p.seen += 1;
    p.least = p.least.min(drew);
    p.most = p.most.max(drew);
    p.run = streak(p.run, drew, threshold);
    if p.run >= k {
        p.open = true;
        tracing::info!(
            "A/B anchor at {:.2} s: {} frames in a row drew {} or more (the last one ends the wait); waited {:.1} s \
             over {} frames, draws {}..{}, {} phases would have turned by now; the phases begin here, every switch off",
            (now - p.first).as_secs_f64(),
            p.run,
            threshold,
            (now - p.first).as_secs_f64(),
            p.seen,
            p.least.min(p.most),
            p.most,
            ((now - p.first).as_secs_f64() / asked.seconds) as u64
        );
        p.started = now;
        p.number = 0;
        p.began = now;
        p.said = now;
        p.frames.clear();
        p.draws = 0;
        return;
    }
    if (now - p.said).as_secs_f64() < 10.0 {
        return;
    }
    p.said = now;
    tracing::info!(
        "A/B gate: waiting for {} frames in a row with draws {} or more: {:.0} s, {} frames, longest run {}, draws {}..{}",
        k,
        threshold,
        (now - p.first).as_secs_f64(),
        p.seen,
        p.run,
        p.least.min(p.most),
        p.most
    );
}

/// The scene a run is of, as the numbers two runs can be held against: the
/// draws of the first frame that drew the world, and the median and nine
/// tenths of the world frames' draws. `scripts/measure-pairs.py` refuses a
/// run whose fingerprint is more than 5 % away from the reference's.
///
/// Not a hash of the frame's pixels, on purpose: the walk the title opens
/// with is driven by a clock, so two runs reach the same *frame number* at
/// different moments of the walk, and the same *moment* at different frame
/// numbers — measured in `docs/victory2/state.md` (t81: the same
/// world-relative frames of two arms differed by 0.4 to 45 in the mean
/// pixel value). The work the frame does is the part that is comparable,
/// and it is what a switch on this layer can change.
mod scene {
    use super::*;

    /// The span of the world the fingerprint is taken over, in seconds: a
    /// fixed *time*, not a number of frames. The walk the title opens with is
    /// driven by a clock, so two runs of one binary reach the same walk
    /// position at the same number of seconds after the world begins, but at
    /// different frame numbers — a window of 120 frames covered 12 s of walk
    /// in one run and 13.2 s in the next, and the two runs' medians came out
    /// 7.7 % apart (`t88`). Counting seconds puts the window on the walk, not
    /// on the frame rate.
    const WINDOW_SECONDS: f64 = 30.0;

    struct Scene {
        first: Instant,
        last: u64,
        frames: u64,
        /// When the first world frame ended; `None` until the world begins.
        from: Option<Instant>,
        world: Vec<u32>,
        first_world: Option<u32>,
        said: Instant,
    }

    /// One present: counts the frame, keeps the world's first
    /// [`WINDOW_SECONDS`] of draws, and prints the fingerprint when it is due.
    pub(super) fn note(now: Instant, drawn: u64) {
        let seconds = fingerprint_seconds();
        if seconds == 0 {
            return;
        }
        static SCENE: Mutex<Option<Scene>> = Mutex::new(None);
        let mut scene = SCENE.lock().unwrap_or_else(|e| e.into_inner());
        let s = scene.get_or_insert_with(|| Scene {
            first: now,
            last: drawn,
            frames: 0,
            from: None,
            world: Vec::new(),
            first_world: None,
            said: now,
        });
        let drew = drawn.saturating_sub(s.last);
        s.last = drawn;
        s.frames += 1;
        if drew < world_draws() {
            return;
        }
        let drew = drew.min(u64::from(u32::MAX)) as u32;
        s.first_world.get_or_insert(drew);
        let from = *s.from.get_or_insert(now);
        let open = (now - from).as_secs_f64() <= WINDOW_SECONDS;
        if open {
            s.world.push(drew);
        }
        if (now - s.said).as_secs_f64() < seconds as f64 {
            return;
        }
        s.said = now;
        let (median, most) = tenths(&s.world);
        let closed = if open { "" } else { ", the window closed: these no longer change" };
        tracing::info!(
            "scene fingerprint at {:.0} s: {} frames seen, {} of them the world ({} draws or more); the first world \
             frame drew {}; the world's first {:.0} s: draws median {median}, p90 {most} over {} frames{closed}",
            (now - s.first).as_secs_f64(),
            s.frames,
            s.world.len(),
            world_draws(),
            s.first_world.unwrap_or(0),
            WINDOW_SECONDS,
            s.world.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_and_seconds_are_read_and_frames_summed_up() {
        let a = parse("10, VICTORY_A,VICTORY_B").unwrap();
        assert_eq!((a.seconds, a.switches), (10.0, vec!["VICTORY_A".to_string(), "VICTORY_B".to_string()]));
        assert!(parse("10").is_none());
        assert!(parse("x,VICTORY_A").is_none());
        assert!(parse("0,VICTORY_A").is_none());
        assert_eq!(summary(&mut [30.0, 10.0, 20.0]), (20.0, 20.0, 30.0));
        assert_eq!(summary(&mut []), (0.0, 0.0, 0.0));
        assert_eq!(pick("VICTORY_NONE_SUCH"), None);
    }

    #[test]
    fn the_gate_counts_frames_in_a_row_that_drew_the_world() {
        let (threshold, k) = (1_000, 3);
        // One frame under the threshold starts the count again.
        let mut run = 0;
        for draws in [1_200, 1_500, 900] {
            run = streak(run, draws, threshold);
        }
        assert_eq!(run, 0, "the 900 broke the run of two");
        // Three in a row open a gate of three, and more than three still do.
        let mut run = 0;
        for draws in [1_200, 1_500, 2_000] {
            run = streak(run, draws, threshold);
        }
        assert_eq!(run, k);
        assert_eq!(streak(3, 5_000, 1_000), 4);
    }

    #[test]
    fn a_pair_counts_only_when_both_sides_drew_the_world_and_the_same_amount_of_it() {
        let off = Taken { bits: 0, frames: 30, median: 100.0, per_frame: 3_400.0 };
        let on = Taken { bits: 1, frames: 30, median: 103.0, per_frame: 3_400.0 };
        assert!(pair_counts(&off, &on, 1_000));
        // The scene moved 6 %: the pair is void.
        let moved = Taken { per_frame: 3_604.0, ..on };
        assert!(!pair_counts(&off, &moved, 1_000));
        // 5 % exactly is still a pair (the tool's gate is `> 5`).
        let edge = Taken { per_frame: 3_570.0, ..on };
        assert!(pair_counts(&off, &edge, 1_000));
        // A menu phase is not the world.
        let menu = Taken { per_frame: 12.0, ..off };
        assert!(!pair_counts(&menu, &Taken { per_frame: 12.0, ..on }, 1_000));
        // Too few frames to median.
        assert!(!pair_counts(&Taken { frames: 7, ..off }, &on, 1_000));
        assert!(pair_counts(&Taken { frames: 8, ..off }, &on, 1_000));
        // The pair is OFF then ON, in that order.
        assert!(!pair_counts(&on, &off, 1_000));
    }

    #[test]
    fn the_gate_and_the_threshold_and_the_period_have_defaults() {
        assert_eq!(parse_gate(None), None);
        assert_eq!(parse_gate(Some("0")), None);
        assert_eq!(parse_gate(Some(" 3 ")), Some(3));
        assert_eq!(parse_gate(Some("many")), None);
        assert_eq!(parse_world_draws(None), 1_000);
        assert_eq!(parse_world_draws(Some("0")), 1_000);
        assert_eq!(parse_world_draws(Some("1500")), 1_500);
        assert_eq!(parse_fingerprint(None), 60);
        assert_eq!(parse_fingerprint(Some("0")), 0);
        assert_eq!(parse_fingerprint(Some("30")), 30);
        assert_eq!(parse_pairs(None), None);
        assert_eq!(parse_pairs(Some("0")), None);
        assert_eq!(parse_pairs(Some("12")), Some(12));
    }

    #[test]
    fn a_fingerprint_is_the_median_and_the_nine_tenths_of_the_world_frames() {
        assert_eq!(tenths(&[]), (0, 0));
        assert_eq!(tenths(&[7]), (7, 7));
        let draws: Vec<u32> = (1..=10).collect();
        assert_eq!(tenths(&draws), (5, 10), "sorts before it reads; an even count averages the two middle");
        assert_eq!(tenths(&[10, 1, 9, 2]), (5, 10));
        assert_eq!(tenths(&[1, 2, 3]), (2, 3));
    }
}
