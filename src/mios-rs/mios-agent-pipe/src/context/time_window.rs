// AI-hint: The publication window a news request asks for: its prompt and schema, the check of the model's dates, and today/yesterday/tomorrow.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/time_window.py
use crate::py;
use chrono::{Datelike, Days, NaiveDate};
use regex::Regex;
use serde_json::{json, Value};
use std::{io::Read, path::Path, sync::LazyLock};

pub const REQUESTED_TIME_WINDOW_PROMPT: &str = r#"REQUESTED PUBLICATION WINDOW:
Emit requested_time_window=null only when the user has not specified a publication/news-freshness interval.
Otherwise emit {"start_date":"YYYY-MM-DD","end_date":"YYYY-MM-DD","timezone":"IANA zone or null"}.
Bounds are inclusive calendar dates. Resolve relative periods against CURRENT_DATE and CURRENT_TIMEZONE
from this request, including calendar-day, weekly and explicitly historical intervals; do not substitute
the operator's default month filter or the date of retrieved material. A request for the current day
has identical start/end dates equal to CURRENT_DATE. Keep historical bounds in their requested year.
Use the caller timezone unless the user explicitly requests a different one; null means the existing
caller/local timezone. If a requested interval cannot be resolved, emit an object with null unresolved
bounds rather than null for the entire field. Never invent missing bounds or a timezone.
These are publication/freshness bounds; an event date, article modification date or retrieval timestamp
does not establish publication date. This is intent classification, not verification that news occurred.
"#;

pub static REQUESTED_TIME_WINDOW_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": ["object", "null"],
        "additionalProperties": false,
        "description": "Requested publication freshness interval; null only when unspecified.",
        "properties": {
            "start_date": {"type": ["string", "null"]},
            "end_date": {"type": ["string", "null"]},
            "timezone": {"type": ["string", "null"]},
        },
        "required": ["start_date", "end_date", "timezone"],
    })
});

/// The checked `{start_date, end_date, timezone}` and an error text, which is empty when there is none.
/// `reference` is grounding's `temporal_reference`; a null `value` gives `(None, "")`.
pub fn validate_requested_time_window(value: &Value, reference: &Value) -> (Option<Value>, String) {
    match checked(value, reference) {
        Ok(window) => (window, String::new()),
        Err(why) => (None, why.to_owned()),
    }
}

fn checked(value: &Value, reference: &Value) -> Result<Option<Value>, &'static str> {
    const UNREADABLE: &str = "The requested date interval or timezone could not be validated.";
    if value.is_null() {
        return Ok(None);
    }
    let window = value
        .as_object()
        .filter(|w| w.len() == 3)
        .and_then(|w| Some((w.get("start_date")?, w.get("end_date")?, w.get("timezone")?)));
    let Some((start, end, zone)) = window else {
        return Err("The requested date interval is incomplete or malformed.");
    };
    let day = |value: &Value| value.as_str().and_then(|text| date(text, &["%Y-%m-%d"]));
    let (first, last) = day(start).zip(day(end)).ok_or(UNREADABLE)?;
    let current = today(reference).ok_or(UNREADABLE)?;
    let zone = match zone {
        Value::Null => &reference["timezone"],
        own => own,
    };
    if !zone.is_null() && !zone.as_str().is_some_and(known_zone) {
        return Err(UNREADABLE);
    }
    if first > last {
        return Err("The requested date interval ends before it starts.");
    }
    if last > current {
        return Err("Future publication dates cannot be verified as completed news reports.");
    }
    Ok(Some(
        json!({"start_date": start, "end_date": end, "timezone": zone}),
    ))
}

/// The date, only when it is written exactly as one of `forms` writes it.
fn date(text: &str, forms: &[&str]) -> Option<NaiveDate> {
    forms.iter().find_map(|form| {
        let day = NaiveDate::parse_from_str(text, form).ok()?;
        let exact = (1..=9999).contains(&day.year()) && day.format(form).to_string() == text;
        exact.then_some(day)
    })
}

/// The caller's own date, in any form `date.fromisoformat` takes with a day in it.
fn today(reference: &Value) -> Option<NaiveDate> {
    let forms = ["%Y-%m-%d", "%Y%m%d", "%G-W%V-%u", "%GW%V%u"];
    date(reference["date"].as_str()?, &forms)
}

/// Whether the system's time zone database has this name.
fn known_zone(name: &str) -> bool {
    const PLACES: [&str; 4] = [
        "/usr/share/zoneinfo",
        "/usr/lib/zoneinfo",
        "/usr/share/lib/zoneinfo",
        "/etc/zoneinfo",
    ];
    let inside = !name.contains('\0') && name.split('/').all(|p| !matches!(p, "" | "." | ".."));
    let file = |place| Some(Path::new(place).join(name)).filter(|path| path.is_file());
    let Some(path) = PLACES.into_iter().find_map(file).filter(|_| inside) else {
        return false;
    };
    let mut magic = [0; 4];
    std::fs::File::open(path).is_ok_and(|mut f| f.read_exact(&mut magic).is_ok())
        && magic == *b"TZif"
}

pub fn temporal_reference_prompt(reference: &Value) -> String {
    let zone = match &reference["timezone"] {
        zone if py::truthy(zone) => py::str(zone),
        _ => "local".into(),
    };
    let date = py::str(&reference["date"]);
    format!("\nCURRENT_DATE: {date}\nCURRENT_TIMEZONE: {zone}")
}

/// Sets `requested_time_window` in `parsed`, and `_requested_time_window_error` when it is not usable.
pub fn refine_requested_time_window(parsed: &mut Value, reference: &Value, user_text: &str) {
    let given = parsed.get("requested_time_window").cloned();
    let (mut window, mut error) =
        validate_requested_time_window(given.as_ref().unwrap_or(&Value::Null), reference);
    if py::truthy(&parsed["news"]) && given.as_ref().is_none_or(Value::is_null) {
        // A null field does not prove that the request named no date. Only plain relative days are
        // resolved here; richer intervals stay the classifier's.
        let days: Vec<String> = DAYS
            .find_iter(user_text)
            .map(|m| m.as_str().to_lowercase())
            .collect();
        if days.is_empty() {
            if given.is_none() {
                error = "The news refiner did not return date-window metadata.".into();
            }
        } else if COMPETING.is_match(user_text) {
            error = "The requested publication interval was not resolved; it includes additional date constraints.".into();
        } else {
            (window, error) = match named_days(&days, reference) {
                Some((first, last)) => validate_requested_time_window(
                    &json!({
                        "start_date": first.to_string(),
                        "end_date": last.to_string(),
                        "timezone": reference["timezone"],
                    }),
                    reference,
                ),
                None => (
                    window,
                    "The request's relative date could not be resolved against the caller clock."
                        .into(),
                ),
            };
        }
    }
    let Some(parsed) = parsed.as_object_mut() else {
        return;
    };
    parsed.insert("requested_time_window".into(), window.into());
    if !error.is_empty() {
        parsed.insert("_requested_time_window_error".into(), error.into());
    }
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

static DAYS: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)\b(?:today|yesterday|tomorrow)\b"));

/// Anything else that could narrow or move the interval.
static COMPETING: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)\b(?:week|month|year|hour|minute|days?|before|after|since|until|between|",
        r"except|not|excluding|timezone|UTC|GMT)\b|\d|[A-Za-z_]+/[A-Za-z_]+"
    ))
});

/// The first and last of these days.
fn named_days(days: &[String], reference: &Value) -> Option<(NaiveDate, NaiveDate)> {
    let current = today(reference)?;
    let dates = days
        .iter()
        .map(|day| match day.as_str() {
            "today" => Some(current),
            "yesterday" => current.checked_sub_days(Days::new(1)),
            "tomorrow" => current.checked_add_days(Days::new(1)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some((*dates.iter().min()?, *dates.iter().max()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_of(value: Value, reference: &Value) -> String {
        let (window, error) = validate_requested_time_window(&value, reference);
        assert_eq!(window.is_none(), !error.is_empty(), "{value}");
        error
            .split(' ')
            .skip(4)
            .take(2)
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn a_window_needs_exact_past_dates_and_a_real_zone() {
        let here = json!({"date": "2026-03-01", "timezone": "Europe/Paris"});
        let window = |start: &str, end: &str, zone: Value| json!({"start_date": start, "end_date": end, "timezone": zone});
        let leap = window("2024-02-01", "2024-02-29", Value::Null);
        assert_eq!(
            validate_requested_time_window(&leap, &here),
            (
                Some(window("2024-02-01", "2024-02-29", json!("Europe/Paris"))),
                String::new()
            )
        );
        assert_eq!(
            validate_requested_time_window(&Value::Null, &here),
            (None, String::new())
        );
        for (value, why) in [
            (
                json!({"start_date": null, "end_date": null}),
                "is incomplete",
            ),
            (json!([]), "is incomplete"),
            (
                json!({"start_date": null, "end_date": null, "timezone": null}),
                "or timezone",
            ),
            (
                window("2026-02-29", "2026-03-01", Value::Null),
                "or timezone",
            ),
            (window("20260101", "2026-03-01", Value::Null), "or timezone"),
            (
                window("2026-1-01", "2026-03-01", Value::Null),
                "or timezone",
            ),
            (
                window("2026-03-01", "2026-02-01", Value::Null),
                "ends before",
            ),
            (
                window("2026-03-01", "2026-03-02", Value::Null),
                "be verified",
            ),
        ] {
            assert_eq!(error_of(value.clone(), &here), why, "{value}");
        }
        let day = |zone: Value| window("2026-01-01", "2026-01-02", zone);
        for zone in [json!("UTC"), json!("America/Argentina/Salta")] {
            assert_eq!(error_of(day(zone), &here), "");
        }
        for zone in [
            "",
            " ",
            "Mars/Base",
            "America",
            "/etc/localtime",
            "../zoneinfo/UTC",
            "Europe//Paris",
            "UTC/",
            "zone.tab",
        ] {
            assert_eq!(error_of(day(json!(zone)), &here), "or timezone", "{zone}");
        }
        assert_eq!(error_of(day(json!(1)), &here), "or timezone");
        assert_eq!(
            error_of(day(Value::Null), &json!({"date": "soon"})),
            "or timezone"
        );
        assert_eq!(
            error_of(day(Value::Null), &json!({"date": "2026-W01-5"})),
            ""
        );
    }

    #[test]
    fn plain_relative_days_are_resolved_and_anything_richer_is_an_error() {
        let here = json!({"date": "2026-01-01", "timezone": "Pacific/Kiritimati"});
        for (text, days, failed) in [
            (
                "what is new today?",
                Some(("2026-01-01", "2026-01-01")),
                false,
            ),
            (
                "Yesterday's news",
                Some(("2025-12-31", "2025-12-31")),
                false,
            ),
            (
                "reports TODAY and yesterday",
                Some(("2025-12-31", "2026-01-01")),
                false,
            ),
            ("news tomorrow", None, true),
            ("news today but not yesterday", None, true),
            ("news today since last week", None, true),
            ("news today in UTC", None, true),
            ("news today in Europe/Paris", None, true),
            ("news today about 1995", None, true),
            ("show reports", None, false),
        ] {
            let mut parsed = json!({"requested_time_window": null, "news": true});
            refine_requested_time_window(&mut parsed, &here, text);
            let window = days.map(|(first, last)| {
                json!({"start_date": first, "end_date": last, "timezone": "Pacific/Kiritimati"})
            });
            assert_eq!(parsed["requested_time_window"], json!(window), "{text}");
            assert_eq!(
                parsed.get("_requested_time_window_error").is_some(),
                failed,
                "{text}"
            );
        }
    }

    #[test]
    fn the_classifiers_answer_comes_first_and_only_news_is_recovered() {
        let here = json!({"date": "2026-01-01", "timezone": null});
        let refined = |mut parsed: Value, text: &str| {
            refine_requested_time_window(&mut parsed, &here, text);
            parsed
        };
        let past = json!({"start_date": "2024-02-01", "end_date": "2024-02-29", "timezone": null});
        let kept = json!({"news": true, "requested_time_window": past});
        assert_eq!(refined(kept.clone(), "news today"), kept);
        assert_eq!(
            refined(json!({"news": false}), "change today's wallpaper"),
            json!({"news": false, "requested_time_window": null})
        );
        assert_eq!(
            refined(json!({"news": true}), "show reports")["_requested_time_window_error"],
            "The news refiner did not return date-window metadata."
        );
        let mut parsed = json!({"news": true});
        refine_requested_time_window(&mut parsed, &json!({"date": "?"}), "news today");
        assert_eq!(
            parsed["_requested_time_window_error"],
            "The request's relative date could not be resolved against the caller clock."
        );
        assert_eq!(
            temporal_reference_prompt(&here),
            "\nCURRENT_DATE: 2026-01-01\nCURRENT_TIMEZONE: local"
        );
    }
}
