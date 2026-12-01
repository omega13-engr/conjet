//! Bounded, opt-in, payload-free host timings. Guest clocks stay separate.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use serde_json::json;

const LIMIT: usize = 4096;
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ENABLED: OnceLock<bool> = OnceLock::new();
static ORIGIN: OnceLock<Instant> = OnceLock::new();

pub(super) struct Span<'a> {
    id: &'a str,
    generation: u64,
    stage: &'static str,
    started: Option<Instant>,
}

impl<'a> Span<'a> {
    pub(super) fn new(id: &'a str, generation: u64, stage: &'static str) -> Self {
        let enabled =
            *ENABLED.get_or_init(|| std::env::var("CONJET_TRACE_STARTUP").as_deref() == Ok("1"));
        if enabled {
            ORIGIN.get_or_init(Instant::now);
        }
        Self {
            id,
            generation,
            stage,
            started: enabled.then(Instant::now),
        }
    }
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        let Some(started) = self.started else {
            return;
        };
        let mut count = COUNT.load(Ordering::Relaxed);
        loop {
            if count >= LIMIT {
                return;
            }
            match COUNT.compare_exchange_weak(
                count,
                count + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => count = actual,
            }
        }
        let mut load = [0.0; 3];
        // getloadavg writes at most three doubles into this fixed-size buffer.
        let available = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3;
        eprintln!(
            "{}",
            json!({"kind":"conjet_startup_timing", "clock":"host_monotonic",
            "container_id":self.id, "generation":self.generation, "stage":self.stage,
            "start_ns":started.duration_since(*ORIGIN.get().expect("enabled origin")).as_nanos(),
            "elapsed_ns":started.elapsed().as_nanos(),
            "host_load":available.then_some(load)})
        );
    }
}
