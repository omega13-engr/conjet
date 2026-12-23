//! Authenticated layer protocol. Content work never owns the container ledger.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, TryLockError, TryLockResult};
use std::time::Instant;

use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::handshake::{hex, unhex};
use crate::image_store::ConnectionId;
use crate::layer_jobs::{Jobs, Reservation, Ticket};
use crate::layer_store::{Ancestry, AncestryBudget, Binding, Store, Upload};

pub(crate) const DIRECTORY: &str = "/run/conjet/volume-disk/.conjet-oci-layers";

fn supported_config(config: &Value) -> bool {
    config["os"] == "linux"
        && config["rootfs"]["type"] == "layers"
        && (config["architecture"] == "arm64"
            || (config["architecture"] == "amd64"
                && (config["variant"].is_null() || config["variant"] == "v1")
                && crate::binfmt::available()))
}

fn checked_lock<T>(
    attempt: impl Fn() -> TryLockResult<T>,
    check: &impl Fn() -> anyhow::Result<()>,
) -> anyhow::Result<T> {
    let profile = crate::startup_profile::Span::new("coordination_wait", "", false);
    loop {
        check()?;
        match attempt() {
            Ok(guard) => {
                profile.success(0);
                return Ok(guard);
            }
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(TryLockError::Poisoned(_)) => anyhow::bail!("layer coordination lock poisoned"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub boot_id: String,
    pub budget_ms: u64,
    operation: Action,
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    #[serde(rename = "layer_profile_read")]
    ProfileRead { page: usize },
    #[serde(rename = "layer_prune")]
    Prune { retain_chain: Option<String> },
    #[serde(rename = "layer_query")]
    Query { blobs: Vec<Blob> },
    #[serde(rename = "layer_begin")]
    Begin {
        transfer: String,
        digest: String,
        size: u64,
    },
    #[serde(rename = "layer_commit")]
    Commit { transfer: String },
    #[serde(rename = "layer_abort")]
    Abort { transfer: String },
    #[serde(rename = "layer_install")]
    Install { manifest: String },
    #[serde(rename = "layer_remove")]
    Remove {
        config_digest: String,
        retain_chain: Option<String>,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob {
    digest: String,
    size: u64,
}
struct Transfer {
    profiling: bool,
    owner: ConnectionId,
    upload: Option<Upload>,
    reservation: Option<Reservation>,
}
struct Lease {
    pins: BTreeSet<String>,
    ancestry: Arc<Mutex<Ancestry>>,
}
#[derive(Default)]
struct State {
    transfers: BTreeMap<String, Arc<Mutex<Transfer>>>,
    // A query pins all named content through install, abort or disconnect.
    leases: BTreeMap<ConnectionId, Lease>,
}
pub(crate) struct Service {
    store: Store,
    jobs: Arc<Jobs>,
    state: Mutex<State>,
    maintenance: RwLock<()>,
    publication: Mutex<()>,
    ancestry_budget: Arc<AncestryBudget>,
    profiles: Mutex<BTreeMap<ConnectionId, Vec<Value>>>,
}
impl Service {
    pub fn open() -> anyhow::Result<Self> {
        Ok(Self {
            store: Store::open(PathBuf::from(DIRECTORY))?,
            jobs: Arc::default(),
            state: Mutex::default(),
            maintenance: RwLock::new(()),
            publication: Mutex::new(()),
            ancestry_budget: Arc::default(),
            profiles: Mutex::default(),
        })
    }
    pub(crate) fn idle(&self) -> bool {
        let Ok(_exclusive) = self.maintenance.try_write() else {
            return false;
        };
        self.state
            .try_lock()
            .is_ok_and(|state| state.transfers.is_empty() && state.leases.is_empty())
    }

    fn ancestry(&self, owner: ConnectionId) -> Arc<Mutex<Ancestry>> {
        self.state
            .lock()
            .unwrap()
            .leases
            .get(&owner)
            .map(|lease| lease.ancestry.clone())
            .unwrap_or_else(|| Arc::new(Mutex::new(Ancestry::new(self.ancestry_budget.clone()))))
    }

    pub fn used_bytes(&self) -> u64 {
        self.store.used_bytes()
    }

    pub fn bindings(&self) -> anyhow::Result<BTreeMap<String, Binding>> {
        let bindings = self.store.bindings()?;
        for binding in bindings.values() {
            crate::layer_views::publish(&self.store, &binding.chain)?;
        }
        Ok(bindings)
    }
    pub fn disconnect(&self, owner: ConnectionId) {
        self.profiles.lock().unwrap().remove(&owner);
        let removed = {
            let mut state = self.state.lock().unwrap();
            state.leases.remove(&owner);
            let ids: Vec<_> = state
                .transfers
                .iter()
                .filter(|(_, t)| t.lock().unwrap().owner == owner)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| state.transfers.remove(&id))
                .collect::<Vec<_>>()
        };
        drop(removed);
    }
    pub fn save_profile(
        &self,
        owner: ConnectionId,
        report: crate::startup_profile::Report,
    ) -> Value {
        let request = report.request.clone();
        let Ok(pages) = report.pages() else {
            return json!({"request":request,"lost":true});
        };
        let mut profiles = self.profiles.lock().unwrap();
        // At most 16 reports, each capped at 512 KiB of serialized row payload.
        if profiles.len() >= 16 && !profiles.contains_key(&owner) {
            return json!({"request":request,"lost":true});
        }
        let replaced = profiles.contains_key(&owner);
        let count = pages.len();
        profiles.insert(owner, pages);
        json!({"request":request,"pages":count,"lost":replaced})
    }
    fn transfer(&self, id: &str, owner: ConnectionId) -> anyhow::Result<Arc<Mutex<Transfer>>> {
        let transfer = self
            .state
            .lock()
            .unwrap()
            .transfers
            .get(id)
            .cloned()
            .context("unknown layer transfer")?;
        ensure!(
            transfer.lock().unwrap().owner == owner,
            "layer transfer owner differs"
        );
        Ok(transfer)
    }
    pub(crate) fn prepare_stream(
        &self,
        request: &crate::wire::LayerPrepare,
        owner: ConnectionId,
        id: crate::wire::RequestId,
        stream: &mut crate::socket::Stream,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<Value> {
        use crate::wire::{Frame, Kind};
        check()?;
        ensure!(request.valid(), "invalid streamed preparation request");
        let _pin = checked_lock(|| self.maintenance.try_read(), check)?;
        let metadata = crate::startup_profile::Span::new(
            "stream_metadata_validation",
            &request.manifest,
            false,
        );
        let manifest: Value = serde_json::from_slice(&self.metadata(&request.manifest)?)?;
        ensure!(
            manifest["schemaVersion"] == 2,
            "invalid OCI manifest version"
        );
        let config = manifest["config"]["digest"]
            .as_str()
            .context("missing config digest")?;
        let config_bytes = self.metadata(config)?;
        ensure!(
            manifest["config"]["size"].as_u64() == Some(config_bytes.len() as u64),
            "config size differs"
        );
        let config_value: Value = serde_json::from_slice(&config_bytes)?;
        ensure!(
            supported_config(&config_value),
            "invalid OCI platform or rootfs"
        );
        let layers = manifest["layers"].as_array().context("missing layers")?;
        let diffs = config_value["rootfs"]["diff_ids"]
            .as_array()
            .context("missing DiffIDs")?;
        ensure!(
            !layers.is_empty()
                && layers.len() <= 64
                && layers.len() == diffs.len()
                && request.index < layers.len(),
            "invalid layer history"
        );
        let mut parent = None;
        for diff in &diffs[..request.index] {
            parent = Some(crate::layer_store::snapshot_chain(
                parent.as_deref(),
                diff.as_str().context("invalid DiffID")?,
                config,
            )?);
        }
        let layer = &layers[request.index];
        let blob = layer["digest"].as_str().context("missing layer digest")?;
        let size = layer["size"].as_u64().context("missing layer size")?;
        let media = layer["mediaType"]
            .as_str()
            .context("missing layer media type")?;
        ensure!(
            size > 0 && size <= crate::oci::packed::BYTE_LIMIT,
            "invalid layer size"
        );
        ensure!(
            matches!(
                media,
                "application/vnd.oci.image.layer.v1.tar"
                    | "application/vnd.oci.image.layer.v1.tar+gzip"
                    | "application/vnd.docker.image.rootfs.diff.tar.gzip"
            ),
            "unsupported layer encoding"
        );
        let diff = diffs[request.index].as_str().context("invalid DiffID")?;
        let chain = crate::layer_store::snapshot_chain(parent.as_deref(), diff, config)?;
        ensure!(
            self.state
                .lock()
                .unwrap()
                .leases
                .get(&owner)
                .is_some_and(|pins| [request.manifest.as_str(), config, blob]
                    .iter()
                    .all(|digest| pins.pins.contains(*digest))),
            "streamed content was not queried"
        );
        metadata.success(0);
        let transaction = self.ancestry(owner);
        let mut ancestry = checked_lock(|| transaction.try_lock(), check)?;
        // The single-layer comparison regressed with retention. It has no
        // cross-layer parent replay to amortize, so preserve its original path.
        ancestry.set_enabled(layers.len() > 1);
        let ticket = self
            .jobs
            .acquire(
                &format!("snapshot:{chain}"),
                crate::wire::LAYER_STREAM_RESERVATION,
                Instant::now() + std::time::Duration::from_millis(request.budget_ms),
                &|| check().map_err(|error| error.to_string()),
                &admission,
            )
            .map_err(anyhow::Error::msg)?;
        let mut received_bytes = 0;
        let mut timings = crate::layer_store::Timings::default();
        match ticket {
            Ticket::Shared(result) => ensure!(
                result == chain
                    && self
                        .store
                        .contains_transaction(&chain, config, &mut ancestry, check)?,
                "shared streamed snapshot differs"
            ),
            Ticket::Owner(reservation) => {
                let result = (|| -> anyhow::Result<String> {
                    if self
                        .store
                        .contains_transaction(&chain, config, &mut ancestry, check)?
                    {
                        crate::startup_profile::Operation::new("layer_reused").success(0);
                        return Ok(chain.clone());
                    }
                    let local = self.store.has_blob(blob, size)?;
                    if !local {
                        self.store.check_blob_capacity(size)?;
                    }
                    let ready = json!({
                        "state": if local { "local" } else { "ready" },
                        "size": if local { 0 } else { size },
                        "chain": chain,
                    });
                    Frame::write(&mut *stream, Kind::LayerPrepare, id, &ready)?;
                    let preparation = crate::layer_store::Preparation {
                        parent: parent.as_deref(),
                        diff_id: diff,
                        blob,
                        media_type: media,
                        config,
                    };
                    if local {
                        return self.store.prepare_transaction(
                            preparation,
                            None,
                            &mut ancestry,
                            check,
                        );
                    }
                    crate::startup_profile::Operation::new("stream_reserved_bytes")
                        .success(crate::wire::LAYER_STREAM_RESERVATION as u64);
                    let result = crate::layer_stream::receive(stream, size, |body| {
                        self.store.prepare_transaction(
                            preparation,
                            Some((body, size)),
                            &mut ancestry,
                            check,
                        )
                    });
                    if result.is_ok() {
                        received_bytes = size;
                    }
                    result
                })();
                if result.is_ok() {
                    timings = self.store.take_timings(&chain);
                }
                // Waiters share text diagnostics. Keep the typed cause for the wire reply.
                let _ = reservation.finish(result.as_ref().cloned().map_err(|e| format!("{e:#}")));
                result?;
            }
        }
        check()?;
        Ok(
            json!({"state":"prepared", "chain":chain, "received_bytes":received_bytes, "timings":timings}),
        )
    }

    pub fn owns(&self, id: &str, owner: ConnectionId) -> bool {
        self.transfer(id, owner).is_ok()
    }
    pub fn check_write(
        &self,
        id: &str,
        owner: ConnectionId,
        offset: u64,
        length: usize,
    ) -> anyhow::Result<()> {
        let transfer = self.transfer(id, owner)?;
        let transfer = transfer.lock().unwrap();
        transfer
            .upload
            .as_ref()
            .context("layer upload already consumed")?
            .check_chunk(offset, length)
    }
    pub fn write(
        &self,
        id: &str,
        owner: ConnectionId,
        offset: u64,
        bytes: &[u8],
    ) -> anyhow::Result<Value> {
        self.check_write(id, owner, offset, bytes.len())?;
        let transfer = self.transfer(id, owner)?;
        let mut transfer = transfer.lock().unwrap();
        let scope =
            crate::startup_profile::Scope::start(transfer.profiling, format!("{id}:{offset}"));
        let upload = transfer
            .upload
            .as_mut()
            .context("layer upload already consumed")?;
        let span = crate::startup_profile::Span::new("upload_write", upload.digest(), true);
        let written = upload.append(offset, bytes)?;
        let mut reply = json!({"offset":written});
        span.success(bytes.len() as u64);
        drop(transfer);
        if let Some(report) = scope.finish(true) {
            reply["profile"] = self.save_profile(owner, report);
        }
        Ok(reply)
    }

    pub fn handle(
        &self,
        request: Request,
        owner: ConnectionId,
        deadline: Instant,
        check: impl Fn() -> anyhow::Result<()>,
        publish: impl Fn(&str, &str) -> anyhow::Result<()>,
        withdraw: impl Fn(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<Value> {
        check()?;
        if let Action::ProfileRead { page } = request.operation {
            let mut profiles = self.profiles.lock().unwrap();
            let pages = profiles.get(&owner).context("profile unavailable")?;
            let value = pages.get(page).context("invalid profile page")?.clone();
            if page + 1 == pages.len() {
                profiles.remove(&owner);
            }
            return Ok(value);
        }
        if let Action::Prune { retain_chain } | Action::Remove { retain_chain, .. } =
            &request.operation
        {
            let _exclusive = checked_lock(|| self.maintenance.try_write(), &check)?;
            ensure!(
                self.state.lock().unwrap().leases.is_empty(),
                "layer preparations are pinned"
            );
            // The callback checks active containers and removes ledger visibility
            // before deletion, while new preparations are excluded.
            let remove = match &request.operation {
                Action::Remove { config_digest, .. } => Some(config_digest.as_str()),
                _ => None,
            };
            self.store
                .reclaim(remove, retain_chain.as_deref(), withdraw)?;
            return Ok(json!({"state":if remove.is_some() { "removed" } else { "pruned" }}));
        }
        let _pin = checked_lock(|| self.maintenance.try_read(), &check)?;
        match request.operation {
            Action::Query { blobs } => {
                ensure!(
                    !blobs.is_empty() && blobs.len() <= 66,
                    "invalid layer query length"
                );
                let mut missing = Vec::new();
                let mut pins = BTreeSet::new();
                for blob in blobs {
                    check()?;
                    ensure!(
                        blob.size > 0 && blob.size <= crate::oci::packed::BYTE_LIMIT,
                        "invalid blob size"
                    );
                    if !self.store.has_blob(&blob.digest, blob.size)? {
                        missing.push(blob.digest.clone());
                    }
                    pins.insert(blob.digest);
                }
                self.state.lock().unwrap().leases.insert(
                    owner,
                    Lease {
                        pins,
                        ancestry: Arc::new(Mutex::new(Ancestry::new(self.ancestry_budget.clone()))),
                    },
                );
                Ok(json!({"missing":missing}))
            }
            Action::Begin {
                transfer,
                digest,
                size,
            } => {
                unhex::<16>(&transfer)?;
                ensure!(
                    self.state
                        .lock()
                        .unwrap()
                        .leases
                        .get(&owner)
                        .is_some_and(|lease| lease.pins.contains(&digest)),
                    "layer transfer was not queried"
                );
                ensure!(
                    size > 0 && size <= crate::oci::packed::BYTE_LIMIT,
                    "invalid layer transfer size"
                );
                if self.store.has_blob(&digest, size)? {
                    return Ok(json!({"offset":size}));
                }
                let ticket = self
                    .jobs
                    .acquire(
                        &format!("blob:{digest}"),
                        crate::wire::IMAGE_UPLOAD_LIMIT,
                        deadline,
                        &|| check().map_err(|e| e.to_string()),
                        &admission,
                    )
                    .map_err(anyhow::Error::msg)?;
                let reservation = match ticket {
                    Ticket::Shared(_) => {
                        ensure!(
                            self.store.has_blob(&digest, size)?,
                            "shared blob is missing"
                        );
                        return Ok(json!({"offset":size}));
                    }
                    Ticket::Owner(reservation) => reservation,
                };
                if self.store.has_blob(&digest, size)? {
                    reservation.finish(Ok(digest)).map_err(anyhow::Error::msg)?;
                    return Ok(json!({"offset":size}));
                }
                self.store.check_blob_capacity(size)?;
                let upload = self.store.begin_blob(&digest, size)?;
                let mut state = self.state.lock().unwrap();
                ensure!(
                    state.transfers.len() < 2 && !state.transfers.contains_key(&transfer),
                    "layer transfer capacity is occupied"
                );
                state.transfers.insert(
                    transfer,
                    Arc::new(Mutex::new(Transfer {
                        profiling: crate::startup_profile::enabled(),
                        owner,
                        upload: Some(upload),
                        reservation: Some(reservation),
                    })),
                );
                Ok(json!({"offset":0}))
            }
            Action::Commit { transfer } => {
                let pending = self.transfer(&transfer, owner)?;
                let result = (|| {
                    let mut pending = pending.lock().unwrap();
                    let upload = pending
                        .upload
                        .take()
                        .context("layer upload already consumed")?;
                    let digest = upload.digest().to_owned();
                    self.store.commit_upload(upload, &check)?;
                    pending
                        .reservation
                        .take()
                        .context("missing layer reservation")?
                        .finish(Ok(digest.clone()))
                        .map_err(anyhow::Error::msg)?;
                    Ok(json!({"state":"committed","digest":digest}))
                })();
                self.state.lock().unwrap().transfers.remove(&transfer);
                result
            }
            Action::Abort { transfer } => {
                self.transfer(&transfer, owner)?;
                self.state.lock().unwrap().transfers.remove(&transfer);
                let transaction = self.ancestry(owner);
                checked_lock(|| transaction.try_lock(), &check)?.clear();
                Ok(json!({"state":"aborted"}))
            }
            Action::Install { manifest } => {
                let transaction = self.ancestry(owner);
                let mut ancestry = checked_lock(|| transaction.try_lock(), &check)?;
                let manifest_bytes = self.metadata(&manifest)?;
                let manifest_value: Value = serde_json::from_slice(&manifest_bytes)?;
                ensure!(
                    manifest_value["schemaVersion"] == 2,
                    "invalid OCI manifest version"
                );
                let config = manifest_value["config"]["digest"]
                    .as_str()
                    .context("missing config digest")?;
                let config_bytes = self.metadata(config)?;
                ensure!(
                    manifest_value["config"]["size"].as_u64() == Some(config_bytes.len() as u64),
                    "config size differs"
                );
                let config_value: Value = serde_json::from_slice(&config_bytes)?;
                ensure!(
                    supported_config(&config_value),
                    "invalid OCI platform or rootfs"
                );
                let diffs = config_value["rootfs"]["diff_ids"]
                    .as_array()
                    .context("missing DiffIDs")?;
                let layers = manifest_value["layers"]
                    .as_array()
                    .context("missing layers")?;
                ensure!(
                    !layers.is_empty() && layers.len() <= 64 && layers.len() == diffs.len(),
                    "invalid layer history"
                );
                ancestry.set_enabled(layers.len() > 1);
                let mut expected = None;
                for diff in diffs {
                    expected = Some(crate::layer_store::snapshot_chain(
                        expected.as_deref(),
                        diff.as_str().context("invalid DiffID")?,
                        config,
                    )?);
                }
                let ready = self.store.history_transaction(
                    expected.as_deref().context("empty history")?,
                    config,
                    Some(&mut ancestry),
                    &check,
                )?;
                let mut timings = crate::layer_store::Timings::default();
                let mut parent: Option<String> = None;
                for (layer, diff) in layers.iter().zip(diffs) {
                    check()?;
                    let blob = layer["digest"].as_str().context("invalid blob digest")?;
                    let size = layer["size"].as_u64().context("invalid blob size")?;
                    ensure!(self.store.has_blob(blob, size)?, "layer content is missing");
                    let diff = diff.as_str().context("invalid DiffID")?;
                    let media = layer["mediaType"]
                        .as_str()
                        .context("invalid layer encoding")?;
                    let chain =
                        crate::layer_store::snapshot_chain(parent.as_deref(), diff, config)?;
                    if !ready
                        && !self.store.contains_transaction(
                            &chain,
                            config,
                            &mut ancestry,
                            &check,
                        )?
                    {
                        match self
                            .jobs
                            .acquire(
                                &format!("snapshot:{chain}"),
                                crate::wire::LAYER_STREAM_RESERVATION,
                                deadline,
                                &|| check().map_err(|e| e.to_string()),
                                &admission,
                            )
                            .map_err(anyhow::Error::msg)?
                        {
                            Ticket::Shared(_) => ensure!(
                                self.store.contains_transaction(
                                    &chain,
                                    config,
                                    &mut ancestry,
                                    &check
                                )?,
                                "shared snapshot is missing"
                            ),
                            Ticket::Owner(reservation) => {
                                let result = self
                                    .store
                                    .prepare_transaction(
                                        crate::layer_store::Preparation {
                                            parent: parent.as_deref(),
                                            diff_id: diff,
                                            blob,
                                            media_type: media,
                                            config,
                                        },
                                        None,
                                        &mut ancestry,
                                        &check,
                                    )
                                    .map_err(|e| format!("{e:#}"));
                                if result.is_ok() {
                                    timings.add(self.store.take_timings(&chain));
                                }
                                reservation.finish(result).map_err(anyhow::Error::msg)?;
                            }
                        }
                    }
                    parent = Some(chain);
                }
                let chain = parent.context("empty image history")?;
                check()?;
                let _publish = checked_lock(|| self.publication.try_lock(), &check)?;
                crate::layer_views::publish(&self.store, &chain)?;
                self.store.bind_transaction(
                    config,
                    &manifest,
                    &chain,
                    Some(&mut ancestry),
                    &check,
                )?;
                publish(config, &chain)?;
                ancestry.clear();
                self.state.lock().unwrap().leases.remove(&owner);
                Ok(
                    json!({"state":"installed","config_digest":config,"chain":chain,"timings":timings}),
                )
            }
            Action::Remove { .. } | Action::Prune { .. } | Action::ProfileRead { .. } => {
                unreachable!()
            }
        }
    }
    fn metadata(&self, digest: &str) -> anyhow::Result<Vec<u8>> {
        let mut file = File::open(self.store.blob(digest)?)?;
        ensure!(
            file.metadata()?.len() <= 64 * 1024,
            "OCI metadata exceeds bound"
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        ensure!(
            format!("sha256:{}", hex(&Sha256::digest(&bytes))) == digest,
            "OCI metadata digest differs"
        );
        Ok(bytes)
    }
}

fn admission() -> usize {
    // Core remains responsible for dynamic memory. Reduce new work when guest
    // headroom is small; never relax existing Core admission or container caps.
    let available = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("MemAvailable:")
                    .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
            })
        });
    if available.is_some_and(|kib| kib >= 256 * 1024) {
        2
    } else {
        1
    }
}
