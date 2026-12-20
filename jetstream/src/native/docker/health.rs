use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use conjet_launch_service::spec::LaunchSpec;
use serde_json::{json, Value};

use super::{events, exec, request, Item, Owner, Rejected};

const HISTORY: usize = 5;
const OUTPUT_LIMIT: usize = 4096;

pub(super) struct Config {
    pub argv: Vec<String>,
    timeout: Duration,
    interval: Duration,
    start_period: Duration,
    start_interval: Duration,
    retries: u64,
}

impl Config {
    pub(super) fn parse(raw: &Value, process: &Value) -> Result<Option<Self>, Rejected> {
        let Some(fields) = request::object(raw, "Docker healthcheck")? else {
            return Ok(None);
        };
        if fields.is_empty() {
            return Ok(None);
        }
        request::options(
            fields,
            &[
                "Test",
                "Interval",
                "Timeout",
                "Retries",
                "StartPeriod",
                "StartInterval",
            ],
            "healthcheck ",
        )?;
        let test = raw["Test"]
            .as_array()
            .ok_or_else(|| Rejected::bad("invalid Docker healthcheck Test"))?;
        let Some((head, argv)) = test.split_first() else {
            return Err(Rejected::bad(
                "Docker healthcheck requires an explicit command",
            ));
        };
        if head == "NONE" && argv.is_empty() {
            return Ok(None);
        }
        if !matches!(head.as_str(), Some("CMD" | "CMD-SHELL")) || argv.is_empty() {
            return Err(Rejected::bad("invalid Docker healthcheck command"));
        }
        if head == "CMD-SHELL" && (argv.len() != 1 || !argv[0].is_string()) {
            return Err(Rejected::bad(
                "CMD-SHELL healthcheck requires one command string",
            ));
        }
        let mut spec: LaunchSpec = serde_json::from_value(process.clone())
            .map_err(|_| Rejected::internal("cannot read native healthcheck process defaults"))?;
        spec.redis_bootstrap = false;
        spec.argv = argv
            .iter()
            .map(|part| {
                part.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| Rejected::bad("invalid Docker healthcheck argument"))
            })
            .collect::<Result<_, _>>()?;
        if head == "CMD-SHELL" {
            spec.argv.splice(..0, ["/bin/sh".into(), "-c".into()]);
        }
        spec.validate_exec()
            .map_err(|error| Rejected::bad(error.to_string()))?;
        let duration = |key: &str, fallback: u64, max: u64| {
            if raw[key].is_null() || raw[key] == 0 {
                return Ok(Duration::from_nanos(fallback));
            }
            raw[key]
                .as_u64()
                .filter(|value| (1_000_000..=max).contains(value))
                .map(Duration::from_nanos)
                .ok_or_else(|| {
                    Rejected::bad(format!(
                        "native healthcheck {key} exceeds its supported window"
                    ))
                })
        };
        let interval = duration("Interval", 30_000_000_000, i64::MAX as u64)?;
        let timeout = duration("Timeout", 30_000_000_000, 30_000_000_000)?;
        let start_period = duration("StartPeriod", 0, i64::MAX as u64)?;
        let start_interval = duration("StartInterval", 5_000_000_000, i64::MAX as u64)?;
        let retries = match &raw["Retries"] {
            Value::Null => 3,
            value if value == &json!(0) => 3,
            value => value
                .as_u64()
                .filter(|value| (1..=i32::MAX as u64).contains(value))
                .ok_or_else(|| Rejected::bad("invalid native healthcheck retry count"))?,
        };
        Ok(Some(Self {
            argv: spec.argv,
            timeout,
            interval,
            start_period,
            start_interval,
            retries,
        }))
    }

    fn delay(&self, elapsed: Duration, starting: bool) -> Duration {
        if starting && elapsed < self.start_period {
            self.start_interval.min(self.start_period - elapsed)
        } else {
            self.interval
        }
    }
}

struct Schedule {
    started: Instant,
    next: Instant,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "PascalCase")]
struct ProbeResult {
    start: String,
    end: String,
    exit_code: i64,
    output: String,
}

pub(super) struct State {
    schedule: Option<Schedule>,
    failures: u64,
    status: &'static str,
    log: VecDeque<ProbeResult>,
}

impl State {
    pub(super) fn starting() -> Self {
        Self {
            schedule: None,
            failures: 0,
            status: "starting",
            log: VecDeque::with_capacity(HISTORY),
        }
    }

    pub(super) fn activate(&mut self, now: Instant, config: &Config) {
        self.schedule = Some(Schedule {
            started: now,
            next: now + config.delay(Duration::ZERO, true),
        });
    }

    pub(super) fn next_probe(&self) -> Option<Instant> {
        self.schedule.as_ref().map(|schedule| schedule.next)
    }

    fn record(
        &mut self,
        began: Instant,
        ended: Instant,
        config: &Config,
        result: ProbeResult,
    ) -> Option<&'static str> {
        let schedule = self
            .schedule
            .as_mut()
            .expect("running health check schedule");
        let previous = self.status;
        if result.exit_code == 0 {
            self.failures = 0;
            self.status = "healthy";
        } else if self.status != "starting" || began - schedule.started >= config.start_period {
            self.failures = self.failures.saturating_add(1);
            if self.failures >= config.retries {
                self.status = "unhealthy";
            }
        }
        schedule.next = ended + config.delay(ended - schedule.started, self.status == "starting");
        if self.log.len() == HISTORY {
            self.log.pop_front();
        }
        self.log.push_back(result);
        match self.status {
            "healthy" if previous != "healthy" => Some("health_status: healthy"),
            "unhealthy" if previous != "unhealthy" => Some("health_status: unhealthy"),
            _ => None,
        }
    }

    pub(super) fn inspect(&self) -> Value {
        json!({"Status":self.status,"FailingStreak":self.failures,"Log":self.log})
    }
}

fn probe_output(bytes: impl Iterator<Item = u8>, dropped: bool) -> String {
    let bytes: Vec<_> = bytes.take(OUTPUT_LIMIT + 1).collect();
    let mut output = String::from_utf8_lossy(&bytes[..bytes.len().min(OUTPUT_LIMIT)]).into_owned();
    if dropped || bytes.len() > OUTPUT_LIMIT {
        output.push_str("...");
    }
    output
}

pub(super) fn probe(owner: &Owner, item: &Item, generation: u64, handle: &Value) {
    let Some(config) = item.container.healthcheck.as_ref() else {
        return;
    };
    let began = Instant::now();
    {
        let state = item.state();
        if state.generation != generation
            || state.paused
            || !state
                .health
                .as_ref()
                .and_then(State::next_probe)
                .is_some_and(|next| began >= next)
        {
            return;
        }
    }
    let _probe = super::timing::Span::new(&item.container.id, generation, "health_probe");
    let Ok(start) = events::daemon_time() else {
        return;
    };
    let execution = exec::execute(
        owner,
        handle.clone(),
        (&config.argv, None),
        [true, true],
        None,
        exec::Budget::Healthcheck(config.timeout.as_nanos().div_ceil(1_000_000) as u64),
    );
    let ended = Instant::now();
    let idle_cache = execution
        .as_ref()
        .is_ok_and(|(_, result)| result.idle_service_cache);
    let (exit_code, output) = match execution {
        Ok((code, result)) => {
            let output = probe_output(result.output.into_iter().flatten(), result.error.is_some());
            let output = if code == -1 {
                timeout_diagnostic(config.timeout, output)
            } else {
                output
            };
            (code, output)
        }
        Err(error) => (-1, probe_output(error.bytes(), false)),
    };
    let end = events::daemon_time().unwrap_or_else(|_| start.clone());
    let mut ledger = owner.ledger.lock().unwrap();
    let mut state = item.state();
    if state.generation == generation
        && !state.paused
        && !state.removed
        && state.terminal.is_none()
        && item.container.cancel.load(Ordering::Acquire) == 0
    {
        if let Some(health) = &mut state.health {
            let action = health.record(
                began,
                ended,
                config,
                ProbeResult {
                    start,
                    end,
                    exit_code,
                    output,
                },
            );
            if let Some(action) = action {
                owner.event(&mut ledger, action, item, None);
            }
            if idle_cache {
                owner.service_idle(item, &mut state);
            }
            item.changed.notify_all();
        }
    }
}

fn timeout_diagnostic(timeout: Duration, output: String) -> String {
    let message = format!("Health check exceeded timeout ({timeout:?})");
    if output.is_empty() {
        message
    } else {
        format!("{message}: {output}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compose_shell_healthcheck_preserves_command_and_timeout() {
        let process = json!({"image_digest":format!("sha256:{}", "a".repeat(64)),
            "argv":["/bin/true"], "env":[], "cwd":"/", "uid":0,"gid":0,
            "network":"none", "limits":{"memory_bytes":16777216,"pids":4,"cpu_millicores":500}});
        let config = Config::parse(
            &json!({"Test":["CMD-SHELL", "pg_isready -U artex -d artex"],
            "Interval":5_000_000_000u64,"Timeout":3_000_000_000u64,"Retries":20}),
            &process,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            config.argv,
            ["/bin/sh", "-c", "pg_isready -U artex -d artex"]
        );
        assert_eq!(config.timeout, Duration::from_secs(3));
        assert_eq!(config.retries, 20);
        assert!(Config::parse(&json!({"Test":["NONE"]}), &process)
            .unwrap()
            .is_none());
        assert!(Config::parse(&json!({"Test":["CMD-SHELL", "true", "extra"]}), &process).is_err());
        assert!(Config::parse(
            &json!({"Test":["CMD", "true"],"Timeout":30_000_000_001u64}),
            &process
        )
        .is_err());
    }

    #[test]
    fn health_generation_starts_fresh_and_requires_the_retry_threshold() {
        let now = Instant::now();
        let config = Config {
            argv: vec!["/bin/true".into()],
            timeout: Duration::from_millis(1),
            interval: Duration::from_millis(250),
            start_period: Duration::from_millis(300),
            start_interval: Duration::from_millis(100),
            retries: 2,
        };
        let mut state = State::starting();
        assert_eq!(state.next_probe(), None);
        state.activate(now, &config);
        assert_eq!(state.next_probe(), Some(now + config.start_interval));
        let record = |state: &mut State, millis: u64, code: i64| {
            let at = now + Duration::from_millis(millis);
            state.record(
                at,
                at,
                &config,
                ProbeResult {
                    start: String::new(),
                    end: String::new(),
                    exit_code: code,
                    output: String::new(),
                },
            )
        };
        assert_eq!(record(&mut state, 100, 1), None);
        assert_eq!(state.inspect()["Status"], "starting");
        assert_eq!(state.inspect()["FailingStreak"], 0);
        assert_eq!(state.next_probe(), Some(now + Duration::from_millis(200)));
        assert_eq!(record(&mut state, 300, 1), None);
        assert_eq!(state.inspect()["FailingStreak"], 1);
        assert_eq!(state.next_probe(), Some(now + Duration::from_millis(550)));
        assert_eq!(record(&mut state, 550, 1), Some("health_status: unhealthy"));
        assert_eq!(state.inspect()["Status"], "unhealthy");
        assert_eq!(record(&mut state, 800, 0), Some("health_status: healthy"));
        assert_eq!(state.inspect()["Status"], "healthy");
        assert_eq!(record(&mut state, 1050, 0), None);
        assert_eq!(record(&mut state, 1300, 0), None);
        let observed = state.inspect();
        assert_eq!(observed["Log"].as_array().unwrap().len(), HISTORY);
        assert_eq!(observed["Log"][0]["ExitCode"], 1);
        assert_eq!(observed["FailingStreak"], 0);
        assert_eq!(State::starting().inspect()["Log"], json!([]));

        let mut state = State::starting();
        state.activate(now, &config);
        assert_eq!(record(&mut state, 100, 0), Some("health_status: healthy"));
        assert_eq!(state.next_probe(), Some(now + Duration::from_millis(350)));
    }

    #[test]
    fn health_output_is_bounded_and_reports_truncation() {
        let output = probe_output(std::iter::repeat(b'x'), false);
        assert_eq!(output.len(), OUTPUT_LIMIT + 3);
        assert!(output.ends_with("..."));
        assert_eq!(
            probe_output(b"from-guest".iter().copied(), false),
            "from-guest"
        );
    }

    #[test]
    fn health_timeout_reports_the_configured_duration_and_retained_output() {
        assert_eq!(
            timeout_diagnostic(Duration::from_millis(200), "probe-started\n".to_owned()),
            "Health check exceeded timeout (200ms): probe-started\n"
        );
        assert_eq!(
            timeout_diagnostic(Duration::from_micros(1_250), String::new()),
            "Health check exceeded timeout (1.25ms)"
        );
    }
}
