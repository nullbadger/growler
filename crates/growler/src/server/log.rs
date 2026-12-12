//! What the server reports about a call.
//!
//! One entry per unary call and per live snapshot. An entry holds the request
//! id, the outcome, the duration, and the path and code of every slot error.
//! It never holds arguments, field values, headers, or request bytes.

use std::{fmt, sync::Arc, time::Duration};

use crate::wire::{ErrorCode, Response, Status, Value};

/// Most slot errors one entry lists. The count in [`Entry::slot_errors`] is not capped.
const MAX_SLOTS: usize = 32;

/// Where entries go. Set with `App::with_log`.
pub(crate) type Hook = Arc<dyn Fn(&Entry<'_>) + Send + Sync>;

/// One call, or one snapshot of a live call.
///
/// `Display` writes one line for the call and one per slot error. Client
/// text is quoted there, so it cannot start a line or add a field.
#[derive(Debug)]
#[non_exhaustive]
pub struct Entry<'a> {
    /// The request id. The client chose it: escape it before printing. `0` when
    /// the request failed before its id was read.
    pub id: &'a str,
    /// The authenticated caller. `None` before authentication and for anonymous.
    pub caller: Option<&'a str>,
    /// How the call ended.
    pub status: Status,
    /// The envelope error, when `status` is `Error`.
    pub code: Option<ErrorCode>,
    /// From the arrival of the request head to the answer. For a snapshot, its execution.
    pub duration: Duration,
    /// True for a snapshot of a live call.
    pub live: bool,
    /// How many slots hold `$error`.
    pub slot_errors: usize,
    /// The first slot errors, in response order.
    pub slots: &'a [SlotError],
}

/// The place and code of one slot error. Never its message.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SlotError {
    /// Response keys joined with `.`, list positions as `[n]`: `$root.flights.get.crew[1]`.
    /// The keys are text the client chose.
    pub path: String,
    /// The protocol code of the slot error.
    pub code: ErrorCode,
}

impl fmt::Display for Entry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "growler id={:?} status={}",
            self.id,
            self.status.as_str()
        )?;
        if self.live {
            f.write_str(" live=true")?;
        }
        if let Some(code) = self.code {
            write!(f, " code={code}")?;
        }
        write!(f, " duration_ms={}", self.duration.as_millis())?;
        if self.slot_errors > 0 {
            write!(f, " slot_errors={}", self.slot_errors)?;
        }
        writeln!(f)?;
        for slot in self.slots {
            writeln!(
                f,
                "growler id={:?} path={:?} code={}",
                self.id, slot.path, slot.code
            )?;
        }
        Ok(())
    }
}

/// Report `response` to the hook. A panic in the hook is contained.
pub(crate) fn report(
    log: &Hook,
    response: &Response,
    caller: Option<&str>,
    duration: Duration,
    live: bool,
) {
    let mut slots = Vec::new();
    let mut slot_errors = 0;
    // `ok` has no slot errors, so its data is not walked.
    if response.status() == Status::Partial {
        if let Some(data) = response.data() {
            collect(data, &mut String::new(), &mut slots, &mut slot_errors);
        }
    }
    let entry = Entry {
        id: response.id(),
        caller,
        status: response.status(),
        code: response.error().map(|error| error.code()),
        duration,
        live,
        slot_errors,
        slots: &slots,
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| log(&entry)));
}

fn collect(value: &Value, path: &mut String, slots: &mut Vec<SlotError>, count: &mut usize) {
    match value {
        Value::Map(entries) => {
            if let [(key, Value::Map(body))] = entries.as_slice() {
                if key == "$error" {
                    *count += 1;
                    if slots.len() < MAX_SLOTS {
                        // An executor that sends a code outside the protocol is at fault.
                        let code = body
                            .iter()
                            .find(|(key, _)| key == "code")
                            .and_then(|(_, value)| value.as_text())
                            .and_then(ErrorCode::parse)
                            .unwrap_or(ErrorCode::Internal);
                        slots.push(SlotError {
                            path: path.clone(),
                            code,
                        });
                    }
                    return;
                }
            }
            for (key, value) in entries {
                let len = path.len();
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(key);
                collect(value, path, slots, count);
                path.truncate(len);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let len = path.len();
                path.push_str(&format!("[{index}]"));
                collect(item, path, slots, count);
                path.truncate(len);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn error(code: &str) -> Value {
        Value::Map(vec![(
            "$error".into(),
            Value::Map(vec![
                ("code".into(), Value::Text(code.into())),
                ("message".into(), Value::Text("secret detail".into())),
            ]),
        )])
    }

    /// A hook that keeps what the default hook would print.
    fn capture() -> (Hook, Arc<Mutex<String>>) {
        let lines = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&lines);
        let hook: Hook = Arc::new(move |entry| sink.lock().unwrap().push_str(&entry.to_string()));
        (hook, lines)
    }

    #[test]
    fn slot_paths_are_reported_from_the_root() {
        let data = Value::Map(vec![(
            "$root".into(),
            Value::Map(vec![
                ("ok".into(), Value::Int(1)),
                ("denied".into(), error("forbidden")),
                (
                    "rows".into(),
                    Value::Array(vec![
                        Value::Map(vec![("name".into(), Value::Text("a".into()))]),
                        Value::Map(vec![("name".into(), error("not_found"))]),
                    ]),
                ),
            ]),
        )]);
        let (hook, lines) = capture();
        report(
            &hook,
            &Response::partial("req-1", data),
            Some("ada"),
            Duration::from_millis(3),
            false,
        );
        let lines = lines.lock().unwrap().clone();
        assert!(
            lines.contains("growler id=\"req-1\" status=partial duration_ms=3 slot_errors=2\n"),
            "{lines}"
        );
        assert!(
            lines.contains("path=\"$root.denied\" code=forbidden\n"),
            "{lines}"
        );
        assert!(
            lines.contains("path=\"$root.rows[1].name\" code=not_found\n"),
            "{lines}"
        );
        // The message of a slot error is never logged.
        assert!(!lines.contains("secret detail"), "{lines}");
    }

    #[test]
    fn client_text_cannot_forge_a_line_or_a_field() {
        let (hook, lines) = capture();
        let response = Response::failure(
            "x status=ok\ngrowler id=\"y\"",
            ErrorCode::BadRequest,
            "bad",
        );
        report(&hook, &response, None, Duration::ZERO, false);
        let lines = lines.lock().unwrap().clone();
        assert_eq!(lines.lines().count(), 1, "{lines}");
        assert!(
            lines.starts_with(
                "growler id=\"x status=ok\\ngrowler id=\\\"y\\\"\" status=error code=bad_request"
            ),
            "{lines}"
        );
    }

    #[test]
    fn a_panicking_hook_does_not_take_the_request_down() {
        let broken: Hook = Arc::new(|_| panic!("logger is down"));
        report(
            &broken,
            &Response::ok("req", Value::Null),
            None,
            Duration::ZERO,
            false,
        );
    }

    #[test]
    fn the_slot_list_is_capped_and_the_count_is_not() {
        let data = Value::Map(vec![(
            "$root".into(),
            Value::Array((0..100).map(|_| error("timeout")).collect()),
        )]);
        let mut slots = Vec::new();
        let mut count = 0;
        collect(&data, &mut String::new(), &mut slots, &mut count);
        assert_eq!(count, 100);
        assert_eq!(slots.len(), MAX_SLOTS);
    }
}
