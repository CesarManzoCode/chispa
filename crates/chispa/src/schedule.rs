//! Scheduled functions (vault/CONTRACT.md §8): a function whose live
//! version has `schedule.interval_ms` is invoked every interval with
//! `POST /<p>/<f>` and `x-chispa-trigger: schedule`. The server runs one
//! [`run`] loop per scheduled function; it reads the interval of the live
//! version before each wait, so a new deploy changes it and one without
//! `schedule` ends the loop.
//!
//! A run starts only after the previous one ended, stream and background
//! tasks included: runs never overlap. A run that lasts longer than the
//! interval delays the next one, which starts as soon as it ends, and the
//! missed ticks are not made up.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;

/// Calls `tick` every `interval()` and awaits it before the next wait,
/// until `interval()` returns `None`. The first call comes one interval
/// after the start.
pub async fn run<I, T, F>(mut interval: I, mut tick: T)
where
    I: FnMut() -> Option<Duration>,
    T: FnMut() -> F,
    F: Future<Output = ()>,
{
    let mut last = Instant::now();
    loop {
        let Some(every) = interval() else {
            return;
        };
        let due = last + every;
        let now = Instant::now();
        if now < due {
            tokio::time::sleep_until(due).await;
            // The interval may have changed meanwhile.
            continue;
        }
        // Keep the cadence unless a run overran a whole interval.
        last = if now - due < every { due } else { now };
        tick().await;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[tokio::test]
    async fn runs_never_overlap() {
        let running = Rc::new(Cell::new(0));
        let overlapped = Rc::new(Cell::new(false));
        let spans = Rc::new(RefCell::new(Vec::new()));
        // Each run takes longer than the interval.
        let interval = || (spans.borrow().len() < 4).then_some(Duration::from_millis(20));
        let tick = || {
            let (running, overlapped, spans) = (running.clone(), overlapped.clone(), spans.clone());
            async move {
                running.set(running.get() + 1);
                overlapped.set(overlapped.get() || running.get() > 1);
                let start = Instant::now();
                tokio::time::sleep(Duration::from_millis(50)).await;
                spans.borrow_mut().push((start, Instant::now()));
                running.set(running.get() - 1);
            }
        };
        run(interval, tick).await;
        assert!(!overlapped.get());
        let spans = spans.borrow();
        assert_eq!(spans.len(), 4);
        for pair in spans.windows(2) {
            assert!(
                pair[1].0 >= pair[0].1,
                "a run started before the previous ended"
            );
        }
    }

    #[tokio::test]
    async fn follows_the_interval_and_stops() {
        let started = Instant::now();
        let starts = RefCell::new(Vec::new());
        let interval = || (starts.borrow().len() < 3).then_some(Duration::from_millis(30));
        run(interval, || {
            starts.borrow_mut().push(started.elapsed());
            async {}
        })
        .await;
        let starts = starts.borrow();
        assert_eq!(starts.len(), 3);
        for (index, at) in starts.iter().enumerate() {
            assert!(
                *at >= Duration::from_millis(30 * (index as u64 + 1)),
                "{at:?}"
            );
        }
    }
}
