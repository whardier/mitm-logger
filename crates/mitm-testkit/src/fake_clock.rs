//! `FakeClock`: a manually driven implementation of the `Clock` Port.
//!
//! It holds a settable wall reading and a separate monotonic reading. `advance` moves
//! both and wakes every sleeper whose deadline has been reached. `set_wall` moves only
//! the wall reading, backward or forward, so tests can show that a wall-clock change
//! leaves ages and sleeps untouched. It never reads the real clock.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mitm_ports::Clock;
use tokio::sync::oneshot;

#[derive(Debug)]
struct Sleeper {
    deadline: Duration,
    wake: oneshot::Sender<()>,
}

#[derive(Debug)]
struct State {
    wall: SystemTime,
    monotonic: Duration,
    sleepers: Vec<Sleeper>,
}

/// A clock that moves only when a test says so. Clones share one state.
#[derive(Debug, Clone)]
pub struct FakeClock {
    state: Arc<Mutex<State>>,
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new(UNIX_EPOCH)
    }
}

impl FakeClock {
    /// A clock whose wall reading is `wall` and whose monotonic reading is zero.
    pub fn new(wall: SystemTime) -> Self {
        FakeClock {
            state: Arc::new(Mutex::new(State {
                wall,
                monotonic: Duration::ZERO,
                sleepers: Vec::new(),
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Move the wall and monotonic readings forward by `duration` and wake every
    /// sleeper whose deadline is now reached.
    pub fn advance(&self, duration: Duration) {
        let due = {
            let mut state = self.lock();
            state.monotonic = state.monotonic.saturating_add(duration);
            // Saturate at the largest representable wall time instead of panicking.
            state.wall = state.wall.checked_add(duration).unwrap_or(state.wall);
            let now = state.monotonic;
            let (due, pending): (Vec<_>, Vec<_>) = std::mem::take(&mut state.sleepers)
                .into_iter()
                .partition(|sleeper| sleeper.deadline <= now);
            state.sleepers = pending;
            due
        };
        // Wake outside the lock. A dropped sleeper has no receiver, which is fine.
        for sleeper in due {
            let _ = sleeper.wake.send(());
        }
    }

    /// Set the wall reading only. The monotonic reading and sleepers are unaffected.
    pub fn set_wall(&self, wall: SystemTime) {
        self.lock().wall = wall;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> SystemTime {
        self.lock().wall
    }

    fn monotonic(&self) -> Duration {
        self.lock().monotonic
    }

    fn sleep(&self, duration: Duration) -> impl std::future::Future<Output = ()> + Send {
        // Register the deadline when `sleep` is called, not at first poll, so that an
        // `advance` between the call and the poll is not missed.
        let receiver = {
            let mut state = self.lock();
            let deadline = state.monotonic.saturating_add(duration);
            if deadline <= state.monotonic {
                None
            } else {
                let (wake, receiver) = oneshot::channel();
                state.sleepers.push(Sleeper { deadline, wake });
                Some(receiver)
            }
        };
        async move {
            if let Some(receiver) = receiver {
                // An Err means the clock was dropped; completing is the safe outcome.
                let _ = receiver.await;
            }
        }
    }
}
