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

use crate::prelude::{FenceHandle, Prelude};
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

/// The title's half: hand a frame over, and wait for one completion only when the window is
/// full.
pub struct Title {
    shared: Arc<Mutex<Shared>>,
    fence: FenceHandle,
}

/// Our half: begin the frames the title handed over, and take what the card finished.
pub struct Service {
    shared: Arc<Mutex<Shared>>,
    backend: Prelude,
}

/// A lane of `capacity` frames, split into the thread that hands over and the thread that
/// records.
pub fn pair(backend: Prelude, capacity: usize) -> windows::core::Result<(Title, Service)> {
    assert!(capacity > 0, "a lane needs room for at least one frame");
    let fence = backend.fence_handle()?;
    let shared = Arc::new(Mutex::new(Shared { capacity, ..Default::default() }));
    Ok((Title { shared: Arc::clone(&shared), fence }, Service { shared, backend }))
}

impl Title {
    /// Hand a frame over. Returns at once unless the window is full, and then waits for
    /// exactly **one** frame to leave it — the oldest — on the fence, never on the service
    /// thread's lock.
    ///
    /// `clock` is how this learns about time, so that a test can show a wait without sleeping.
    pub fn hand_over<C: FnMut() -> u64>(&mut self, frame: Frame, mut clock: C) -> Took {
        loop {
            let mut shared = Shared::lock(&self.shared);
            if shared.room() {
                shared.pending.push_back(frame);
                shared.handed_over += 1;
                return Took::AtOnce;
            }
            // (The window is full. If nothing has been begun yet there is no completion to
            // wait for — the title would be waiting for our thread, which is not what the
            // window is for — so this lets the service thread run and asks again.)
            let Some(&(oldest, value)) = shared.running.front() else {
                drop(shared);
                std::thread::yield_now();
                continue;
            };
            drop(shared);
            let started = clock();
            self.fence.wait(value);
            let spent = clock().saturating_sub(started);
            let mut shared = Shared::lock(&self.shared);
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
            return Took::Waited(spent);
        }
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
