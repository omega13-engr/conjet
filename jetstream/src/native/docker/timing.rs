//! Bounded, opt-in, payload-free host timings. Guest clocks stay separate.
use std::cell::RefCell;
use std::io::Write;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::json;

const LIMIT: usize = 4096;
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ENABLED: OnceLock<bool> = OnceLock::new();
static ORIGIN: OnceLock<Instant> = OnceLock::new();
static EMITTED: AtomicUsize = AtomicUsize::new(0);
static DROPPED: AtomicUsize = AtomicUsize::new(0);
static WRITE_ERRORS: AtomicUsize = AtomicUsize::new(0);
static IDS: AtomicUsize = AtomicUsize::new(1);
thread_local! { static PARENTS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) }; }

pub(crate) fn profiling() -> bool {
    static PROFILE: OnceLock<bool> = OnceLock::new();
    *PROFILE.get_or_init(|| std::env::var("CONJET_PROFILE_STARTUP").as_deref() == Ok("1"))
}

fn write(value: serde_json::Value) {
    let mut bytes = value.to_string().into_bytes();
    bytes.push(b'\n');
    if std::io::stderr().lock().write_all(&bytes).is_err() {
        WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
    } else {
        EMITTED.fetch_add(1, Ordering::Relaxed);
    }
}

fn emit(value: serde_json::Value) {
    if COUNT.fetch_add(1, Ordering::Relaxed) >= LIMIT {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    write(value);
}

pub(crate) fn footer() {
    if *ENABLED.get_or_init(|| std::env::var("CONJET_TRACE_STARTUP").as_deref() == Ok("1"))
        || profiling()
    {
        write(
            json!({"kind":"conjet_startup_trace_footer","process":std::process::id(),
            "attempted":COUNT.load(Ordering::Relaxed),"emitted":EMITTED.load(Ordering::Relaxed),
            "dropped":DROPPED.load(Ordering::Relaxed),"write_errors":WRITE_ERRORS.load(Ordering::Relaxed)}),
        );
    }
}

pub(crate) fn profile_page(domain: &str, subject: &str, value: serde_json::Value) {
    emit(
        json!({"kind":"conjet_startup_profile","domain":domain,"subject":subject,
        "host_parent":PARENTS.with(|p| p.borrow().last().copied()),"profile":value}),
    );
}

pub(crate) struct Detail {
    scope: Option<conjet_launch_service::startup_profile::Scope>,
    subject: String,
    success: bool,
}
impl Detail {
    pub(crate) fn new(subject: &str) -> Self {
        let subject = if profiling() {
            subject.to_owned()
        } else {
            String::new()
        };
        Self {
            scope: Some(conjet_launch_service::startup_profile::Scope::start(
                profiling(),
                if profiling() {
                    format!(
                        "host:{}:{}",
                        std::process::id(),
                        IDS.fetch_add(1, Ordering::Relaxed)
                    )
                } else {
                    String::new()
                },
            )),
            subject,
            success: false,
        }
    }
    pub(crate) fn success(mut self) {
        self.success = true;
    }
}
impl Drop for Detail {
    fn drop(&mut self) {
        if let Some(report) = self
            .scope
            .take()
            .and_then(|scope| scope.finish(self.success))
        {
            match report.pages() {
                Ok(pages) => {
                    for page in pages {
                        profile_page("host", &self.subject, page);
                    }
                }
                Err(_) => profile_page("host", &self.subject, json!({"lost":true})),
            }
        }
    }
}

pub(crate) struct Span<'a> {
    id: &'a str,
    generation: u64,
    stage: &'static str,
    started: Option<Instant>,
    bytes: Option<u64>,
    span: usize,
    parent: Option<usize>,
    cpu: Option<u64>,
    thread: u64,
    _thread: PhantomData<Rc<()>>,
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
        let span = if enabled {
            IDS.fetch_add(1, Ordering::Relaxed)
        } else {
            0
        };
        let parent = enabled
            .then(|| {
                PARENTS.with(|p| {
                    let mut p = p.borrow_mut();
                    let parent = p.last().copied();
                    p.push(span);
                    parent
                })
            })
            .flatten();
        Self {
            id,
            generation,
            stage,
            started: enabled.then(Instant::now),
            bytes: None,
            span,
            parent,
            cpu: enabled
                .then(conjet_launch_service::startup_profile::thread_cpu_ns)
                .flatten(),
            thread: if enabled {
                conjet_launch_service::startup_profile::thread_id()
            } else {
                0
            },
            _thread: PhantomData,
        }
    }
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        let Some(started) = self.started else {
            return;
        };
        PARENTS.with(|p| {
            let mut p = p.borrow_mut();
            if let Some(index) = p.iter().position(|id| *id == self.span) {
                p.remove(index);
            }
        });
        let mut load = [0.0; 3];
        // getloadavg writes at most three doubles into this fixed-size buffer.
        let available = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3;
        emit(
            json!({"kind":"conjet_startup_timing", "clock":"host_monotonic",
            "process":std::process::id(), "thread":self.thread,"span_id":self.span,"parent_span_id":self.parent,
            "cpu_ns":self.cpu.zip(conjet_launch_service::startup_profile::thread_cpu_ns()).and_then(|(a,b)| b.checked_sub(a)),
            "outcome":"scope_exit_unclassified",
            "container_id":self.id, "generation":self.generation, "stage":self.stage,
            "start_ns":started.duration_since(*ORIGIN.get().expect("enabled origin")).as_nanos(),
            "elapsed_ns":started.elapsed().as_nanos(),
            "bytes":self.bytes, "host_load":available.then_some(load)}),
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
            emit(
                json!({"kind":"conjet_startup_timing", "clock":"guest_monotonic",
                "subject_id":image, "stage":stage, "elapsed_ns":elapsed,
                "bytes":timings["bytes"].as_u64(), "sync_performed":timings["sync_performed"].as_bool()}),
            );
        }
    }
}
