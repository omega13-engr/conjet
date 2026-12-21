#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
use std::io::Read;

pub(crate) const MIN_AVAILABLE_BYTES: u64 = 64 * 1024 * 1024;

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn available_bytes() -> Option<u64> {
    parse_available(&meminfo()?)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn meminfo() -> Option<String> {
    let mut info = String::new();
    std::fs::File::open("/proc/meminfo")
        .ok()?
        .take(8192)
        .read_to_string(&mut info)
        .ok()?;
    Some(info)
}

fn parse_available(info: &str) -> Option<u64> {
    meminfo_bytes(info, "MemAvailable:")
}

fn meminfo_bytes(info: &str, key: &str) -> Option<u64> {
    let mut fields = info
        .lines()
        .find_map(|line| line.strip_prefix(key))?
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
    clean_file_bytes(stat, u64::MAX)
}

pub(crate) fn service_cache_bytes(stat: &str) -> Option<u64> {
    // A live database may read the same files again. Exclude active and
    // unclassified pages from this request.
    clean_file_bytes(stat, counter(stat, "inactive_file")?)
}

fn counter(stat: &str, name: &str) -> Option<u64> {
    stat.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.parse::<u64>().ok()).flatten()
    })
}

fn clean_file_bytes(stat: &str, limit: u64) -> Option<u64> {
    let field = |name| counter(stat, name);
    let mut bytes = field("file")?.min(limit);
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
    fn listed(&self) -> Option<u64> {
        self.active.checked_add(self.inactive)
    }

    fn at_exit(stat: &str) -> Option<Self> {
        let mut sample = Self::read(stat)?;
        sample.clean = clean_file_bytes(stat, sample.listed()?)?;
        Some(sample)
    }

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
        self.update(CacheSample::read(stat)?, false)
    }

    pub(crate) fn daemon_budget(&mut self, stat: &str) -> Option<u64> {
        let mut now = CacheSample::read(stat)?;
        now.clean = service_cache_bytes(stat)?;
        self.update(now, true)
    }

    pub(crate) fn exit_budget(&mut self, stat: &str) -> Option<u64> {
        let now = CacheSample::at_exit(stat)?;
        // Aging can move the new file pages between lists. Never follow
        // growth of their combined size or a new read of an evicted page.
        if now.refaults != self.sample.refaults || now.listed()? > self.sample.listed()? {
            return None;
        }
        Some(self.limit(now))
    }

    fn update(&mut self, now: CacheSample, daemon: bool) -> Option<u64> {
        // Reclaim can promote referenced files to the active list. Allow
        // that only while the daemon's combined file lists are shrinking.
        // Live services still stop at any increase in active pages.
        if now.refaults != self.sample.refaults
            || now.inactive > self.sample.inactive
            || (now.active > self.sample.active
                && (!daemon
                    || now.active - self.sample.active >= self.sample.inactive - now.inactive))
        {
            return None;
        }
        Some(self.limit(now))
    }

    fn limit(&mut self, now: CacheSample) -> u64 {
        self.sample = CacheSample {
            clean: now.clean.min(self.sample.clean),
            ..now
        };
        self.sample.clean.saturating_sub(self.floor)
    }
}

// Skip small incremental builds. Only consider the extra pass if the
// worker actually released more memory than the remaining guest footprint.
// Requested bytes alone cannot establish progress.
pub(crate) fn substantial_turnover(released: u64, after: u64, info: &str) -> bool {
    let used = meminfo_bytes(info, "MemTotal:")
        .and_then(|total| total.checked_sub(meminfo_bytes(info, "MemFree:")?));
    used.is_some_and(|used| used >= after && released > used)
        && !pressures_reserve(parse_available(info))
}

// Only reclaim daemon cache grown above the observed working set. If
// previously reclaimed pages are read again during a build, protect the
// current cache and let a later build establish new growth.
#[derive(Default)]
pub(crate) struct DaemonCache {
    refaults: Option<u64>,
    floor: u64,
    idle_file: Option<u64>,
    deferred: Option<(u64, u64)>,
}

impl DaemonCache {
    // An immediate rebuild can interrupt a large reclaim. Carry only the
    // measured decrease to the next idle event. Recompute the cache budget
    // and fragmentation there. Any other workload admission changes the
    // generation, including replacement of the worker itself.
    pub(crate) fn take(&mut self, generation: u64, ran_step: bool) -> Option<u64> {
        self.deferred
            .take()
            .filter(|(id, _)| *id == generation)
            .map(|(_, released)| released)
            .or_else(|| ran_step.then_some(0))
    }

    pub(crate) fn defer(&mut self, generation: u64, released: u64) {
        self.deferred = Some((generation, released));
    }

    pub(crate) fn record_idle(&mut self, stat: &str) {
        self.idle_file = counter(stat, "file");
    }

    // Multi-gen LRU can count newly loaded image data as active. At final
    // exit, only include the growth above the previous idle file total.
    // Without that observation keep all active bytes. Additionally reserve
    // the volume of files read back since the previous reclaim.
    pub(crate) fn after_services(&mut self, stat: &str, page: u64) -> Option<IdleCache> {
        if !page.is_power_of_two() {
            return None;
        }
        let sample = CacheSample::at_exit(stat)?;
        let protected = self
            .idle_file
            .take()
            .unwrap_or(sample.active)
            .min(sample.active);
        let previous = self.refaults.replace(sample.refaults).unwrap_or(0);
        let reused = sample.refaults.checked_sub(previous)?.saturating_mul(page);
        self.floor = self
            .floor
            .max(reused)
            .min(sample.clean.saturating_sub(protected));
        Some(IdleCache {
            sample,
            floor: self.floor.saturating_add(protected),
        })
    }

    pub(crate) fn begin(&mut self, stat: &str) -> Option<IdleCache> {
        self.idle_file = None;
        let mut sample = CacheSample::read(stat)?;
        sample.clean = service_cache_bytes(stat)?;
        let previous = self.refaults.replace(sample.refaults);
        if previous.is_some_and(|count| count != sample.refaults) {
            self.floor = sample.clean;
            return None;
        }
        self.floor = self.floor.min(sample.clean);
        Some(IdleCache {
            sample,
            floor: self.floor,
        })
    }
}

// The reporting device can return only whole host pages. Count just the
// free blocks below its order, across all zones, using guest page units.
pub(crate) fn unreportable_bytes(buddies: &str, order: u32, page: u64) -> Option<u64> {
    if order == 0 || !page.is_power_of_two() || order > page.leading_zeros() {
        return None;
    }
    let mut total = 0u64;
    for line in buddies.lines() {
        let mut columns = line.split_whitespace();
        if columns.next()? != "Node"
            || columns.next()?.strip_suffix(',')?.parse::<u32>().is_err()
            || columns.next()? != "zone"
        {
            return None;
        }
        columns.next()?;
        for index in 0..order {
            let count: u64 = columns.next()?.parse().ok()?;
            total = total.checked_add(count.checked_mul(page << index)?)?;
        }
        // The requested order must exist on this kernel.
        columns.next()?.parse::<u64>().ok()?;
    }
    (!buddies.is_empty()).then_some(total)
}

pub(crate) fn compact_after_build(stat: &str, stranded: u64, available: Option<u64>) -> bool {
    // A global pass can migrate live pages. Only consider it after a large
    // turnover relative to the worker and with room for migration.
    counter(stat, "anon").is_some_and(|live| {
        live != 0
            && stranded > live
            && !pressures_reserve(available.map(|bytes| bytes.saturating_sub(stranded)))
    })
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

    fn daemon_sample(inactive: u64, faults: u64, dirty: u64) -> String {
        format!(
            "file 1200000\nshmem 0\nfile_mapped 0\nfile_dirty {dirty}\nfile_writeback 0\ninactive_file {inactive}\nactive_file 0\nworkingset_refault_file {faults}"
        )
    }

    #[test]
    fn daemon_promotions_must_shrink_file_lists_without_weakening_service_checks() {
        let mut cache = DaemonCache::default();
        let first = daemon_sample(120000, 0, 0);
        let mut plan = cache.begin(&first).unwrap();
        let mut service = plan;
        let promoted = daemon_sample(80000, 0, 0).replace("active_file 0", "active_file 15000");
        assert_eq!(plan.daemon_budget(&promoted), Some(80000));
        assert_eq!(service.budget(&promoted), None);
        let growth = daemon_sample(79000, 0, 0).replace("active_file 0", "active_file 17000");
        assert_eq!(plan.daemon_budget(&growth), None);
        let mapped = daemon_sample(30000, 0, 0)
            .replace("file_mapped 0", "file_mapped 11000")
            .replace("shmem 0", "shmem 6000")
            .replace("file_writeback 0", "file_writeback 10000");
        assert_eq!(
            cache.begin(&mapped).unwrap().daemon_budget(&mapped),
            Some(3000)
        );
    }

    #[test]
    fn daemon_reclaim_stops_on_reuse_and_remembers_refaulted_working_set() {
        let mut cache = DaemonCache::default();
        assert!(cache.begin("file 10").is_none());
        let first = daemon_sample(120000, 5, 18000);
        let mut plan = cache.begin(&first).unwrap();
        assert_eq!(plan.daemon_budget(&first), Some(102000));
        assert_eq!(plan.daemon_budget(&daemon_sample(80000, 5, 0)), Some(80000));
        assert_eq!(plan.daemon_budget(&daemon_sample(81000, 5, 0)), None);
        assert_eq!(plan.daemon_budget(&daemon_sample(70000, 6, 0)), None);
        assert!(cache.begin(&daemon_sample(70000, 6, 0)).is_none());
        let next = daemon_sample(100000, 6, 5000);
        let mut plan = cache.begin(&next).unwrap();
        assert_eq!(plan.daemon_budget(&next), Some(25000));
        assert_eq!(plan.daemon_budget(&daemon_sample(69000, 6, 0)), Some(0));
        assert!(cache.begin(&daemon_sample(80000, 0, 0)).is_none());
    }

    #[test]
    fn service_exit_keeps_refaulted_cache_and_stops_on_new_demand() {
        let mut cache = DaemonCache::default();
        cache.begin(&daemon_sample(64000, 4, 0)).unwrap();
        let at_exit = daemon_sample(120000, 6, 18000);
        let mut plan = cache.after_services(&at_exit, 4096).unwrap();
        assert_eq!(plan.exit_budget(&at_exit), Some(102000 - 2 * 4096));
        assert_eq!(plan.exit_budget(&daemon_sample(70000, 7, 0)), None);
        let next = daemon_sample(70000, 7, 0);
        let mut plan = cache.after_services(&next, 4096).unwrap();
        assert_eq!(plan.exit_budget(&next), Some(70000 - 2 * 4096));
        assert_eq!(plan.exit_budget(&daemon_sample(4096, 7, 0)), Some(0));
        assert!(
            cache
                .after_services(&daemon_sample(9000, 0, 0), 4096)
                .is_none()
        );
    }

    #[test]
    fn final_exit_tracks_new_clean_file_bytes_across_lru_generations() {
        let mut cache = DaemonCache::default();
        let new = daemon_sample(0, 2, 8000)
            .replace(
                "active_file 0\nworkingset",
                "active_file 160000\nworkingset",
            )
            .replace("file_mapped 0", "file_mapped 2000");
        assert_eq!(service_cache_bytes(&new), Some(0));
        assert_eq!(
            cache.after_services(&new, 4096).unwrap().exit_budget(&new),
            Some(0)
        );
        cache.record_idle("file 50000");
        let mut plan = cache.after_services(&new, 4096).unwrap();
        assert_eq!(plan.exit_budget(&new), Some(100000));
        let moved = daemon_sample(80000, 2, 0)
            .replace("active_file 0\nworkingset", "active_file 40000\nworkingset");
        assert_eq!(plan.exit_budget(&moved), Some(70000));
        assert_eq!(plan.exit_budget(&daemon_sample(125000, 2, 0)), None);
        assert_eq!(plan.exit_budget(&daemon_sample(70000, 3, 0)), None);
        // Reusing an old idle observation would allow another pass.
        assert_eq!(
            cache.after_services(&new, 4096).unwrap().exit_budget(&new),
            Some(0)
        );
    }

    #[test]
    fn service_exit_requires_valid_counters_and_page_units() {
        let mut cache = DaemonCache::default();
        let first = daemon_sample(32000, 2, 0);
        assert!(cache.after_services("file 10", 4096).is_none());
        assert!(cache.after_services(&first, 0).is_none());
        assert!(cache.after_services(&first, 3000).is_none());
        let mut plan = cache.after_services(&first, 16384).unwrap();
        assert_eq!(plan.exit_budget(&first), Some(0));
    }

    #[test]
    fn stranded_free_pages_follow_host_granule_and_guest_page_size() {
        let zones = "Node 0, zone   DMA  5 2 2 1\nNode 1, zone Normal 3 1 0 4\n";
        assert_eq!(unreportable_bytes(zones, 1, 4096), Some(8 * 4096));
        assert_eq!(unreportable_bytes(zones, 2, 4096), Some(14 * 4096));
        assert_eq!(unreportable_bytes(zones, 3, 16384), Some(22 * 16384));
        for order in [0, 4, 63, 64, u32::MAX] {
            assert_eq!(unreportable_bytes(zones, order, 4096), None);
        }
        for invalid in [
            "",
            "invalid",
            "Node 0, zone DMA 6 2",
            "Node 0, zone DMA 18446744073709551615 1 1",
        ] {
            assert_eq!(unreportable_bytes(invalid, 2, 4096), None);
        }
        assert_eq!(unreportable_bytes(zones, 2, 0), None);
    }

    #[test]
    fn idle_handoff_is_single_use_and_invalidated_by_other_admissions() {
        let mut cache = DaemonCache::default();
        assert_eq!(cache.take(1, false), None);
        assert_eq!(cache.take(1, true), Some(0));
        cache.defer(1, 4000);
        assert_eq!(cache.take(1, false), Some(4000));
        assert_eq!(cache.take(1, false), None);
        cache.defer(1, 5000);
        assert_eq!(cache.take(2, false), None);
        assert_eq!(cache.take(1, false), None);
        cache.defer(2, 6000);
        assert_eq!(cache.take(3, true), Some(0));
    }

    #[test]
    fn only_substantial_measured_turnover_qualifies() {
        let info = "MemTotal: 200000 kB\nMemFree: 190000 kB\nMemAvailable: 191000 kB\n";
        let after = 4000 * 1024;
        assert!(substantial_turnover(10001 * 1024, after, info));
        assert!(!substantial_turnover(10000 * 1024, after, info));
        assert!(!substantial_turnover(2000 * 1024, after, info));
        assert!(!substantial_turnover(30000 * 1024, 12000 * 1024, info));
        assert!(!substantial_turnover(u64::MAX, after, ""));
        assert!(!substantial_turnover(
            u64::MAX,
            after,
            &info.replace("191000", "1000")
        ));
        assert!(!substantial_turnover(
            u64::MAX,
            after,
            &info.replace("190000", "300000")
        ));
    }

    #[test]
    fn compaction_needs_fragmentation_and_migration_headroom() {
        let room = Some(MIN_AVAILABLE_BYTES + 100);
        assert!(compact_after_build("anon 49", 100, room));
        assert!(!compact_after_build("anon 50", 50, room));
        assert!(!compact_after_build("anon 50", 101, room));
        assert!(!compact_after_build("anon 50", 80, None));
        for invalid in ["", "anon 0", "anon -1"] {
            assert!(!compact_after_build(invalid, 80, room));
        }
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
