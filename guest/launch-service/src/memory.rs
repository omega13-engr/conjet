#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use std::io::Read;

pub(crate) const MIN_AVAILABLE_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn available_bytes() -> Option<u64> {
    let mut info = String::new();
    std::fs::File::open("/proc/meminfo")
        .ok()?
        .take(8192)
        .read_to_string(&mut info)
        .ok()?;
    parse_available(&info)
}

fn parse_available(info: &str) -> Option<u64> {
    let mut fields = info
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?
        .split_whitespace();
    let kib: u64 = fields.next()?.parse().ok()?;
    if fields.next()? != "kB" || fields.next().is_some() {
        return None;
    }
    kib.checked_mul(1024)
}

pub(crate) fn pressures_reserve(available_bytes: Option<u64>) -> bool {
    available_bytes.is_none_or(|bytes| bytes < MIN_AVAILABLE_BYTES)
}

/// Estimate the clean, unmapped file cache. Kernel counters are sampled
/// independently and may overlap, so err on the side of retaining memory.
pub(crate) fn build_cache_bytes(stat: &str) -> Option<u64> {
    clean_file_bytes(stat, false)
}

pub(crate) fn service_cache_bytes(stat: &str) -> Option<u64> {
    clean_file_bytes(stat, true)
}

fn counter(stat: &str, name: &str) -> Option<u64> {
    stat.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.parse::<u64>().ok()).flatten()
    })
}

fn clean_file_bytes(stat: &str, service: bool) -> Option<u64> {
    let field = |name| counter(stat, name);
    let mut bytes = field("file")?;
    // A live database may read the same files again. Limit its request to
    // the inactive file list, excluding active and unclassified pages.
    if service {
        bytes = bytes.min(field("inactive_file")?);
    }
    for name in ["shmem", "file_mapped", "file_dirty", "file_writeback"] {
        bytes = bytes.saturating_sub(field(name)?);
    }
    Some(bytes)
}

// Observe completed service activity using the existing workload wait path.
// A quiet workload has no new timer, statistics RPC or sampling loop.
#[derive(Clone, Copy, Default)]
pub(crate) struct ServiceCache {
    previous: Option<CacheSample>,
    floor: u64,
    growing: bool,
    pending: Option<IdleCache>,
    epoch: u64,
    active: usize,
    due: bool,
}

#[derive(Clone, Copy)]
struct CacheSample {
    inactive: u64,
    active: u64,
    clean: u64,
    refaults: u64,
}

impl CacheSample {
    fn read(stat: &str) -> Option<Self> {
        let field = |name| counter(stat, name);
        let inactive = field("inactive_file")?;
        // shmem is on the anonymous LRU and can also be counted as
        // file_mapped. Bound the estimate by both file totals separately.
        let file = field("file")?;
        let clean = inactive
            .min(file.saturating_sub(field("shmem")?))
            .min(file.saturating_sub(field("file_mapped")?))
            .saturating_sub(field("file_dirty")?)
            .saturating_sub(field("file_writeback")?);
        Some(Self {
            inactive,
            active: field("active_file")?,
            clean,
            refaults: field("workingset_refault_file")?,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct IdleCache {
    sample: CacheSample,
    floor: u64,
}

impl IdleCache {
    pub(crate) fn budget(&mut self, stat: &str) -> Option<u64> {
        let now = CacheSample::read(stat)?;
        // Stop on renewed growth or a refault, including between batches.
        if now.refaults != self.sample.refaults
            || now.inactive > self.sample.inactive
            || now.active > self.sample.active
        {
            return None;
        }
        self.sample = CacheSample {
            clean: now.clean.min(self.sample.clean),
            ..now
        };
        Some(self.sample.clean.saturating_sub(self.floor))
    }
}

impl ServiceCache {
    // The caller already holds the workload ledger. Invalidate an in-flight
    // observation or reclaim whenever a new session starts or a probe fails.
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = None;
    }

    pub(crate) fn begin(&mut self) -> u64 {
        self.growing |= self.pending.is_some();
        self.invalidate();
        self.active += 1;
        self.epoch
    }

    pub(crate) fn end(&mut self) {
        self.active -= 1;
        self.due = self.active == 0;
    }

    pub(crate) fn schedule(&mut self) {
        self.due = true;
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn quiet(&self, epoch: u64) -> bool {
        self.epoch == epoch && self.active == 0
    }

    // A relay may open and close again while an exec reads memory.stat.
    // Reject that old sample and leave the last-close observation armed.
    pub(crate) fn finish_exec(&mut self, epoch: u64, stat: Option<&str>) -> bool {
        self.end();
        self.quiet(epoch) && stat.is_some_and(|s| self.observe(s))
    }

    pub(crate) fn sample_due(&self) -> bool {
        self.due && self.active == 0
    }

    pub(crate) fn observe(&mut self, stat: &str) -> bool {
        self.due = false;
        let Some(now) = CacheSample::read(stat) else {
            self.invalidate();
            self.previous = None;
            self.growing = false;
            return false;
        };
        if self.active != 0 {
            return false;
        }
        match self.previous.replace(now) {
            Some(prev) if prev.refaults == now.refaults => {
                self.floor = self.floor.min(now.inactive);
                // An inactive page moving to the active list is demand, not
                // an idle edge. A finished writeback may expose more cache.
                if now.inactive > prev.inactive
                    || now.active > prev.active
                    || (now.clean > prev.clean && now.inactive > self.floor && !self.growing)
                {
                    self.invalidate();
                    self.growing = true;
                    self.schedule();
                } else if self.growing && now.clean > self.floor {
                    self.pending = Some(IdleCache {
                        sample: now,
                        floor: self.floor,
                    });
                    self.growing = false;
                    return true;
                } else if let Some(limit) = &mut self.pending {
                    // A coalesced notification may still be in flight. Keep
                    // its ticket, narrowing it to the latest quiet sample.
                    limit.sample = now;
                }
            }
            _ => {
                self.invalidate();
                self.floor = now.inactive;
                self.growing = false;
            }
        }
        false
    }

    pub(crate) fn take(&mut self) -> Option<IdleCache> {
        self.pending.take()
    }
}

/// Start with a fraction of a CPU-sized batch on the build path so that
/// reporting can overlap subsequent reclaim. Grow up to the original ceiling.
/// No progress, time and workload ownership checks are made by the caller.
pub(crate) struct ReclaimBatches {
    limit: u64,
    next: u64,
}

impl ReclaimBatches {
    pub(crate) fn new(bytes: u64, cpus: u64, pipeline: bool) -> Self {
        let cpus = cpus.max(1);
        let limit = bytes.div_ceil(cpus);
        let next = if pipeline {
            limit.div_ceil(cpus)
        } else {
            limit
        };
        Self { limit, next }
    }

    pub(crate) fn request(&mut self, remaining: u64, available: u64) -> u64 {
        let bytes = remaining.min(self.next).min(available);
        self.next = self.next.saturating_mul(2).min(self.limit);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_starts_small_then_respects_cpu_and_cache_limits() {
        let mut plan = ReclaimBatches::new(3600, 6, true);
        let requests: Vec<_> = (0..5).map(|_| plan.request(3600, 3600)).collect();
        assert_eq!(requests, [100, 200, 400, 600, 600]);
        assert_eq!(plan.request(600, 19), 19);
        assert_eq!(plan.request(11, 600), 11);
        assert_eq!(plan.request(0, 600), 0);
        assert_eq!(ReclaimBatches::new(3600, 6, false).request(3600, 3600), 600);
    }

    #[test]
    fn reclaim_batches_are_bounded_for_small_and_extreme_inputs() {
        for cpus in [0, 1, 2, 6, 64] {
            for size in [0, 1, 100, 10000000, u64::MAX] {
                let mut plan = ReclaimBatches::new(size, cpus, true);
                let mut left = size;
                for _ in 0..(cpus + u64::BITS as u64) {
                    let n = plan.request(left, size);
                    if left == 0 {
                        assert_eq!(n, 0);
                        break;
                    }
                    assert!(n > 0 && n <= left);
                    left -= n;
                }
                assert_eq!(left, 0);
            }
        }
    }

    fn cache_sample(inactive: u64, faults: u64, dirty: u64) -> String {
        format!(
            "file 480000\nshmem 234000\nfile_mapped 252000\nfile_dirty {dirty}\nfile_writeback 0\ninactive_file {inactive}\nactive_file 0\nworkingset_refault_file {faults}"
        )
    }

    #[test]
    fn idle_growth_preserves_warm_floor_and_stops_on_reuse() {
        let mut cache = ServiceCache::default();
        for n in [71000, 71000, 150000, 202000] {
            assert!(!cache.observe(&cache_sample(n, 0, 0)));
        }
        let stable = cache_sample(202000, 0, 1000);
        assert!(cache.observe(&stable));
        let mut limit = cache.take().unwrap();
        assert!(cache.take().is_none());
        assert_eq!(limit.budget(&stable), Some(130000));
        assert_eq!(limit.budget(&cache_sample(80000, 0, 0)), Some(9000));
        assert_eq!(limit.budget(&cache_sample(70000, 0, 0)), Some(0));
        assert_eq!(limit.budget(&cache_sample(202001, 0, 0)), None);
        assert_eq!(limit.budget(&cache_sample(202000, 1, 0)), None);
        assert_eq!(limit.budget(""), None);
        assert!(!cache.observe(&stable));
    }

    #[test]
    fn idle_ticket_survives_coalescing_and_tracks_each_batch() {
        let mut cache = ServiceCache::default();
        let stat = |n| cache_sample(n, 0, 0);
        assert!(!cache.observe(&stat(100)));
        assert!(!cache.observe(&stat(300)));
        assert!(cache.observe(&stat(300)));
        assert!(!cache.observe(&stat(300)));
        assert!(!cache.observe(&stat(290)));
        let mut limit = cache.take().unwrap();
        assert_eq!(limit.budget(&stat(290)), Some(190));
        assert_eq!(limit.budget(&stat(200)), Some(100));
        assert_eq!(limit.budget(&stat(250)), None);
        assert!(!cache.observe(&stat(290)));
        assert!(cache.take().is_none());
    }

    #[test]
    fn service_activity_defers_until_the_last_close_and_cancels_stale_samples() {
        let mut cache = ServiceCache::default();
        let stat = |n| cache_sample(n, 0, 0);
        cache.schedule();
        assert!(cache.sample_due());
        assert!(!cache.observe(&stat(100)));
        assert!(!cache.sample_due());
        let first = cache.epoch();
        cache.begin();
        cache.begin();
        cache.end();
        assert!(!cache.quiet(first));
        assert!(!cache.sample_due());
        assert!(!cache.observe(&stat(200)));
        cache.end();
        assert!(cache.sample_due());
        assert!(!cache.observe(&stat(300)));
        assert!(cache.sample_due());
        assert!(cache.observe(&stat(300)));
        assert!(!cache.sample_due());
        cache.begin();
        assert!(cache.take().is_none());
        cache.end();
        assert!(cache.observe(&stat(300)));
        let quiet = cache.epoch();
        assert!(cache.take().is_some());
        assert!(cache.quiet(quiet));
        assert!(!cache.observe(""));
        assert!(!cache.quiet(quiet));
    }

    #[test]
    fn probe_racing_a_complete_connection_cannot_confirm_quiescence() {
        let mut cache = ServiceCache::default();
        let stat = cache_sample(300, 0, 0);
        assert!(!cache.observe(&cache_sample(100, 0, 0)));
        assert!(!cache.observe(&stat));
        let probe = cache.begin();
        cache.begin();
        cache.end();
        assert!(!cache.finish_exec(probe, Some(&stat)));
        assert!(cache.take().is_none());
        assert!(cache.sample_due());
        assert!(cache.observe(&stat));
        assert!(cache.take().is_some());
        let probe = cache.begin();
        assert!(!cache.finish_exec(probe, Some("")));
        assert!(!cache.sample_due());
        let command = cache.begin();
        assert!(!cache.finish_exec(command, None));
        assert!(cache.sample_due());
    }

    #[test]
    fn activation_and_refaults_cancel_idle_work() {
        let mut cache = ServiceCache::default();
        let stat = |n, active, faults| {
            cache_sample(n, faults, 0)
                .replace("active_file 0\n", &format!("active_file {active}\n"))
        };
        assert!(!cache.observe(&stat(100, 0, 0)));
        assert!(!cache.observe(&stat(300, 0, 0)));
        assert!(!cache.observe(&stat(250, 50, 0)));
        assert!(cache.observe(&stat(250, 50, 0)));
        let mut limit = cache.take().unwrap();
        assert_eq!(limit.budget(&stat(230, 70, 0)), None);
        assert!(!cache.observe(&stat(300, 50, 0)));
        assert!(cache.observe(&stat(300, 50, 0)));
        assert!(!cache.observe(&stat(300, 50, 1)));
        assert!(cache.take().is_none());
    }

    #[test]
    fn writeback_completion_can_release_the_rest_without_retrying_a_stall() {
        let mut cache = ServiceCache::default();
        assert!(!cache.observe(&cache_sample(100, 0, 0)));
        assert!(!cache.observe(&cache_sample(400, 0, 100)));
        assert!(cache.observe(&cache_sample(400, 0, 100)));
        assert!(!cache.observe(&cache_sample(400, 0, 100)));
        assert!(!cache.observe(&cache_sample(400, 0, 0)));
        assert!(cache.observe(&cache_sample(400, 0, 0)));
        assert!(!cache.observe(&cache_sample(400, 0, 0)));
    }

    #[test]
    fn refault_or_missing_data_cancels_pending_idle_work() {
        let mut cache = ServiceCache::default();
        for n in [100, 300] {
            assert!(!cache.observe(&cache_sample(n, 0, 0)));
        }
        assert!(!cache.observe(&cache_sample(300, 1, 0)));
        assert!(!cache.observe(&cache_sample(400, 1, 0)));
        assert!(!cache.observe(&cache_sample(400, 1, 200)));
        assert!(cache.observe(&cache_sample(400, 1, 0)));
        assert!(!cache.observe("inactive_file 400"));
        assert!(cache.take().is_none());
    }

    #[test]
    fn build_cache_tracks_clean_file_pages_only() {
        let stat = "file 4096\nshmem 512\nfile_dirty 128\nfile_writeback 256\nfile_mapped 1024\nanon 999999";
        assert_eq!(build_cache_bytes(stat), Some(2176));
        assert_eq!(build_cache_bytes(&stat.replace("4096", "1")), Some(0));
        assert_eq!(build_cache_bytes("file 123"), None);
        assert_eq!(build_cache_bytes(&stat.replace("128", "invalid")), None);
    }

    #[test]
    fn service_budget_follows_inactive_clean_file_cache() {
        let stat =
            "file 8192\nshmem 256\nfile_dirty 64\nfile_writeback 128\nfile_mapped 512\nanon 65536";
        assert_eq!(service_cache_bytes(stat), None);
        assert_eq!(
            service_cache_bytes(&format!("{stat}\ninactive_file 512")),
            Some(0)
        );
        assert_eq!(
            service_cache_bytes(&format!("{stat}\ninactive_file 2048")),
            Some(1088)
        );
        assert_eq!(
            service_cache_bytes(&format!("{stat}\ninactive_file 16384")),
            build_cache_bytes(stat)
        );
    }

    #[test]
    fn missing_and_malformed_telemetry_cannot_authorize_preparation() {
        for text in [
            "MemFree: 999999 kB",
            "MemAvailable: unknown kB",
            "MemAvailable: 999999 bytes",
            "MemAvailable: 18446744073709551615 kB",
        ] {
            assert!(pressures_reserve(parse_available(text)));
        }
        assert!(pressures_reserve(parse_available(
            "MemAvailable: 65535 kB\n"
        )));
        assert!(!pressures_reserve(parse_available(
            "MemAvailable: 65536 kB\n"
        )));
    }
}
