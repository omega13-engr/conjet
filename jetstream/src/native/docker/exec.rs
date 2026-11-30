use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use conjet_launch_service::handshake::{hex, random, unhex};
use conjet_launch_service::spec::{buildkit_control_exec, ExecOverrides, LaunchSpec};
use conjet_launch_service::wire::{
    read_exec_stream, write_exec_input, write_exec_stream, ExecConsole, Kind, WireError,
    BUILDKIT_EXEC_BUDGET_MS, EXEC_OUTPUT_LIMIT, EXEC_STREAM_CHUNK, EXEC_STREAM_INPUT,
    EXEC_STREAM_NO_DEADLINE,
};
use serde_json::{json, Value};

use super::{client, request, ExecStartup, Item, Owner, Rejected, CHUNK};

const CAPACITY: usize = 32;
const BUDGET_MS: u64 = 2000;
const STARTUP_BUDGET: Duration = Duration::from_secs(5);

enum State {
    Created,
    Submitted,
    Finished(i64),
}

pub(super) enum Start {
    Run(Value, Option<[u16; 2]>),
    AlreadyStarted(String),
}

struct Invocation {
    argv: Vec<String>,
    overrides: ExecOverrides,
}

pub(super) struct Entry {
    id: String,
    container: Arc<Item>,
    generation: u64,
    invocation: Invocation,
    output: [bool; 2],
    tty: bool,
    stdin: bool,
    console_size: Option<[u16; 2]>,
    state: Mutex<State>,
    created: Instant,
}

pub(super) struct Result {
    pub(super) output: [Vec<u8>; 2],
    pub(super) error: Option<String>,
}

fn console_size(value: &Value) -> std::result::Result<Option<[u16; 2]>, Rejected> {
    if value.is_null() || value == &json!([0, 0]) {
        return Ok(None);
    }
    let dimension = |value: &Value| {
        value
            .as_u64()
            .and_then(|size| u16::try_from(size).ok())
            .filter(|size| *size != 0)
    };
    let size = value
        .as_array()
        .filter(|size| size.len() == 2)
        .and_then(|size| Some([dimension(&size[0])?, dimension(&size[1])?]))
        .ok_or_else(|| Rejected::bad("invalid exec console size"))?;
    Ok(Some(size))
}

fn apply_defaults(value: &Value, config: &Value) -> std::result::Result<Invocation, Rejected> {
    let options = value
        .as_object()
        .ok_or_else(|| Rejected::bad("expected a Docker exec request"))?;
    for (name, value) in options {
        let supported = match name.as_str() {
            "Cmd" => value.is_array(),
            // The route has already selected the container. SDKs also send its
            // identifier in the body, which the Docker handler does not use.
            "Container" | "containerId" => value.is_string(),
            "AttachStdout" | "AttachStderr" => value.is_boolean(),
            "AttachStdin" => value.is_null() || value.is_boolean(),
            "Privileged" | "Detach" => value.is_null() || value == false,
            "ConsoleSize" => console_size(value).is_ok(),
            "Tty" => value.is_null() || value.is_boolean(),
            "User" | "WorkingDir" => value.is_null() || value.is_string(),
            "DetachKeys" | "detachKeys" => value.is_null() || value == "",
            "Env" => value.is_null() || value.is_array(),
            _ => false,
        };
        if !supported {
            return Err(Rejected::bad(format!(
                "unsupported Docker exec option {name}"
            )));
        }
    }
    let mut spec: LaunchSpec = serde_json::from_value(config.clone())
        .map_err(|_| Rejected::internal("could not read container process defaults"))?;
    spec.set_exec_argv(
        serde_json::from_value(value["Cmd"].clone())
            .map_err(|_| Rejected::bad("exec requires an argv array"))?,
    );
    if let Some(user) = value["User"].as_str().filter(|user| !user.is_empty()) {
        if user != format!("{}:{}", spec.uid, spec.gid)
            && !(user == "root" && spec.uid == 0 && spec.gid == 0)
        {
            return Err(Rejected::bad(
                "native exec user must match the container identity",
            ));
        }
    }
    let overrides = ExecOverrides {
        environment: value
            .get("Env")
            .filter(|env| !env.is_null())
            .map(request::strings)
            .transpose()?
            .unwrap_or_default(),
        working_directory: value["WorkingDir"]
            .as_str()
            .filter(|cwd| !cwd.is_empty())
            .map(str::to_owned),
    };
    if spec.buildkit_worker && !overrides.is_empty() {
        return Err(Rejected::bad(
            "cannot override BuildKit control exec defaults",
        ));
    }
    spec.apply_exec_overrides(&overrides)
        .and_then(|()| spec.validate_exec())
        .map_err(|error| Rejected::bad(error.to_string()))?;
    Ok(Invocation {
        argv: spec.argv,
        overrides,
    })
}

impl Entry {
    fn open(
        item: Arc<Item>,
        generation: u64,
        invocation: Invocation,
        data: &Value,
    ) -> std::result::Result<Self, Rejected> {
        let id = hex(&random::<32>().map_err(|_| Rejected::internal("cannot allocate exec ID"))?);
        Ok(Self {
            id,
            container: item,
            generation,
            invocation,
            output: [data["AttachStdout"] == true, data["AttachStderr"] == true],
            tty: data["Tty"] == true,
            stdin: data["AttachStdin"] == true,
            console_size: console_size(&data["ConsoleSize"])?,
            state: Mutex::new(State::Created),
            created: Instant::now(),
        })
    }

    pub(super) fn tty(&self) -> bool {
        self.tty
    }

    pub(super) fn stdin(&self) -> bool {
        self.stdin
    }

    pub(super) fn inspect(&self) -> Value {
        let state = self.state.lock().unwrap();
        let spec = &self.container.container.spec;
        let user = format!("{}:{}", spec["uid"], spec["gid"]);
        json!({
            "ID":self.id, "ContainerID":self.container.container.id,
            "Running":matches!(*state, State::Submitted),
            "ExitCode":match *state {State::Finished(code)=>Some(code), _=>None},
            "ProcessConfig":{"entrypoint":self.invocation.argv[0],"arguments":self.invocation.argv[1..],
                "tty":self.tty,"user":user},
            "OpenStdin":self.stdin, "OpenStdout":self.output[0], "OpenStderr":self.output[1],
        })
    }

    pub(super) fn reserve(&self, body: &[u8]) -> std::result::Result<Start, Rejected> {
        let data: Value =
            serde_json::from_slice(body).map_err(|_| Rejected::bad("invalid exec start body"))?;
        let data = data
            .as_object()
            .ok_or_else(|| Rejected::bad("invalid exec start body"))?;
        for (name, value) in data {
            let supported = match name.as_str() {
                "Detach" => value.is_null() || value == false,
                // Dockerode also includes its local stream option. AttachStdin
                // from exec-create governs whether the guest receives input.
                "Tty" | "stdin" => value.is_null() || value.is_boolean(),
                "ConsoleSize" => console_size(value).is_ok(),
                _ => false,
            };
            if !supported {
                return Err(Rejected::bad(format!(
                    "unsupported exec start option {name}"
                )));
            }
        }
        if data.get("Tty").and_then(Value::as_bool).unwrap_or(false) != self.tty {
            return Err(Rejected::bad(
                "exec start TTY differs from the created exec",
            ));
        }
        let mut state = self.state.lock().unwrap();
        if matches!(*state, State::Created) && self.created.elapsed() >= Duration::from_secs(30) {
            return Err(Rejected(404, "native exec reservation expired".into()));
        }
        let no_longer_running = |container: &super::Lifecycle| {
            !container.started
                || container.paused
                || container.removed
                || container.terminal.is_some()
                || container.error.is_some()
                || container.generation != self.generation
        };
        // The admission handle can arrive before the init process is
        // running. Ask the generation watcher to report readiness while
        // keeping the command's execution budget and shared exec slot free.
        let mut container = self.container.state();
        if !no_longer_running(&container) && container.exec_startup == ExecStartup::Unobserved {
            container.exec_startup = ExecStartup::Awaiting;
        }
        let (container, _) = self
            .container
            .changed
            .wait_timeout_while(container, STARTUP_BUDGET, |container| {
                !no_longer_running(container) && container.exec_startup != ExecStartup::Ready
            })
            .unwrap();
        if no_longer_running(&container) {
            return Err(Rejected(
                409,
                "native exec target is no longer running".into(),
            ));
        }
        let existing = match *state {
            State::Created => None,
            State::Submitted => Some("is already running"),
            State::Finished(_) => Some("has already run"),
        };
        if let Some(message) = existing {
            return Ok(Start::AlreadyStarted(format!(
                "exec command {} {message}\r\n",
                self.id
            )));
        }
        if container.exec_startup != ExecStartup::Ready {
            return Err(Rejected(409, "native exec target is preparing".into()));
        }
        let handle = container
            .native_handle
            .clone()
            .ok_or_else(|| Rejected(409, "native exec target is preparing".into()))?;
        *state = State::Submitted;
        Ok(Start::Run(
            handle,
            console_size(data.get("ConsoleSize").unwrap_or(&Value::Null))?.or(self.console_size),
        ))
    }

    pub(super) fn resize(
        &self,
        owner: &Owner,
        height: u16,
        width: u16,
    ) -> std::result::Result<(), Rejected> {
        let handle = {
            let state = self.state.lock().unwrap();
            let container = self.container.state();
            if !self.tty
                || !matches!(*state, State::Submitted)
                || container.generation != self.generation
                || container.removed
            {
                return Err(Rejected(409, "native exec terminal is not active".into()));
            }
            container
                .native_handle
                .clone()
                .ok_or_else(|| Rejected(409, "native exec terminal is preparing".into()))?
        };
        let mut peer = owner.scoped_peer()?;
        let response = peer
            .exchange(
                Kind::ExecResize,
                Kind::ExecResize,
                &json!({"handle":handle,"budget_ms":500,"console_id":self.id,
                    "height":height,"width":width}),
                Duration::from_millis(750),
            )
            .map_err(|error| match error {
                WireError::PeerError(code)
                    if matches!(code.as_str(), "not_running" | "not_found" | "busy") =>
                {
                    Rejected(409, "native exec terminal is not active".into())
                }
                _ => Rejected::internal(format!("native exec terminal resize failed: {error}")),
            })?;
        if response["handle"] != handle
            || response["console_id"] != self.id
            || response["height"] != height
            || response["width"] != width
        {
            return Err(Rejected::internal(
                "native exec terminal resize lost its identity",
            ));
        }
        Ok(())
    }

    pub(super) fn fail(&self, error: String) -> Result {
        *self.state.lock().unwrap() = State::Finished(125);
        Result {
            output: Default::default(),
            error: Some(error),
        }
    }

    pub(super) fn run(&self, owner: &Owner, handle: Value, size: Option<[u16; 2]>) -> Result {
        let enabled = if self.tty {
            [self.output[0] || self.output[1], false]
        } else {
            self.output
        };
        let console = self.console(size);
        let result = execute(
            owner,
            handle,
            (&self.invocation.argv, Some(&self.invocation.overrides)),
            enabled,
            console.as_ref(),
            BUDGET_MS,
        );
        let (status, reply) = match result {
            Ok(result) => result,
            Err(error) => return self.fail(error),
        };
        *self.state.lock().unwrap() = State::Finished(status);
        reply
    }

    fn console(&self, size: Option<[u16; 2]>) -> Option<ExecConsole> {
        self.tty.then(|| ExecConsole {
            id: self.id.clone(),
            size,
        })
    }

    pub(super) fn run_stream(
        &self,
        owner: &Owner,
        handle: &Value,
        size: Option<[u16; 2]>,
        input: &mut BufReader<UnixStream>,
        output: &mut UnixStream,
    ) -> anyhow::Result<()> {
        let result = (|| {
            let startup = Instant::now() + Duration::from_millis(500);
            let digest = self.container.container.spec["image_digest"]
                .as_str()
                .unwrap_or_default();
            let budget_ms = if buildkit_control_exec(digest, &self.invocation.argv) {
                BUILDKIT_EXEC_BUDGET_MS
            } else {
                EXEC_STREAM_NO_DEADLINE
            };
            let console = self.console(size);
            let mut guest = loop {
                let opened = owner
                    .scoped_peer()
                    .map_err(|error| anyhow::anyhow!(error.1))?
                    .exec_stream(
                        handle,
                        &self.invocation.argv,
                        &self.invocation.overrides,
                        budget_ms,
                        console.as_ref(),
                    );
                match opened {
                    Err(error)
                        if matches!(error.downcast_ref::<WireError>(), Some(WireError::PeerError(code))
                            if code == "preparing")
                            && Instant::now() < startup =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    result => break result?,
                }
            };
            let mut sender = guest.try_clone()?;
            input.get_ref().set_read_timeout(None)?;
            let disconnect = if self.tty {
                None
            } else {
                Some((output.try_clone()?, guest.try_clone()?))
            };
            let finished = AtomicBool::new(false);
            let result = std::thread::scope(|workers| -> io::Result<i64> {
                // Input can be blocked writing to the guest. Observe the client
                // independently so a full close still releases the guest slot.
                let finished = &finished;
                let watcher = disconnect.map(|(client, peer)| {
                    workers.spawn(move || {
                        while !finished.load(Ordering::Acquire) {
                            if super::http::client_disconnected(&client) {
                                let _ = peer.shutdown(Shutdown::Both);
                                break;
                            }
                            std::thread::park_timeout(Duration::from_millis(100));
                        }
                    })
                });
                let sender = workers.spawn(move || {
                    let result = if self.stdin {
                        let mut bytes = [0; EXEC_STREAM_INPUT];
                        loop {
                            match input.read(&mut bytes) {
                                Ok(0) if self.tty => break Ok(()),
                                Ok(count) => {
                                    if let Err(error) =
                                        write_exec_input(&mut sender, &bytes[..count])
                                    {
                                        break Err(error);
                                    }
                                    if count == 0 {
                                        break Ok(());
                                    }
                                }
                                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                                    continue
                                }
                                Err(error) => break Err(error),
                            }
                        }
                    } else if self.tty {
                        Ok(())
                    } else {
                        write_exec_input(&mut sender, &[])
                    };
                    if !self.tty && result.is_err() {
                        let _ = sender.shutdown(Shutdown::Both);
                    }
                });
                let outcome = (|| {
                    let mut bytes = [0; EXEC_STREAM_CHUNK];
                    let mut attached = true;
                    loop {
                        let (stream, count) = read_exec_stream(&mut guest, &mut bytes)?;
                        if stream == 4 {
                            return Ok(i64::from(bytes[0]));
                        }
                        if self.tty {
                            // Docker leaves a started exec alive after the CLI departs.
                            // Keep draining the scoped stream until its exit status arrives.
                            if attached
                                && (stream == 3 || self.output.iter().any(|enabled| *enabled))
                            {
                                attached = output.write_all(&bytes[..count]).is_ok();
                            }
                        } else if stream == 3 || self.output[usize::from(stream - 1)] {
                            write_exec_stream(&mut *output, stream, &bytes[..count])?;
                        }
                    }
                })();
                finished.store(true, Ordering::Release);
                let _ = output.shutdown(Shutdown::Read);
                let _ = guest.shutdown(Shutdown::Both);
                if let Some(watcher) = watcher {
                    watcher.thread().unpark();
                    watcher
                        .join()
                        .map_err(|_| io::Error::other("Docker exec disconnect watcher stopped"))?;
                }
                sender
                    .join()
                    .map_err(|_| io::Error::other("Docker exec input stream stopped"))?;
                outcome
            })?;
            Ok::<_, anyhow::Error>(result)
        })();
        *self.state.lock().unwrap() = State::Finished(result.as_ref().copied().unwrap_or(125));
        result.map(|_| ())
    }
}

pub(super) fn execute(
    owner: &Owner,
    handle: Value,
    process: (&[String], Option<&ExecOverrides>),
    enabled: [bool; 2],
    console: Option<&ExecConsole>,
    budget_ms: u64,
) -> std::result::Result<(i64, Result), String> {
    let deadline = Instant::now() + Duration::from_millis(budget_ms);
    let mut control = loop {
        match owner.exec_peer.try_lock() {
            Ok(control) => break control,
            Err(std::sync::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err("native exec slot remained occupied until its deadline".into());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(2)));
            }
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err("native exec slot is unresolved".into());
            }
        }
    };
    if control.is_none() {
        let native = owner.native.lock().unwrap();
        let candidate =
            client::Connection::open(&native.peer_directory, &native.identity, &native.key)
                .map_err(|error| error.to_string())?;
        if !candidate.oci || candidate.boot != native.boot {
            return Err("native exec boot generation changed".into());
        }
        *control = Some(candidate);
    }
    let connected = control.as_mut().expect("exec peer");
    let (argv, overrides) = process;
    let mut request = json!({"handle":handle,"budget_ms":budget_ms,"argv":argv});
    if let Some(overrides) = overrides.filter(|settings| !settings.is_empty()) {
        request["overrides"] = json!(overrides);
    }
    if let Some(console) = console {
        request["tty"] = json!(true);
        request["console_id"] = json!(console.id);
        if let Some(size) = console.size {
            request["console_size"] = json!(size);
        }
    }
    let reply = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("native exec startup budget elapsed".into());
        }
        request["budget_ms"] = json!((remaining.as_millis() as u64).max(1));
        match connected.exchange(
            Kind::Exec,
            Kind::Exec,
            &request,
            remaining + Duration::from_secs(1),
        ) {
            Ok(reply) => break reply,
            Err(WireError::PeerError(code)) if code == "preparing" => {
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
            Err(WireError::PeerError(code)) => return Err(format!("native exec rejected: {code}")),
            Err(error) => {
                *control = None;
                return Err(format!("native exec outcome is unresolved: {error}"));
            }
        }
    };
    let result = decode_output(connected, reply, enabled);
    if result.is_err() {
        *control = None;
    }
    result
}

fn decode_output(
    peer: &mut client::Connection,
    reply: Value,
    enabled: [bool; 2],
) -> std::result::Result<(i64, Result), String> {
    let code = reply["exit_code"]
        .as_i64()
        .filter(|code| (0..=255).contains(code))
        .ok_or("invalid native exec exit status")?;
    let mut output: [Vec<u8>; 2] = Default::default();
    let mut overflow = false;
    let mut bytes = 0;
    let output_id = match reply.get("output_id") {
        Some(value) => Some(
            value
                .as_str()
                .filter(|value| unhex::<16>(value).is_ok())
                .ok_or("invalid native exec output identity")?,
        ),
        None => None,
    };
    for (index, stream) in ["stdout", "stderr"].iter().enumerate() {
        let decoded = if let Some(output_id) = output_id {
            let size = reply[*stream]["bytes"]
                .as_u64()
                .filter(|size| *size <= EXEC_OUTPUT_LIMIT as u64)
                .ok_or("native exec output exceeds its retained limit")?
                as usize;
            let dropped = reply[*stream]["dropped_bytes"]
                .as_u64()
                .ok_or("missing exec drop count")?;
            read_exec_chunks(peer, output_id, stream, size, dropped)?
        } else {
            decode_chunk(&reply[*stream])?
        };
        bytes += decoded.len();
        if output_id.is_none() && bytes > CHUNK {
            return Err("native exec output exceeds its wire bound".into());
        }
        overflow |= reply[*stream]["dropped_bytes"]
            .as_u64()
            .ok_or("missing exec drop count")?
            != 0;
        if enabled[index] {
            output[index] = decoded;
        }
    }
    Ok((
        code,
        Result {
            output,
            error: overflow.then(|| "native exec output exceeds the retained limit".into()),
        },
    ))
}

fn decode_chunk(reply: &Value) -> std::result::Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(reply["data"].as_str().ok_or("missing native exec output")?)
        .map_err(|_| "invalid native exec encoding".into())
}

fn read_exec_chunks(
    peer: &mut client::Connection,
    output_id: &str,
    stream: &str,
    size: usize,
    dropped: u64,
) -> std::result::Result<Vec<u8>, String> {
    let mut output = Vec::with_capacity(size);
    while output.len() < size {
        let offset = output.len();
        let reply = peer
            .exchange(
                Kind::ExecOutput,
                Kind::ExecOutput,
                &json!({"boot_id":peer.boot,"budget_ms":1000,"output_id":output_id,
                    "stream":stream,"offset":offset}),
                Duration::from_secs(2),
            )
            .map_err(|error| format!("native exec output transfer failed: {error}"))?;
        let chunk = decode_chunk(&reply)?;
        let next = offset + chunk.len();
        if chunk.is_empty()
            || chunk.len() > CHUNK
            || next > size
            || reply["offset"].as_u64() != Some(offset as u64)
            || reply["next_offset"].as_u64() != Some(next as u64)
            || reply["dropped_bytes"].as_u64() != Some(dropped)
            || reply["eof"].as_bool() != Some(next == size)
        {
            return Err("invalid native exec output chunk".into());
        }
        output.extend_from_slice(&chunk);
    }
    Ok(output)
}

impl Owner {
    pub(super) fn create_exec(
        &self,
        item: Arc<Item>,
        data: Value,
    ) -> std::result::Result<Value, Rejected> {
        let invocation = apply_defaults(&data, &item.container.spec)?;
        let mut ledger = self.ledger.lock().unwrap();
        ledger.execs.retain(|entry| {
            if !matches!(*entry.state.lock().unwrap(), State::Created) {
                return true;
            }
            let target = entry.container.state();
            !target.removed
                && target.generation == entry.generation
                && entry.created.elapsed() < Duration::from_secs(30)
        });
        let generation = {
            let state = item.state();
            if !state.started
                || state.paused
                || state.removed
                || state.terminal.is_some()
                || state.error.is_some()
            {
                return Err(Rejected(409, "native exec target is not running".into()));
            }
            state.generation
        };
        if ledger.execs.len() == CAPACITY {
            let expired = ledger
                .execs
                .iter()
                .position(|entry| matches!(*entry.state.lock().unwrap(), State::Finished(_)));
            if let Some(expired) = expired {
                ledger.execs.remove(expired);
            } else {
                return Err(Rejected(409, "native exec capacity is occupied".into()));
            }
        }
        let entry = Arc::new(Entry::open(item, generation, invocation, &data)?);
        let receipt = json!({"Id":entry.id});
        ledger.execs.push_back(entry);
        Ok(receipt)
    }

    pub(super) fn lookup_exec(&self, id: &str) -> std::result::Result<Arc<Entry>, Rejected> {
        self.ledger
            .lock()
            .unwrap()
            .execs
            .iter()
            .find(|entry| id == entry.id)
            .cloned()
            .ok_or_else(|| Rejected(404, "native exec does not exist".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_dimensions_accept_docker_default_and_valid_initial_size() {
        assert_eq!(console_size(&Value::Null).unwrap(), None);
        assert_eq!(console_size(&json!([0, 0])).unwrap(), None);
        assert_eq!(console_size(&json!([24, 80])).unwrap(), Some([24, 80]));
        for malformed in [
            json!([24]),
            json!([24, 80, 0]),
            json!([0, 80]),
            json!([-1, 80]),
            json!([24, 65536]),
            json!(["24", 80]),
        ] {
            assert!(matches!(console_size(&malformed), Err(Rejected(400, _))));
        }
    }

    #[test]
    fn admitted_target_that_exits_before_readiness_cannot_reserve_an_exec() {
        let item = Arc::new(Item {
            container: super::super::Container {
                id: "exec-fixture".into(),
                name: Mutex::new("exec-fixture".into()),
                config: Value::Null,
                spec: Value::Null,
                volume: None,
                anonymous_volume: false,
                bind: None,
                created: 0,
                healthcheck: None,
                auto_remove: false,
                buildkit_worker: false,
                restart_policy: Default::default(),
                cancel: Default::default(),
            },
            state: Mutex::new(super::super::Lifecycle {
                started: true,
                native_handle: Some(json!({"workload_id":"exec-fixture"})),
                ..Default::default()
            }),
            control: Mutex::new(()),
            input_attachment: Mutex::new(()),
            changed: Default::default(),
            published: Mutex::new(None),
        });
        let entry = Entry::open(
            item.clone(),
            0,
            Invocation {
                argv: vec!["/bin/true".into()],
                overrides: Default::default(),
            },
            &Value::Null,
        )
        .unwrap();
        std::thread::scope(|scope| {
            let (finished, result) = std::sync::mpsc::channel();
            scope.spawn(move || {
                finished.send(entry.reserve(b"{}")).unwrap();
            });
            assert!(matches!(
                result.recv_timeout(Duration::from_millis(100)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            item.state().error = Some("startup failed".into());
            item.changed.notify_all();
            assert!(matches!(
                result.recv_timeout(Duration::from_secs(1)).unwrap(),
                Err(Rejected(409, _))
            ));
        });
    }

    #[test]
    fn sdk_container_fields_do_not_change_the_routed_exec() {
        let spec = json!({
            "image_digest": format!("sha256:{}", "a".repeat(64)),
            "argv": ["/bin/sleep", "120"],
            "env": [],
            "cwd": "/",
            "uid": 0,
            "gid": 0,
            "network": "none",
            "limits": {"memory_bytes": 16 * 1024 * 1024, "pids": 4, "cpu_millicores": 500},
        });
        for field in ["Container", "containerId"] {
            let request = json!({
                (field): "sdk-metadata",
                "Cmd": ["/bin/true"],
                "AttachStdout": true,
                "AttachStderr": true,
                "ConsoleSize": null,
            });
            assert_eq!(apply_defaults(&request, &spec).unwrap().argv, ["/bin/true"]);
        }
        let request = json!({
            "Cmd": ["/bin/true"],
            "Env": ["TERM=conjet", "MODE=fixture"],
            "WorkingDir": "/tmp",
            "User": "0:0",
        });
        let parsed = apply_defaults(&request, &spec).unwrap();
        assert_eq!(
            parsed.overrides.environment,
            ["TERM=conjet", "MODE=fixture"]
        );
        assert_eq!(parsed.overrides.working_directory.as_deref(), Some("/tmp"));
        let ambiguous = json!({"Cmd":["/bin/true"],"Env":["TERM=a","TERM=b"]});
        assert!(apply_defaults(&ambiguous, &spec).is_err());
        let unsupported =
            json!({"Container":"sdk-metadata", "Cmd":["/bin/true"], "Privileged":true});
        assert!(apply_defaults(&unsupported, &spec).is_err());
    }
}
