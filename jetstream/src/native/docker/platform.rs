use super::Rejected;
use serde_json::Value;

/// The BuildKit worker, boot root and VM are always native. Only image
/// requests are allowed to opt into a different Linux userspace ABI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) enum LinuxPlatform {
    #[default]
    Arm64,
    Amd64,
}

impl LinuxPlatform {
    pub(super) fn parse(value: &str) -> Result<Self, Rejected> {
        match value {
            "linux/arm64" | "linux/arm64/v8" | "linux/aarch64" | "arm64" | "aarch64" => {
                Ok(Self::Arm64)
            }
            "linux/amd64" | "linux/amd64/v1" | "linux/x86_64" | "amd64" | "x86_64" => {
                Ok(Self::Amd64)
            }
            _ => Err(Rejected::bad(
                "unsupported platform, use linux/arm64 or linux/amd64",
            )),
        }
    }

    pub(in crate::native) fn name(self) -> &'static str {
        match self {
            Self::Arm64 => "linux/arm64",
            Self::Amd64 => "linux/amd64",
        }
    }

    pub(in crate::native) fn matches(self, descriptor: &Value) -> bool {
        if descriptor["os"] != "linux" {
            return false;
        }
        let (arch, variant) = match self {
            Self::Arm64 => ("arm64", "v8"),
            Self::Amd64 => ("amd64", "v1"),
        };
        descriptor["architecture"] == arch
            && (descriptor["variant"].is_null() || descriptor["variant"] == variant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recognizes_only_supported_linux_platforms() {
        for name in [
            "amd64",
            "linux/amd64",
            "linux/amd64/v1",
            "linux/x86_64",
            "x86_64",
        ] {
            assert!(matches!(
                LinuxPlatform::parse(name),
                Ok(LinuxPlatform::Amd64)
            ));
        }
        for name in [
            "linux/386",
            "linux/amd64/v3",
            "darwin/amd64",
            "linux/arm",
            "",
        ] {
            assert!(LinuxPlatform::parse(name).is_err());
        }
        let mut descriptor = json!({"os":"linux","architecture":"amd64"});
        assert!(LinuxPlatform::Amd64.matches(&descriptor));
        assert!(!LinuxPlatform::Arm64.matches(&descriptor));
        descriptor["variant"] = json!("v3");
        assert!(!LinuxPlatform::Amd64.matches(&descriptor));
        descriptor["variant"] = json!("v1");
        descriptor["os"] = json!("windows");
        assert!(!LinuxPlatform::Amd64.matches(&descriptor));
    }
}
