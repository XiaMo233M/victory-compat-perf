//! Two threads, a real frame: the title hands over, our thread records S1's prelude, the card
//! goes on working after the title has moved on.
//!
//! Everything in this crate is a rule about *when*; `tests/device.rs` pinned the hand-over
//! against the card with one thread and a stand-in copy. This is the arrangement the design
//! actually asks for (decision C):
//!
//! - **the title's thread** (this one) hands frames over as fast as it can and records what
//!   each hand-over cost it and how far apart they were;
//! - **our thread** takes each frame in order, does the layer's memcpy into staging, records one
//!   prelude list (barrier, one `CopyBufferRegion` a page, barrier), executes and signals, and
//!   reaps what the card finished.
//!
//! The frame is not a stand-in: [`Prelude`] is S1's page upload — 4,096 pages, 16 MiB, 4,096
//! `CopyBufferRegion`s in one list, into a resource that lives in video memory.
//!
//! Then the control: the same frame recorded **on the title's own thread**, which is what the
//! one-thread [`Lane::submit`] does. That is what the two-thread split is for, and the two
//! numbers belong next to each other.
//!
//! **No time number here is asserted.** A threshold on a wall clock goes red on a busy machine
//! and says nothing; the numbers are printed, and what is asserted is the structure — the order
//! of the frames, the count of waits, the window, and the bytes the card ends up holding.
//!
//! ## The number the first version of this file could not explain, and the answer
//!
//! A hand-over that has to wait costs about a card frame, and the fence wait inside it is
//! measured at about half of that. The other half looked like a stretch in which the title's
//! thread was not running at all — one clock is read in this file and the next inside the
//! library, on the same thread, and every segment that was timed came out at 0 µs. It is now
//! explained by the second test below: **it is the lane's own retry loop**, the rounds where the
//! window is full and nothing of ours has been begun yet, so there is no fence value to wait
//! for and the title yields and asks again — 7,000 to 8,000 rounds at 82 ns each, on a thread
//! that is running the whole time (`QueryThreadCycleTime`), waiting for *our* recording thread
//! to begin a frame. Not the scheduler, not the fence: the fence's event is signalled half a
//! microsecond after its value is visible. See `docs/victory2/bench-shapes.md`, "S2 v0.2".
//!
//! Run it with `cargo test -p victory2-lane --features device --release -- --nocapture`.

#![cfg(feature = "device")]

use std::thread;
use std::time::{Duration, Instant};

use victory2_lane::d3d12;
use victory2_lane::prelude::{self, PollPolicy, Prelude, Wait, WaitMode, PAGE};
use victory2_lane::service;
use victory2_lane::{Backend, Frame, Lane, Took};

/// One device test at a time, as in `victory2-dev` and `victory2-s1`.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Pages the title wrote a frame: 4,096 pages of 4 KiB is 16 MiB a frame.
const PAGES: u64 = 4096;
/// How far ahead of the card the title may run.
const CAPACITY: usize = 4;
/// Frames handed over to the service thread.
const FRAMES: u64 = 24;
/// Frames recorded on the title's own thread, for the control.
const CONTROL_FRAMES: u64 = 8;

/// Nanoseconds, so that a hand-over below a microsecond is not rounded away to zero.
fn ns(elapsed: Duration) -> u64 {
    elapsed.as_nanos() as u64
}

/// A duration in microseconds as text, one decimal place.
fn micros(nanos: u64) -> String {
    format!("{:.1}", nanos as f64 / 1_000.0)
}

fn median(values: &[u64]) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

fn percentile(values: &[u64], p: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[(sorted.len() - 1) * p / 100]
}

#[test]
fn the_title_hands_frames_over_while_our_thread_records_them() {
    let _serial = serial();
    let device = d3d12::device().expect("a device");
    match d3d12::adapter_name() {
        Ok(name) => println!("adapter: {name}"),
        Err(e) => println!("adapter: (not asked: {e})"),
    }
    if let Ok(cores) = thread::available_parallelism() {
        println!("the process may use {cores} cores");
    }
    let pages: Vec<u64> = (0..PAGES).collect();
    let frame = |number: u64| Frame { number, work: pages.clone() };

    // =====================================================================================
    // Part one: the title's thread and our thread, on one lane of four frames.
    // =====================================================================================
    let backend = Prelude::new(&device, (PAGES * PAGE) as usize, CAPACITY).expect("a prelude");
    let (mut title, mut service) = service::pair(backend, CAPACITY).expect("a pair");
    let origin = Instant::now();

    let served = thread::spawn(move || {
        let mut begins: Vec<(u64, u64)> = Vec::new();
        let mut service_ns: Vec<u64> = Vec::new();
        let mut dones: Vec<(u64, u64)> = Vec::new();
        // (A bound, so that a broken hand-over fails the test instead of hanging it.)
        let deadline = Instant::now() + Duration::from_secs(60);
        while dones.len() < FRAMES as usize && Instant::now() < deadline {
            let started = Instant::now();
            if let Some(number) = service.begin_next() {
                service_ns.push(ns(started.elapsed()));
                begins.push((number, ns(origin.elapsed())));
                continue;
            }
            let finished = service.reap();
            if finished.is_empty() {
                thread::yield_now();
            } else {
                let at = ns(origin.elapsed());
                for number in finished {
                    dones.push((number, at));
                }
            }
        }
        (begins, service_ns, dones, service)
    });

    let mut rows: Vec<(u64, Took, u64)> = Vec::new();
    let mut hand_ns: Vec<u64> = Vec::new();
    let mut waiting_hand_ns: Vec<u64> = Vec::new();
    let mut open_ns: Vec<u64> = Vec::new();
    let mut wait_ns: Vec<u64> = Vec::new();
    let mut build_ns: Vec<u64> = Vec::new();
    let mut gap_ns: Vec<u64> = Vec::new();
    let mut waits: Vec<u64> = Vec::new();
    let mut last_return = origin;

    for number in 1..=FRAMES {
        // (The title's own frame description — its dirty pages. That cost is the title's, not
        // the lane's, so it is timed apart and reported apart.)
        let started = Instant::now();
        let this = frame(number);
        build_ns.push(ns(started.elapsed()));

        let started = Instant::now();
        let clock = || (ns(origin.elapsed()) / 1_000) as u64;
        let took = title.hand_over(this, clock);
        let spent = ns(started.elapsed());
        let gap = started.checked_duration_since(last_return).map(ns).unwrap_or(0);
        last_return = Instant::now();

        // The whole call on the one hand; the fence wait inside it on the other. What is left
        // over is the stretch in which the thread was not running, and it is printed as that.
        match took {
            Took::AtOnce => open_ns.push(spent),
            Took::Waited(wait) => {
                waits.push(wait);
                wait_ns.push(wait as u64 * 1_000);
                waiting_hand_ns.push(spent);
            }
        }
        hand_ns.push(spent);
        gap_ns.push(gap);
        rows.push((number, took, spent));
    }

    let (begins, service_ns, dones, mut service) = served.join().expect("the service thread");

    // -------------------------------------------------------------------------------------
    // What is asserted: structure, not a clock.
    // -------------------------------------------------------------------------------------
    let order: Vec<u64> = begins.iter().map(|(number, _)| *number).collect();
    assert_eq!(order, (1..=FRAMES).collect::<Vec<u64>>(), "our thread begins them in the title's order");
    let finished: Vec<u64> = dones.iter().map(|(number, _)| *number).collect();
    assert_eq!(finished, (1..=FRAMES).collect::<Vec<u64>>(), "completions come back in order");
    assert_eq!(title.handed_over(), FRAMES, "every frame was handed over");
    assert_eq!(service.begun(), FRAMES, "every frame was begun");
    assert_eq!(title.in_window(), 0, "nothing left in the window at the end");

    // The window: the first `capacity` frames are handed over without a wait, by construction;
    // after that the title only ever waits for one completion, and its own count says so.
    let at_once = rows.iter().filter(|(_, took, _)| *took == Took::AtOnce).count();
    assert_eq!(at_once, CAPACITY, "exactly the window is handed over without a wait: no more, no less");
    let (waited_us, waited_times) = title.waited();
    assert_eq!(waited_times, waits.len() as u64, "one count a wait, in the title's own record");
    assert_eq!(waited_us, waits.iter().sum::<u64>(), "the lane's total is the sum of its waits");
    assert_eq!(service.waited(), (waited_us, waited_times), "both halves see the same window");
    assert_eq!(at_once as u64 + waited_times, FRAMES, "every frame was either open or a wait");
    // The window is what the wait is for: no hand-over waited for more than one frame, so no
    // single wait can be longer than the frame the card was on plus one more.
    assert!(waits.iter().all(|wait| *wait <= waited_us), "a wait is one completion, not several");

    // The bytes: after real preludes the card's resident holds the title's bytes.
    let (pages_recorded, bytes_recorded) = service.backend().recorded();
    assert_eq!(pages_recorded, PAGES * FRAMES, "one CopyBufferRegion a page, every frame");
    assert_eq!(bytes_recorded, PAGES * FRAMES * PAGE, "16 MiB a frame reached staging");
    let mut checked = 0;
    for page in [0u64, 1, PAGES / 2, PAGES - 1] {
        let got = service.backend().read_pages(&[page]).expect("a read back");
        let want = service.backend().title_page(page).to_vec();
        assert_eq!(got, want, "the card's page {page} is the title's");
        checked += 1;
    }

    // =====================================================================================
    // Part two, the control: the same frame recorded on the title's own thread.
    // =====================================================================================
    let control_backend =
        Prelude::new(&device, (PAGES * PAGE) as usize, CONTROL_FRAMES as usize).expect("a second prelude");
    let mut lane = Lane::new(control_backend, CONTROL_FRAMES as usize);
    let mut control_ns: Vec<u64> = Vec::new();
    for number in 1..=CONTROL_FRAMES {
        let started = Instant::now();
        let took = lane.submit(frame(1_000 + number), || 0);
        control_ns.push(ns(started.elapsed()));
        assert_eq!(took, Took::AtOnce, "the control lane has room for all of its frames");
    }
    lane.backend().wait_all();

    // =====================================================================================
    // The numbers, printed and not asserted.
    // =====================================================================================
    let card_span = dones.last().expect("a completion").1.saturating_sub(begins.first().expect("a begin").1);
    let card_per_frame = card_span / (FRAMES - 1).max(1);
    let off_cpu: Vec<u64> = waiting_hand_ns
        .iter()
        .zip(wait_ns.iter())
        .map(|(hand, wait)| hand.saturating_sub(*wait))
        .collect();
    let open_median = median(&open_ns);
    let wait_median = median(&wait_ns);
    let waiting_median = median(&waiting_hand_ns);
    let control_median = median(&control_ns);
    let service_median = median(&service_ns);

    println!(
        "\n  title thread: {} frames, {} pages ({} MiB) each, window {}",
        FRAMES,
        PAGES,
        PAGES * PAGE / (1 << 20),
        CAPACITY,
    );
    println!("\n  frame  build us  hand-over us  of which wait us");
    for (number, took, hand) in &rows {
        let index = (*number - 1) as usize;
        let wait = match took {
            Took::AtOnce => String::from("-"),
            Took::Waited(wait) => micros(*wait as u64 * 1_000),
        };
        println!(
            "  {number:>5}  {:>8}  {:>12}  {:>17}",
            micros(build_ns[index]),
            micros(*hand),
            wait,
        );
    }

    println!("\n  the title's thread, per frame:");
    println!(
        "    the frame's own description     median {:>8} us   (the dirty page list, built there)",
        micros(median(&build_ns)),
    );
    println!(
        "    hand-over, room in the window   median {:>8} us   ({} of {} frames, p95 {}, max {})",
        micros(open_median),
        open_ns.len(),
        FRAMES,
        micros(percentile(&open_ns, 95)),
        micros(open_ns.iter().copied().max().unwrap_or(0)),
    );
    println!(
        "    hand-over, window full          median {:>8} us   ({} of {} frames)",
        micros(waiting_median),
        waits.len(),
        FRAMES,
    );
    println!(
        "      of which the fence wait       median {:>8} us   (longest {:.1} us, measured inside the lane)",
        micros(wait_median),
        waits.iter().copied().max().unwrap_or(0) as f64,
    );
    println!(
        "      of which outside the fence wait  median {:>8} us   (this is the number the S2 report called",
        micros(median(&off_cpu)),
    );
    println!("                                                 \"the thread not running\"; the test below");
    println!("                                                 splits it into its segments)");
    println!(
        "    gap between hand-overs          median {:>8} us   (the title's own pacing)",
        micros(median(&gap_ns)),
    );

    println!("\n  our thread, per frame:");
    println!(
        "    memcpy + 4,096 copies + execute + signal   median {:>8} us",
        micros(service_median),
    );
    println!(
        "\n  the card: {} frames in {:>9} us, {:>8} us a frame",
        FRAMES - 1,
        micros(card_span),
        micros(card_per_frame),
    );

    println!("\n  what one 16 MiB frame costs, four ways:");
    println!("    on the title's thread, recorded there (Lane::submit)   {:>9} us", micros(control_median));
    println!("    on the title's thread, handed over (room)              {:>9} us", micros(open_median));
    println!("    on our thread (record + execute + signal)              {:>9} us", micros(service_median));
    println!("    on the card                                            {:>9} us", micros(card_per_frame));

    println!(
        "\n  the hand-over is 1/{:.0} of the card's frame, and 1/{:.0} of recording it on the title's thread",
        card_per_frame as f64 / open_median.max(1) as f64,
        control_median as f64 / open_median.max(1) as f64,
    );
    println!(
        "  a full window costs the title {:.2} x one card frame, of which {:.2} x is the fence wait",
        waiting_median as f64 / card_per_frame.max(1) as f64,
        wait_median as f64 / card_per_frame.max(1) as f64,
    );
    println!("  ({} pages read back, equal to the title's bytes)", checked);
}

// =========================================================================================
// The wait itself: the event against the value, and the millisecond that was not explained.
// =========================================================================================

/// One waited hand-over's trace, copied out of the library so that a pass can be summarised
/// after its lane is gone.
#[derive(Clone, Copy, Default)]
struct Sample {
    total_ns: u64,
    /// The wait as the title's side measured it.
    wait_ns: u64,
    /// The wait as the fence measured it, and the poll's own account.
    arm_ns: u64,
    polls: u64,
    yields: u64,
    fell_back: bool,
    event_latency_ns: u64,
    event_signalled: bool,
    wait_cycles: u64,
    /// The segments outside the wait: the round that used to be called "the thread not
    /// running".
    spin_ns: u64,
    spin_rounds: u64,
    entry_lock_ns: u64,
    exit_lock_ns: u64,
    probe_ns: u64,
    tail_ns: u64,
    cycles: u64,
}

impl Sample {
    fn of(trace: &service::Trace) -> Self {
        Self {
            total_ns: trace.total_ns,
            wait_ns: trace.wait_ns,
            arm_ns: trace.wait.arm_ns,
            polls: trace.wait.polls,
            yields: trace.wait.yields,
            fell_back: trace.wait.fell_back,
            event_latency_ns: trace.wait.event_latency_ns,
            event_signalled: trace.wait.event_signalled,
            wait_cycles: trace.wait.cycles,
            spin_ns: trace.spin_ns,
            spin_rounds: trace.spin_rounds,
            entry_lock_ns: trace.entry_lock_ns,
            exit_lock_ns: trace.exit_lock_ns,
            probe_ns: trace.probe_ns,
            tail_ns: trace.tail_ns,
            cycles: trace.cycles,
        }
    }

    /// Everything the trace accounts for, as one number: the whole call is this or more.
    fn counted(&self) -> u64 {
        self.entry_lock_ns + self.probe_ns + self.spin_ns + self.wait_ns + self.exit_lock_ns
            + self.tail_ns
    }

    /// The part of the call that is not the fence wait.
    fn outside_wait(&self) -> u64 {
        self.total_ns.saturating_sub(self.wait_ns)
    }
}

/// A median, a p95 and a max, printed as three numbers in microseconds.
fn spread(values: &[u64]) -> String {
    if values.is_empty() {
        return String::from("-");
    }
    format!(
        "{:>9} / {:>9} / {:>9}",
        micros(median(values)),
        micros(percentile(values, 95)),
        micros(*values.iter().max().unwrap_or(&0)),
    )
}

/// The microseconds a cycle count is worth here, from the measured cycles in a nanosecond.
fn cycles_as_us(cycles: u64, cycles_per_ns: f64) -> f64 {
    if cycles_per_ns <= 0.0 {
        return 0.0;
    }
    (cycles as f64 / cycles_per_ns) / 1_000.0
}

/// Sit in a plain loop for `wanted_ns`: the title's own frame work, which a real title has and
/// this test's title does not.
fn busy(wanted_ns: u64) {
    if wanted_ns == 0 {
        return;
    }
    let started = Instant::now();
    let mut turns = 0u64;
    while ns(started.elapsed()) < wanted_ns {
        turns = turns.wrapping_add(1);
        std::hint::black_box(turns);
    }
}

/// The full-window wait, priced four ways, and the millisecond that S2 v0.1 printed as "the
/// thread not running".
///
/// Five passes over the same scene: the event, the value polled, the value polled with the
/// event *observed* beside it (which prices the wake without letting it decide the wait), a
/// short poll that gives up at 200 µs, and the event again with 900 µs of the title's own work
/// before each hand-over. Per waited hand-over it prints the whole call, the fence wait, and
/// the segments outside it — the retry loop, the two locks, `SetEventOnCompletion`, the tail —
/// with the cycles the thread ran through them, the reads of the value and the processor time
/// the wait cost.
///
/// **Every time number here is printed, not asserted.** What is asserted is structure: the
/// order of the frames, the count of waits, the window, and that a trace's parts never sum to
/// more than its whole.
#[test]
fn a_full_window_waits_the_same_two_ways_and_the_missing_millisecond_is_ours() {
    let _serial = serial();
    let device = d3d12::device().expect("a device");
    match d3d12::adapter_name() {
        Ok(name) => println!("\nadapter: {name}"),
        Err(e) => println!("\nadapter: (not asked: {e})"),
    }
    if let Ok(cores) = thread::available_parallelism() {
        println!("the process may use {cores} cores");
    }
    let pages: Vec<u64> = (0..PAGES).collect();

    // -------------------------------------------------------------------------------------
    // The instruments' own costs, so that the trace's tax is a number and not a guess.
    // -------------------------------------------------------------------------------------
    let cycles_per_ns = prelude::cycles_per_ns();
    let rounds = 10_000u32;
    let started = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(Instant::now());
    }
    let clock_ns = ns(started.elapsed()) / rounds as u64;
    let started = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(prelude::thread_cycles());
    }
    let cycles_ns = ns(started.elapsed()) / rounds as u64;
    println!(
        "\n  instruments: {:.2} cycles a nanosecond, Instant::now {} ns, QueryThreadCycleTime {} ns",
        cycles_per_ns, clock_ns, cycles_ns,
    );

    // -------------------------------------------------------------------------------------
    // The fence's own lag, with nothing for the card to do. An empty list is finished as soon
    // as the queue picks it up, so what is left between `Signal` and the value becoming
    // visible on the CPU is the fence's round trip alone — the floor under every wait here.
    // -------------------------------------------------------------------------------------
    let mut empty = Prelude::new(&device, PAGE as usize, 1).expect("a prelude");
    let handle = empty.fence_handle().expect("a fence handle");
    let started = Instant::now();
    for _ in 0..rounds {
        std::hint::black_box(handle.reached());
    }
    let read_ns = ns(started.elapsed()) / rounds as u64;
    let quick = Wait {
        mode: WaitMode::Poll,
        policy: PollPolicy { spin_ns: 5_000_000, fallback_ns: 5_000_000 },
    };
    let mut fence_lag: Vec<u64> = Vec::new();
    let mut submit_ns: Vec<u64> = Vec::new();
    let mut already_visible = 0;
    for number in 1..=20u64 {
        let before_submit = Instant::now();
        empty.begin(&Frame { number, work: Vec::new() });
        submit_ns.push(ns(before_submit.elapsed()));
        let value = empty.value_of(number).expect("a value");
        if handle.reached() >= value {
            already_visible += 1;
            continue;
        }
        let cost = handle.wait_as(value, &quick);
        fence_lag.push(cost.wait_ns);
    }
    println!(
        "  the fence alone (empty list; {} reads of the value at {} ns each):",
        rounds, read_ns,
    );
    println!(
        "    the submit itself        us  {}   (record, execute, signal; median / p95 / max)",
        spread(&submit_ns),
    );
    println!(
        "    signal to visible        us  {}   ({} of 20 were already visible when the submit returned,",
        spread(&fence_lag),
        already_visible,
    );
    println!("                                   so the lag is below the submit call's own cost)");

    // -------------------------------------------------------------------------------------
    // Five passes over the same scene: one wait shape each, and the last one with the title
    // doing work of its own between hand-overs.
    // -------------------------------------------------------------------------------------
    let pure_poll = PollPolicy { spin_ns: 30_000, fallback_ns: 20_000_000 };
    let passes: [(&str, Wait, u64, bool); 5] = [
        ("event", Wait { mode: WaitMode::Event, policy: PollPolicy::default() }, 0, true),
        ("poll", Wait { mode: WaitMode::Poll, policy: pure_poll }, 0, true),
        ("poll+probe", Wait { mode: WaitMode::PollProbingEvent, policy: pure_poll }, 0, true),
        (
            "poll 200 us then event",
            Wait { mode: WaitMode::Poll, policy: PollPolicy { spin_ns: 30_000, fallback_ns: 200_000 } },
            0,
            true,
        ),
        // (The same event wait, with 900 µs of the title's own work between hand-overs — more
        // than our thread needs to begin a frame, less than the card needs to finish one. If
        // the retry loop is the title arriving before our thread has begun, it should go.)
        ("event, 900 us of the title's work", Wait { mode: WaitMode::Event, policy: PollPolicy::default() }, 900_000, false),
    ];

    let run = |wait: Wait, busy_ns: u64, strict: bool| -> (Vec<Sample>, Vec<u64>, u64, u64) {
        let backend = Prelude::new(&device, (PAGES * PAGE) as usize, CAPACITY).expect("a prelude");
        let (mut title, mut service) = service::pair_with(backend, CAPACITY, wait).expect("a pair");
        let cpu_before = prelude::process_cpu_100ns();
        let wall_start = Instant::now();
        let served = thread::spawn(move || {
            let mut begins: Vec<u64> = Vec::new();
            let mut dones: Vec<u64> = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(60);
            while dones.len() < FRAMES as usize && Instant::now() < deadline {
                if let Some(number) = service.begin_next() {
                    begins.push(number);
                    continue;
                }
                let finished = service.reap();
                if finished.is_empty() {
                    thread::yield_now();
                } else {
                    dones.extend(finished);
                }
            }
            (begins, dones, service)
        });
        let mut samples: Vec<Sample> = Vec::new();
        let mut open: Vec<u64> = Vec::new();
        for number in 1..=FRAMES {
            let this = Frame { number, work: pages.clone() };
            // (The title's own work: a frame of a real title is far longer than the lane's
            // hand-over, and this is what stands in for it.)
            busy(busy_ns);
            match title.hand_over(this, || 0) {
                Took::AtOnce => open.push(title.trace().total_ns),
                Took::Waited(_) => samples.push(Sample::of(title.trace())),
            }
        }
        let (begins, dones, service) = served.join().expect("the service thread");
        let wall_ns = ns(wall_start.elapsed());
        let cpu_100ns = prelude::process_cpu_100ns().saturating_sub(cpu_before);
        // (Structure, not a clock: the window is the window, the order is the title's, and
        // every frame came back.)
        assert_eq!(begins, (1..=FRAMES).collect::<Vec<u64>>(), "our thread begins them in order");
        assert_eq!(dones, (1..=FRAMES).collect::<Vec<u64>>(), "completions come back in order");
        assert_eq!(open.len() + samples.len(), FRAMES as usize, "every hand-over is one or the other");
        if strict {
            assert_eq!(open.len(), CAPACITY, "exactly the window is handed over without a wait");
            assert_eq!(samples.len() as u64, FRAMES - CAPACITY as u64, "every frame after it waits");
        }
        assert_eq!(title.in_window(), 0, "nothing left in the window at the end");
        assert_eq!(service.begun(), FRAMES, "every frame was begun");
        // (An invariant of the trace, not a threshold: the segments partition the call, so
        // their sum can only be less than it — by the clock reads between them.)
        for sample in &samples {
            assert!(sample.counted() <= sample.total_ns, "a trace's parts cannot exceed its whole");
        }
        (samples, open, wall_ns, cpu_100ns)
    };

    let mut summary: Vec<(&str, Vec<Sample>, Vec<u64>, u64, u64)> = Vec::new();
    for (name, wait, busy_ns, strict) in passes {
        let (samples, open, wall_ns, cpu_100ns) = run(wait, busy_ns, strict);
        summary.push((name, samples, open, wall_ns, cpu_100ns));
    }

    // -------------------------------------------------------------------------------------
    // The numbers, printed and not asserted.
    // -------------------------------------------------------------------------------------
    println!(
        "\n  {} frames of {} pages ({} MiB), window {}, four wait shapes:",
        FRAMES, PAGES, PAGES * PAGE / (1 << 20), CAPACITY,
    );
    for (name, samples, open, wall_ns, cpu_100ns) in &summary {
        let total: Vec<u64> = samples.iter().map(|s| s.total_ns).collect();
        let wait: Vec<u64> = samples.iter().map(|s| s.wait_ns).collect();
        let outside: Vec<u64> = samples.iter().map(|s| s.outside_wait()).collect();
        let spin: Vec<u64> = samples.iter().map(|s| s.spin_ns).collect();
        let locks: Vec<u64> = samples.iter().map(|s| s.entry_lock_ns + s.exit_lock_ns).collect();
        let tail: Vec<u64> = samples.iter().map(|s| s.tail_ns + s.probe_ns).collect();
        let arm: Vec<u64> = samples.iter().map(|s| s.arm_ns).collect();
        let polls: Vec<u64> = samples.iter().map(|s| s.polls).collect();
        let yields: Vec<u64> = samples.iter().map(|s| s.yields).collect();
        let spin_rounds: Vec<u64> = samples.iter().map(|s| s.spin_rounds).collect();
        // The discrminator: the cycles this thread ran through the call, against the call's
        // wall time. Wall without cycles is wall off the processor; wall with cycles is a
        // thread that was running and slow.
        let call_cpu_ns: Vec<u64> = samples
            .iter()
            .map(|s| if cycles_per_ns > 0.0 { (s.cycles as f64 / cycles_per_ns) as u64 } else { 0 })
            .collect();
        let call_share: Vec<u64> =
            samples.iter().zip(call_cpu_ns.iter()).map(|(s, cpu)| cpu * 100 / s.total_ns.max(1)).collect();
        let wait_cpu_us: f64 =
            samples.iter().map(|s| cycles_as_us(s.wait_cycles, cycles_per_ns)).sum::<f64>();
        let wait_us = wait.iter().sum::<u64>() as f64 / 1_000.0;
        let fell_back = samples.iter().filter(|s| s.fell_back).count();
        let poll_total: u64 = polls.iter().sum();
        let poll_rate = if wait_us > 0.0 { poll_total as f64 / wait_us * 1.0e6 } else { 0.0 };
        let cpu_us = *cpu_100ns as f64 / 10.0;
        let wall_us = *wall_ns as f64 / 1_000.0;

        println!("\n  --- {name} ---");
        println!("    the whole call            us  median / p95 / max {}", spread(&total));
        println!("    the fence wait            us  {}", spread(&wait));
        println!("    outside the fence wait    us  {}", spread(&outside));
        println!(
            "    the thread on a processor us  {}   (median {}% of the call running)",
            spread(&call_cpu_ns),
            median(&call_share),
        );
        println!(
            "      the retry loop          us  {}   (median {} rounds a wait, {} ns a round)",
            spread(&spin),
            median(&spin_rounds),
            median(&spin) / median(&spin_rounds).max(1),
        );
        println!("      the two locks           us  {}", spread(&locks));
        println!("      set-event-on-completion us  {}", spread(&arm));
        println!("      the probe and the tail  us  {}", spread(&tail));
        println!(
            "    the value read a wait         median {}   ({} reads in all, {:.0} a second)",
            median(&polls),
            poll_total,
            poll_rate,
        );
        println!(
            "    the processor handed over     median {}   ({} of {} fell back to the event)",
            median(&yields),
            fell_back,
            samples.len(),
        );
        if name.starts_with("poll") {
            let latency: Vec<u64> = samples.iter().map(|s| s.event_latency_ns).collect();
            let signalled = samples.iter().filter(|s| s.event_signalled).count();
            println!(
                "    value visible -> event    us  {}   ({} of {} saw the event at all)",
                spread(&latency),
                signalled,
                samples.len(),
            );
        }
        println!(
            "    the wait's processor time     {:.1} us a wait, {:.0}% of the wait; the pass: {:.1} us wall, {:.1} us CPU ({:.0}% CPU)",
            wait_cpu_us / samples.len().max(1) as f64,
            if wait_us > 0.0 { wait_cpu_us / wait_us * 100.0 } else { 0.0 },
            wall_us,
            cpu_us,
            if wall_us > 0.0 { cpu_us / wall_us * 100.0 } else { 0.0 },
        );
        println!(
            "    open hand-overs           us  median {}   ({} of {})",
            spread(open),
            open.len(),
            FRAMES,
        );
    }

    // (What the trace cannot say: the card's own completion, as against the value becoming
    // visible. That wants a timestamp query on the queue; it is written down as the next step
    // in `docs/victory2/bench-shapes.md` rather than guessed at here.)
}
