//! The lane with two threads: the title hands over, and our thread records.
//!
//! Decision C in `docs/victory2/design.md` is that the title's thread must not do the frame's
//! device work. [`crate::Lane`] is the rule with one thread and a [`crate::Backend`] a test can
//! drive; this is the same rule with the halves on two threads, which is what the rule is for.
//!
//! ```text
//!   title thread                          our thread
//!   ------------                          ----------
//!   hand_over(frame)  ──pending──▶        begin_next(): record, execute, signal
//!   (waits only when the window is full)  reap(): take what the card finished
//! ```
//!
//! ## Why there is no `Mutex<Lane<B>>` here
//!
//! One lock around the whole lane is the obvious way to put a `&mut self` rule on two threads,
//! and it is wrong in a way that is easy to measure: recording a frame is a millisecond of
//! `CopyBufferRegion`s (S1's prelude, 4,096 of them for 16 MiB), and a lock that covers the
//! record puts **that** millisecond back on the title's thread every time the service thread
//! holds it. Measured: `tests/end_to_end.rs` prints both arrangements' cost of a hand-over.
//!
//! So the two threads share only what is cheap to share — the window, the queue of frames
//! handed over, the fence values — and the recording lives on one thread alone. The title waits
//! for a completion **on its own handle of the fence**, never on the service thread's lock.
//!
//! What is still shared, and what it costs: one `Mutex<Shared>` for a few deque operations, and
//! the window itself, which is the point — the title may run ahead of the card by `capacity`
//! frames and no more.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::prelude::{thread_cycles, FenceHandle, Prelude, Wait, WaitCost};
use crate::{Backend, Frame, Took};

/// The little both threads share: the window and the frames in it.
#[derive(Default)]
struct Shared {
    capacity: usize,
    /// Handed over and not begun yet.
    pending: VecDeque<Frame>,
    /// Begun and not yet accounted for: `(frame number, fence value)`.
    running: VecDeque<(u64, u64)>,
    /// Taken out of the queue and being recorded right now: still in the window, because the
    /// title has not got the hand-over's room back until the frame is begun.
    recording: usize,
    /// Numbers the title itself has already taken out of the window by waiting for them. The
    /// card reports them finished all the same — the backend keeps its own book — and the
    /// reaper must not take one of them out a second time.
    accounted: VecDeque<u64>,
    waited_us: u64,
    waited_times: u64,
    handed_over: u64,
    begun: u64,
}

impl Shared {
    fn lock(shared: &Arc<Mutex<Shared>>) -> MutexGuard<'_, Shared> {
        shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn room(&self) -> bool {
        self.pending.len() + self.recording + self.running.len() < self.capacity
    }
}

/// The nanoseconds between two readings of the same clock.
fn nanos(from: Instant, to: Instant) -> u64 {
    to.saturating_duration_since(from).as_nanos() as u64
}

/// The title's half: hand a frame over, and wait for one completion only when the window is
/// full.
pub struct Title {
    shared: Arc<Mutex<Shared>>,
    fence: FenceHandle,
    /// How a full window is waited out. The default is the event; the poll is measured
    /// beside it by `tests/end_to_end.rs`.
    wait: Wait,
    /// Where the last hand-over went, in nanoseconds. Read with [`Title::trace`].
    trace: Trace,
}

/// Our half: begin the frames the title handed over, and take what the card finished.
pub struct Service {
    shared: Arc<Mutex<Shared>>,
    backend: Prelude,
}

/// Where a full-window hand-over went: the segments of the call, each measured where it
/// happens, and the cycles the thread ran through them.
///
/// This exists because one number was printed and not explained: the call is a card frame
/// long, the fence wait inside it about half of that, and the rest was called "the thread not
/// running" without anything having been measured to say so. The segments say which one it
/// is. Every one of them is printed and **none is asserted** — a threshold on a wall clock
/// goes red on a busy machine.
#[derive(Clone, Copy, Debug, Default)]
pub struct Trace {
    /// The whole call, from its first instruction to its return.
    pub total_ns: u64,
    /// The shared window: this many acquisitions of the `Mutex`, added up over the retries.
    pub entry_lock_ns: u64,
    /// Looking at the window: the room check and the queue's front.
    pub probe_ns: u64,
    /// Rounds of *"the window is full but nothing of ours has been begun yet"* — the wait is
    /// then for our own thread, not for the card — and how long those rounds took.
    pub spin_ns: u64,
    pub spin_rounds: u64,
    /// The wait, as the fence itself measured it.
    pub wait: WaitCost,
    /// The wait, as this side measured it: the fence's own parts should add up to it.
    pub wait_ns: u64,
    /// The shared window again, after the wait.
    pub exit_lock_ns: u64,
    /// Taking the oldest out, pushing the frame in, unlocking and returning.
    pub tail_ns: u64,
    /// Cycles this thread ran during the whole call, or 0 when the platform will not say:
    /// wall time with no cycles is wall time off the processor.
    pub cycles: u64,
}

/// A lane of `capacity` frames, split into the thread that hands over and the thread that
/// records.
pub fn pair(backend: Prelude, capacity: usize) -> windows::core::Result<(Title, Service)> {
    pair_with(backend, capacity, Wait::default())
}

/// The same, with a say in how a full window is waited out.
pub fn pair_with(
    backend: Prelude,
    capacity: usize,
    wait: Wait,
) -> windows::core::Result<(Title, Service)> {
    assert!(capacity > 0, "a lane needs room for at least one frame");
    let fence = backend.fence_handle()?;
    let shared = Arc::new(Mutex::new(Shared { capacity, ..Default::default() }));
    let title = Title { shared: Arc::clone(&shared), fence, wait, trace: Trace::default() };
    Ok((title, Service { shared, backend }))
}

impl Title {
    /// Hand a frame over. Returns at once unless the window is full, and then waits for
    /// exactly **one** frame to leave it — the oldest — on the fence, never on the service
    /// thread's lock.
    ///
    /// `clock` is how this learns about time, so that a test can show a wait without sleeping.
    /// (The [`Trace`] is real time and is not the clock: it is a diagnostic, and it costs four
    /// clock reads on the open path — about 80 ns, which is most of the 0.4 µs an open
    /// hand-over reads here against the 0.2 to 0.3 µs it read before the trace existed.)
    pub fn hand_over<C: FnMut() -> u64>(&mut self, frame: Frame, mut clock: C) -> Took {
        let began = Instant::now();
        let mut locked_at = began;
        let mut trace = Trace::default();
        // (Read only once the window has been seen full, so that a hand-over with room pays
        // nothing for the diagnostic.)
        let mut cycles_at_entry: Option<u64> = None;
        loop {
            let mut shared = Shared::lock(&self.shared);
            let held_at = Instant::now();
            trace.entry_lock_ns += nanos(locked_at, held_at);
            // (Both readings of the window are taken under the one lock: `room` and, when it
            // is false, the oldest frame that could free it.)
            let room = shared.room();
            let oldest = if room { None } else { shared.running.front().copied() };
            let probed_at = Instant::now();
            trace.probe_ns += nanos(held_at, probed_at);
            if room {
                shared.pending.push_back(frame);
                shared.handed_over += 1;
                drop(shared);
                trace.tail_ns = nanos(probed_at, Instant::now());
                return Self::done(&mut self.trace, trace, began, None, Took::AtOnce);
            }
            let cycles_at = *cycles_at_entry.get_or_insert_with(thread_cycles);
            // (The window is full. If nothing has been begun yet there is no completion to
            // wait for — the title would be waiting for our thread, which is not what the
            // window is for — so this lets the service thread run and asks again. This is the
            // round that `bench-shapes.md` used to call "the thread not running": it is our
            // own retry, and the trace measures it as one.)
            let Some((oldest, value)) = oldest else {
                drop(shared);
                let before_yield = Instant::now();
                std::thread::yield_now();
                let after_yield = Instant::now();
                trace.spin_ns += nanos(before_yield, after_yield);
                trace.spin_rounds += 1;
                locked_at = after_yield;
                continue;
            };
            drop(shared);
            let started = clock();
            let waited_at = Instant::now();
            trace.wait = self.fence.wait_as(value, &self.wait);
            let woken_at = Instant::now();
            trace.wait_ns = nanos(waited_at, woken_at);
            let spent = clock().saturating_sub(started);
            let mut shared = Shared::lock(&self.shared);
            let relocked_at = Instant::now();
            trace.exit_lock_ns = nanos(woken_at, relocked_at);
            // (The service thread may have reaped it while this thread waited; then the frame
            // has already left the window and there is nothing to take out here.)
            if shared.running.front().map(|(number, _)| *number) == Some(oldest) {
                shared.running.pop_front();
                shared.accounted.push_back(oldest);
            }
            shared.waited_us += spent;
            shared.waited_times += 1;
            shared.pending.push_back(frame);
            shared.handed_over += 1;
            drop(shared);
            trace.tail_ns = nanos(relocked_at, Instant::now());
            return Self::done(&mut self.trace, trace, began, Some(cycles_at), Took::Waited(spent));
        }
    }

    /// Close the trace: the whole call, and the cycles the thread ran through the part of it
    /// that waits — measured from the first sight of a full window, so that "the thread was
    /// not running" can be told from "the thread was running through its own retry loop".
    fn done(
        slot: &mut Trace,
        mut trace: Trace,
        began: Instant,
        cycles_at_entry: Option<u64>,
        took: Took,
    ) -> Took {
        trace.total_ns = nanos(began, Instant::now());
        if let Some(entry) = cycles_at_entry {
            trace.cycles = thread_cycles().saturating_sub(entry);
        }
        *slot = trace;
        took
    }

    /// Where the last hand-over went. Meaningful for the last call only, and for the waiting
    /// path only in its parts: an open hand-over has nothing but its own microseconds.
    pub fn trace(&self) -> &Trace {
        &self.trace
    }

    /// What the title lost to the window: microseconds, and how many times.
    pub fn waited(&self) -> (u64, u64) {
        let shared = Shared::lock(&self.shared);
        (shared.waited_us, shared.waited_times)
    }

    /// How many frames are in the window altogether: handed over and not accounted for.
    pub fn in_window(&self) -> usize {
        let shared = Shared::lock(&self.shared);
        shared.pending.len() + shared.recording + shared.running.len()
    }

    /// How many frames were handed over.
    pub fn handed_over(&self) -> u64 {
        Shared::lock(&self.shared).handed_over
    }
}

impl Service {
    /// Begin the oldest frame handed over, if there is one: the record, the execute and the
    /// signal, and no wait.
    ///
    /// The frame is taken out of the shared window first and recorded with the lock released,
    /// which is the whole reason this type exists.
    pub fn begin_next(&mut self) -> Option<u64> {
        let frame = {
            let mut shared = Shared::lock(&self.shared);
            let frame = shared.pending.pop_front()?;
            shared.recording += 1;
            frame
        };
        self.backend.begin(&frame);
        let value = self.backend.value_of(frame.number);
        let mut shared = Shared::lock(&self.shared);
        if let Some(value) = value {
            shared.running.push_back((frame.number, value));
        }
        shared.recording -= 1;
        shared.begun += 1;
        Some(frame.number)
    }

    /// Take what the card finished, oldest first, freeing the window.
    pub fn reap(&mut self) -> Vec<u64> {
        let done = self.backend.finished();
        let mut shared = Shared::lock(&self.shared);
        for number in &done {
            // (The title may have waited for this one already; it left the window then.)
            if let Some(at) = shared.accounted.iter().position(|n| n == number) {
                shared.accounted.remove(at);
                continue;
            }
            debug_assert_eq!(
                shared.running.front().map(|(n, _)| *n),
                Some(*number),
                "completions come in order",
            );
            if shared.running.front().map(|(n, _)| *n) == Some(*number) {
                shared.running.pop_front();
            }
        }
        done
    }

    /// What the title lost to the window, as the lane counted it.
    pub fn waited(&self) -> (u64, u64) {
        let shared = Shared::lock(&self.shared);
        (shared.waited_us, shared.waited_times)
    }

    /// How many frames were begun.
    pub fn begun(&self) -> u64 {
        Shared::lock(&self.shared).begun
    }

    /// The device behind this half, for a test that wants to read the resident back.
    pub fn backend(&mut self) -> &mut Prelude {
        &mut self.backend
    }
}
