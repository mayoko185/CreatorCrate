//! Decides when Companion ends.
//!
//! Links are acted on without `main` or `setup`, so windows alone don't tell whether Companion is
//! still needed. Everything else that needs it holds a [`Work`]: a link until it has opened
//! something or failed, a Social Poster window until it exists, a message of the operating system
//! until the user has closed it, and another launch until it has been dealt with.
//!
//! Companion ends once there is neither work nor a window. That decision and the arrival of
//! another launch use the same lock. A launch therefore either keeps Companion running, or is
//! kept until Companion has ended and then starts it again. It never gets lost in between.

use std::sync::{Arc, Mutex};

type IdleHook = Arc<dyn Fn() + Send + Sync>;

/// Clones share everything.
///
/// Exists before any window or setting does, like
/// [`Activations`](crate::activation::Activations).
#[derive(Clone, Default)]
pub struct Lifecycle(Arc<Inner>);

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    on_idle: Mutex<Option<IdleHook>>,
}

#[derive(Default)]
struct State {
    stage: Stage,
    /// How many [`Work`]s there are.
    work: usize,
    settling: Settling,
    /// The arguments of launches that came before or after [`Stage::Running`].
    early_or_late: Vec<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Starting,
    Running,
    /// There is no way back.
    Ended,
}

/// Whether Social Poster was given the time to tell its servers what the user has cancelled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Settling {
    #[default]
    No,
    Waiting,
    Done,
}

/// What to do when Companion could end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Stay,
    /// Wait for what is still winding down, call [`Lifecycle::settled`], and ask again.
    Settle,
    End,
}

/// Keeps Companion running for as long as it exists.
#[must_use]
pub struct Work(Lifecycle);

impl Drop for Work {
    fn drop(&mut self) {
        let mut state = self.0.0.state.lock().unwrap();
        state.work -= 1;
        let idle = state.work == 0 && state.stage == Stage::Running;
        drop(state);
        if idle {
            let hook = self.0.0.on_idle.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }
}

impl Lifecycle {
    /// `hook` runs on any thread whenever the last work ends, and must not block. Windows may
    /// still be open then. It replaces the previous hook.
    pub fn on_idle(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.0.on_idle.lock().unwrap() = Some(Arc::new(hook));
    }

    /// To be called before whatever leads to the work ends.
    pub fn begin(&self) -> Work {
        self.0.state.lock().unwrap().work += 1;
        Work(self.clone())
    }

    /// Another launch has passed on its `arguments`. `None` if Companion can't act on them now.
    /// [`Self::started`] or [`Self::missed`] returns them then.
    pub fn arrive(&self, arguments: &[String]) -> Option<Work> {
        let mut state = self.0.state.lock().unwrap();
        if state.stage != Stage::Running {
            state.early_or_late.push(arguments.to_vec());
            return None;
        }
        state.work += 1;
        Some(Work(self.clone()))
    }

    /// Everything is ready for launches from now on. Returns the arguments of those that came
    /// too early.
    pub fn started(&self) -> Vec<Vec<String>> {
        let mut state = self.0.state.lock().unwrap();
        state.stage = Stage::Running;
        std::mem::take(&mut state.early_or_late)
    }

    /// The arguments of launches that came after [`Verdict::End`].
    pub fn missed(&self) -> Vec<Vec<String>> {
        std::mem::take(&mut self.0.state.lock().unwrap().early_or_late)
    }

    /// Whether Companion ends now. `open` says whether the user has any window of it, and
    /// `unsettled` whether something is winding down that isn't work any more.
    pub fn ask_to_end(&self, open: bool, unsettled: bool) -> Verdict {
        let mut state = self.0.state.lock().unwrap();
        if state.stage == Stage::Ended {
            return Verdict::End;
        }
        if open || state.work > 0 {
            if state.settling == Settling::Done {
                state.settling = Settling::No;
            }
            return Verdict::Stay;
        }
        match state.settling {
            Settling::No if unsettled => {
                state.settling = Settling::Waiting;
                Verdict::Settle
            }
            // Whoever waits asks again.
            Settling::Waiting => Verdict::Stay,
            Settling::No | Settling::Done => {
                state.stage = Stage::Ended;
                Verdict::End
            }
        }
    }

    /// The time for winding down is over, whether or not everything has.
    pub fn settled(&self) {
        self.0.state.lock().unwrap().settling = Settling::Done;
    }
}

#[cfg(test)]
impl Work {
    /// For tests that aren't about the end of Companion.
    pub fn unobserved() -> Self {
        Lifecycle::default().begin()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Barrier;
    use std::thread;

    use super::*;

    fn arguments(value: &str) -> Vec<String> {
        vec!["companion".into(), value.into()]
    }

    fn running() -> Lifecycle {
        let lifecycle = Lifecycle::default();
        assert!(lifecycle.started().is_empty());
        lifecycle
    }

    #[test]
    fn ends_only_without_work_and_windows() {
        let lifecycle = running();
        let (first, second) = (lifecycle.begin(), lifecycle.begin());
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::Stay);
        drop(first);
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::Stay);
        drop(second);
        assert_eq!(lifecycle.ask_to_end(true, false), Verdict::Stay);
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::End);
        assert_eq!(lifecycle.ask_to_end(true, true), Verdict::End, "this is final");
    }

    #[test]
    fn the_end_of_the_last_work_is_reported_each_time() {
        let lifecycle = Lifecycle::default();
        let reported = Arc::new(AtomicUsize::new(0));
        let count = reported.clone();
        let asked = lifecycle.clone();
        lifecycle.on_idle(move || {
            // The hook may use it at once.
            assert_eq!(asked.ask_to_end(true, false), Verdict::Stay);
            count.fetch_add(1, Ordering::Relaxed);
        });
        drop(lifecycle.begin());
        assert_eq!(reported.load(Ordering::Relaxed), 0, "the first window is yet to come");
        lifecycle.started();
        let work = lifecycle.begin();
        drop(lifecycle.begin());
        assert_eq!(reported.load(Ordering::Relaxed), 0);
        drop(work);
        assert_eq!(reported.load(Ordering::Relaxed), 1);
        drop(lifecycle.begin());
        assert_eq!(reported.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn work_that_panics_ends_as_well() {
        let lifecycle = running();
        let work = lifecycle.begin();
        let panicked = thread::spawn(move || {
            let _work = work;
            panic!("expected by this test");
        });
        assert!(panicked.join().is_err());
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::End);
    }

    #[test]
    fn winding_down_is_waited_for_once_and_a_launch_meanwhile_keeps_companion_running() {
        let lifecycle = running();
        assert_eq!(lifecycle.ask_to_end(false, true), Verdict::Settle);
        assert_eq!(lifecycle.ask_to_end(false, true), Verdict::Stay, "still waiting");
        let arrived = lifecycle.arrive(&arguments("link")).unwrap();
        lifecycle.settled();
        assert_eq!(lifecycle.ask_to_end(false, true), Verdict::Stay);
        drop(arrived);
        // What the launch began may have to wind down, too. That takes a limited time.
        assert_eq!(lifecycle.ask_to_end(false, true), Verdict::Settle);
        lifecycle.settled();
        assert_eq!(lifecycle.ask_to_end(false, true), Verdict::End);
    }

    #[test]
    fn launches_before_the_start_and_after_the_end_are_kept() {
        let lifecycle = Lifecycle::default();
        assert!(lifecycle.arrive(&arguments("early")).is_none());
        assert_eq!(lifecycle.started(), [arguments("early")]);
        let arrived = lifecycle.arrive(&arguments("in time")).unwrap();
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::Stay);
        drop(arrived);
        assert_eq!(lifecycle.ask_to_end(false, false), Verdict::End);
        assert!(lifecycle.arrive(&arguments("late")).is_none());
        assert_eq!(lifecycle.missed(), [arguments("late")]);
        assert!(lifecycle.missed().is_empty());
    }

    /// A launch and the end at the same moment, in whichever order.
    #[test]
    fn no_launch_is_lost_to_a_simultaneous_end() {
        for _ in 0..500 {
            let lifecycle = running();
            let last = lifecycle.begin();
            let together = Barrier::new(3);
            let (accepted, verdict) = thread::scope(|scope| {
                let arriving = scope.spawn(|| {
                    together.wait();
                    lifecycle.arrive(&arguments("link"))
                });
                let ending = scope.spawn(|| {
                    together.wait();
                    lifecycle.ask_to_end(false, false)
                });
                together.wait();
                drop(last);
                (arriving.join().unwrap(), ending.join().unwrap())
            });
            match accepted {
                Some(work) => {
                    assert_eq!(verdict, Verdict::Stay);
                    assert!(lifecycle.missed().is_empty());
                    drop(work);
                    assert_eq!(lifecycle.ask_to_end(false, false), Verdict::End);
                }
                None => {
                    assert_eq!(verdict, Verdict::End);
                    assert_eq!(lifecycle.missed(), [arguments("link")]);
                }
            }
        }
    }
}
