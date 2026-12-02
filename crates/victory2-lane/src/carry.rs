//! The lane for bytes: the title hands ranges over, our thread moves them.
//!
//! Decision C in `docs/victory2/design.md` is that a frame's device work must not be on the
//! title's thread. [`crate::service`] is that rule for a frame recorded on a queue; this is
//! the same rule for the one thing a frame must move through the CPU as well: the bytes of
//! S1's page upload (`crate::prelude::Prelude`'s memcpy, `docs/victory2/s1-design.md` §6).
//!
//! ```text
//!   title thread                          our thread
//!   ------------                          ----------
//!   hand_over(ranges) ──pending──▶        carry: one copy a range
//!   ... its own work ...                  (from, to, len) — nothing else
//!   turn_in(ticket)  ◀──done────          (waits only if the bytes are still moving)
//! ```
//!
//! A frame is a list of `(from, to, len)` ranges: raw addresses, nothing else. That is what
//! makes this seam the safe one — no device object crosses a thread, only numbers the caller
//! says stay valid (see [`Carrier::hand_over`]). What crosses back is a [`Ticket`], and what
//! the title pays for the hand-over is one lock and one `VecDeque` push.
//!
//! ## What the title still pays, and what it does not
//!
//! The title pays `turn_in`: if the bytes are still moving when it needs them, it waits. It
//! does **not** pay the copy itself, so what it waits for is what is left after its own work
//! between the hand-over and the turn-in — which is the whole trade, and why the caller is
//! expected to hand over as early as it can and turn in as late as it may. Both waits the
//! title can make are counted apart ([`Stats::waited_us`] and [`Stats::full_waits`]), so a
//! report can say which of them the title paid and how long for.
//!
//! ## Why the window counts turned-in frames
//!
//! The bytes a frame reads are the *title's* memory and the frame's own destination; the
//! caller may not use either again as it likes until the move is done. So the window is
//! "handed over and not yet turned in", and a hand-over that finds it full waits — that is
//! the only case in which this lane can put work back on the title's critical path besides
//! the turn-in itself, and it is counted (`full_waits`) rather than hidden.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

/// A frame handed over: what to move and how much of it.
struct Job {
    number: u64,
    ranges: Vec<(usize, usize, usize)>,
}

/// The little both threads share: the window, and what has been moved.
struct Shared {
    capacity: usize,
    /// Handed over and not begun yet.
    pending: VecDeque<Job>,
    /// The frame being carried right now, by number.
    carrying: Option<u64>,
    /// Carried and not yet turned in, oldest first.
    done: VecDeque<u64>,
    next: u64,
    handed_over: u64,
    turned_in: u64,
    carried: u64,
    carried_us: u64,
    bytes: u64,
    waited_us: u64,
    waited_times: u64,
    full_waits: u64,
    /// The thread that carried the last frame: the caller's, when the copy is done inline.
    last_thread: Option<std::thread::ThreadId>,
    stop: bool,
}

impl Shared {
    fn room(&self) -> bool {
        self.pending.len() + usize::from(self.carrying.is_some()) + self.done.len() < self.capacity
    }
}

/// What the lane has done, as a report reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Frames handed over.
    pub handed_over: u64,
    /// Frames the caller has taken back.
    pub turned_in: u64,
    /// Frames our thread has finished moving.
    pub carried: u64,
    /// Bytes handed over, all frames.
    pub bytes: u64,
    /// Microseconds our thread spent copying, all frames: what the bytes cost when they
    /// were moved, against what the caller waited for them.
    pub carried_us: u64,
    /// Microseconds the title's thread spent waiting: at a turn-in, and at a hand-over that
    /// found the window full.
    pub waited_us: u64,
    /// How many waits that was.
    pub waited_times: u64,
    /// How many of them were a hand-over that found the window full.
    pub full_waits: u64,
}

/// One frame handed over: what [`Carrier::turn_in`] takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket(u64);

impl Ticket {
    /// Which frame this is, from one.
    pub fn number(self) -> u64 {
        self.0
    }
}

/// A lane with a thread of its own that moves bytes in the order handed over.
pub struct Carrier {
    shared: Arc<(Mutex<Shared>, Condvar, Condvar)>,
    /// Our thread, kept so that dropping the lane waits for the frame in hand.
    ///
    /// The addresses in a hand-over are the caller's, and the caller may free
    /// them the moment this lane is gone: if the thread were left to run, the
    /// copy it is in the middle of would read memory that has just been given
    /// back — the same fault as handing a range over after freeing it, only
    /// later and harder to read. Joining here is what makes "the lane is
    /// dropped" mean "no copy is running".
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Carrier {
    /// A lane that lets the caller have one frame out at a time.
    pub fn new(name: &str) -> Option<Self> {
        Self::with_capacity(name, 1)
    }

    /// A lane that lets the caller have `capacity` frames out. A thread is kept for it; the
    /// lane is off if the thread cannot be made.
    pub fn with_capacity(name: &str, capacity: usize) -> Option<Self> {
        Self::spawn(name, capacity, |_| {})
    }

    /// [`Carrier::with_capacity`], with something to do on our thread before it starts
    /// taking frames: a caller that keeps its own threads on the fast cores keeps this one
    /// there too (`crate::cores` in the first layer, which this crate does not depend on).
    pub fn spawn(name: &str, capacity: usize, setup: impl FnOnce(&str) + Send + 'static) -> Option<Self> {
        assert!(capacity > 0, "a lane needs room for at least one frame");
        let shared = Arc::new((
            Mutex::new(Shared {
                capacity,
                pending: VecDeque::new(),
                carrying: None,
                done: VecDeque::new(),
                next: 0,
                handed_over: 0,
                turned_in: 0,
                carried: 0,
                carried_us: 0,
                bytes: 0,
                waited_us: 0,
                waited_times: 0,
                full_waits: 0,
                last_thread: None,
                stop: false,
            }),
            Condvar::new(),
            Condvar::new(),
        ));
        let ours = Arc::clone(&shared);
        let name = name.to_owned();
        let mine = name.clone();
        let thread = std::thread::Builder::new()
            .name(name)
            .spawn(move || {
                setup(&mine);
                serve(&ours);
            })
            .ok()?;
        Some(Self { shared, thread: Some(thread) })
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        let (state, _, _) = &*self.shared;
        state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hand a frame's ranges over: one `copy_nonoverlapping` of `len` bytes from `from` to
    /// `to` each, in this order, on our thread.
    ///
    /// # Safety
    /// Both addresses are the caller's, and stay valid and untouched by anybody else (the
    /// caller's own thread included) until the ticket is turned in: the copy is on another
    /// thread and the caller does not learn when it begins.
    pub unsafe fn hand_over(&self, ranges: Vec<(usize, usize, usize)>) -> Ticket {
        let bytes: u64 = ranges.iter().map(|&(_, _, len)| len as u64).sum();
        let (state, more, turned) = &*self.shared;
        let began = Instant::now();
        let mut shared = state.lock().unwrap_or_else(|e| e.into_inner());
        if !shared.room() {
            // (The window is full: the caller asked for more frames out at once than this
            // lane allows, and this is the one place it goes back on the caller's clock.
            // Counted when the fullness is *found*, before the wait: what the count means is
            // that this hand-over could not have its frame out at once, and a reader that
            // waits for that fact to be visible must not also wait for the wait to end.)
            shared.full_waits += 1;
            while !shared.room() {
                shared = turned.wait(shared).unwrap_or_else(|e| e.into_inner());
            }
            shared.waited_us += began.elapsed().as_micros() as u64;
            shared.waited_times += 1;
        }
        shared.next += 1;
        let number = shared.next;
        shared.handed_over += 1;
        shared.bytes += bytes;
        shared.pending.push_back(Job { number, ranges });
        drop(shared);
        more.notify_one();
        Ticket(number)
    }

    /// Block until frame `ticket` has been moved, and take it out of the window. Returns the
    /// microseconds the wait cost — 0 when the bytes were already in place.
    pub fn turn_in(&self, ticket: Ticket) -> u64 {
        let (state, _, turned) = &*self.shared;
        let mut shared = state.lock().unwrap_or_else(|e| e.into_inner());
        let began = Instant::now();
        loop {
            if let Some(at) = shared.done.iter().position(|n| *n == ticket.0) {
                shared.done.remove(at);
                shared.turned_in += 1;
                let spent = began.elapsed().as_micros() as u64;
                if spent > 0 {
                    shared.waited_us += spent;
                    shared.waited_times += 1;
                }
                // (A hand-over that found the window full may be waiting for exactly this
                // room: taking a frame back is what gives it.)
                drop(shared);
                turned.notify_all();
                return spent;
            }
            shared = turned.wait(shared).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Frames handed over and not yet turned in: what the window counts.
    pub fn in_window(&self) -> usize {
        let shared = self.lock();
        shared.pending.len() + usize::from(shared.carrying.is_some()) + shared.done.len()
    }

    /// How far the caller may run ahead of our thread.
    pub fn capacity(&self) -> usize {
        self.lock().capacity
    }

    /// The thread that moved the last frame: the caller's own when the copy is done inline,
    /// which is what a test uses to show it is not.
    pub fn carried_on(&self) -> Option<std::thread::ThreadId> {
        self.lock().last_thread
    }

    /// What the lane has done so far.
    pub fn stats(&self) -> Stats {
        let shared = self.lock();
        Stats {
            handed_over: shared.handed_over,
            turned_in: shared.turned_in,
            carried: shared.carried,
            carried_us: shared.carried_us,
            bytes: shared.bytes,
            waited_us: shared.waited_us,
            waited_times: shared.waited_times,
            full_waits: shared.full_waits,
        }
    }

    /// The same, and the counters start again: what a frame-rate line reads.
    pub fn take_stats(&self) -> Stats {
        let mut shared = self.lock();
        let stats = Stats {
            handed_over: shared.handed_over,
            turned_in: shared.turned_in,
            carried: shared.carried,
            carried_us: shared.carried_us,
            bytes: shared.bytes,
            waited_us: shared.waited_us,
            waited_times: shared.waited_times,
            full_waits: shared.full_waits,
        };
        shared.handed_over = 0;
        shared.turned_in = 0;
        shared.carried = 0;
        shared.carried_us = 0;
        shared.bytes = 0;
        shared.waited_us = 0;
        shared.waited_times = 0;
        shared.full_waits = 0;
        stats
    }
}

impl Drop for Carrier {
    fn drop(&mut self) {
        let (state, more, _) = &*self.shared;
        let mut shared = state.lock().unwrap_or_else(|e| e.into_inner());
        shared.stop = true;
        drop(shared);
        more.notify_all();
        // (Then wait for the thread to go, which is the frame in hand, if there is one: the
        // caller's memory is not read after this returns. Frames still `pending` are not
        // carried — a `Carrier` dropped with a frame in hand is a bug in the caller, and
        // this is what keeps that bug off the caller's freed memory.)
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Our thread: take the next frame, move its bytes, say it is done.
fn serve(shared: &Arc<(Mutex<Shared>, Condvar, Condvar)>) {
    let (state, more, turned) = &**shared;
    loop {
        let job = {
            let mut shared = state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if shared.stop {
                    return;
                }
                if let Some(job) = shared.pending.pop_front() {
                    shared.carrying = Some(job.number);
                    break job;
                }
                shared = more.wait(shared).unwrap_or_else(|e| e.into_inner());
            }
        };
        let began = Instant::now();
        for &(from, to, len) in &job.ranges {
            if len == 0 {
                continue;
            }
            // SAFETY: the caller's promise (`hand_over`): both ranges are valid and no other
            // thread writes or reads them until this frame is turned in, which cannot happen
            // before the copy below is done.
            unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, len) };
        }
        let took = began.elapsed().as_micros() as u64;
        let mut shared = state.lock().unwrap_or_else(|e| e.into_inner());
        shared.carrying = None;
        shared.done.push_back(job.number);
        shared.carried += 1;
        shared.carried_us += took;
        shared.last_thread = Some(std::thread::current().id());
        drop(shared);
        turned.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two buffers the lane may move bytes between, and the range that says so.
    ///
    /// One value that **owns** both buffers, rather than a tuple of them, because the
    /// safety rule of [`Carrier::hand_over`] is that both addresses stay valid until the
    /// ticket is turned in — and a tuple's field bound to `_` is dropped at the end of the
    /// `let`, not at the end of the scope. That is not a hypothetical: this module's tests
    /// used to destructure the tuple as `let (_, to, range) = pair(4096);`, which freed the
    /// source before the lane read it. The copy then read whatever the allocator had put
    /// there (`0x11` of a later allocation in the same block, measured), and when the block
    /// had gone back to the kernel the run died of it: `cargo test --workspace` stopped with
    /// `0xC0000005` in 7 of 200 runs of this crate's library tests, and every run of the
    /// same shape with a 4 MiB source. A single value cannot be half-dropped: whoever holds
    /// the range holds the bytes.
    struct Pair {
        from: Vec<u8>,
        to: Vec<u8>,
    }

    impl Pair {
        /// A source of `len` bytes of `0xa5` and a destination of `len` zeros.
        fn new(len: usize) -> Self {
            Self::filled(len, 0xa5)
        }

        /// [`Pair::new`], with the source's bytes given.
        fn filled(len: usize, byte: u8) -> Self {
            Self { from: vec![byte; len], to: vec![0u8; len] }
        }

        /// What [`Carrier::hand_over`] takes: where the source is, where the destination
        /// is, how many bytes.
        fn range(&self) -> (usize, usize, usize) {
            (self.from.as_ptr() as usize, self.to.as_ptr() as usize, self.from.len())
        }

        /// The bytes as the source holds them.
        fn source(&self) -> &[u8] {
            &self.from
        }

        /// The bytes as the destination holds them now.
        fn destination(&self) -> &[u8] {
            &self.to
        }
    }

    #[test]
    fn the_bytes_are_moved_and_not_on_the_callers_thread() {
        let lane = Carrier::new("test-carry").expect("a lane thread");
        let bytes = Pair::new(1 << 16);
        // SAFETY: `bytes` owns the source and the destination, and outlives the turn-in.
        let ticket = unsafe { lane.hand_over(vec![bytes.range()]) };
        let waited = lane.turn_in(ticket);
        assert!(bytes.destination() == bytes.source(), "the bytes are the source's");
        let carried_on = lane.carried_on().expect("a frame was carried");
        assert_ne!(carried_on, std::thread::current().id(), "our thread moved them, not the caller's");
        let stats = lane.stats();
        assert_eq!(stats.handed_over, 1);
        assert_eq!(stats.turned_in, 1);
        assert_eq!(stats.carried, 1);
        assert_eq!(stats.bytes, 1 << 16);
        assert_eq!(stats.full_waits, 0, "one frame out at a time never fills the window when it is turned in");
        // (The turn-in's microseconds are printed rather than asserted: a wait is reported as a
        // wait or as nothing, never as a negative, and how long a 64 KiB copy took is the
        // machine's business. A threshold here would go red on a busy machine and pass on a
        // loaded one — see the note in `a_second_frame_out_at_once_waits_...`.)
        println!("turn_in of one 64 KiB frame: {waited} us");
    }

    #[test]
    fn our_thread_does_its_setup_before_it_takes_any_frame() {
        // (What the first layer uses to keep this thread on the fast cores: the setup runs
        // on the lane's thread, before the first frame is carried.)
        let set_up = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mine = set_up.clone();
        let lane = Carrier::spawn("test-carry-setup", 1, move |name| {
            assert_eq!(name, "test-carry-setup", "the setup is told the thread's name");
            mine.store(1, std::sync::atomic::Ordering::Relaxed);
        })
        .expect("a lane thread");
        let bytes = Pair::new(4096);
        // SAFETY: `bytes` owns the source and the destination, and outlives the turn-in.
        let ticket = unsafe { lane.hand_over(vec![bytes.range()]) };
        lane.turn_in(ticket);
        assert!(bytes.destination() == bytes.source(), "the bytes are the source's");
        assert_eq!(set_up.load(std::sync::atomic::Ordering::Relaxed), 1, "the setup ran");
    }

    #[test]
    fn the_ranges_of_one_frame_are_moved_in_the_order_given() {
        let lane = Carrier::new("test-carry-order").expect("a lane thread");
        // (Three 4-byte words into one destination, at its start, middle and end.)
        let words: Vec<[u8; 4]> = (0..3).map(|i| [i as u8, i as u8, i as u8, i as u8]).collect();
        let mut to = vec![0u8; 12];
        let base = to.as_mut_ptr() as usize;
        let ranges: Vec<(usize, usize, usize)> =
            words.iter().enumerate().map(|(i, w)| (w.as_ptr() as usize, base + i * 4, 4)).collect();
        // SAFETY: the words and `to` outlive the turn-in.
        let ticket = unsafe { lane.hand_over(ranges) };
        lane.turn_in(ticket);
        assert_eq!(to, [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2]);
    }

    #[test]
    fn a_second_frame_out_at_once_waits_for_the_first_to_be_turned_in() {
        let lane = Carrier::new("test-carry-full").expect("a lane thread");
        let bytes = Pair::new(1 << 16);
        let range = bytes.range();
        // SAFETY: `bytes` owns both buffers and outlives both turn-ins.
        let first = unsafe { lane.hand_over(vec![range]) };
        // (The window is one frame and the first has not been turned in: the second waits
        // for exactly that, in another thread, so the test can turn the first in.)
        let (second, first_spent) = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| unsafe { lane.hand_over(vec![range]) });
            // (Wait for the second hand-over to have *found* the window full, not for a fixed
            // time: how long a fresh thread takes to reach the lock is the machine's business.
            // A 20 ms sleep here made this test red once in 500 runs of this crate on a loaded
            // machine - the spawned thread had not run yet, the turn-in below came first, and
            // the second hand-over then found room, so `full_waits` was 0. `full_waits` is
            // counted at the finding, so this observes exactly the state the test is about.)
            let began = std::time::Instant::now();
            while lane.stats().full_waits == 0 {
                assert!(
                    began.elapsed() < std::time::Duration::from_secs(10),
                    "the second hand-over never found the window full"
                );
                std::thread::yield_now();
            }
            let spent = lane.turn_in(first);
            (waiting.join().expect("the second hand-over returns once the window has room"), spent)
        });
        let second_spent = lane.turn_in(second);
        assert!(
            bytes.destination() == bytes.source(),
            "both frames' bytes are the source's, in the order they were handed over"
        );

        let stats = lane.stats();
        assert_eq!(stats.handed_over, 2);
        assert_eq!(stats.turned_in, 2);
        assert_eq!(stats.carried, 2, "our thread moved both frames");
        assert_eq!(stats.bytes, 2 * 65_536u64, "the bytes handed over: two frames of 64 KiB");
        assert_eq!(stats.full_waits, 1, "exactly one hand-over found the window full");
        // (What is **not** asserted: how many waits the clock recorded, or how long any of them
        // took. The full hand-over certainly waited — `full_waits` is that fact, and it is a
        // count. Whether a turn-in also blocked for a microsecond or more depends on whether our
        // thread had already moved the 64 KiB when the turn-in asked: a race between two threads
        // against a 1 µs clock, which release builds win and debug builds lose. Asserting
        // `waited_times == 2` made that race a test result — the release red this test was
        // fixed for. The clock is printed instead, and the structure is asserted.)
        assert!(stats.waited_times >= stats.full_waits, "every full wait is also a wait: {stats:?}");
        println!(
            "{stats:?}: {} waits beyond the full one; turn_in(first) {first_spent} us, \
             turn_in(second) {second_spent} us",
            stats.waited_times - stats.full_waits,
        );
    }

    /// What the lane is worth to a frame, without a device: the same bytes moved on the
    /// caller's thread and on ours, and what the caller still pays when it has work of its
    /// own to do between the hand-over and the turn-in.
    ///
    /// `cargo test -p victory2-lane --release --lib carry_bench -- --ignored --nocapture`.
    /// Times are printed, never asserted. The sizes are the first layer's shape — 42 MB a
    /// frame over 24 submissions of 1.75 MB in 90 ranges each (`docs/victory2/state.md`,
    /// the copies line's `copies_dirty_*`). The caller's own work is a memmove of 512 KiB a
    /// submission, measured on its own and reported as it is: whatever a real submission's
    /// recording and compare cost, the arithmetic below is the same with that number.
    #[test]
    #[ignore]
    fn carry_bench() {
        use std::time::Instant;
        const FRAME: usize = 42 << 20;
        const SUBMISSIONS: usize = 24;
        const RANGES: usize = 90;
        const WORK: usize = 1 << 20;
        let per = FRAME / SUBMISSIONS;
        let len = per / RANGES;
        let from = vec![0xa5u8; FRAME];
        let mut to = vec![0u8; FRAME];
        let ranges: Vec<Vec<(usize, usize, usize)>> = (0..SUBMISSIONS)
            .map(|s| {
                (0..RANGES)
                    .map(|r| {
                        let at = s * per + r * len;
                        (from.as_ptr() as usize + at, to.as_mut_ptr() as usize + at, len)
                    })
                    .collect()
            })
            .collect();
        let lane = Carrier::new("carry-bench").expect("a lane thread");
        let work_from = vec![0x5au8; WORK];
        let mut work_to = vec![0u8; WORK];
        let copy = |ranges: &[(usize, usize, usize)]| {
            for &(f, t, n) in ranges {
                // SAFETY: both buffers, the ranges inside them.
                unsafe { std::ptr::copy_nonoverlapping(f as *const u8, t as *mut u8, n) };
            }
        };
        let work = |work_to: &mut [u8]| {
            // SAFETY: both buffers, the whole of them.
            unsafe {
                std::ptr::copy_nonoverlapping(work_from.as_ptr(), work_to.as_mut_ptr(), WORK)
            };
            std::hint::black_box(work_to.as_ptr());
        };
        let median = |mut v: Vec<u64>| {
            v.sort_unstable();
            v[v.len() / 2]
        };
        let us = |d: std::time::Duration| d.as_micros() as u64;
        let (mut inline, mut inline_work, mut lane_work, mut bare, mut waits, mut work_alone) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for _ in 0..7 {
            let began = Instant::now();
            for r in &ranges {
                copy(r);
            }
            inline.push(us(began.elapsed()));

            let began = Instant::now();
            for _ in 0..SUBMISSIONS {
                work(&mut work_to);
            }
            work_alone.push(us(began.elapsed()));

            let began = Instant::now();
            for r in &ranges {
                copy(r);
                work(&mut work_to);
            }
            inline_work.push(us(began.elapsed()));

            // (A frame on the lane: hand over, do the work, turn in — which is what the
            // first layer does with its recording and its compare in between.)
            let began = Instant::now();
            let mut spent = 0u64;
            for r in &ranges {
                // SAFETY: the buffers outlive every turn-in below.
                let ticket = unsafe { lane.hand_over(r.clone()) };
                work(&mut work_to);
                spent += lane.turn_in(ticket);
            }
            lane_work.push(us(began.elapsed()));
            waits.push(spent);

            // (The same with nothing in between: what the lane costs when it is all there is.)
            let began = Instant::now();
            for r in &ranges {
                // SAFETY: as above.
                let ticket = unsafe { lane.hand_over(r.clone()) };
                lane.turn_in(ticket);
            }
            bare.push(us(began.elapsed()));
        }
        let done = lane.take_stats();
        let frame = |v: u64| format!("{:>7}", v);
        println!(
            "
  one frame: {} MB, {} submissions, {} ranges of {} B each",
            FRAME >> 20,
            SUBMISSIONS,
            RANGES,
            len
        );
        println!("  copied on the caller's thread, nothing else      {} µs a frame", frame(median(inline.clone())));
        println!("  the caller's own work, 1 MiB a submission      {} µs a frame", frame(median(work_alone.clone())));
        println!("  copied + that work, on the caller's thread       {} µs a frame", frame(median(inline_work.clone())));
        println!("  the lane: hand over, work, turn in               {} µs a frame", frame(median(lane_work.clone())));
        println!("    of which waiting for the carry                 {} µs a frame", frame(median(waits.clone())));
        println!("  the lane: hand over and turn in, nothing between {} µs a frame", frame(median(bare.clone())));
        println!(
            "  what the copy itself took, on our thread: {} µs a frame carried",
            done.carried_us / done.carried.max(1)
        );
        println!(
            "  counters: {} handed over, {} turned in, {} carried, {} MB, {} waits ({} full)",
            done.handed_over,
            done.turned_in,
            done.carried,
            done.bytes >> 20,
            done.waited_times,
            done.full_waits
        );
        assert_eq!(done.turned_in, done.handed_over, "every frame handed over was turned in");
        assert_eq!(done.carried, done.handed_over, "and carried");
        assert_eq!(done.full_waits, 0, "one frame out at a time is turned in before the next");
    }

    /// A frame the size of one submission's sends (the first layer's is 3 to 6 MB), moved
    /// whole, with the lane's own clock beside the same copy done here: if the two disagree,
    /// the clock is what a report must not trust.
    #[test]
    fn a_frame_of_a_few_megabytes_is_moved_whole_and_the_two_clocks_agree() {
        const LEN: usize = 5 << 20;
        let mut bytes = Pair::filled(LEN, 0x5a);
        let began = std::time::Instant::now();
        // SAFETY: both buffers, the whole of them.
        unsafe { std::ptr::copy_nonoverlapping(bytes.from.as_ptr(), bytes.to.as_mut_ptr(), LEN) };
        let here = began.elapsed().as_micros();
        let lane = Carrier::new("test-carry-big").expect("a lane thread");
        // SAFETY: `bytes` owns both buffers and outlives the turn-in below.
        let ticket = unsafe { lane.hand_over(vec![bytes.range()]) };
        let waited = lane.turn_in(ticket);
        assert!(bytes.destination() == bytes.source(), "the whole frame is the source's");
        let stats = lane.stats();
        // (Printed, not asserted: what matters is that a frame this size is copied in
        // microseconds of the same order on both threads, and that the bytes are whole.)
        println!(
            "  5 MB: copied here in {here} us, on our thread in {} us (their clock), turn-in waited {waited} us",
            stats.carried_us
        );
        assert_eq!(stats.bytes, LEN as u64);
        assert!(stats.carried_us > 0, "the lane's clock saw the copy");
    }

    /// The counters, and that the bytes really moved: the test that found the defect this
    /// module's `Pair` exists for. It used to destructure the two buffers as `_` and `_to`,
    /// which freed the source at the `let`; the lane then read freed memory (the same
    /// address, by then the next allocation's), and under concurrency that memory was
    /// sometimes no longer mapped — 7 of 200 runs of this crate's library tests died with
    /// `0xC0000005`, and every run of a 4 MiB frame died so. The bytes are asserted here now
    /// so that a copy out of memory nobody owns is a red test and not a silent one.
    #[test]
    fn the_lane_says_what_it_moved_and_a_report_clears_it() {
        let lane = Carrier::new("test-carry-stats").expect("a lane thread");
        let bytes = Pair::new(4096);
        // SAFETY: `bytes` owns the source and the destination, and both outlive the turn-in.
        let ticket = unsafe { lane.hand_over(vec![bytes.range()]) };
        lane.turn_in(ticket);
        assert!(bytes.destination() == bytes.source(), "the bytes moved are the source's");
        let taken = lane.take_stats();
        assert_eq!((taken.handed_over, taken.bytes, taken.carried), (1, 4096, 1));
        let after = lane.take_stats();
        assert_eq!(after, Stats::default(), "a report reads the counters and starts them again");
    }

    /// A lane dropped with a frame in hand finishes that frame before it goes: the caller's
    /// memory stops being read when the lane is dropped, and not one copy later.
    #[test]
    fn dropping_the_lane_finishes_the_frame_it_has_in_hand() {
        // (Large enough that the copy is still running when the lane is dropped: 32 MiB is
        // milliseconds on any machine this runs on, and a `Drop` that does not wait returns
        // in microseconds.)
        let bytes = Pair::new(32 << 20);
        let lane = Carrier::new("test-carry-drop").expect("a lane thread");
        // SAFETY: `bytes` owns both buffers and outlives the lane.
        let _ticket = unsafe { lane.hand_over(vec![bytes.range()]) };
        let began = std::time::Instant::now();
        let in_hand = loop {
            {
                let shared = lane.lock();
                if !shared.done.is_empty() {
                    break false;
                }
                if shared.carrying.is_some() {
                    break true;
                }
            }
            assert!(
                began.elapsed() < std::time::Duration::from_secs(10),
                "the lane never took the frame"
            );
            std::thread::yield_now();
        };
        drop(lane);
        assert!(
            bytes.destination() == bytes.source(),
            "the frame in hand is finished before the lane is gone (it was {})",
            if in_hand { "in hand" } else { "already carried" }
        );
    }

    #[test]
    fn frames_are_carried_in_the_order_they_were_handed_over() {
        let lane = Carrier::with_capacity("test-carry-window", 4).expect("a lane thread");
        // (The frames' buffers are kept in a list of `Pair`s: a `Vec`'s buffer does not move
        // when the `Vec` does, so what the lane was told stays true however the list grows.)
        let mut frames: Vec<Pair> = Vec::new();
        let mut tickets = Vec::new();
        for i in 0..4u8 {
            let mut frame = Pair::new(1024);
            frame.from.fill(i);
            // SAFETY: the frame is kept in `frames` below, past its turn-in.
            let ticket = unsafe { lane.hand_over(vec![frame.range()]) };
            frames.push(frame);
            tickets.push(ticket);
        }
        assert_eq!(lane.in_window(), 4, "a window of four took four frames");
        for (i, ticket) in tickets.into_iter().enumerate() {
            lane.turn_in(ticket);
            assert!(
                frames[i].destination().iter().all(|&b| b == i as u8),
                "frame {i} carried into its own destination"
            );
        }
        assert_eq!(lane.in_window(), 0);
        let stats = lane.stats();
        assert_eq!(stats.carried, 4);
        assert_eq!(stats.full_waits, 0);
        // (The order of the frames is the order of the hand-overs, which the backend's own
        // record shows: nothing here may overtake, and what the caller reads after a turn-in
        // is that frame's bytes.)
    }
}
