use std::collections::BTreeMap;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::{discovery, Owner, Rejected};

pub(super) fn daemon_time() -> Result<String, Rejected> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Rejected::internal("host clock is before the Unix epoch"))?;
    let seconds = now
        .as_secs()
        .try_into()
        .map_err(|_| Rejected::internal("host clock is out of range"))?;
    format_time(seconds, now.subsec_nanos())
}

pub(super) fn format_time(seconds: libc::time_t, nanos: u32) -> Result<String, Rejected> {
    let mut time = std::mem::MaybeUninit::<libc::tm>::uninit();
    if unsafe { libc::gmtime_r(&seconds, time.as_mut_ptr()) }.is_null() {
        return Err(Rejected::internal("could not read UTC daemon time"));
    }
    let time = unsafe { time.assume_init() };
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec,
        nanos
    ))
}

pub(super) fn parse_daemon_time(value: &str) -> Option<u128> {
    let (timestamp, fractional) = value.strip_suffix('Z')?.split_once('.')?;
    if timestamp.len() != 19 {
        return None;
    }
    let timestamp = std::ffi::CString::new(timestamp).ok()?;
    let mut time: libc::tm = unsafe { std::mem::zeroed() };
    let end =
        unsafe { libc::strptime(timestamp.as_ptr(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &mut time) };
    if end.is_null() || unsafe { *end } != 0 {
        return None;
    }
    let seconds = u64::try_from(unsafe { libc::timegm(&mut time) }).ok()?;
    let nanos = epoch_ns(&format!("0.{fractional}"))?;
    Some(u128::from(seconds) * 1_000_000_000 + nanos)
}

pub(super) fn epoch_ns(value: &str) -> Option<u128> {
    let (seconds, fractional) = value.split_once('.').unwrap_or((value, ""));
    let seconds = seconds.parse::<u64>().ok()?;
    if fractional.len() > 9 || !fractional.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let nanos = fractional.parse::<u32>().unwrap_or(0) * 10u32.pow(9 - fractional.len() as u32);
    Some(u128::from(seconds) * 1_000_000_000 + u128::from(nanos))
}

pub(super) struct Subscription {
    filters: BTreeMap<String, Vec<String>>,
    since: Option<u128>,
    until: Option<u128>,
}

impl Subscription {
    pub(super) fn parse(query: &BTreeMap<String, String>) -> Result<Self, Rejected> {
        if query
            .keys()
            .any(|key| !matches!(key.as_str(), "filters" | "since" | "until"))
        {
            return Err(Rejected::bad("unsupported Docker event query"));
        }
        let filters = discovery::parse_filters(query.get("filters"))?;
        for key in filters.keys() {
            if !matches!(key.as_str(), "type" | "event" | "container" | "label") {
                return Err(Rejected::bad(format!(
                    "unsupported Docker event filter {key}"
                )));
            }
        }
        let time = |field| {
            query
                .get(field)
                .map(|value| {
                    epoch_ns(value).ok_or_else(|| {
                        Rejected::bad(format!("invalid Docker event {field} timestamp"))
                    })
                })
                .transpose()
        };
        let since = time("since")?;
        let until = time("until")?;
        if since.zip(until).is_some_and(|(since, until)| since > until) {
            return Err(Rejected::bad(
                "Docker event since timestamp cannot be after until",
            ));
        }
        Ok(Self {
            filters,
            since,
            until,
        })
    }

    fn matches(&self, event: &Value) -> bool {
        let timestamp = u128::from(event["timeNano"].as_u64().unwrap_or(0));
        if self.since.is_some_and(|since| timestamp < since)
            || self
                .until
                .is_some_and(|until| until > 0 && timestamp > until)
        {
            return false;
        }
        let attribute = &event["Actor"]["Attributes"];
        self.filters.iter().all(|(key, terms)| {
            terms.is_empty()
                || match key.as_str() {
                    "type" => terms.iter().any(|value| event["Type"] == value.as_str()),
                    "event" => terms.iter().any(|value| event["Action"] == value.as_str()),
                    "container" => terms.iter().any(|value| {
                        attribute["name"] == value.as_str()
                            || event["Actor"]["ID"]
                                .as_str()
                                .is_some_and(|id| id.starts_with(value))
                    }),
                    "label" => discovery::labels_match(terms, attribute),
                    _ => false,
                }
        })
    }

    pub(super) fn stream(self, owner: &Owner, writer: &mut UnixStream) -> io::Result<()> {
        let mut ledger = owner.ledger.lock().unwrap();
        let mut cursor = ledger.discarded_events
            + if self.since.is_some() || self.until.is_some() {
                0
            } else {
                ledger.events.len()
            };
        while !ledger.closing {
            let finished = self.until.is_some_and(|until| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .is_ok_and(|now| now.as_nanos() >= until)
            });
            if super::http::client_disconnected(writer) {
                break;
            }
            let index = cursor.checked_sub(ledger.discarded_events).ok_or_else(|| {
                io::Error::other("Docker event subscriber fell behind bounded history")
            })?;
            let mut batch = Vec::new();
            for event in ledger.events.iter().skip(index) {
                cursor += 1;
                if self.matches(event) {
                    batch.extend_from_slice(event.to_string().as_bytes());
                    batch.push(b'\n');
                }
            }
            if !batch.is_empty() {
                drop(ledger);
                writer.write_all(&batch)?;
                if finished {
                    return Ok(());
                }
                ledger = owner.ledger.lock().unwrap();
            } else if finished {
                break;
            } else {
                ledger = owner
                    .event_changed
                    .wait_timeout(ledger, Duration::from_millis(200))
                    .unwrap()
                    .0;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_log_cutoffs_compare_to_daemon_timestamps_at_nanosecond_precision() {
        let start = format_time(123, 250_123_456).unwrap();
        let time = parse_daemon_time(&start).unwrap();
        assert!(epoch_ns("123.250").unwrap() < time);
        assert_eq!(epoch_ns("123.250123456"), Some(time));
        assert!(epoch_ns("123.250123457").unwrap() > time);
        assert!(parse_daemon_time("1970-01-01T00:02:03.invalidZ").is_none());
    }

    #[test]
    fn event_filters_select_only_owned_container_labels_and_actions() {
        let query = BTreeMap::from([(
            "filters".into(),
            json!({"type":["container"],
            "label":["com.docker.compose.project=owned"],"event":["start"]})
            .to_string(),
        )]);
        let filter = Subscription::parse(&query).unwrap();
        let mut event = json!({"Type":"container","Action":"start",
            "Actor":{"ID":"private","Attributes":{"com.docker.compose.project":"owned"}}});
        assert!(filter.matches(&event));
        event["Actor"]["Attributes"]["com.docker.compose.project"] = json!("other");
        assert!(!filter.matches(&event));
        assert_eq!(epoch_ns("123.25"), Some(123_250_000_000));
        assert_eq!(epoch_ns("123.1234567890"), None);
    }

    #[test]
    fn historical_window_filters_both_bounds_and_rejects_reversed_ranges() {
        let query = |since: &str, until: &str| {
            BTreeMap::from([
                ("since".into(), since.to_owned()),
                ("until".into(), until.to_owned()),
            ])
        };
        let filter = Subscription::parse(&query("1.000000100", "1.000000200")).unwrap();
        for (nanos, included) in [(99, false), (100, true), (200, true), (201, false)] {
            assert_eq!(
                filter.matches(&json!({"timeNano":1_000_000_000 + nanos})),
                included
            );
        }
        assert!(Subscription::parse(&query("2", "1")).is_err());
    }
}
