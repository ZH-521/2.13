//! Inactivity watchdog for long-running conversion items.
//!
//! A task is allowed to run indefinitely while it reports meaningful progress.
//! If it stops reporting progress for 30 seconds, the caller abandons that item
//! and can continue with the next package, airport, object build, or texture.
//! Work that is detached after a timeout must write only to an isolated staging
//! directory; the caller must never commit its output.

use std::cell::RefCell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const INACTIVITY_LIMIT: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const MAX_DETACHED_WORKERS: usize = 32;

static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
struct State {
    last_activity: Instant,
    stage: String,
    /// Number of bounded child operations currently running. A parent stage
    /// must let the child's own deadline fire before applying its fallback.
    paused_for_bounded_child: usize,
    stage_before_pause: Option<String>,
}

/// Shared progress state for a conversion item. It can be cloned into Rayon
/// workers so any completed subtask refreshes the parent item's watchdog.
#[derive(Debug, Clone)]
pub struct ProgressToken {
    state: Arc<Mutex<State>>,
    cancelled: Arc<AtomicBool>,
}

impl ProgressToken {
    pub fn update(&self, stage: impl Into<String>) {
        if let Ok(mut state) = self.state.lock() {
            let stage = stage.into();
            if state.paused_for_bounded_child > 0 {
                // A sibling Rayon task can report useful progress while one
                // child image operation is paused. Preserve that newest parent
                // stage for restoration when the last bounded child completes.
                state.stage_before_pause = Some(stage.clone());
            }
            state.stage = stage;
            state.last_activity = Instant::now();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn stalled_for(&self) -> (Duration, String) {
        match self.state.lock() {
            Ok(state) if state.paused_for_bounded_child > 0 => {
                (Duration::ZERO, state.stage.clone())
            }
            Ok(state) => (state.last_activity.elapsed(), state.stage.clone()),
            Err(_) => (INACTIVITY_LIMIT, "progress monitor lock poisoned".into()),
        }
    }

    fn pause_for_bounded_child(&self, stage: String) {
        if let Ok(mut state) = self.state.lock() {
            if state.paused_for_bounded_child == 0 {
                state.stage_before_pause = Some(state.stage.clone());
            }
            state.paused_for_bounded_child += 1;
            state.stage = stage;
            state.last_activity = Instant::now();
        }
    }

    fn resume_after_bounded_child(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.paused_for_bounded_child = state.paused_for_bounded_child.saturating_sub(1);
            if state.paused_for_bounded_child == 0 {
                if let Some(previous_stage) = state.stage_before_pause.take() {
                    state.stage = previous_stage;
                }
                state.last_activity = Instant::now();
            }
        }
    }
}

/// RAII guard that suspends the enclosing stage watchdog while an operation
/// with its own hard deadline is running. This prevents a 30-second image
/// worker from racing the 30-second package/object watchdog and causing the
/// *whole* package to be skipped before the image's own failure is reported.
pub struct BoundedChildGuard {
    token: ProgressToken,
}

impl Drop for BoundedChildGuard {
    fn drop(&mut self) {
        self.token.resume_after_bounded_child();
    }
}

/// Pause the current stage watchdog while waiting for a child operation that
/// already has its own hard deadline (for example a 30-second texture worker
/// or a 20-second isolated KTX2 decoder). No-op outside a managed conversion.
pub fn pause_current(stage: impl Into<String>) -> Option<BoundedChildGuard> {
    CURRENT.with(|current| {
        current.borrow().as_ref().map(|token| {
            token.pause_for_bounded_child(stage.into());
            BoundedChildGuard { token: token.clone() }
        })
    })
}

thread_local! {
    static CURRENT: RefCell<Option<ProgressToken>> = const { RefCell::new(None) };
}

/// Report progress for the current watchdog-managed task. Outside a managed
/// task this is intentionally a no-op, allowing the same pipeline functions
/// to run in tests and standalone callers.
pub fn activity(stage: impl Into<String>) {
    CURRENT.with(|current| {
        if let Some(token) = current.borrow().as_ref() {
            token.update(stage);
        }
    });
}

/// Get the current task's token so it can be propagated into Rayon closures.
pub fn current() -> Option<ProgressToken> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Install a progress token around work scheduled on another thread pool.
/// Rayon does not inherit thread-local state, so callers must explicitly move
/// the watchdog context into `ThreadPool::install` before entering parallel
/// conversion code.
pub fn with_progress<T, F>(token: ProgressToken, work: F) -> T
where
    F: FnOnce() -> T,
{
    let previous = CURRENT.with(|current| current.replace(Some(token)));
    let result = catch_unwind(AssertUnwindSafe(work));
    CURRENT.with(|current| {
        let _ = current.replace(previous);
    });
    match result {
        Ok(value) => value,
        Err(payload) => resume_unwind(payload),
    }
}

/// Whether the current watchdog-managed item has been abandoned by its caller.
pub fn cancelled() -> bool {
    current().is_some_and(|token| token.is_cancelled())
}

/// Run one independent conversion item with a 30-second inactivity deadline.
/// On timeout, the worker is detached and the caller receives the last known
/// stage. A maximum worker count prevents repeated timeouts from creating an
/// unbounded number of detached threads.
pub fn run<T, F>(label: impl Into<String>, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    run_with_limit(label, INACTIVITY_LIMIT, work)
}

/// Variant for a parent stage that contains an operation with its own shorter
/// deadline. This allows the inner operation to report its timeout and return
/// control before the enclosing stage is abandoned.
pub fn run_with_limit<T, F>(label: impl Into<String>, inactivity_limit: Duration, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let label = label.into();
    tracing::info!(
        "watchdog: started {label}; skipping this item after {:.0}s without a progress update",
        inactivity_limit.as_secs_f64(),
    );
    let mut active = ACTIVE_WORKERS.load(Ordering::Acquire);
    loop {
        if active >= MAX_DETACHED_WORKERS {
            return Err(format!(
                "{label}: watchdog worker limit ({MAX_DETACHED_WORKERS}) reached; skipped without starting"
            ));
        }
        match ACTIVE_WORKERS.compare_exchange_weak(
            active,
            active + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(next) => active = next,
        }
    }

    let token = ProgressToken {
        state: Arc::new(Mutex::new(State {
            last_activity: Instant::now(),
            stage: "starting".into(),
            paused_for_bounded_child: 0,
            stage_before_pause: None,
        })),
        cancelled: Arc::new(AtomicBool::new(false)),
    };
    let worker_token = token.clone();
    let (sender, receiver) = mpsc::sync_channel::<Result<T, String>>(1);
    let thread_name = format!("msfs2xp-watchdog-{}", ACTIVE_WORKERS.load(Ordering::Relaxed));
    let spawn = thread::Builder::new().name(thread_name).spawn(move || {
        let previous = CURRENT.with(|current| current.replace(Some(worker_token.clone())));
        let outcome = catch_unwind(AssertUnwindSafe(work)).map_err(|panic| {
            if let Some(message) = panic.downcast_ref::<&str>() {
                format!("worker panicked: {message}")
            } else if let Some(message) = panic.downcast_ref::<String>() {
                format!("worker panicked: {message}")
            } else {
                "worker panicked with a non-string payload".into()
            }
        });
        CURRENT.with(|current| {
            let _ = current.replace(previous);
        });
        let _ = sender.send(outcome);
        ACTIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
    });
    if let Err(error) = spawn {
        ACTIVE_WORKERS.fetch_sub(1, Ordering::AcqRel);
        return Err(format!("{label}: could not start watchdog worker: {error}"));
    }

    loop {
        let (idle, stage) = token.stalled_for();
        if idle >= inactivity_limit {
            token.cancelled.store(true, Ordering::Release);
            tracing::warn!(
                "watchdog: skipped {label} after {:.1}s without progress; last reported stage: {stage}",
                idle.as_secs_f64(),
            );
            return Err(format!(
                "{label}: no progress for {:.1}s during '{stage}'; this item was skipped and conversion will continue. Its isolated worker was detached and will discard staged output if it eventually returns",
                idle.as_secs_f64(),
            ));
        }
        let until_deadline = inactivity_limit.saturating_sub(idle);
        let wait = POLL_INTERVAL.min(until_deadline);
        match receiver.recv_timeout(wait) {
            Ok(Ok(value)) => {
                tracing::info!("watchdog: completed {label}");
                return Ok(value);
            }
            Ok(Err(error)) => {
                tracing::warn!("watchdog: {label} failed: {error}");
                return Err(format!("{label}: {error}"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                tracing::warn!("watchdog: {label} worker exited without returning a result");
                return Err(format!("{label}: worker exited without returning a result"));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactivity_timeout_reports_last_stage_and_returns_to_caller() {
        let result = run_with_limit("test texture stage", Duration::from_millis(40), || {
            activity("decoding test texture sample.ktx2");
            thread::sleep(Duration::from_millis(160));
            7usize
        });
        let error = result.expect_err("stalled work must be skipped");
        assert!(error.contains("no progress for"), "{error}");
        assert!(error.contains("decoding test texture sample.ktx2"), "{error}");
        assert!(error.contains("conversion will continue"), "{error}");
    }

    #[test]
    fn progress_context_can_be_propagated_to_a_separate_worker_pool_thread() {
        let result = run("test parent stage", || {
            let token = current().expect("watchdog token is installed on its worker");
            thread::spawn(move || with_progress(token, || activity("child pool stage")))
                .join()
                .expect("child worker should finish");
            current().expect("parent watchdog token remains installed").stalled_for().1
        })
        .expect("work should finish before its deadline");
        assert_eq!(result, "child pool stage");
    }

    #[test]
    fn progress_updates_prevent_a_false_inactivity_timeout() {
        let result = run_with_limit("test progressing stage", Duration::from_millis(250), || {
            for index in 0..4 {
                activity(format!("working on substep {index}"));
                thread::sleep(Duration::from_millis(80));
            }
            11usize
        });
        assert_eq!(result.unwrap(), 11);
    }

    #[test]
    fn bounded_child_deadline_does_not_race_the_parent_inactivity_deadline() {
        let result = run_with_limit("test parent stage", Duration::from_millis(50), || {
            activity("indexing source texture ZWWW_ALBD.PNG.KTX2");
            let first = pause_current("waiting for first bounded image worker");
            activity("model worker completed GUID {test-model}");
            let second = pause_current("waiting for second bounded image worker");
            thread::sleep(Duration::from_millis(120));
            drop(first);
            drop(second);
            current().expect("progress token remains installed").stalled_for().1
        });
        assert_eq!(
            result.expect("parent watchdog must defer to bounded child deadline"),
            "model worker completed GUID {test-model}",
        );
    }
}
