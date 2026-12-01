//! The lane against a real card.
//!
//! The rules in this crate are about *when*: the title hands a frame over, gets its thread
//! back, and only ever waits when the lane is full. The seven pure tests say so with counters.
//! This one says it with a clock and a fence, because that is the whole claim of the first
//! layer: **the submission returns before the card is done**.
//!
//! Run it with `cargo test -p victory2-lane --features device --release -- --nocapture`; the
//! table it prints is what `docs/victory2/bench-shapes.md` records. It is one test on purpose:
//! two device tests in one crate run in parallel and take each other down (see
//! `docs/victory2/state.md`), so it holds the crate's `SERIAL` and does its three parts in
//! order.

#![cfg(feature = "device")]

use std::time::Instant;

use victory2_lane::d3d12::{self, D3d12};
use victory2_lane::{Frame, Lane, Took};

/// One device test at a time, for the reason `victory2-dev` and `victory2-s1` carry their own.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

const MIB: u64 = 1 << 20;

/// One frame of `bytes` of card work: a single copy of that many bytes.
fn frame(number: u64, bytes: u64) -> Frame {
    Frame { number, work: vec![bytes] }
}

/// Microseconds from `began`, as the lane's own clock.
fn since(began: Instant) -> impl FnMut() -> u64 {
    move || us(began.elapsed())
}

/// Whole microseconds, the unit every number here is reported in.
fn us(elapsed: std::time::Duration) -> u64 {
    elapsed.as_micros() as u64
}

/// Whether a wait was a block rather than a look at a fence that had already been reached.
/// A 64 MiB copy on this machine is milliseconds, so half a millisecond is a floor with room
/// under it and still an order above a fence read.
fn wait_was_real(waited_us: u64) -> bool {
    waited_us > 500
}

#[test]
fn the_lane_gives_the_title_its_thread_back_before_the_card_is_done() {
    let _serial = serial();
    let device = d3d12::device().expect("a device");
    match d3d12::adapter_name() {
        Ok(name) => println!("adapter: {name}"),
        Err(e) => println!("adapter: (not asked: {e})"),
    }

    // ---------------------------------------------------------------------------------
    // A. What a submission costs the title's thread, against what the card costs besides.
    //    One lane, room for eight frames, and it never makes the title wait: each frame is
    //    submitted, the clock is read at the moment `submit` returned, and only then is the
    //    fence waited on.
    // ---------------------------------------------------------------------------------
    let mut lane = Lane::new(D3d12::on(&device, 128 * MIB as usize, 8).expect("a backend"), 8);
    // (The first list on each slot pays the driver's own set-up, and is not a steady
    // number; spend one frame per slot and throw them away, as `frame_costs` does.)
    for number in 1..=8 {
        lane.submit(frame(number, MIB), || 0);
    }
    lane.backend().wait_all();
    assert_eq!(lane.reap(), (1..=8).collect::<Vec<u64>>(), "the warm-up frames come back");

    let sizes = [1u64, 4, 16, 64, 128];
    let mut alone = Vec::new();
    println!("\n  frame work   submit us   fence wait us   card/submit");
    for (i, size) in sizes.iter().enumerate() {
        let number = 10 + i as u64;
        let began = Instant::now();
        let t0 = Instant::now();
        let took = lane.submit(frame(number, size * MIB), since(began));
        let submit_us = us(t0.elapsed());
        assert_eq!(took, Took::AtOnce, "an empty lane never makes the title wait");
        // What the card had reached at the moment `submit` returned. For the sizes that hold
        // this test up at all, the answer must be "not this frame".
        let reached_at_return = lane.backend().reached();
        let signalled_at_return = lane.backend().signalled();
        let t1 = Instant::now();
        lane.backend().wait_for(number);
        let wait_us = us(t1.elapsed());
        let reached_after_wait = lane.backend().reached();
        println!(
            "  {:>4} MiB  {:>10}  {:>14}  {:>11.1}x",
            size,
            submit_us,
            wait_us,
            wait_us as f64 / submit_us.max(1) as f64,
        );
        assert_eq!(lane.reap(), vec![number], "the lane takes the frame back once the card is done");
        assert_eq!(lane.in_flight(), 0);
        alone.push((*size, wait_us));

        // (The claim, on the fence rather than on the clock: when `submit` returned, the
        // value it had just signalled was still ahead of what the card had reached.)
        if *size >= 16 {
            assert!(
                reached_at_return < signalled_at_return,
                "the card had already reached {signalled_at_return} when submit returned for {size} MiB",
            );
            assert!(
                reached_after_wait >= signalled_at_return,
                "after waiting, the card has reached the frame",
            );
            assert!(
                wait_us > submit_us,
                "the card's time is longer than the hand-over for {size} MiB: {wait_us} us against {submit_us} us",
            );
        }
    }
    // The lane never waited in part A: the whole of what it "cost the title" is the submits.
    assert_eq!(lane.waited(), (0, 0), "eight frames of room, five frames handed over");

    // ---------------------------------------------------------------------------------
    // B. Full lane: the N+1-th submission waits for one frame, and it is the oldest.
    // ---------------------------------------------------------------------------------
    // (Both frames are big and equal, so that the wait for the first is a real block and is
    // visibly half of the two frames' work: a wait for "everything" would take twice as long.)
    let mut lane = Lane::new(D3d12::on(&device, 64 * MIB as usize, 4).expect("a backend"), 2);
    assert_eq!(lane.submit(frame(101, 64 * MIB), || 0), Took::AtOnce);
    assert_eq!(lane.submit(frame(102, 64 * MIB), || 0), Took::AtOnce);
    assert_eq!(lane.in_flight(), 2);
    assert!(lane.backend().reached() < 2, "both frames are still on the card when the lane fills");

    let began = Instant::now();
    let t0 = Instant::now();
    let took = lane.submit(frame(103, MIB), since(began));
    let wall_us = us(t0.elapsed());
    let Took::Waited(waited_us) = took else {
        panic!("a full lane must make the title wait, and it did not: {took:?}");
    };
    let reached = lane.backend().reached();
    let signalled = lane.backend().signalled();
    println!(
        "\n  back-pressure (capacity 2): the third submission waited {waited_us} us of its \
         {wall_us} us ({} us to record and to signal on a queue with work in it), card at \
         {reached} of {signalled}",
        wall_us - waited_us,
    );

    // The wait is the one this submission made, and the lane's own count agrees.
    assert_eq!(lane.waited(), (waited_us, 1), "one wait, and it is the one the file just made");
    assert!(waited_us <= wall_us, "the wait is part of the submission, not beside it");
    assert!(
        wait_was_real(waited_us),
        "the oldest frame was still on the card, so this was a block rather than a look: {waited_us} us",
    );
    // It waited for exactly one completion: the oldest frame left, the other stayed.
    assert_eq!(lane.in_flight(), 2, "one frame left the lane and one entered it");
    assert_eq!(
        lane.backend().waited_for(),
        &[101],
        "the wait was for the oldest frame, and for one frame",
    );
    // And it waited for one frame and not for two: the pair behind it costs about twice that.
    let one_alone = alone.iter().find(|(size, _)| *size == 64).expect("64 MiB measured above").1;
    assert!(
        waited_us * 2 < one_alone * 3,
        "a wait for the oldest frame ({waited_us} us) is nearer one frame's card time ({one_alone} us) than two frames'",
    );

    // Order on the way out: whatever finished is taken out oldest first.
    let drain_started = Instant::now();
    lane.backend().wait_all();
    let drained_us = us(drain_started.elapsed());
    println!("  back-pressure: the rest of both 64 MiB frames took {drained_us} us more");
    assert_eq!(lane.reap(), vec![102, 103], "completions come back in the order they were handed over");
    assert_eq!(lane.in_flight(), 0);
    // (Both frames did run: the wait plus the drain is the card time of the pair, which is
    // about twice one frame — so the lane waited for one of them and kept the other off the
    // title's thread.)
    assert!(
        waited_us + drained_us > one_alone,
        "both frames ran: {} us of wait and drain against {one_alone} us for one",
        waited_us + drained_us,
    );

    // ---------------------------------------------------------------------------------
    // C. As many frames as the capacity: no waits, and four completions in order.
    // ---------------------------------------------------------------------------------
    let mut lane = Lane::new(D3d12::on(&device, 2 * MIB as usize, 8).expect("a backend"), 4);
    for number in 1..=4 {
        assert_eq!(lane.submit(frame(200 + number, MIB), || 0), Took::AtOnce);
    }
    assert_eq!(lane.capacity(), 4);
    assert_eq!(lane.waited(), (0, 0), "four frames in a lane with room for four");
    assert_eq!(lane.begun(), 4);
    lane.backend().wait_all();
    assert_eq!(lane.reap(), vec![201, 202, 203, 204], "four frames, in the order they were handed over");
    assert_eq!(lane.in_flight(), 0);
    assert_eq!(lane.reap(), Vec::<u64>::new(), "nothing left to reap");
}
