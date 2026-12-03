//! One verified tree per query/install transaction. Never a persistent index.
use super::*;
use std::sync::atomic::AtomicUsize;

pub(crate) const TRANSACTION_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const TOTAL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Budget(AtomicUsize);
impl Budget {
    fn retain(self: &Arc<Self>, bytes: usize) -> Option<Retention> {
        let mut used = self.0.load(Ordering::Acquire);
        loop {
            let next = used.checked_add(bytes).filter(|sum| *sum <= TOTAL_BYTES)?;
            match self
                .0
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    return Some(Retention {
                        budget: self.clone(),
                        bytes,
                    });
                }
                Err(current) => used = current,
            }
        }
    }
}
struct Retention {
    budget: Arc<Budget>,
    bytes: usize,
}
impl Drop for Retention {
    fn drop(&mut self) {
        self.budget.0.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

pub(super) struct Proof {
    pub(super) chain: String,
    digest: [u8; 32],
    version: u32,
    depth: usize,
}

impl Proof {
    pub(super) fn new(chain: &str, receipt: &Receipt) -> anyhow::Result<Self> {
        struct Hash(Sha256);
        impl Write for Hash {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.update(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut hash = Hash(Sha256::new());
        serde_json::to_writer(&mut hash, receipt)?;
        Ok(Self {
            chain: chain.to_owned(),
            digest: hash.0.finalize().into(),
            version: receipt.version,
            depth: receipt.depth,
        })
    }
}

pub(super) struct Verified {
    pub tree: Tree,
    pub proof: Vec<Proof>,
}
impl Verified {
    pub fn depth(&self) -> usize {
        self.proof.last().expect("nonempty proof").depth
    }
    fn charge(&self) -> usize {
        // Charge sparse BTree nodes and every Arc allocation/string per path,
        // even when hardlinks share their Entry. This is a bound, not RSS.
        self.tree
            .iter()
            .fold(std::mem::size_of::<Self>(), |sum, (path, entry)| {
                sum.saturating_add(
                    12 * (std::mem::size_of::<(String, Arc<Entry>)>()
                        + 2 * std::mem::size_of::<usize>()),
                )
                .saturating_add(path.capacity())
                .saturating_add(std::mem::size_of::<Entry>() + 2 * std::mem::size_of::<usize>())
                .saturating_add(entry.target.capacity())
            })
            .saturating_add(
                self.proof
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Proof>()),
            )
            .saturating_add(self.proof.iter().map(|p| p.chain.capacity()).sum::<usize>())
    }
    fn verify(&self, store: &Store, check: &impl Fn() -> anyhow::Result<()>) -> anyhow::Result<()> {
        let profile = ProfileSpan::new(
            "verified_ancestry_check",
            &self.proof.last().context("empty proof")?.chain,
            false,
        );
        for proof in &self.proof {
            check()?;
            ensure!(
                store.owned_snapshot(&proof.chain)?,
                "cached snapshot missing"
            );
            // Reparse and validate every receipt before reuse. A canonical digest
            // binds all its fields to the metadata previously replayed/validated.
            let receipt = store.receipt(&proof.chain)?;
            ensure!(
                Self::receipt_matches(proof, &receipt)?,
                "verified ancestry receipt changed"
            );
            let path = store.snapshot(&proof.chain)?;
            ensure!(
                crate::layer_erofs::Artifact::verify(&path, &proof.chain, check)?.is_some()
                    == receipt.snapshot_backend.is_some(),
                "cached EROFS representation is missing or unexpected"
            );
            ensure!(
                path.join("layer-local-v2").try_exists()? == (proof.version == DELTA_VERSION)
                    && path.join("layer-local-v3").try_exists()?
                        == (proof.version == SEMANTIC_VERSION),
                "snapshot format marker mismatch"
            );
            ensure!(
                path.join("root").symlink_metadata()?.is_dir(),
                "committed snapshot root is missing"
            );
        }
        profile.items_success(self.proof.len() as u64);
        Ok(())
    }
    pub fn receipt_matches(proof: &Proof, receipt: &Receipt) -> anyhow::Result<bool> {
        Ok(Proof::new(&proof.chain, receipt)?.digest == proof.digest)
    }
}

struct Cached {
    config: String,
    verified: Verified,
    _retention: Retention,
}

pub(crate) struct Ancestry {
    budget: Arc<Budget>,
    cached: Option<Cached>,
    enabled: bool,
}
impl Ancestry {
    pub(crate) fn new(budget: Arc<Budget>) -> Self {
        Self {
            budget,
            cached: None,
            enabled: true,
        }
    }
    pub(crate) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.clear();
        }
    }
    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
    pub(crate) fn clear(&mut self) {
        self.cached = None;
    }
    pub(super) fn take(
        &mut self,
        store: &Store,
        chain: &str,
        config: &str,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Verified>> {
        if !self.enabled {
            return Ok(None);
        }
        if !self.cached.as_ref().is_some_and(|cache| {
            cache.config == config
                && cache
                    .verified
                    .proof
                    .last()
                    .is_some_and(|p| p.chain == chain)
        }) {
            ProfileOperation::new("verified_ancestry_miss").success(0);
            return Ok(None);
        }
        let cached = self.cached.take().unwrap();
        cached.verified.verify(store, check)?;
        ProfileOperation::new("verified_ancestry_hit").success(0);
        Ok(Some(cached.verified))
    }
    pub(super) fn contains(
        &mut self,
        store: &Store,
        chain: &str,
        config: &str,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        if let Some(verified) = self.take(store, chain, config, check)? {
            self.put(config, verified);
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub(super) fn put(&mut self, config: &str, verified: Verified) {
        self.clear();
        if !self.enabled {
            return;
        }
        let bytes = verified
            .charge()
            .saturating_add(config.len())
            .saturating_add(std::mem::size_of::<Cached>());
        let retention = (bytes <= TRANSACTION_BYTES)
            .then(|| self.budget.retain(bytes))
            .flatten();
        let Some(retention) = retention else {
            ProfileOperation::new("verified_ancestry_budget_fallback").success(bytes as u64);
            return;
        };
        ProfileOperation::new("verified_ancestry_retained").success(bytes as u64);
        self.cached = Some(Cached {
            config: config.to_owned(),
            verified,
            _retention: retention,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tree(count: usize) -> Verified {
        let mut tree = Tree::new();
        for index in 0..count {
            tree.insert(
                format!("file-{index}"),
                Arc::new(Entry {
                    mode: 0o644,
                    uid: 0,
                    gid: 0,
                    kind: Kind::File,
                    layer: 0,
                    data: 0..1,
                    target: String::new(),
                }),
            );
        }
        Verified {
            tree,
            proof: Vec::new(),
        }
    }
    #[test]
    fn retention_is_bounded_and_released_without_tree_cloning() {
        let budget = Arc::new(Budget::default());
        let mut cache = Ancestry::new(budget.clone());
        cache.put("config", tree(1));
        assert!(budget.0.load(Ordering::Acquire) > 0);
        cache.clear();
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        let first = budget.retain(TRANSACTION_BYTES).unwrap();
        let second = budget.retain(TRANSACTION_BYTES).unwrap();
        assert!(budget.retain(1).is_none());
        cache.put("config", tree(1));
        assert!(cache.cached.is_none());
        assert_eq!(budget.0.load(Ordering::Acquire), TOTAL_BYTES);
        drop((first, second));
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        let oversized = tree(20_000);
        assert!(oversized.charge() > TRANSACTION_BYTES);
        cache.put("config", oversized);
        assert!(cache.cached.is_none());
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
        cache.put("config", tree(1));
        drop(cache);
        assert_eq!(budget.0.load(Ordering::Acquire), 0);
    }
}
