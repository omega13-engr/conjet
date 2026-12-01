//! Opt-in, thread-local profiling. It never controls runtime admission or errors.
//! Aggregate measurements are work totals, not contiguous timeline intervals.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;

const LIMIT: usize = 1024;
thread_local! { static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) }; }

#[derive(Default, Serialize)]
pub struct Report {
    pub version: u8,
    pub request: String,
    pub process: u32,
    pub thread: u64,
    pub clock: &'static str,
    pub outcome: &'static str,
    pub emitted: usize,
    pub dropped: usize,
    pub stack_errors: usize,
    pub device_sample_errors: usize,
    pub memory_sample_errors: usize,
    pub device_sampling_ms: Option<u64>,
    pub rows: Vec<Row>,
}

impl Report {
    /// Keep every wire page below the existing 16 KiB frame limit. Truncation is
    /// observable and invalidates attribution; it never fails the image action.
    pub fn pages(mut self) -> serde_json::Result<Vec<serde_json::Value>> {
        let mut groups: Vec<Vec<serde_json::Value>> = vec![Vec::new()];
        let mut group_bytes = 0;
        let mut total_bytes = 0;
        let rows = std::mem::take(&mut self.rows);
        self.emitted = 0;
        for row in rows {
            let value = serde_json::to_value(row)?;
            let size = serde_json::to_vec(&value)?.len();
            if size > 8192 || total_bytes + size > 512 * 1024 {
                self.dropped += 1;
                continue;
            }
            if group_bytes + size > 8192 {
                groups.push(Vec::new());
                group_bytes = 0;
            }
            group_bytes += size;
            total_bytes += size;
            self.emitted += 1;
            groups.last_mut().expect("initial page").push(value);
        }
        let count = groups.len();
        let metadata = serde_json::to_value(self)?;
        Ok(groups
            .into_iter()
            .enumerate()
            .map(|(page, rows)| {
                serde_json::json!({
                    "metadata":metadata, "page":page, "pages":count, "rows":rows,
                })
            })
            .collect())
    }
}

#[derive(Serialize)]
pub struct Row {
    pub id: u64,
    pub parent: u64,
    pub stage: &'static str,
    pub subject: String,
    pub kind: &'static str,
    pub start_ns: u64,
    pub end_ns: u64,
    pub elapsed_ns: u64,
    pub cpu_ns: Option<u64>,
    pub count: u64,
    pub bytes: u64,
    pub items: u64,
    pub failed: u64,
    pub device_before: Option<BTreeMap<String, Vec<u64>>>,
    pub device_after: Option<BTreeMap<String, Vec<u64>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<BTreeMap<String, u64>>,
}

struct State {
    report: Report,
    stack: Vec<u64>,
    next: u64,
    aggregates: BTreeMap<(u64, &'static str), usize>,
}

pub fn enabled() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}

pub struct Reader<R>(pub R, pub &'static str);
impl<R: Read> Read for Reader<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let profile = Operation::new(self.1);
        let count = self.0.read(bytes)?;
        profile.success(count as u64);
        Ok(count)
    }
}

fn clock(id: libc::clockid_t) -> Option<u64> {
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // Both pointers and clock IDs are fixed; failure is explicitly unavailable.
    if unsafe { libc::clock_gettime(id, &mut value) } != 0 {
        return None;
    }
    (value.tv_sec as u64)
        .checked_mul(1_000_000_000)?
        .checked_add(value.tv_nsec as u64)
}

pub fn thread_id() -> u64 {
    #[cfg(target_os = "linux")]
    {
        unsafe { libc::syscall(libc::SYS_gettid) as u64 }
    }
    #[cfg(target_os = "macos")]
    {
        let mut id = 0;
        unsafe {
            libc::pthread_threadid_np(libc::pthread_self(), &mut id);
        }
        id
    }
}

pub fn thread_cpu_ns() -> Option<u64> {
    clock(libc::CLOCK_THREAD_CPUTIME_ID)
}

fn devices() -> Option<BTreeMap<String, Vec<u64>>> {
    #[cfg(target_os = "linux")]
    {
        let mut result = BTreeMap::new();
        let mut text = String::new();
        std::fs::File::open("/proc/diskstats")
            .ok()?
            .take(65537)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() > 65536 {
            return None;
        }
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            fields.next()?;
            fields.next()?;
            let name = fields.next()?;
            // Whole guest virtual disks only; no host-wide or user path data.
            if !name.starts_with("vd") || name.bytes().last()?.is_ascii_digit() {
                continue;
            }
            if result.len() == 16 {
                return None;
            }
            let values = fields
                .take(17)
                .map(str::parse)
                .collect::<Result<Vec<u64>, _>>()
                .ok()?;
            if values.len() < 11 {
                return None;
            }
            result.insert(name.to_owned(), values);
        }
        if result.is_empty() {
            return None;
        }
        Some(result)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(any(test, target_os = "linux"))]
fn memory_fields(text: &str, prefix: &str, names: &[&str]) -> Option<BTreeMap<String, u64>> {
    let mut result = BTreeMap::new();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if !names.contains(&name) {
            continue;
        }
        let mut fields = value.split_whitespace();
        let bytes = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
        if fields.next()? != "kB" || fields.next().is_some() {
            return None;
        }
        result.insert(format!("{prefix}.{name}"), bytes);
    }
    if result.len() != names.len() {
        return None;
    }
    Some(result)
}

fn memory() -> Option<BTreeMap<String, u64>> {
    #[cfg(target_os = "linux")]
    {
        fn bounded(path: &str) -> Option<String> {
            let mut text = String::new();
            std::fs::File::open(path)
                .ok()?
                .take(65_537)
                .read_to_string(&mut text)
                .ok()?;
            (text.len() <= 65_536).then_some(text)
        }
        let mut result = memory_fields(
            &bounded("/proc/meminfo")?,
            "global",
            &[
                "MemTotal",
                "MemFree",
                "MemAvailable",
                "AnonPages",
                "Cached",
                "Buffers",
                "Shmem",
                "SReclaimable",
                "Dirty",
                "Writeback",
            ],
        )?;
        result.extend(memory_fields(
            &bounded("/proc/self/status")?,
            "launch_service",
            &["VmRSS", "VmHWM", "RssAnon", "RssFile", "RssShmem"],
        )?);
        Some(result)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Read-only capability evidence, independent of whether profiling is enabled.
pub(crate) fn runtime_features() -> serde_json::Value {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        fn bounded(path: &str) -> Option<String> {
            let mut text = String::new();
            std::fs::File::open(path)
                .ok()?
                .take(65_537)
                .read_to_string(&mut text)
                .ok()?;
            (text.len() <= 65_536).then_some(text)
        }
        serde_json::json!({
            "architecture": "aarch64",
            "kernel_release": bounded("/proc/sys/kernel/osrelease").map(|s| s.trim().to_owned()),
            "sha2_hwcap": std::arch::is_aarch64_feature_detected!("sha2"),
            "erofs_registered": bounded("/proc/filesystems").map(|s| s.lines().any(|line| line.split_whitespace().last() == Some("erofs"))),
        })
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        serde_json::json!({"architecture": "unavailable"})
    }
}

/// A request owns a bounded collector. No collector or profiling clocks are
/// allocated/read on the disabled path. This guard must stay on its thread.
struct DeviceSampler {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<(Vec<Row>, usize, usize)>>,
}
impl DeviceSampler {
    fn start() -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let worker = std::thread::Builder::new()
            .name("startup-disk-profile".into())
            .spawn(move || {
                let mut rows = Vec::new();
                let mut errors = 0;
                let mut memory_errors = 0;
                while !stopping.load(Ordering::Acquire) {
                    if rows.len() < LIMIT {
                        let time = clock(libc::CLOCK_MONOTONIC).unwrap_or(0);
                        let sample = devices();
                        if sample.is_none() {
                            errors += 1;
                        }
                        let memory = memory();
                        if memory.is_none() {
                            memory_errors += 1;
                        }
                        rows.push(Row {
                            id: 0,
                            parent: 0,
                            stage: "device_sample",
                            subject: String::new(),
                            kind: "sample",
                            start_ns: time,
                            end_ns: time,
                            elapsed_ns: 0,
                            cpu_ns: None,
                            count: 1,
                            bytes: 0,
                            items: 0,
                            failed: 0,
                            device_before: sample,
                            device_after: None,
                            memory,
                        });
                    } else {
                        errors += 1;
                    }
                    std::thread::park_timeout(Duration::from_millis(50));
                }
                (rows, errors, memory_errors)
            })
            .ok()?;
        Some(Self {
            stop,
            worker: Some(worker),
        })
    }
    fn finish(&mut self) -> (Vec<Row>, usize, usize) {
        self.stop.store(true, Ordering::Release);
        let Some(worker) = self.worker.take() else {
            return (Vec::new(), 0, 0);
        };
        worker.thread().unpark();
        worker.join().unwrap_or_else(|_| (Vec::new(), 1, 1))
    }
}
impl Drop for DeviceSampler {
    fn drop(&mut self) {
        self.finish();
    }
}

pub struct Scope {
    active: bool,
    sampler: Option<DeviceSampler>,
    sample_devices: bool,
    _thread: PhantomData<Rc<()>>,
}
impl Scope {
    pub fn start(on: bool, request: String) -> Self {
        Self::new(on, request, false)
    }
    pub fn with_devices(on: bool, request: String) -> Self {
        Self::new(on, request, true)
    }
    fn new(on: bool, request: String, sample_devices: bool) -> Self {
        let active = on
            && ACTIVE.with(|cell| {
                let mut cell = cell.borrow_mut();
                if cell.is_some() {
                    return false;
                }
                *cell = Some(State {
                    report: Report {
                        version: 1,
                        request,
                        process: std::process::id(),
                        thread: thread_id(),
                        clock: "os_monotonic",
                        ..Report::default()
                    },
                    stack: Vec::new(),
                    next: 1,
                    aggregates: BTreeMap::new(),
                });
                true
            });
        Self {
            active,
            sampler: if active && sample_devices {
                DeviceSampler::start()
            } else {
                None
            },
            sample_devices,
            _thread: PhantomData,
        }
    }
    pub fn finish(mut self, success: bool) -> Option<Report> {
        if !self.active {
            return None;
        }
        self.active = false;
        let samples = self.sampler.as_mut().map(DeviceSampler::finish);
        ACTIVE.with(|cell| {
            cell.borrow_mut().take().map(|mut state| {
                state.report.outcome = if success { "ok" } else { "error" };
                state.report.stack_errors += state.stack.len();
                if let Some((rows, errors, memory_errors)) = samples {
                    state.report.device_sampling_ms = Some(50);
                    state.report.device_sample_errors = errors;
                    state.report.memory_sample_errors = memory_errors;
                    for mut row in rows {
                        if state.report.rows.len() == LIMIT {
                            state.report.dropped += 1;
                            continue;
                        }
                        row.id = state.next;
                        state.next += 1;
                        state.report.rows.push(row);
                    }
                } else if self.sample_devices && cfg!(target_os = "linux") {
                    state.report.device_sample_errors = 1;
                    state.report.memory_sample_errors = 1;
                }
                state.report.emitted = state.report.rows.len();
                state.report
            })
        })
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        if self.active {
            ACTIVE.with(|cell| {
                cell.borrow_mut().take();
            });
        }
    }
}

/// A contiguous phase span. Device counters are guest-device-wide snapshots;
/// overlapping phases cannot claim exclusive ownership of their deltas.
pub struct Span {
    row: Option<Row>,
    cpu: Option<u64>,
    _thread: PhantomData<Rc<()>>,
}
impl Span {
    pub fn new(stage: &'static str, subject: &str, disk: bool) -> Self {
        let mut row = ACTIVE.with(|cell| {
            let mut cell = cell.borrow_mut();
            let state = cell.as_mut()?;
            if state.report.rows.len() + state.stack.len() >= LIMIT {
                state.report.dropped += 1;
                return None;
            }
            let id = state.next;
            state.next += 1;
            let parent = state.stack.last().copied().unwrap_or(0);
            state.stack.push(id);
            Some(Row {
                id,
                parent,
                stage,
                subject: subject.chars().take(160).collect(),
                kind: "span",
                start_ns: clock(libc::CLOCK_MONOTONIC).unwrap_or(0),
                end_ns: 0,
                elapsed_ns: 0,
                cpu_ns: None,
                count: 1,
                bytes: 0,
                items: 0,
                failed: 1,
                device_before: disk.then(devices).flatten(),
                device_after: None,
                memory: None,
            })
        });
        if let Some(row) = &mut row {
            row.start_ns = clock(libc::CLOCK_MONOTONIC).unwrap_or(0);
        }
        let cpu = row
            .as_ref()
            .and_then(|_| clock(libc::CLOCK_THREAD_CPUTIME_ID));
        Self {
            row,
            cpu,
            _thread: PhantomData,
        }
    }
    pub fn items_success(mut self, items: u64) {
        if let Some(row) = &mut self.row {
            row.failed = 0;
            row.items = items;
        }
    }
    pub fn success(mut self, bytes: u64) {
        if let Some(row) = &mut self.row {
            row.failed = 0;
            row.bytes = bytes;
        }
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        let Some(mut row) = self.row.take() else {
            return;
        };
        row.end_ns = clock(libc::CLOCK_MONOTONIC).unwrap_or(row.start_ns);
        row.elapsed_ns = row.end_ns.saturating_sub(row.start_ns);
        row.cpu_ns = self
            .cpu
            .zip(clock(libc::CLOCK_THREAD_CPUTIME_ID))
            .and_then(|(a, b)| b.checked_sub(a));
        if row.device_before.is_some() {
            row.device_after = devices();
        }
        ACTIVE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                if state.stack.pop() != Some(row.id) {
                    state.report.stack_errors += 1;
                }
                state.report.rows.push(row);
            }
        });
    }
}

/// Repeated short operations aggregate under the current phase, bounding output
/// independently of file/chunk count. Failures and attempted bytes stay visible.
pub struct Operation {
    started: Option<(u64, Option<u64>, u64)>,
    stage: &'static str,
    bytes: u64,
    success: bool,
    _thread: PhantomData<Rc<()>>,
}
impl Operation {
    pub fn new(stage: &'static str) -> Self {
        let parent = ACTIVE.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|s| s.stack.last().copied().unwrap_or(0))
        });
        Self {
            started: parent.map(|parent| {
                (
                    clock(libc::CLOCK_MONOTONIC).unwrap_or(0),
                    clock(libc::CLOCK_THREAD_CPUTIME_ID),
                    parent,
                )
            }),
            stage,
            bytes: 0,
            success: false,
            _thread: PhantomData,
        }
    }
    pub fn success(mut self, bytes: u64) {
        self.bytes = bytes;
        self.success = true;
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        let Some((start, cpu, parent)) = self.started else {
            return;
        };
        let end = clock(libc::CLOCK_MONOTONIC).unwrap_or(start);
        let cpu = cpu
            .zip(clock(libc::CLOCK_THREAD_CPUTIME_ID))
            .and_then(|(a, b)| b.checked_sub(a));
        ACTIVE.with(|cell| {
            let mut cell = cell.borrow_mut();
            let Some(state) = cell.as_mut() else {
                return;
            };
            let key = (parent, self.stage);
            let index = if let Some(index) = state.aggregates.get(&key) {
                *index
            } else {
                if state.report.rows.len() + state.stack.len() >= LIMIT {
                    state.report.dropped += 1;
                    return;
                }
                let index = state.report.rows.len();
                state.aggregates.insert(key, index);
                let id = state.next;
                state.next += 1;
                state.report.rows.push(Row {
                    id,
                    parent,
                    stage: self.stage,
                    subject: String::new(),
                    kind: "aggregate",
                    start_ns: start,
                    end_ns: end,
                    elapsed_ns: 0,
                    cpu_ns: Some(0),
                    count: 0,
                    bytes: 0,
                    items: 0,
                    failed: 0,
                    device_before: None,
                    device_after: None,
                    memory: None,
                });
                index
            };
            let row = &mut state.report.rows[index];
            row.end_ns = end;
            row.elapsed_ns += end.saturating_sub(start);
            row.cpu_ns = row.cpu_ns.zip(cpu).map(|(a, b)| a + b);
            row.count += 1;
            row.bytes += self.bytes;
            row.failed += u64::from(!self.success);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_fields_require_known_units_complete_fields_and_bounded_values() {
        let fields = memory_fields(
            "AnonPages: 123 kB\nCached: 45 kB\nIgnored: 999 kB",
            "global",
            &["AnonPages", "Cached"],
        )
        .unwrap();
        assert_eq!(fields["global.AnonPages"], 123 * 1024);
        assert_eq!(fields["global.Cached"], 45 * 1024);
        assert!(memory_fields("Cached: 2 MB", "global", &["Cached"]).is_none());
        assert!(memory_fields("Cached: 2 kB", "global", &["Cached", "AnonPages"]).is_none());
        assert!(memory_fields("Cached: 18446744073709551615 kB", "global", &["Cached"]).is_none());
    }

    #[test]
    fn disabled_and_failed_scopes_do_not_leak_to_next_request() {
        let scope = Scope::start(false, "off".into());
        Operation::new("read").success(8);
        assert!(scope.finish(true).is_none());
        {
            let _scope = Scope::start(true, "abandoned".into());
        }
        assert!(!enabled());
    }
    #[test]
    fn hierarchy_cpu_counts_and_outcomes_survive_aggregation() {
        let scope = Scope::start(true, "request".into());
        let span = Span::new("layer", "digest", false);
        for _ in 0..20 {
            Operation::new("read").success(4);
        }
        drop(Operation::new("write"));
        span.success(80);
        let report = scope.finish(false).unwrap();
        assert_eq!(report.stack_errors, 0);
        assert_eq!(report.rows.len(), 3);
        let read = &report.rows[0];
        assert_eq!(
            (read.count, read.bytes, read.failed, read.parent),
            (20, 80, 0, 1)
        );
        assert!(read.cpu_ns.is_some());
        assert_eq!(report.rows[1].failed, 1);
        assert_eq!(report.outcome, "error");
    }
    #[test]
    fn saturation_is_explicit_and_storage_is_bounded() {
        let scope = Scope::start(true, "full".into());
        for _ in 0..LIMIT + 7 {
            Span::new("phase", "", false).success(0);
        }
        let report = scope.finish(true).unwrap();
        assert_eq!(report.rows.len(), LIMIT);
        assert_eq!(report.dropped, 7);
    }

    #[test]
    fn pages_preserve_counts_and_fit_the_existing_wire_bound() {
        let scope = Scope::start(true, "paged-request".into());
        for _ in 0..140 {
            Span::new("phase", &"a".repeat(160), false).success(0);
        }
        let pages = scope.finish(true).unwrap().pages().unwrap();
        assert!(pages.len() > 1);
        let mut seen = 0;
        for (index, page) in pages.iter().enumerate() {
            assert_eq!(page["page"], index);
            assert_eq!(page["pages"], pages.len());
            assert_eq!(page["metadata"]["emitted"], 140);
            assert_eq!(page["metadata"]["dropped"], 0);
            assert!(serde_json::to_vec(page).unwrap().len() < crate::wire::MAX_PAYLOAD);
            seen += page["rows"].as_array().unwrap().len();
        }
        assert_eq!(seen, 140);
    }
}
