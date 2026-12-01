use std::collections::BTreeMap;

use regex::Regex;
use serde_json::Value;

use super::Rejected;

#[derive(Default)]
pub(super) struct Filters {
    names: Vec<String>,
    labels: Vec<String>,
    statuses: Vec<String>,
    ids: Vec<String>,
    volume_drivers: Vec<String>,
    volume_name_patterns: Vec<Regex>,
    dangling: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Volumes,
    Containers,
    Networks,
}

impl Filters {
    pub(super) fn parse(encoded: Option<&String>) -> Result<Self, Rejected> {
        Self::parse_for(encoded, Scope::Volumes)
    }

    pub(super) fn containers(encoded: Option<&String>) -> Result<Self, Rejected> {
        Self::parse_for(encoded, Scope::Containers)
    }

    pub(super) fn networks(encoded: Option<&String>) -> Result<Self, Rejected> {
        Self::parse_for(encoded, Scope::Networks)
    }

    fn parse_for(encoded: Option<&String>, scope: Scope) -> Result<Self, Rejected> {
        let mut result = Self::default();
        for (key, values) in parse_filters(encoded)? {
            match key.as_str() {
                "name" => {
                    if scope == Scope::Volumes {
                        result.volume_name_patterns = values
                            .iter()
                            .filter_map(|name| {
                                regex::RegexBuilder::new(name)
                                    .size_limit(1 << 20)
                                    .build()
                                    .ok()
                            })
                            .collect();
                    }
                    result.names = values;
                }

                "label" => result.labels = values,
                "driver" if scope == Scope::Volumes => result.volume_drivers = values,
                "dangling" if scope == Scope::Volumes => {
                    result.dangling =
                        Some(boolean_filter(&values).ok_or_else(|| {
                            Rejected::bad("invalid Docker volume dangling filter")
                        })?);
                }
                "id" if scope == Scope::Networks => result.ids = values,
                "status" if scope == Scope::Containers => {
                    if values.iter().any(|status| {
                        !matches!(
                            status.as_str(),
                            "created"
                                | "restarting"
                                | "running"
                                | "removing"
                                | "paused"
                                | "exited"
                                | "dead"
                        )
                    }) {
                        return Err(Rejected::bad("invalid Docker container status filter"));
                    }
                    result.statuses = values;
                }
                _ => {
                    return Err(Rejected::bad(format!(
                        "unsupported Docker discovery filter {key}"
                    )))
                }
            }
        }
        Ok(result)
    }

    pub(super) fn matches_container_status(&self, status: &str, all: bool) -> bool {
        if self.statuses.is_empty() {
            all || matches!(status, "running" | "paused" | "restarting")
        } else {
            self.statuses.iter().any(|filter| filter == status)
        }
    }

    pub(super) fn matches_network(&self, name: &str, id: &str, labels: &Value) -> bool {
        (self.ids.is_empty() || self.ids.iter().any(|filter| id.starts_with(filter)))
            && self.matches(name, labels)
    }

    pub(super) fn matches_volume(&self, name: &str, labels: &Value, referenced: bool) -> bool {
        (self.volume_drivers.is_empty()
            || self.volume_drivers.iter().any(|driver| driver == "local"))
            && self.dangling.is_none_or(|dangling| dangling != referenced)
            && (self.names.is_empty()
                || self.names.iter().any(|value| value == name)
                || self
                    .volume_name_patterns
                    .iter()
                    .any(|pattern| pattern.is_match(name)))
            && labels_match(&self.labels, labels)
    }

    pub(super) fn matches(&self, name: &str, labels: &Value) -> bool {
        (self.names.is_empty()
            || self
                .names
                .iter()
                .any(|filter| filter.trim_start_matches('/') == name))
            && labels_match(&self.labels, labels)
    }
}

pub(super) fn boolean_filter(values: &[String]) -> Option<bool> {
    let yes = values
        .iter()
        .any(|value| matches!(value.as_str(), "1" | "true"));
    let no = values
        .iter()
        .any(|value| matches!(value.as_str(), "0" | "false"));
    (yes != no).then_some(yes)
}

pub(super) fn parse_filters(
    encoded: Option<&String>,
) -> Result<BTreeMap<String, Vec<String>>, Rejected> {
    let Some(encoded) = encoded else {
        return Ok(BTreeMap::new());
    };
    let raw: Value =
        serde_json::from_str(encoded).map_err(|_| Rejected::bad("invalid Docker filters"))?;
    let raw = raw
        .as_object()
        .ok_or_else(|| Rejected::bad("invalid Docker filters"))?;
    let mut result = BTreeMap::new();
    for (key, value) in raw {
        let values: Vec<&str> = if let Some(values) = value.as_array() {
            values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| Rejected::bad("invalid Docker filter value"))
                })
                .collect::<Result<_, _>>()?
        } else if let Some(values) = value.as_object() {
            if values.values().any(|value| value.as_bool() != Some(true)) {
                return Err(Rejected::bad("invalid Docker filter set"));
            }
            values.keys().map(String::as_str).collect()
        } else {
            return Err(Rejected::bad("invalid Docker filter set"));
        };
        if values.len() > 16
            || values
                .iter()
                .any(|value| value.is_empty() || value.len() > 256 || value.starts_with('='))
        {
            return Err(Rejected::bad("Docker filter exceeds the supported scope"));
        }
        result.insert(key.clone(), values.into_iter().map(str::to_owned).collect());
    }
    Ok(result)
}

pub(super) fn image_reference_match(pattern: &str, reference: &str) -> bool {
    let pattern = super::image::Tags::familiar(pattern);
    let reference = super::image::Tags::familiar(reference);
    let matched = |reference: &str| {
        let Ok(pattern) = std::ffi::CString::new(pattern) else {
            return false;
        };
        let Ok(reference) = std::ffi::CString::new(reference) else {
            return false;
        };
        unsafe { libc::fnmatch(pattern.as_ptr(), reference.as_ptr(), libc::FNM_PATHNAME) == 0 }
    };
    if matched(reference) {
        return true;
    }
    let last = pattern.rsplit('/').next().unwrap_or_default();
    if last.contains([':', '@']) {
        return false;
    }
    let name = reference
        .split_once('@')
        .map(|(name, _)| name)
        .or_else(|| reference.rsplit_once(':').map(|(name, _)| name));
    name.is_some_and(matched)
}

pub(super) fn labels_match(filters: &[String], labels: &Value) -> bool {
    filters.iter().all(|filter| {
        let (key, expected) = label_filter(filter);
        label_matches(labels, key, expected)
    })
}

fn label_filter(filter: &str) -> (&str, Option<&str>) {
    filter
        .split_once('=')
        .map_or((filter, None), |(key, value)| (key, Some(value)))
}

fn label_matches(labels: &Value, key: &str, expected: Option<&str>) -> bool {
    labels
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|value| expected.map_or(true, |expected| value == expected))
}

pub(super) fn image_labels_match(required: &[String], excluded: &[String], labels: &Value) -> bool {
    required
        .iter()
        .map(|filter| (filter, false))
        .chain(excluded.iter().map(|filter| (filter, true)))
        .all(|(filter, negate)| {
            let (key, value) = label_filter(filter);
            match key.strip_suffix('!') {
                Some(key) => label_matches(labels, key, value) == negate,
                None => label_matches(labels, key, value) != negate,
            }
        })
}

pub(super) fn image_is_dangling(image: &Value) -> bool {
    image["RepoTags"].as_array().is_none_or(Vec::is_empty)
        && image["RepoDigests"].as_array().is_none_or(|digests| {
            // These internal references locate retained local content. A
            // real repository digest still names the image without a tag.
            digests.iter().all(|digest| {
                digest
                    .as_str()
                    .and_then(|digest| digest.split_once('@'))
                    .is_some_and(|(repo, _)| repo == super::archive::LOCAL)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn local_volume_driver_and_reference_filters_compose_with_labels() {
        let parse = |value: Value| Filters::parse(Some(&value.to_string()));
        let labels = json!({"fixture":"yes"});
        let dangling = parse(
            json!({"driver":["elsewhere","local"],"dangling":["1","true"],
                                    "label":["fixture=yes"]}),
        )
        .unwrap();
        assert!(dangling.matches_volume("volume", &labels, false));
        assert!(!dangling.matches_volume("volume", &labels, true));
        assert!(!dangling.matches_volume("volume", &json!({}), false));
        let referenced = parse(json!({"dangling":{"false":true}})).unwrap();
        assert!(referenced.matches_volume("volume", &labels, true));
        assert!(!referenced.matches_volume("volume", &labels, false));
        let foreign = parse(json!({"driver":["foreign"]})).unwrap();
        assert!(!foreign.matches_volume("volume", &labels, true));
        for values in [json!([]), json!(["maybe"]), json!(["1", "false"])] {
            assert!(parse(json!({"dangling":values})).is_err());
        }
    }

    #[test]
    fn volume_names_accept_exact_values_and_unanchored_patterns() {
        let parse = |value: Value| Filters::parse(Some(&value.to_string())).unwrap();
        let labels = json!({});
        let pattern = parse(json!({"name":["^fixture-[a-z]+$", "middle", "["]}));
        assert!(pattern.matches_volume("fixture-one", &labels, false));
        assert!(pattern.matches_volume("in-middle-of-name", &labels, false));
        assert!(!pattern.matches_volume("fixture-one-2", &labels, false));
        let exact = parse(json!({"name":["literal.1", "["]}));
        assert!(exact.matches_volume("literal.1", &labels, false));
        assert!(!exact.matches_volume("other", &labels, false));
    }

    #[test]
    fn exact_labels_and_names_are_project_scoped() {
        let query = json!({"name":{"shared":true},"label":["project=alpha","service"]}).to_string();
        let filters = Filters::parse(Some(&query)).unwrap();
        assert!(filters.matches("shared", &json!({"project":"alpha","service":"app"})));
        assert!(!filters.matches("shared", &json!({"project":"beta","service":"app"})));
        assert!(!filters.matches("shared", &json!({"project":"alpha"})));
        assert!(!filters.matches("shared-other", &json!({"project":"alpha","service":"app"})));
        assert!(Filters::parse(Some(&r#"{"unimplemented":["true"]}"#.into())).is_err());
    }

    #[test]
    fn network_id_filter_selects_the_exact_sdk_network_and_supports_prefixes() {
        let query = json!({"id":["123abc"], "label":["suite=fixture"]}).to_string();
        let filters = Filters::networks(Some(&query)).unwrap();
        let labels = json!({"suite":"fixture"});
        assert!(filters.matches_network("owned", "123abc456def", &labels));
        assert!(!filters.matches_network("other", "456def123abc", &labels));
        assert!(!filters.matches_network("owned", "123abc456def", &json!({"suite":"other"})));
        assert!(Filters::containers(Some(&query)).is_err());
    }

    #[test]
    fn explicit_container_status_filters_include_stopped_matches() {
        let query = json!({"status":["created","exited"]}).to_string();
        let filters = Filters::containers(Some(&query)).unwrap();
        assert!(filters.matches_container_status("created", false));
        assert!(filters.matches_container_status("exited", false));
        assert!(!filters.matches_container_status("running", true));
        assert!(Filters::parse(Some(&query)).is_err());
        assert!(Filters::containers(Some(&json!({"status":["invalid"]}).to_string())).is_err());
        let defaults = Filters::default();
        assert!(defaults.matches_container_status("paused", false));
        assert!(!defaults.matches_container_status("exited", false));
        assert!(defaults.matches_container_status("exited", true));
    }

    #[test]
    fn image_discovery_combines_negated_labels_and_preserves_named_digests() {
        let labels = serde_json::json!({"role":"current", "owner":"fixture"});
        let required = vec!["owner=fixture".into(), "role!=old".into()];
        assert!(image_labels_match(&required, &["role=old".into()], &labels));
        assert!(!image_labels_match(&required, &["role".into()], &labels));
        assert!(image_labels_match(
            &required,
            &["role!=current".into()],
            &labels
        ));
        assert_eq!(boolean_filter(&["true".into(), "1".into()]), Some(true));
        assert_eq!(boolean_filter(&["true".into(), "false".into()]), None);
        assert!(image_is_dangling(&serde_json::json!({
            "RepoTags": [], "RepoDigests": ["conjet.local/archive@sha256:fixture"],
        })));
        assert!(!image_is_dangling(&serde_json::json!({
            "RepoTags": ["fixture:latest"], "RepoDigests": ["conjet.local/archive@sha256:fixture"],
        })));
        assert!(!image_is_dangling(&serde_json::json!({
            "RepoTags": [], "RepoDigests": ["docker.io/library/alpine@sha256:fixture"],
        })));
    }
}
