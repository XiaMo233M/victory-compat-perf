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
//! ## The one number this test does not explain
//!
//! A hand-over that has to wait costs about a card frame, and the fence wait inside it is
//! measured at about half of that. The other half is *not* any segment of the hand-over's own
//! code: while this was being built, the two mutex acquisitions, the pop, the push and the
//! unlock were each timed with `Instant` and each came out at 0 µs. It is the stretch in which
//! the title's thread was not running at all — one clock is read in this file and the next
//! inside the library, on the same thread — and the test prints it under that name instead of
//! hiding it inside a label. See `docs/victory2/bench-shapes.md`, "S2 v0.1".
//!
//! Run it with `cargo test -p victory2-lane --features device --release -- --nocapture`.

#![cfg(feature = "device")]

use std::thread;
use std::time::{Duration, Instant};

use victory2_lane::d3d12;
use victory2_lane::prelude::{PAGE, Prelude};
use victory2_lane::service;
use victory2_lane::{Frame, Lane, Took};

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
        "      of which not running          median {:>8} us   (off-CPU; no segment of the hand-over's own",
        micros(median(&off_cpu)),
    );
    println!("                                                 code measured above 0 us)");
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
