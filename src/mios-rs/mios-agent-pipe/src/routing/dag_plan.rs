// AI-hint: Reads the claims and their sources out of a research node's answer, whether it came as JSON or as prose.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_plan.py, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs
use crate::py;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

static CITATION: LazyLock<Regex> = LazyLock::new(|| regex(r"\[([^\]]+)\]"));
static CHECKABLE: LazyLock<Regex> = LazyLock::new(|| regex(r"\b\d{3,}\b|http"));

/// `{"claim", "source"}` objects with a non-empty claim; from JSON both keep the type the model gave them, and `source` may be null.
pub fn parse_research_claims(output: &str) -> Vec<Value> {
    let output = output.trim();
    let mut claims = from_json(output);
    if claims.is_empty() {
        claims = from_prose(output);
    }
    claims.retain(|found| py::truthy(&found["claim"]));
    claims
}

/// The outermost JSON of an answer. It counts only when both kinds of bracket are in the text.
fn from_json(output: &str) -> Vec<Value> {
    let Some(start) = output
        .find('[')
        .zip(output.find('{'))
        .map(|(a, b)| a.min(b))
    else {
        return Vec::new();
    };
    let end = output.rfind([']', '}']).unwrap_or(0);
    let data = output
        .get(start..=end)
        .and_then(|text| serde_json::from_str(text).ok());
    let rows = match &data {
        Some(one @ Value::Object(fields)) if fields.contains_key("claim") => {
            std::slice::from_ref(one)
        }
        Some(Value::Object(fields)) => fields
            .get("claims")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice),
        Some(Value::Array(rows)) => rows,
        _ => &[],
    };
    rows.iter()
        .filter_map(|row| Some(json!({"claim": row.get("claim")?, "source": row.get("source")})))
        .collect()
}

fn from_prose(output: &str) -> Vec<Value> {
    let mut claims = Vec::new();
    for line in output
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let lower = line.to_lowercase();
        if ["claim", "fact", "source"]
            .iter()
            .any(|word| lower.contains(word))
        {
            if let [claim, source] = line.split("Source:").collect::<Vec<_>>()[..] {
                let claim = claim.replace("Claim:", "").replace("claim:", "");
                claims.push(json!({"claim": claim.trim(), "source": source.trim()}));
                continue;
            }
        }
        let cited: Vec<&str> = CITATION
            .captures_iter(line)
            .filter_map(|found| Some(found.get(1)?.as_str()))
            .collect();
        if !cited.is_empty() {
            let claim = CITATION.replace_all(line, "");
            claims.push(json!({"claim": claim.trim(), "source": cited.join(", ")}));
        }
    }
    if claims.is_empty() {
        claims = output
            .split('\n')
            .take(5)
            .filter(|line| py::len(line) > 20 && CHECKABLE.is_match(line))
            .map(|line| json!({"claim": line, "source": "web_search"}))
            .collect();
    }
    claims
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::native_loop_step::{
        entity_tokens, guard_entity_grounding, guard_fabricated_execution, is_punt,
    };

    #[test]
    fn claims_come_from_json_or_prose() {
        let cases = [
            (r#"text {"claims":[{"claim":"a"},{"claim":""},"x",{"claim":7,"source":["u"]}]} tail"#,
             json!([{"claim": "a", "source": null}, {"claim": 7, "source": ["u"]}])),
            (r#"[{"claim": ""}] Claim: x Source: y"#, json!([])),
            (r#"{"claim":"no list bracket"}"#, json!([])),
            (r#"{"claim":"a [1]","source":null}"#, json!([{"claim": "a [1]", "source": null}])),
            (r#"[{"claim": "cut", "source": "#, json!([])),
            ("]{ [a]", json!([{"claim": "]{", "source": "a"}])),
            ("Claim: Water boils at 100C Source: physics.example\nThe disk is 91% full [sys_logs] and hot [hw]\nSource: a Source: b [c]\nplain",
             json!([{"claim": "Water boils at 100C", "source": "physics.example"},
                    {"claim": "The disk is 91% full  and hot", "source": "sys_logs, hw"},
                    {"claim": "Source: a Source: b", "source": "c"}])),
            ("The tower was finished in 1889 by engineers\nshort 1889\n  see http://example.org for more",
             json!([{"claim": "The tower was finished in 1889 by engineers", "source": "web_search"},
                    {"claim": "  see http://example.org for more", "source": "web_search"}])),
            ("", json!([])),
            (r#"[{"claim":"a","source":"s"},{"nope":1}]"#, json!([{"claim": "a", "source": "s"}])),
            (r#"[{"claim":"b"}]"#, json!([{"claim": "b", "source": null}])),
            (r#"{"claims":[{"claim":"x","source":"y"}]}"#, json!([{"claim": "x", "source": "y"}])),
            ("Claim: Water boils Source: wiki\nPlain line [1][b] thing",
             json!([{"claim": "Water boils", "source": "wiki"},
                    {"claim": "Plain line  thing", "source": "1, b"}])),
            ("this line has number 12345 and is long enough ok\nshort",
             json!([{"claim": "this line has number 12345 and is long enough ok", "source": "web_search"}])),
        ];
        for (output, claims) in cases {
            assert_eq!(json!(parse_research_claims(output)), claims, "{output}");
        }
    }

    /// What the Python gave for these answers before their checks moved to a module of their own.
    #[test]
    fn finished_answers_are_still_judged_as_recorded() {
        for (answer, punt) in [
            ("", true),
            ("I cannot help", true),
            ("I cannot help but 2025 says [1] x", false),
            ("fine answer", false),
        ] {
            assert_eq!(is_punt(answer), punt, "{answer:?}");
        }
        for (answer, kept) in [
            ("hi\n\u{1f91d} tool output here\n\nrest", "hi\n\n\nrest"),
            ("done ok", "done ok"),
        ] {
            let got = guard_fabricated_execution(answer, false, &json!([]), true);
            assert_eq!(got, kept, "{answer:?}");
        }
        let names = entity_tokens("The Alpha Corp met Beta Ltd in Paris 2024");
        let expected = ["2024", "Alpha", "Beta", "Corp", "Ltd", "Paris", "The"];
        assert_eq!(names, expected.map(str::to_owned).into());
        let real = "## Alpha Corp\nAlpha Corp Beta Ltd Gamma Inc Delta";
        let answer = format!("{real}\n\n## Z\nZed Yak Xan Wolf Vee Uma");
        let corpus = "alpha corp beta ltd gamma inc delta";
        let got = guard_entity_grounding(&answer, corpus, 3, 0.34, "(note)");
        assert_eq!(got, format!("{real}\n\n(note)"));
    }
}
