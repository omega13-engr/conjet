//! Bounded, opt-in, payload-free host timings. Guest clocks stay separate.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::json;

const LIMIT: usize = 4096;
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ENABLED: OnceLock<bool> = OnceLock::new();
static ORIGIN: OnceLock<Instant> = OnceLock::new();

pub(crate) struct Span<'a> {
    id: &'a str,
    generation: u64,
    stage: &'static str,
    started: Option<Instant>,
    bytes: Option<u64>,
}

impl<'a> Span<'a> {
    pub(crate) fn bytes(mut self, bytes: u64) -> Self {
        self.bytes = Some(bytes);
        self
    }

    pub(crate) fn new(id: &'a str, generation: u64, stage: &'static str) -> Self {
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
            bytes: None,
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
            "bytes":self.bytes, "host_load":available.then_some(load)})
        );
    }
}

/// Forward durations measured entirely in the guest; never compare clock origins.
pub(crate) fn guest(image: &str, timings: &serde_json::Value) {
    if !*ENABLED.get_or_init(|| std::env::var("CONJET_TRACE_STARTUP").as_deref() == Ok("1")) {
        return;
    }
    for stage in [
        "spool_write_ns",
        "hash_ns",
        "validation_ns",
        "extraction_ns",
        "sync_ns",
        "publication_ns",
        "commit_ledger_wait_ns",
        "root_mount_ns",
    ] {
        if let Some(elapsed) = timings[stage].as_u64() {
            if COUNT.fetch_add(1, Ordering::Relaxed) >= LIMIT {
                return;
            }
            eprintln!(
                "{}",
                json!({"kind":"conjet_startup_timing", "clock":"guest_monotonic",
                "subject_id":image, "stage":stage, "elapsed_ns":elapsed,
                "bytes":timings["bytes"].as_u64(), "sync_performed":timings["sync_performed"].as_bool()})
            );
        }
    }
}
