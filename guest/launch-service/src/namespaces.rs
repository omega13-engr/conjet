use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NamespaceOwner {
    pub boot_id: String,
    pub workload_id: String,
}

impl NamespaceOwner {
    pub(crate) fn valid(&self) -> bool {
        crate::handshake::unhex::<16>(&self.boot_id).is_ok()
            && crate::handshake::unhex::<16>(&self.workload_id).is_ok()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PidNamespace {
    #[default]
    Private,
    Guest,
    Workload(NamespaceOwner),
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcNamespace {
    #[default]
    Private,
    WithoutSharedMemory,
    Shareable,
    Guest,
    Workload(NamespaceOwner),
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Namespaces {
    pub pid: PidNamespace,
    pub ipc: IpcNamespace,
}

impl Namespaces {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn valid(&self) -> bool {
        (!matches!(&self.pid, PidNamespace::Workload(owner) if !owner.valid()))
            && (!matches!(&self.ipc, IpcNamespace::Workload(owner) if !owner.valid()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_owned_generation_handles_can_request_workload_namespaces() {
        let mut value = json!({"pid": {"workload": {"boot_id": "00".repeat(16), "workload_id": "01".repeat(16)}},
                               "ipc": "shareable"});
        let parsed = serde_json::from_value::<Namespaces>(value.clone()).unwrap();
        assert!(parsed.valid());
        assert_eq!(parsed.ipc, IpcNamespace::Shareable);
        assert!(!parsed.is_default());
        assert!(Namespaces::default().is_default());

        value["pid"]["workload"]["workload_id"] = json!("/proc/15/ns/pid");
        assert!(
            !serde_json::from_value::<Namespaces>(value.clone())
                .unwrap()
                .valid()
        );
        value["pid"]["workload"]["path"] = json!("untrusted");
        assert!(serde_json::from_value::<Namespaces>(value).is_err());
    }
}
