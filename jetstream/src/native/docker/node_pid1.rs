//! Preserve the standard Node image's PID and signal exit status on Linux.
use base64::{engine::general_purpose::STANDARD, Engine};
use conjet_launch_service::spec::LaunchSpec;
use serde_json::{json, Value};

pub(super) fn standard_image(defaults: &Value) -> bool {
    if defaults["Entrypoint"] != json!(["docker-entrypoint.sh"])
        || !super::request::falsey(&defaults["StopSignal"])
    {
        return false;
    }
    // Only opt in for modern official-image metadata with --import support.
    defaults["Env"].as_array().is_some_and(|env| {
        env.iter().filter_map(Value::as_str).any(|entry| {
            let Some(version) = entry.strip_prefix("NODE_VERSION=") else {
                return false;
            };
            let mut parts = version.split('.').map(str::parse::<u32>);
            matches!(parts.next(), Some(Ok(20..)))
                && matches!(parts.next(), Some(Ok(_)))
                && matches!(parts.next(), Some(Ok(_)))
                && parts.next().is_none()
        })
    })
}

pub(super) fn launch_argv(config: &Value, original: &Value) -> Option<Value> {
    if !config["HostConfig"]["Init"].is_null()
        || !config["Entrypoint"].is_null()
        || !super::request::falsey(&config["StopSignal"])
    {
        return None;
    }
    let mut launch: LaunchSpec = serde_json::from_value(original.clone()).ok()?;
    let [entrypoint, command, script, ..] = launch.argv.as_slice() else {
        return None;
    };
    if entrypoint != "docker-entrypoint.sh"
        || command != "node"
        || script.starts_with('-')
        || ![".js", ".mjs", ".cjs"]
            .iter()
            .any(|ext| script.ends_with(ext))
        || launch.env.iter().any(|e| e.starts_with("NODE_OPTIONS="))
    {
        return None;
    }
    let hook = STANDARD.encode(include_bytes!("node_pid1.mjs"));
    launch
        .argv
        .insert(2, format!("--import=data:text/javascript;base64,{hook}"));
    // A compatibility option must never push a valid invocation over the
    // guest's argument count or byte limits.
    launch.validate_exec().ok()?;
    Some(json!(launch.argv))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::docker::request::Image;

    fn defaults() -> Value {
        json!({"Entrypoint":["docker-entrypoint.sh"],"Cmd":["node","app.js","--port=3000"],
            "Env":["NODE_VERSION=25.9.0"],"WorkingDir":"/app","User":""})
    }

    #[test]
    fn only_standard_modern_images_without_an_image_stop_signal_match() {
        let mut image = defaults();
        assert!(standard_image(&image));
        for version in ["18.12.0", "25", "25.1.bad", ""] {
            image["Env"] = json!([format!("NODE_VERSION={version}")]);
            assert!(!standard_image(&image));
        }
        image = defaults();
        image["StopSignal"] = json!("SIGINT");
        assert!(!standard_image(&image));
        image = defaults();
        image["Entrypoint"] = json!(["custom.sh"]);
        assert!(!standard_image(&image));
    }

    #[test]
    fn only_plain_file_launches_get_the_pid_one_hook() {
        let image = Image {
            reference: "local/node".into(),
            config_digest: format!("sha256:{}", "a".repeat(64)),
            defaults: defaults(),
            diff_ids: None,
        };
        let config = json!({"Image":image.reference,"HostConfig":{"NetworkMode":"none"}});
        let spec = image.process(&config, true, 2).unwrap();
        let injected = launch_argv(&config, &spec).unwrap();
        assert!(injected[2].as_str().unwrap().starts_with("--import=data:"));
        assert_eq!(injected[3], "app.js");
        assert_eq!(injected[4], "--port=3000");
        assert_eq!(spec["argv"][2], "app.js");
        for options in [
            json!({"HostConfig":{"Init":true}}),
            json!({"HostConfig":{"Init":false}}),
            json!({"StopSignal":"SIGUSR1"}),
            json!({"Entrypoint":["docker-entrypoint.sh"]}),
        ] {
            assert!(launch_argv(&options, &spec).is_none());
        }
        let mut other = spec.clone();
        for cmd in [
            json!(["node", "-e", "code"]),
            json!(["npm", "start"]),
            json!(["node", "--test.js"]),
            json!(["node", "--require", "app.js"]),
        ] {
            let mut args = vec![json!("docker-entrypoint.sh")];
            args.extend(cmd.as_array().unwrap().iter().cloned());
            other["argv"] = json!(args);
            assert!(launch_argv(&config, &other).is_none());
        }
        let mut env = spec.clone();
        env["env"] = json!(["NODE_OPTIONS=--trace-warnings"]);
        assert!(launch_argv(&config, &env).is_none());
        let mut full = spec;
        full["argv"]
            .as_array_mut()
            .unwrap()
            .resize(conjet_launch_service::spec::MAX_OCI_ARGUMENTS, json!("x"));
        assert!(launch_argv(&config, &full).is_none());
    }
}
