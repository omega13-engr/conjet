use std::collections::BTreeMap;

use serde_json::Value;

use super::Rejected;

#[derive(Default)]
pub(super) struct Filters {
    names: Vec<String>,
    labels: Vec<String>,
    statuses: Vec<String>,
    ids: Vec<String>,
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
                "name" => result.names = values,
                "label" => result.labels = values,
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

    pub(super) fn matches(&self, name: &str, labels: &Value) -> bool {
        (self.names.is_empty()
            || self
                .names
                .iter()
                .any(|filter| filter.trim_start_matches('/') == name))
            && labels_match(&self.labels, labels)
    }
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
        let (key, expected) = filter
            .split_once('=')
            .map_or((filter.as_str(), None), |(key, value)| (key, Some(value)));
        labels
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| expected.map_or(true, |expected| value == expected))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
}
