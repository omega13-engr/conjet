use conjet_launch_service::namespaces::{IpcNamespace, NamespaceOwner, Namespaces, PidNamespace};
use serde_json::Value;

use super::{request, Rejected};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode<'a> {
    Private,
    None,
    Shareable,
    Host,
    Container(&'a str),
}

pub(super) struct Request<'a> {
    pid: Mode<'a>,
    ipc: Mode<'a>,
}

impl<'a> Request<'a> {
    pub(super) fn parse(host: &'a Value) -> Result<Self, Rejected> {
        Ok(Self {
            pid: parse(&host["PidMode"], false)?,
            ipc: parse(&host["IpcMode"], true)?,
        })
    }

    pub(super) fn is_default(&self) -> bool {
        self.pid == Mode::Private && self.ipc == Mode::Private
    }

    pub(super) fn ipc_shareable(&self) -> bool {
        self.ipc == Mode::Shareable
    }

    pub(super) fn requires_private_pid(&self) -> bool {
        self.pid == Mode::Private
    }

    pub(super) fn donors(&self) -> impl Iterator<Item = &str> {
        [self.pid, self.ipc]
            .into_iter()
            .filter_map(|mode| match mode {
                Mode::Container(value) => Some(value),
                _ => None,
            })
    }

    pub(super) fn resolve(
        &self,
        mut donor: impl FnMut(&str, bool) -> Result<NamespaceOwner, Rejected>,
    ) -> Result<Namespaces, Rejected> {
        let pid = match self.pid {
            Mode::Private => PidNamespace::Private,
            Mode::Host => PidNamespace::Guest,
            Mode::Container(name) => PidNamespace::Workload(donor(name, false)?),
            _ => return Err(invalid(false)),
        };
        let ipc = match self.ipc {
            Mode::Private => IpcNamespace::Private,
            Mode::Host => IpcNamespace::Guest,
            Mode::None => IpcNamespace::WithoutSharedMemory,
            Mode::Shareable => IpcNamespace::Shareable,
            Mode::Container(name) => IpcNamespace::Workload(donor(name, true)?),
        };
        Ok(Namespaces { pid, ipc })
    }
}

fn parse(value: &Value, ipc: bool) -> Result<Mode<'_>, Rejected> {
    let mode = match value {
        Value::Null => "",
        Value::String(value) => value,
        _ => return Err(invalid(ipc)),
    };
    match mode {
        "" => Ok(Mode::Private),
        "host" => Ok(Mode::Host),
        "private" if ipc => Ok(Mode::Private),
        "none" if ipc => Ok(Mode::None),
        "shareable" if ipc => Ok(Mode::Shareable),
        mode => mode
            .strip_prefix("container:")
            .filter(|name| request::name(name))
            .map(Mode::Container)
            .ok_or_else(|| invalid(ipc)),
    }
}

fn invalid(ipc: bool) -> Rejected {
    let field = if ipc { "IpcMode" } else { "PidMode" };
    Rejected::bad(format!("invalid Docker {field}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn namespace_modes_are_typed_and_distinguish_pid_from_ipc() {
        assert_eq!(parse(&Value::Null, false).unwrap(), Mode::Private);
        assert_eq!(parse(&json!("host"), false).unwrap(), Mode::Host);
        assert_eq!(parse(&json!("shareable"), true).unwrap(), Mode::Shareable);
        assert_eq!(parse(&json!("none"), true).unwrap(), Mode::None);
        assert_eq!(
            parse(&json!("container:owned-id"), false).unwrap(),
            Mode::Container("owned-id")
        );
        for mode in ["none", "private", "shareable"] {
            assert!(parse(&json!(mode), false).is_err(), "{mode}");
        }
        for mode in [
            json!("container:"),
            json!("container:../peer"),
            json!("container:host:nested"),
            json!(0),
            json!(["host"]),
        ] {
            assert!(parse(&mode, true).is_err(), "{mode}");
        }
    }
}
