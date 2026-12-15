use serde_json::{Value, json};

use super::{Owner, Rejected, Removal, archive::ImageTimestamp, discovery, image_time};

pub(super) struct Filters {
    labels: Vec<String>,
    excluded: Vec<String>,
    until: Option<ImageTimestamp>,
}

impl Filters {
    pub(super) fn parse(encoded: Option<&String>) -> Result<Self, Rejected> {
        let mut fields = discovery::parse_filters(encoded)?;
        if fields.values().any(Vec::is_empty) {
            return Err(Rejected::bad("empty Docker prune filter"));
        }
        let labels = fields.remove("label").unwrap_or_default();
        let excluded = fields.remove("label!").unwrap_or_default();
        let until = fields.remove("until").unwrap_or_default();
        if !fields.is_empty() || until.len() > 1 {
            return Err(Rejected::bad("unsupported Docker prune filter"));
        }
        Ok(Self {
            labels,
            excluded,
            until: image_time::until(&until)?,
        })
    }

    fn matches(&self, labels: &Value, created: Option<ImageTimestamp>) -> bool {
        // Old network records have no timestamp. Never guess their age.
        self.until
            .map_or(true, |cutoff| created.is_some_and(|time| time < cutoff))
            && discovery::image_labels_match(&self.labels, &self.excluded, labels)
    }
}

impl Owner {
    pub(super) fn prune_containers(&self, filters: &Filters) -> Result<Value, Rejected> {
        let candidates = {
            let ledger = self.ledger.lock().unwrap();
            if ledger.closing || ledger.poisoned {
                return Err(Rejected(409, "native OCI state is unresolved".into()));
            }
            ledger
                .active
                .iter()
                .filter(|item| {
                    let container = &item.container;
                    let created = container.created;
                    matches!(item.state().status(), "created" | "exited")
                        && filters.matches(
                            &container.config["Labels"],
                            Some((created.as_secs() as i64, created.subsec_nanos())),
                        )
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut deleted = Vec::new();
        let mut reclaimed = 0u64;
        for item in candidates {
            if let Some(bytes) = self.remove_container(&item, Removal::Prune)? {
                reclaimed = reclaimed
                    .checked_add(bytes)
                    .ok_or_else(|| Rejected::internal("writable layer size overflow"))?;
                deleted.push(item.container.id.clone());
            }
        }
        Ok(json!({"ContainersDeleted":deleted,"SpaceReclaimed":reclaimed}))
    }

    pub(super) fn prune_networks(&self, filters: &Filters) -> Result<Value, Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(
                409,
                "private bridges are draining or unresolved".into(),
            ));
        }
        let mut deleted = Vec::new();
        // The built-in bridge is outside this collection. Iterate backwards so
        // deletion cannot shift an index we have yet to inspect.
        for index in (0..ledger.networks.len()).rev() {
            let network = &ledger.networks[index];
            if network.overlay.is_some() || !filters.matches(&network.labels, network.created) {
                continue;
            }
            let name = network.name.clone();
            if self.remove_network_at(&mut ledger, index)? {
                deleted.push(name);
            }
        }
        Ok(json!({"NetworksDeleted":deleted}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_rejects_bad_filters_and_protects_unknown_creation_times() {
        for invalid in [
            r#"{"all":["true"]}"#,
            r#"{"label":[]}"#,
            r#"{"until":["bad"]}"#,
        ] {
            assert!(Filters::parse(Some(&invalid.into())).is_err());
        }
        let raw = r#"{"label":{"team=a":true},"label!":["keep"],"until":["1700000000"]}"#.into();
        let filters = Filters::parse(Some(&raw)).unwrap();
        let labels = json!({"team":"a"});
        assert!(filters.matches(&labels, Some((1, 0))));
        assert!(!filters.matches(&labels, None));
        assert!(!filters.matches(&labels, Some((1700000000, 0))));
        assert!(!filters.matches(&json!({"team":"a","keep":"1"}), Some((1, 0))));
    }
}
