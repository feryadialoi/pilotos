//! Decides whether a call may run, and stops it: the user with Esc, or the agent by cancelling it.

use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use accessos_ax::mac::Canceller;

/// Between two calls the agent is thinking, and the user may want to stop it then too.
const ESC_COUNTS_FOR: Duration = Duration::from_secs(10);

pub struct Control {
    canceller: Canceller,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The user pressed Esc and has not allowed the agent to go on.
    stopped: bool,
    waiting: HashSet<String>,
    running: Option<String>,
    last_end: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Go,
    /// The user stopped the agent.
    Stopped,
    /// The agent took the call back, and expects no answer.
    Withdrawn,
}

impl Control {
    pub fn new(canceller: Canceller) -> Self {
        Self {
            canceller,
            state: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|broken| broken.into_inner())
    }

    pub fn arrived(&self, id: &str) {
        self.state().waiting.insert(id.to_owned());
    }

    pub fn start(&self, id: &str) -> Start {
        let mut state = self.state();
        if !state.waiting.remove(id) {
            return Start::Withdrawn;
        }
        state.running = Some(id.to_owned());
        self.canceller.reset();
        if state.stopped {
            Start::Stopped
        } else {
            Start::Go
        }
    }

    /// Ends the running call. Returns whether the agent still expects its answer.
    pub fn end(&self) -> bool {
        let mut state = self.state();
        state.last_end = Some(Instant::now());
        state.running.take().is_some()
    }

    /// The agent cancelled this call.
    pub fn withdraw(&self, id: &str) {
        let mut state = self.state();
        if !state.waiting.remove(id) && state.running.as_deref() == Some(id) {
            state.running = None;
            self.canceller.cancel();
        }
    }

    /// The user pressed Esc. It counts only while the agent is at work, because Esc has other uses.
    pub fn escape(&self) {
        let mut state = self.state();
        let at_work = state.running.is_some()
            || state
                .last_end
                .is_some_and(|end| end.elapsed() < ESC_COUNTS_FOR);
        if at_work {
            state.stopped = true;
            self.canceller.cancel();
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.state().stopped
    }

    /// The user allowed the agent to go on.
    pub fn resume(&self) {
        self.state().stopped = false;
    }

    /// Stops the running call and lets no other start.
    pub fn shut_down(&self) {
        let mut state = self.state();
        state.waiting.clear();
        state.running = None;
        self.canceller.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accessos_ax::mac::{Waiter, Wake};
    use std::sync::Arc;
    use std::thread;

    // spec: accessos.AC-005
    #[test]
    fn esc_ends_the_running_call_and_blocks_the_next() {
        let waiter = Waiter::new();
        let control = Arc::new(Control::new(waiter.canceller()));
        control.arrived("1");
        control.arrived("2");
        assert_eq!(control.start("1"), Start::Go);
        let user = Arc::clone(&control);
        let pressed = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            user.escape();
            Instant::now()
        });
        assert_eq!(waiter.pause(Duration::from_secs(5)), Wake::Cancelled);
        assert!(pressed.join().unwrap().elapsed() < Duration::from_millis(200));
        assert!(control.end());
        assert_eq!(control.start("2"), Start::Stopped);
        control.end();
        control.resume();
        control.arrived("3");
        assert_eq!(control.start("3"), Start::Go);
    }

    // spec: accessos.R-010
    #[test]
    fn esc_means_nothing_while_no_agent_is_at_work() {
        let control = Control::new(Waiter::new().canceller());
        control.escape();
        control.arrived("1");
        assert_eq!(control.start("1"), Start::Go);
    }

    #[test]
    fn a_withdrawn_call_does_not_run_and_the_next_one_does() {
        let waiter = Waiter::new();
        let control = Control::new(waiter.canceller());
        for id in ["1", "2", "3"] {
            control.arrived(id);
        }
        control.withdraw("2");
        assert_eq!(control.start("1"), Start::Go);
        control.withdraw("1");
        assert_eq!(waiter.pause(Duration::from_secs(5)), Wake::Cancelled);
        assert!(!control.end());
        assert_eq!(control.start("2"), Start::Withdrawn);
        assert_eq!(control.start("3"), Start::Go);
        assert_eq!(waiter.pause(Duration::from_millis(10)), Wake::TimeUp);
    }
}
