use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use conjet_launch_service::wire::{Kind, TopProcess, WireError};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{Item, Owner, Rejected};

#[derive(Clone, Copy)]
enum Column {
    User,
    Uid,
    Pid,
    Parent,
    Cpu,
    Start,
    Terminal,
    Time,
    Arguments,
    Command,
    State,
}

const DEFAULT: &[(Column, &str)] = &[
    (Column::User, "UID"),
    (Column::Pid, "PID"),
    (Column::Parent, "PPID"),
    (Column::Cpu, "C"),
    (Column::Start, "STIME"),
    (Column::Terminal, "TTY"),
    (Column::Time, "TIME"),
    (Column::Arguments, "CMD"),
];

fn columns(options: &str) -> Result<Vec<(Column, &str)>, Rejected> {
    let options: Vec<_> = options.split_ascii_whitespace().collect();
    let fields = match options.as_slice() {
        [] | ["-ef"] | ["-e", "-f"] => return Ok(DEFAULT.to_vec()),
        ["-eo" | "-o", fields] | ["-e", "-o", fields] => fields.split(','),
        _ => return Err(Rejected::bad("unsupported native top ps options")),
    };
    fields
        .take(33)
        .map(|field| {
            let (field, title) = field
                .split_once('=')
                .map_or((field, None), |(name, title)| (name, Some(title)));
            let (column, default) = match field {
                "uid" | "euid" => (Column::Uid, "UID"),
                "user" | "euser" => (Column::User, "USER"),
                "pid" => (Column::Pid, "PID"),
                "ppid" => (Column::Parent, "PPID"),
                "c" => (Column::Cpu, "C"),
                "stime" => (Column::Start, "STIME"),
                "tty" | "tt" => (Column::Terminal, "TT"),
                "time" => (Column::Time, "TIME"),
                "args" => (Column::Arguments, "COMMAND"),
                "cmd" | "command" => (Column::Arguments, "CMD"),
                "comm" => (Column::Command, "COMMAND"),
                "state" | "s" => (Column::State, "S"),
                _ => return Err(Rejected::bad("unsupported native top column")),
            };
            if title.is_some_and(|title| title.len() > 32 || title.chars().any(char::is_control)) {
                return Err(Rejected::bad("invalid native top column title"));
            }
            Ok((column, title.unwrap_or(default)))
        })
        .collect::<Result<Vec<_>, _>>()
        .and_then(|columns| {
            if columns.len() > 32 {
                Err(Rejected::bad("too many native top columns"))
            } else {
                Ok(columns)
            }
        })
}

impl Column {
    fn value(self, process: &TopProcess, now: u64) -> String {
        match self {
            Self::User if process.uid == 0 => "root".into(),
            Self::User | Self::Uid => process.uid.to_string(),
            Self::Pid => process.pid.to_string(),
            Self::Parent => process.ppid.to_string(),
            Self::Cpu => process.cpu.to_string(),
            Self::Start => {
                let start = process.started.min(now);
                format!("{:02}:{:02}", (start / 3600) % 24, (start / 60) % 60)
            }
            Self::Terminal => process.terminal.clone(),
            Self::Time => {
                let seconds = process.cpu_seconds;
                format!(
                    "{:02}:{:02}:{:02}",
                    seconds / 3600,
                    (seconds / 60) % 60,
                    seconds % 60
                )
            }
            Self::Arguments => process.arguments.clone(),
            Self::Command => process.command.clone(),
            Self::State => process.state.clone(),
        }
    }
}

#[derive(Deserialize)]
struct Page {
    processes: Vec<TopProcess>,
    next: Option<u32>,
}

pub(super) fn top(owner: &Owner, item: &Item, options: &str) -> Result<Value, Rejected> {
    let columns = columns(options)?;
    let until = Instant::now() + Duration::from_secs(4);
    let mut peer = owner.scoped_peer()?;
    let mut after = 0;
    let mut rows = Vec::new();
    let mut bytes = 0;
    let mut witness = None;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Rejected(
                409,
                "native workload process list is unavailable".into(),
            ));
        }
        let handle = {
            let state = item.state();
            if !state.started || state.terminal.is_some() || state.removed || state.error.is_some()
            {
                return Err(Rejected(409, "container is not running".into()));
            }
            state.native_handle.clone()
        };
        let Some(handle) = handle else {
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
            continue;
        };
        if witness.as_ref().is_some_and(|seen| *seen != handle) {
            return Err(Rejected(
                409,
                "container changed during process listing".into(),
            ));
        }
        witness.get_or_insert_with(|| handle.clone());
        let request = json!({"handle":handle, "budget_ms":500, "after":after});
        let reply = match peer.exchange(
            Kind::ProcessList,
            Kind::ProcessList,
            &request,
            remaining.min(Duration::from_millis(800)),
        ) {
            Err(WireError::PeerError(code)) if code == "not_running" && after == 0 => {
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
                continue;
            }
            other => other.map_err(|error| Rejected::guest(error.into()))?,
        };
        let page: Page = serde_json::from_value(reply)
            .map_err(|_| Rejected::internal("invalid native process list response"))?;
        let mut last = after;
        for process in page.processes {
            if process.pid <= last || rows.len() == 4096 {
                return Err(Rejected::internal(
                    "invalid native process list cursor or size",
                ));
            }
            last = process.pid;
            let row: Vec<_> = columns
                .iter()
                .map(|(column, _)| column.value(&process, now))
                .collect();
            bytes += row.iter().map(String::len).sum::<usize>();
            if bytes > 1024 * 1024 {
                return Err(Rejected::internal(
                    "native process list exceeds its byte bound",
                ));
            }
            rows.push(row);
        }
        match page.next {
            None => break,
            Some(next) if next == last && next > after => after = next,
            _ => return Err(Rejected::internal("invalid native process continuation")),
        }
    }

    Ok(
        json!({"Titles": columns.iter().map(|(_, title)| *title).collect::<Vec<_>>(),
              "Processes": rows}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requested_top_titles_without_evaluating_ps_arguments() {
        let titles = |options| {
            columns(options)
                .unwrap()
                .into_iter()
                .map(|(_, title)| title)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            titles(""),
            ["UID", "PID", "PPID", "C", "STIME", "TTY", "TIME", "CMD"]
        );
        assert_eq!(
            titles("-eo pid,ppid,comm,args"),
            ["PID", "PPID", "COMMAND", "COMMAND"]
        );
        assert_eq!(titles("-e -o pid=PROCESS,state"), ["PROCESS", "S"]);
        assert!(columns("-eo pid,invalid").is_err());
        assert!(columns("-z").is_err());
    }
}
