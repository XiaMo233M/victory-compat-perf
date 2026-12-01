//! The lane: what the title's thread hands a frame to, and what comes back to it.
//!
//! Decisions C and D in `docs/victory2/design.md`. In the first layer the title's own
//! thread prepared, submitted and presented each frame, so it waited for all of it —
//! 40 to 60 ms — before its next frame began, and the card stood idle meanwhile.
//!
//! Here the title hands the frame over and gets control back; a thread of ours takes
//! from the lane in the title's order. What still bounds how far the title may run
//! ahead is the number of frames in flight: when the lane is full, the title waits for
//! the oldest to finish, and that wait is *reported*, because it is the one thing that
//! can still put our work back on the title's critical path.
//!
//! Written against a [`Backend`] a test drives by hand, so that the ordering and the
//! back-pressure are pinned down before any of this points at a device. The device is
//! there too (`d3d12`, behind the non-default `device` feature): the same rules with a
//! real copy queue, one command list per in-flight slot and one fence, and one test that
//! puts a clock on the claim this crate exists for — [`Lane::submit`] returns to the
//! title's thread long before the card is done with the frame.
//!
//! And two threads, which is what the rule is for: [`service::pair`] is the same window
//! with the halves on different threads — the title hands a frame over, and *our* thread
//! records S1's prelude ([`prelude::Prelude`]) and reaps. `tests/end_to_end.rs` prints the
//! two threads' clocks side by side.
//!
//! [`carry`] is the same rule for the one thing an upload must do through the CPU as well:
//! S1's memcpy. It is device-free on purpose — the ranges are raw addresses and a byte
//! count, so no device object crosses a thread — and it is what the first layer's upload is
//! pointed at (`VICTORY2_LANE=1`, `crates/victory-gpu/src/host/send.rs`).

pub mod carry;

#[cfg(feature = "device")]
pub mod d3d12;

#[cfg(feature = "device")]
pub mod prelude;

#[cfg(feature = "device")]
pub mod service;

/// A frame as far as the lane is concerned: a number and its work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Which submission this is, from one, so a trace and a report line up.
    pub number: u64,
    /// The work itself: the lane does not look inside.
    pub work: Vec<u64>,
}

/// What the lane is pointed at.
///
/// A device implements this with lists and a fence; a test implements it with counters.
pub trait Backend {
    /// Begin the frame. Called on our thread, never on the title's.
    fn begin(&mut self, frame: &Frame);
    /// Block until one frame the lane started has finished, and say which. Called only
    /// when the lane is full: this is the only place the title's thread may still wait.
    fn wait_one(&mut self) -> u64;
    /// Which frames have finished since the last call, oldest first, without blocking.
    fn finished(&mut self) -> Vec<u64>;
}

/// What became of a submission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Took {
    /// Handed over at once: nothing of ours is on the title's thread.
    AtOnce,
    /// Handed over after waiting this long for a frame to leave the lane.
    Waited(u64),
}

/// Frames handed over, and what is left of them.
pub struct Lane<B: Backend> {
    backend: B,
    capacity: usize,
    running: std::collections::VecDeque<u64>,
    waited_us: u64,
    waited_times: u64,
    begun: u64,
}

impl<B: Backend> Lane<B> {
    /// A lane that lets the title run `capacity` frames ahead of the card.
    pub fn new(backend: B, capacity: usize) -> Self {
        assert!(capacity > 0, "a lane needs room for at least one frame");
        Self { backend, capacity, running: Default::default(), waited_us: 0, waited_times: 0, begun: 0 }
    }

    /// Hand a frame over. Returns at once unless the lane is full, and then waits for
    /// exactly one frame to leave it — never for the whole queue.
    ///
    /// `clock` is how this learns about time, so that a test can show a wait without
    /// sleeping.
    pub fn submit<C: FnMut() -> u64>(&mut self, frame: Frame, mut clock: C) -> Took {
        let mut took = Took::AtOnce;
        if self.running.len() >= self.capacity {
            let started = clock();
            let done = self.backend.wait_one();
            debug_assert_eq!(self.running.front().copied(), Some(done), "a completion must be the oldest frame");
            self.running.pop_front();
            let spent = clock().saturating_sub(started);
            self.waited_us += spent;
            self.waited_times += 1;
            took = Took::Waited(spent);
        }
        self.backend.begin(&frame);
        self.running.push_back(frame.number);
        self.begun += 1;
        took
    }

    /// How many frames are in flight.
    pub fn in_flight(&self) -> usize {
        self.running.len()
    }

    /// How far the title may run ahead.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// What the title lost to waiting for the lane: microseconds, and how many times.
    pub fn waited(&self) -> (u64, u64) {
        (self.waited_us, self.waited_times)
    }

    /// How many frames were begun.
    pub fn begun(&self) -> u64 {
        self.begun
    }

    /// Take what the card finished, oldest first, freeing the lane.
    pub fn reap(&mut self) -> Vec<u64> {
        let done = self.backend.finished();
        for number in &done {
            debug_assert_eq!(self.running.front().copied(), Some(*number), "completions come in order");
            if self.running.front().copied() == Some(*number) {
                self.running.pop_front();
            }
        }
        done
    }

    /// The backend, for a test that drives it.
    pub fn backend(&mut self) -> &mut B {
        &mut self.backend
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backend a test drives: it records what it was given, and finishes what it is told.
    struct Hand {
        began: Vec<u64>,
        done: std::collections::VecDeque<u64>,
        waited_for: Vec<u64>,
    }

    impl Hand {
        fn new() -> Self {
            Self { began: Vec::new(), done: Default::default(), waited_for: Vec::new() }
        }
        fn finish(&mut self, number: u64) {
            self.done.push_back(number);
        }
    }

    impl Backend for Hand {
        fn begin(&mut self, frame: &Frame) {
            self.began.push(frame.number);
        }
        fn wait_one(&mut self) -> u64 {
            // (In a real build this waits on a fence; here the test has already finished one.)
            let number = self.done.pop_front().expect("a test must finish a frame before the lane can wait");
            self.waited_for.push(number);
            number
        }
        fn finished(&mut self) -> Vec<u64> {
            self.done.drain(..).collect()
        }
    }

    fn frame(number: u64) -> Frame {
        Frame { number, work: vec![number] }
    }

    #[test]
    fn the_title_hands_a_frame_over_and_has_control_back() {
        let mut lane = Lane::new(Hand::new(), 2);
        assert_eq!(lane.submit(frame(1), || 0), Took::AtOnce);
        assert_eq!(lane.in_flight(), 1);
        assert_eq!(lane.waited(), (0, 0));
        assert_eq!(lane.backend().began, vec![1]);
    }

    #[test]
    fn the_order_is_the_titles() {
        let mut lane = Lane::new(Hand::new(), 4);
        for number in 1..=4 {
            lane.submit(frame(number), || 0);
        }
        assert_eq!(lane.backend().began, vec![1, 2, 3, 4]);
        assert_eq!(lane.begun(), 4);
    }

    #[test]
    fn the_title_may_run_exactly_as_far_ahead_as_the_capacity() {
        let mut lane = Lane::new(Hand::new(), 3);
        for number in 1..=3 {
            assert_eq!(lane.submit(frame(number), || 0), Took::AtOnce);
        }
        assert_eq!(lane.in_flight(), 3);
        assert_eq!(lane.capacity(), 3);
    }

    #[test]
    fn a_full_lane_waits_for_one_frame_and_says_for_how_long() {
        // (A clock the test steps: 0 when the wait begins, 7 when it is asked again.)
        let steps = std::cell::Cell::new(0u64);
        let clock = || {
            let n = steps.get();
            steps.set(n + 1);
            if n == 0 { 0 } else { 7 }
        };
        let mut lane = Lane::new(Hand::new(), 2);
        lane.submit(frame(1), || 0);
        lane.submit(frame(2), || 0);
        // (The card finishes frame 1 while the title is away: the third submission waits
        // only for that one frame, and the clock moves 7 µs meanwhile.)
        lane.backend().finish(1);
        let took = lane.submit(frame(3), clock);
        assert_eq!(took, Took::Waited(7));
        assert_eq!(lane.waited(), (7, 1));
        assert_eq!(lane.in_flight(), 2);
        assert_eq!(lane.backend().waited_for, vec![1]);
    }

    #[test]
    fn freeing_a_frame_means_the_next_submission_never_waits() {
        let mut lane = Lane::new(Hand::new(), 1);
        lane.submit(frame(1), || 0);
        lane.backend().finish(1);
        assert_eq!(lane.reap(), vec![1]);
        assert_eq!(lane.in_flight(), 0);
        assert_eq!(lane.submit(frame(2), || 0), Took::AtOnce);
    }

    #[test]
    fn completions_come_out_in_order() {
        let mut lane = Lane::new(Hand::new(), 4);
        for number in 1..=3 {
            lane.submit(frame(number), || 0);
        }
        lane.backend().finish(1);
        lane.backend().finish(2);
        assert_eq!(lane.reap(), vec![1, 2]);
        assert_eq!(lane.in_flight(), 1);
    }

    #[test]
    fn a_capacity_of_zero_is_refused_at_construction() {
        assert!(std::panic::catch_unwind(|| Lane::new(Hand::new(), 0)).is_err());
    }
}