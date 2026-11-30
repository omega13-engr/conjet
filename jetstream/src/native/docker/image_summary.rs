use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::archive::{ImageTimestamp, LOCAL};

#[derive(Clone, Copy, Default)]
pub(super) struct Options {
    pub(super) modern: bool,
    pub(super) manifests: bool,
    pub(super) identity: bool,
    pub(super) shared_size: bool,
}

#[derive(Clone, Default)]
pub(super) struct Entry {
    pub(super) info: Value,
    pub(super) recorded: Option<ImageTimestamp>,
    pub(super) content: BTreeMap<String, u64>,
}

#[derive(Default)]
pub(super) struct Names<'a> {
    pub(super) tags: Vec<&'a str>,
    pub(super) digests: Vec<&'a str>,
}

pub(super) fn render(mut images: Vec<Entry>, options: Options) -> Vec<Value> {
    if options.modern {
        images.sort_by_key(|entry| std::cmp::Reverse(entry.info["Created"].as_i64().unwrap_or(0)));
    }
    let mut uses = BTreeMap::new();
    if options.shared_size {
        for entry in &images {
            for digest in entry.content.keys() {
                *uses.entry(digest.clone()).or_insert(0) += 1;
            }
        }
    }
    images
        .into_iter()
        .map(|entry| {
            let mut image = entry.info;
            if options.shared_size {
                // Count both shared CAS blobs and packages reached by several targets.
                let shared = entry
                    .content
                    .into_iter()
                    .filter_map(|(digest, bytes)| (uses[&digest] > 1).then_some(bytes))
                    .sum::<u64>();
                image["SharedSize"] = json!(shared);
            }
            if options.modern || image["Descriptor"].is_object() {
                project(&image, options)
            } else {
                if let Some(parent) = image.as_object_mut().and_then(|info| info.remove("Parent")) {
                    image["ParentId"] = parent;
                }
                image
            }
        })
        .collect()
}

fn project(image: &Value, options: Options) -> Value {
    let index = &image["Descriptor"];
    let descriptor = if index.is_object() {
        index
    } else {
        &image["Manifests"][0]["Descriptor"]
    };
    let repo_digests = match (
        image["RepoTags"]
            .as_array()
            .and_then(|tags| tags.last())
            .and_then(Value::as_str),
        descriptor["digest"].as_str(),
    ) {
        (Some(tag), Some(digest)) => tag
            .rsplit_once(':')
            .map_or_else(Vec::new, |(repository, _)| {
                vec![format!("{repository}@{digest}")]
            }),
        _ => image["RepoDigests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|digest| {
                let digest = digest.as_str()?;
                let (repository, _) = digest.rsplit_once('@')?;
                (repository != LOCAL).then(|| digest.to_owned())
            })
            .collect(),
    };
    let mut summary = json!({
        "Id": index.get("digest").unwrap_or(&image["Id"]),
        "ParentId": if index.is_object() { "" } else { image["Parent"].as_str().unwrap_or("") },
        "Created": image["Created"],
        "RepoTags": image["RepoTags"], "RepoDigests": repo_digests,
        "Size": image["Size"].as_u64().unwrap_or(0),
        "SharedSize": image["SharedSize"].as_i64().unwrap_or(-1),
        "Labels": image["Labels"],
        "Containers": if options.modern { image["Containers"].clone() } else { json!(-1) },
    });
    if options.modern && descriptor.is_object() {
        summary["Descriptor"] = descriptor.clone();
    }
    if options.modern && options.manifests && image["Manifests"].is_array() {
        summary["Manifests"] = image["Manifests"].clone();
    }
    summary
}
