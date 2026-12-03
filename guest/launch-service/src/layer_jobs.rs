//! Bounded preparation admission and per-content reservations. No filesystem or
//! transport operation runs while the scheduler mutex is held.
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const WORKERS: usize = 2;
pub const BUFFER_BYTES: usize = 32 * 1024 * 1024;
type Outcome = Result<String, String>;

#[derive(Default)]
struct State {
    active: BTreeMap<String, Arc<Job>>,
    buffers: usize,
}
#[derive(Default)]
struct Job {
    result: Mutex<Option<Outcome>>,
    changed: Condvar,
}
#[derive(Default)]
pub struct Jobs {
    state: Mutex<State>,
    changed: Condvar,
}
pub enum Ticket {
    Owner(Reservation),
    Shared(String),
}
pub struct Reservation {
    jobs: Arc<Jobs>,
    job: Arc<Job>,
    key: String,
    bytes: usize,
    complete: bool,
}

fn remaining(
    deadline: Instant,
    check: &impl Fn() -> Result<(), String>,
) -> Result<Duration, String> {
    check()?;
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err("preparation deadline elapsed".into());
    }
    Ok(left.min(Duration::from_millis(50)))
}

impl Jobs {
    pub fn acquire(
        self: &Arc<Self>,
        key: &str,
        bytes: usize,
        deadline: Instant,
        check: &impl Fn() -> Result<(), String>,
        admission: &impl Fn() -> usize,
    ) -> Result<Ticket, String> {
        let profile = crate::startup_profile::Span::new("reservation_wait", key, false);
        if bytes > BUFFER_BYTES {
            return Err("preparation buffer exceeds aggregate limit".into());
        }
        let mut state = self.state.lock().unwrap();
        loop {
            let wait = remaining(deadline, check)?;
            if let Some(job) = state.active.get(key).cloned() {
                drop(state);
                let mut result = job.result.lock().unwrap();
                loop {
                    let wait = remaining(deadline, check)?;
                    if let Some(result) = result.as_ref() {
                        let result = result.clone().map(Ticket::Shared);
                        if result.is_ok() {
                            profile.success(0);
                        }
                        return result;
                    }
                    result = job.changed.wait_timeout(result, wait).unwrap().0;
                }
            }
            if state.active.len() < admission().clamp(1, WORKERS)
                && bytes <= BUFFER_BYTES - state.buffers
            {
                let job = Arc::new(Job::default());
                state.active.insert(key.to_owned(), job.clone());
                state.buffers += bytes;
                profile.success(0);
                return Ok(Ticket::Owner(Reservation {
                    jobs: self.clone(),
                    job,
                    key: key.to_owned(),
                    bytes,
                    complete: false,
                }));
            }
            state = self.changed.wait_timeout(state, wait).unwrap().0;
        }
    }
}

impl Reservation {
    pub fn finish(mut self, result: Outcome) -> Outcome {
        self.release(result.clone());
        result
    }
    fn release(&mut self, result: Outcome) {
        if self.complete {
            return;
        }
        // Publish the outcome before removing the reservation. Existing waiters
        // retain the Job; subsequent requests recheck committed content.
        *self.job.result.lock().unwrap() = Some(result);
        let mut state = self.jobs.state.lock().unwrap();
        state.active.remove(&self.key);
        state.buffers -= self.bytes;
        self.complete = true;
        drop(state);
        self.job.changed.notify_all();
        self.jobs.changed.notify_all();
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.release(Err("preparation cancelled before publication".into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }
    fn owner(ticket: Ticket) -> Reservation {
        match ticket {
            Ticket::Owner(r) => r,
            Ticket::Shared(_) => panic!("expected owner"),
        }
    }
    #[test]
    fn two_independent_jobs_progress_while_duplicates_share_one_result() {
        let jobs = Arc::new(Jobs::default());
        let a = owner(
            jobs.acquire("a", BUFFER_BYTES / 2, deadline(), &|| Ok(()), &|| 2)
                .unwrap(),
        );
        let b = owner(
            jobs.acquire("b", BUFFER_BYTES / 2, deadline(), &|| Ok(()), &|| 2)
                .unwrap(),
        );
        assert_eq!(jobs.state.lock().unwrap().active.len(), 2);
        let shared = jobs.clone();
        let waiter =
            std::thread::spawn(move || shared.acquire("a", 1, deadline(), &|| Ok(()), &|| 2));
        // Give the duplicate a bounded deterministic opportunity to register.
        // The Job Arc count proves it is waiting before completing the owner.
        let end = deadline();
        while Arc::strong_count(&a.job) < 3 {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        a.finish(Ok("committed".into())).unwrap();
        assert!(matches!(waiter.join().unwrap().unwrap(), Ticket::Shared(s) if s == "committed"));
        drop(b);
        let state = jobs.state.lock().unwrap();
        assert!(state.active.is_empty());
        assert_eq!(state.buffers, 0);
    }
    #[test]
    fn cancellation_deadline_pressure_and_aggregate_memory_release_reservations() {
        let jobs = Arc::new(Jobs::default());
        assert!(
            jobs.acquire("large", BUFFER_BYTES + 1, deadline(), &|| Ok(()), &|| 2)
                .is_err()
        );
        let active = owner(
            jobs.acquire("active", 4 * 1024 * 1024, deadline(), &|| Ok(()), &|| 2)
                .unwrap(),
        );
        assert!(
            jobs.acquire(
                "pressure",
                1,
                Instant::now() + Duration::from_millis(5),
                &|| Ok(()),
                &|| 1
            )
            .is_err()
        );
        assert!(
            jobs.acquire("cancel", 1, deadline(), &|| Err("cancelled".into()), &|| 2)
                .is_err()
        );
        drop(active);
        let next = owner(
            jobs.acquire("next", 1, deadline(), &|| Ok(()), &|| 1)
                .unwrap(),
        );
        assert!(next.finish(Err("disk full".into())).is_err());
        assert!(jobs.state.lock().unwrap().active.is_empty());
        assert_eq!(jobs.state.lock().unwrap().buffers, 0);
    }
    #[test]
    fn abandoned_owner_wakes_duplicate_with_failure() {
        let jobs = Arc::new(Jobs::default());
        let first = owner(jobs.acquire("a", 1, deadline(), &|| Ok(()), &|| 2).unwrap());
        let duplicate = jobs.clone();
        let waiter =
            std::thread::spawn(move || duplicate.acquire("a", 1, deadline(), &|| Ok(()), &|| 2));
        let end = deadline();
        while Arc::strong_count(&first.job) < 3 {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        drop(first);
        assert!(
            waiter
                .join()
                .unwrap()
                .unwrap_err_string()
                .contains("cancelled")
        );
    }
    trait ErrorText {
        fn unwrap_err_string(self) -> String;
    }
    impl ErrorText for Result<Ticket, String> {
        fn unwrap_err_string(self) -> String {
            match self {
                Err(e) => e,
                Ok(_) => panic!("expected failure"),
            }
        }
    }
}
