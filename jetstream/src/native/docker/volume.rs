use std::time::Duration;

use conjet_launch_service::handshake::{hex, random};
use conjet_launch_service::spec::{mount_paths_overlap, valid_volume_target, VolumeMount};
use conjet_launch_service::volume_disk::{encode_labels, valid_name, VolumeLabels};
use conjet_launch_service::wire::{Kind, WireError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{client, request, Ledger, Owner, Rejected};

const ANONYMOUS_LABEL: &str = "com.docker.volume.anonymous";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mounted {
    pub mount: VolumeMount,
    pub anonymous: bool,
}

impl Mounted {
    pub(super) fn valid_inherited(&self) -> bool {
        valid_name(&self.mount.name)
            && !super::build_api::private_cache_name(&self.mount.name)
            && self.mount.inode != 0
            && valid_volume_target(&self.mount.target)
            && self.mount.docker_copy_up == Some(false)
    }
}

pub(super) fn source(value: &Value) -> Result<Option<(&str, bool)>, Rejected> {
    if value.is_null() || value.as_array().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    let Some([source]) = value.as_array().map(Vec::as_slice) else {
        return Err(Rejected::bad("VolumesFrom requires one source container"));
    };
    let source = source
        .as_str()
        .ok_or_else(|| Rejected::bad("invalid VolumesFrom source container"))?;
    let (reference, mode) = source.split_once(':').unwrap_or((source, "rw"));
    let reference = reference.strip_prefix('/').unwrap_or(reference);
    if !request::name(reference) || !matches!(mode, "ro" | "rw") {
        return Err(Rejected::bad(
            "invalid VolumesFrom container or access mode",
        ));
    }
    Ok(Some((reference, mode == "ro")))
}

pub(super) fn inherit(
    ledger: &Ledger,
    (reference, read_only): (&str, bool),
) -> Result<Vec<Mounted>, Rejected> {
    let source = ledger
        .active
        .iter()
        .find(|item| {
            let container = &item.container;
            reference == container.id
                || reference == &container.id[..12]
                || reference == container.name().as_str()
        })
        .ok_or_else(|| Rejected::bad("VolumesFrom source container was not found"))?;
    let source = &source.container;
    if source.buildkit_worker
        || source.bind.is_some()
        || source.spec["tmpfs"]
            .as_array()
            .is_some_and(|mounts| !mounts.is_empty())
    {
        return Err(Rejected::bad(
            "VolumesFrom supports ordinary native volumes only",
        ));
    }
    let mut volumes = source.volumes.clone();
    for volume in &mut volumes {
        volume.mount.read_only |= read_only;
        volume.mount.docker_copy_up = Some(false);
    }
    Ok(volumes)
}

pub(super) fn set_spec(spec: &mut Value, volumes: &[Mounted]) {
    if let Some((first, remaining)) = volumes.split_first() {
        spec["volume"] = json!(first.mount);
        if !remaining.is_empty() {
            spec["volumes"] = remaining.iter().map(|v| json!(v.mount)).collect();
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Mount<'a> {
    pub name: Option<&'a str>,
    pub target: &'a str,
    pub read_only: bool,
    pub copy_up: bool,
}

pub(super) fn requested(config: &Value) -> Result<Vec<Mount<'_>>, Rejected> {
    let host = &config["HostConfig"];
    let entries = |key: &str| match &host[key] {
        Value::Null => Ok(&[][..]),
        Value::Array(items) => Ok(items.as_slice()),
        _ => Err(Rejected::bad(format!("{key} must be an array"))),
    };
    let binds = entries("Binds")?;
    let mounts = entries("Mounts")?;
    if binds.len() + mounts.len() > VolumeMount::MAX_MOUNTS {
        return Err(Rejected::bad(format!(
            "at most {} native volumes are supported",
            VolumeMount::MAX_MOUNTS
        )));
    }
    let mut result: Vec<Mount<'_>> = Vec::with_capacity(binds.len() + mounts.len());
    for mount in binds
        .iter()
        .map(named_bind)
        .chain(mounts.iter().map(long_mount))
    {
        let mount = mount?;
        if result
            .iter()
            .any(|prior| mount_paths_overlap(prior.target, mount.target))
        {
            return Err(Rejected::bad("native volume mount targets overlap"));
        }
        // The anonymous volume's persisted identity is the container ID.
        if mount.name.is_none() && result.iter().any(|prior| prior.name.is_none()) {
            return Err(Rejected::bad("only one anonymous volume is supported"));
        }
        result.push(mount);
    }
    Ok(result)
}

fn long_mount(mount: &Value) -> Result<Mount<'_>, Rejected> {
    let mount = request::object(mount, "Docker mount")?
        .ok_or_else(|| Rejected::bad("invalid Docker mount"))?;
    for key in mount.keys() {
        if !["Type", "Source", "Target", "ReadOnly", "VolumeOptions"].contains(&key.as_str()) {
            return Err(Rejected::bad(format!(
                "unsupported native mount option {key}"
            )));
        }
    }
    let naming = |field: &str| mount.get(field).and_then(Value::as_str);
    if naming("Type") != Some("volume") {
        return Err(Rejected::bad("require a Docker volume mount"));
    }
    let target = naming("Target")
        .filter(|target| valid_volume_target(target))
        .ok_or_else(|| Rejected::bad("unsupported native volume target"))?;
    let name = match mount.get("Source") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) if name.is_empty() => None,
        Some(Value::String(name)) if valid_name(name) => Some(name.as_str()),
        _ => return Err(Rejected::bad("invalid native volume name")),
    };
    let read_only = mount.get("ReadOnly").map_or(Ok(false), |flag| {
        flag.as_bool()
            .ok_or_else(|| Rejected::bad("invalid native volume ReadOnly flag"))
    })?;
    let mut copy_up = true;
    if let Some(options) = mount.get("VolumeOptions") {
        if let Some(options) = request::object(options, "Docker VolumeOptions")? {
            if options
                .iter()
                .any(|(key, value)| key != "NoCopy" || !value.is_boolean())
            {
                return Err(Rejected::bad("unsupported native VolumeOptions"));
            }
            copy_up = options.get("NoCopy").and_then(Value::as_bool) != Some(true);
        }
    }
    Ok(Mount {
        name,
        target,
        read_only,
        copy_up,
    })
}

fn named_bind(binding: &Value) -> Result<Mount<'_>, Rejected> {
    let invalid = || Rejected::bad("HostConfig Binds requires a named volume and supported target");
    let mut parts = binding.as_str().ok_or_else(invalid)?.split(':');
    let name = parts
        .next()
        .filter(|name| valid_name(name))
        .ok_or_else(invalid)?;
    let target = parts
        .next()
        .filter(|target| valid_volume_target(target))
        .ok_or_else(invalid)?;
    let read_only = match parts.next() {
        None | Some("rw") => false,
        Some("ro") => true,
        _ => return Err(invalid()),
    };
    if parts.next().is_some() {
        return Err(invalid());
    }
    Ok(Mount {
        name: Some(name),
        target,
        read_only,
        copy_up: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_volume_source_accepts_one_owned_container_and_explicit_access() {
        assert_eq!(source(&Value::Null).unwrap(), None);
        assert_eq!(source(&json!([])).unwrap(), None);
        assert_eq!(source(&json!(["owned"])).unwrap(), Some(("owned", false)));
        assert_eq!(
            source(&json!(["/owned:ro"])).unwrap(),
            Some(("owned", true))
        );
        for invalid in [
            json!(["../owned"]),
            json!(["owned:ro:rw"]),
            json!(["owned:shared"]),
            json!(["owned", "second"]),
            json!("owned"),
        ] {
            assert!(source(&invalid).is_err());
        }
    }

    #[test]
    fn short_mount_syntax_keeps_host_paths_and_flags_out() {
        assert_eq!(
            named_bind(&json!("owned:/data:ro")).unwrap(),
            Mount {
                name: Some("owned"),
                target: "/data",
                read_only: true,
                copy_up: true
            }
        );
        for input in [
            "/host/path:/data",
            "../relative:/data",
            "owned:/etc",
            "owned:/data:rw,z",
            "owned:/data:ro:rw",
        ] {
            assert!(named_bind(&json!(input)).is_err(), "{input}");
        }
    }

    #[test]
    fn mixed_volume_encodings_keep_target_mode_and_copy_policy_per_mount() {
        let config = json!({"HostConfig": {
            "Binds": ["first:/app/first:rw", "second:/app/second:ro"],
            "Mounts": [
                {"Type":"volume","Source":"third","Target":"/app/third",
                 "ReadOnly":true,"VolumeOptions":{"NoCopy":true}},
                {"Type":"volume","Source":"first","Target":"/mirror"}
            ]
        }});
        let mounts = requested(&config).unwrap();
        assert_eq!(
            mounts
                .iter()
                .map(|m| (m.name, m.target, m.read_only, m.copy_up))
                .collect::<Vec<_>>(),
            [
                (Some("first"), "/app/first", false, true),
                (Some("second"), "/app/second", true, true),
                (Some("third"), "/app/third", true, false),
                (Some("first"), "/mirror", false, true),
            ]
        );
    }

    #[test]
    fn volume_requests_check_all_entries_before_resolving_any_mounts() {
        let mounts = (0..VolumeMount::MAX_MOUNTS)
            .map(|i| format!("v{i}:/root/dir{i}"))
            .collect::<Vec<_>>();
        let mut config = json!({"HostConfig":{"Binds":mounts}});
        assert_eq!(requested(&config).unwrap().len(), VolumeMount::MAX_MOUNTS);
        config["HostConfig"]["Mounts"] = json!([{"Type":"volume","Target":"/other"}]);
        assert!(requested(&config).is_err());
        for target in ["/app/data", "/app/data/child", "/app", "/etc/hosts"] {
            let config = json!({"HostConfig":{
                "Binds":["first:/app/data"],
                "Mounts":[{"Type":"volume","Source":"second","Target":target}]
            }});
            assert!(requested(&config).is_err(), "{target}");
        }
        for bad in [
            json!({"Binds":["first:/a","second:/b:invalid"]}),
            json!({"Binds":["first:/a"],"Mounts":{}}),
            json!({"Mounts":[{"Type":"volume","Target":"/a"},{"Type":"volume","Target":"/b"}]}),
            json!({"Binds":["first:/a"],"Mounts":[{"Type":"volume","Source":"../bad","Target":"/b"}]}),
        ] {
            assert!(requested(&json!({"HostConfig":bad})).is_err(), "{bad}");
        }
    }

    #[test]
    fn prune_filters_default_to_anonymous_and_validate_all() {
        let parse = |value: Value| prune_filters(Some(&value.to_string()));
        let filters = parse(json!({
            "all": [], "label": ["project=fixture"], "label!": ["keep"],
        }))
        .unwrap();
        assert_eq!(filters.included, ["project=fixture", ANONYMOUS_LABEL]);
        assert_eq!(filters.excluded.unwrap(), ["keep"]);
        let all = parse(json!({"all": ["true", "true"]})).unwrap();
        assert!(all.matches(&json!({})));
        let excluded = parse(json!({"all": ["true"], "label!": []})).unwrap();
        assert!(!excluded.matches(&json!({})));
        assert!(parse(json!({"all": ["true", "false"]})).is_err());
        assert!(parse(json!({"name": ["unrecognized"]})).is_err());
    }

    #[test]
    fn volume_description_matches_nullable_fields_and_formats_creation_time() {
        let info = json!({
            "labels": {"project": "fixture"},
            "created_unix_seconds": 1_700_000_000,
        });
        let description = describe("owned", &info).unwrap();
        assert_eq!(description["CreatedAt"], "2023-11-14T22:13:20.000000000Z");
        assert_eq!(description["Options"], Value::Null);
        assert_eq!(description["Labels"], info["labels"]);
        assert!(description.get("Status").is_none());
        let old = describe("owned", &json!({"labels": {}})).unwrap();
        assert!(old.get("CreatedAt").is_none());
    }
}

pub(super) fn ask(owner: &Owner, action: &str, name: Option<&str>) -> Result<Value, Rejected> {
    let mut operation = json!({"action":action});
    if let Some(name) = name {
        if !valid_name(name) {
            return Err(Rejected::bad("invalid native volume name"));
        }
        operation["name"] = json!(name);
    }
    exchange(owner, operation)
}

pub(super) fn remove_layer(owner: &Owner, id: &str, measure: bool) -> Result<u64, Rejected> {
    let mut operation = json!({"action":"remove_layer","id":id});
    if measure {
        operation["measure"] = json!(true);
    }
    let reply = exchange(owner, operation)?;
    if reply["removed"] != true {
        return Err(Rejected::internal(
            "native workload layer removal was not confirmed",
        ));
    }
    if measure {
        reply["bytes"]
            .as_u64()
            .ok_or_else(|| Rejected::internal("missing writable layer size"))
    } else {
        Ok(0)
    }
}

fn exchange(owner: &Owner, operation: Value) -> Result<Value, Rejected> {
    // Removing a worker cache waits for the full recursive unlink and the
    // guest directory fsync. Keep that acknowledgement within a distinct
    // bounded budget so a large cache is not mistaken for lost ownership.
    let budget_ms = if matches!(
        operation["action"].as_str(),
        Some("remove" | "remove_layer")
    ) {
        15_000
    } else {
        1_500
    };
    let (directory, identity, key, boot) = {
        let native = owner.native.lock().unwrap();
        (
            native.peer_directory.clone(),
            native.identity.clone(),
            native.key,
            native.boot.clone(),
        )
    };
    let mut peer = client::Connection::open(&directory, &identity, &key).map_err(|error| {
        Rejected::internal(format!("native volume channel unavailable ({error})"))
    })?;
    if peer.boot != boot {
        return Err(Rejected::internal("native volume generation changed"));
    }
    match peer.exchange(
        Kind::Volume,
        Kind::Volume,
        &json!({
            "boot_id":boot,"budget_ms":budget_ms,"operation":operation,
        }),
        Duration::from_millis(budget_ms + 500),
    ) {
        Ok(value) => Ok(value),
        Err(WireError::PeerError(code)) => Err(match code.as_str() {
            "not_found" => Rejected(404, "native volume was not found".into()),
            "in_use" => Rejected(409, "native volume is in use".into()),
            "capacity" => Rejected(409, "native volume capacity exhausted".into()),
            "unsupported_option" => Rejected(501, "native volume disk is not configured".into()),
            "malformed" => Rejected::bad("invalid native volume request"),
            _ => Rejected::internal(format!("native volume operation failed ({code})")),
        }),
        Err(error) => Err(Rejected::internal(format!(
            "native volume outcome is unknown ({error})"
        ))),
    }
}

fn describe(name: &str, info: &Value) -> Result<Value, Rejected> {
    let mut description = json!({
        "Name": name, "Driver": "local", "Mountpoint": guest_path(name), "Scope": "local",
        "Options": null, "Labels": info["labels"]
    });
    if let Some(created) = info.get("created_unix_seconds") {
        let seconds = created
            .as_i64()
            .filter(|seconds| *seconds >= 0)
            .ok_or_else(|| Rejected::internal("invalid native volume creation time"))?;
        description["CreatedAt"] = json!(super::events::format_time(seconds, 0)?);
    }
    Ok(description)
}

pub(super) fn inspect(owner: &Owner, name: &str) -> Result<Value, Rejected> {
    let info = ask(owner, "inspect", Some(name))?;
    describe(name, &info)
}

fn guest_path(name: &str) -> String {
    format!("/run/conjet/volume-disk/volumes/{name}")
}

pub(super) fn list(owner: &Owner, filters: &super::discovery::Filters) -> Result<Value, Rejected> {
    list_with_ledger(owner, filters, &owner.ledger.lock().unwrap())
}

fn list_with_ledger(
    owner: &Owner,
    filters: &super::discovery::Filters,
    ledger: &Ledger,
) -> Result<Value, Rejected> {
    let names = exchange(owner, json!({"action":"list","details":true}))?;
    let volumes = names["volumes"]
        .as_array()
        .ok_or_else(|| Rejected::internal("invalid native volume inventory"))?
        .iter()
        .map(|info| {
            info["name"]
                .as_str()
                .filter(|name| valid_name(name))
                .map(|name| (name, info))
                .ok_or_else(|| Rejected::internal("invalid native volume inventory name"))
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|(name, info)| {
            !super::build_api::private_cache_name(name)
                && filters.matches_volume(name, &info["labels"], ledger.references_volume(name))
        })
        .map(|(name, info)| describe(name, info))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"Volumes":volumes,"Warnings":null}))
}

struct PruneFilters {
    included: Vec<String>,
    excluded: Option<Vec<String>>,
}

impl PruneFilters {
    fn matches(&self, labels: &Value) -> bool {
        use super::discovery::labels_match;

        labels_match(&self.included, labels)
            && !self
                .excluded
                .as_ref()
                .is_some_and(|filters| labels_match(filters, labels))
    }
}

fn prune_filters(encoded: Option<&String>) -> Result<PruneFilters, Rejected> {
    let mut filters = super::discovery::parse_filters(encoded)?;
    let mut all_values = filters.remove("all").unwrap_or_default();
    all_values.sort_unstable();
    all_values.dedup();
    let all = match all_values.as_slice() {
        [] => false,
        [value] => match value.as_str() {
            "1" | "t" | "T" | "true" | "TRUE" | "True" => true,
            "0" | "f" | "F" | "false" | "FALSE" | "False" => false,
            _ => return Err(Rejected::bad("invalid volume prune all filter")),
        },
        _ => return Err(Rejected::bad("invalid volume prune all filter")),
    };
    let mut labels = filters.remove("label").unwrap_or_default();
    if !all {
        labels.push(ANONYMOUS_LABEL.into());
    }
    let excluded = filters.remove("label!");
    if !filters.is_empty() {
        return Err(Rejected::bad("unsupported volume prune filter"));
    }
    Ok(PruneFilters {
        included: labels,
        excluded,
    })
}

pub(super) fn prune(owner: &Owner, encoded: Option<&String>) -> Result<Value, Rejected> {
    let _prune = owner
        .volume_prune
        .try_lock()
        .map_err(|_| Rejected(409, "a volume prune operation is already running".into()))?;
    let filters = prune_filters(encoded)?;

    // Serialize selection and deletion with public volume operations and mounts.
    let ledger = owner.ledger.lock().unwrap();
    let listed = list_with_ledger(owner, &super::discovery::Filters::default(), &ledger)?;
    let mut deleted = Vec::new();
    let mut bytes = 0u64;
    for volume in listed["Volumes"].as_array().expect("native volume list") {
        if !filters.matches(&volume["Labels"]) {
            continue;
        }
        let name = volume["Name"]
            .as_str()
            .expect("validated native volume name");
        match owner.remove_volume_storage(&ledger, name, true) {
            Ok(reclaimed) => {
                bytes = bytes
                    .checked_add(reclaimed)
                    .ok_or_else(|| Rejected::internal("native volume size overflow"))?;
                deleted.push(name);
            }
            Err(Rejected(404 | 409, _)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!({"VolumesDeleted": deleted, "SpaceReclaimed": bytes}))
}

pub(super) fn remove_measured(owner: &Owner, name: &str) -> Result<u64, Rejected> {
    let result = exchange(owner, json!({"action":"remove","name":name,"measure":true}))?;
    result["bytes"]
        .as_u64()
        .filter(|_| result["removed"] == true)
        .ok_or_else(|| Rejected::internal("native volume removal size was not confirmed"))
}

pub(super) fn create(owner: &Owner, body: &Value) -> Result<Value, Rejected> {
    let data = request::object(body, "Docker volume request")?
        .ok_or_else(|| Rejected::bad("invalid Docker volume request"))?;
    request::options(data, &["Name", "Driver", "Labels"], "volume ")?;
    if !body["Driver"].is_null() && body["Driver"] != "" && body["Driver"] != "local" {
        return Err(Rejected::bad(
            "only the native local volume driver is supported",
        ));
    }
    let anonymous = body["Name"].is_null() || body["Name"] == "";
    let name = if anonymous {
        hex(&random::<32>().map_err(|_| Rejected::internal("cannot allocate a volume name"))?)
    } else {
        body["Name"]
            .as_str()
            .filter(|name| valid_name(name))
            .ok_or_else(|| Rejected::bad("invalid native volume name"))?
            .to_owned()
    };
    if super::build_api::private_cache_name(&name) {
        return Err(Rejected::bad("reserved default BuildKit cache name"));
    }
    let mut labels: VolumeLabels = if body["Labels"].is_null() {
        VolumeLabels::new()
    } else {
        serde_json::from_value(body["Labels"].clone())
            .map_err(|_| Rejected::bad("invalid native volume labels"))?
    };
    if anonymous {
        labels.insert(ANONYMOUS_LABEL.into(), String::new());
    }
    let _ledger = owner.ledger.lock().unwrap();
    describe(&name, &create_with_labels(owner, &name, &labels)?)
}

pub(super) fn create_anonymous_mount(owner: &Owner, name: &str) -> Result<Value, Rejected> {
    let labels = VolumeLabels::from([(ANONYMOUS_LABEL.into(), String::new())]);
    create_with_labels(owner, name, &labels)
}

fn create_with_labels(owner: &Owner, name: &str, labels: &VolumeLabels) -> Result<Value, Rejected> {
    encode_labels(labels).map_err(|error| Rejected::bad(error.to_string()))?;
    exchange(
        owner,
        json!({"action":"create","name":name,"labels":labels}),
    )
}

pub(super) fn mount_metadata(volume: &VolumeMount) -> Value {
    json!({"Type":"volume","Name":volume.name,"Source":guest_path(&volume.name),
           "Destination":volume.target,"Driver":"local","RW":!volume.read_only,
           "Mode":if volume.read_only {"ro"} else {"rw"},"Propagation":""})
}
