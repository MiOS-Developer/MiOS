// AI-hint: Sends a screenshot and an element description to the local vision model and prints the element's click coordinates as JSON.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-computer-use, src/mios-rs/mios-runtime/src/support.rs
use crate::support::{at, config, http, quiet_pipe, run, Json, Outcome, Reply};
use base64::Engine;
use regex::Regex;
use serde_json::json;
use std::{path::Path, time::Duration};

pub const TOOLS: &[crate::Tool] = &[("mios-pc-vision", main)];

const TIMEOUT: Duration = Duration::from_secs(60);
const USAGE: &str = "usage: mios-pc-vision [-h] [--model MODEL] [--endpoint ENDPOINT]
                      [--format {auto,json,uitars}]
                      [--coord-space {image,thousand}] [--pretty]
                      screenshot query";
const HELP: &str = "
Screenshot + element query -> click coordinates (local vision LLM)

positional arguments:
  screenshot            Path to PNG / JPEG screenshot
  query                 Natural-language description of the UI element

options:
  -h, --help            show this help message and exit
  --model MODEL         Override vision model (else mios.toml
                        [ai].vision_grounding_model)
  --endpoint ENDPOINT   Override vision endpoint (else mios.toml
                        [ai].vision_grounding_endpoint)
  --format {auto,json,uitars}
                        Output format (else mios.toml
                        [ai].vision_grounding_format; auto picks by model)
  --coord-space {image,thousand}
                        UI-TARS coordinate space (else mios.toml
                        [ai].vision_grounding_coord_space)
  --pretty              Pretty-print JSON";

const JSON_PROMPT: &str = r#"You are a UI grounding model. Given a screenshot and a
natural-language description of a UI element, return ONLY a single-line
JSON object with the click coordinates of the matching element:

{"x": <integer pixel x>, "y": <integer pixel y>, "confidence": <0.0..1.0>, "reasoning": "<one short sentence>"}

Rules:
- Coordinates are pixel offsets from the top-left of the image (0,0 is top-left).
- Click coordinates should be in the visual centre of the matched element.
- If you cannot find the element, return {"x": -1, "y": -1, "confidence": 0.0, "reasoning": "not found"}.
- Return ONLY the JSON object, no markdown fences, no extra prose.
"#;

const ACTION_PROMPT: &str = "You are a GUI grounding agent. You are given a screenshot and
an instruction naming a target UI element. Output ONE action pointing at the
centre of that element, in exactly this format and nothing else:

Action: click(start_box='(x,y)')

x and y are integer pixel coordinates measured from the top-left of the
screenshot. Output only the single Action line.";

/// Per setting: its option, the option's allowed values, its environment variable and its mios.toml keys.
type Setting = (
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static [&'static str],
);
#[rustfmt::skip]
const SETTINGS: [Setting; 4] = [
    ("--model", &[], "MIOS_VISION_MODEL", &["ai.vision_grounding_model"]),
    ("--endpoint", &[], "MIOS_VISION_ENDPOINT", &["ai.vision_grounding_endpoint"]),
    ("--format", &["auto", "json", "uitars"], "MIOS_VISION_FORMAT", &["ai.vision_grounding_format", "computer_use.grounding_format"]),
    ("--coord-space", &["image", "thousand"], "MIOS_VISION_COORD_SPACE", &["ai.vision_grounding_coord_space"]),
];

#[derive(Debug, Default, PartialEq)]
struct Args {
    help: bool,
    pretty: bool,
    values: [Option<String>; 4],
    words: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let names = || SETTINGS.iter().map(|o| o.0).chain(["--pretty", "--help"]);
    // A dash-led word with a space, or a negative number, is a query rather than an option.
    let is_word = |arg: &str| {
        let known = names().any(|n| n.starts_with(arg.split('=').next().unwrap_or(arg)));
        !arg.starts_with('-')
            || arg == "-"
            || !known && (arg.contains(' ') || arg.parse::<f64>().is_ok())
    };
    let (mut out, mut unknown) = (Args::default(), Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            out.words.extend(rest.by_ref().cloned());
        } else if arg == "-h" {
            out.help = true;
            return Ok(out);
        } else if is_word(arg) {
            out.words.push(arg.clone());
        } else {
            let (flag, given) = arg
                .split_once('=')
                .map_or((&**arg, None), |(f, v)| (f, Some(v)));
            let found: Vec<_> = names()
                .filter(|name| flag.len() > 2 && name.starts_with(flag))
                .collect();
            let [name] = found[..] else {
                unknown.push(arg.clone());
                continue;
            };
            let Some(index) = SETTINGS.iter().position(|option| option.0 == name) else {
                if let Some(value) = given {
                    return Err(format!(
                        "argument {name}: ignored explicit argument '{value}'"
                    ));
                }
                out.pretty |= name == "--pretty";
                out.help = name == "--help";
                if out.help {
                    return Ok(out);
                }
                continue;
            };
            let value = given
                .map(str::to_owned)
                .or_else(|| rest.next().filter(|next| is_word(next)).cloned())
                .ok_or_else(|| format!("argument {name}: expected one argument"))?;
            let choices = SETTINGS[index].1;
            if !choices.is_empty() && !choices.contains(&value.as_str()) {
                let choices = choices.join("', '");
                return Err(format!(
                    "argument {name}: invalid choice: '{value}' (choose from '{choices}')"
                ));
            }
            out.values[index] = Some(value);
        }
    }
    if out.words.len() < 2 {
        let missing = ["screenshot", "query"][out.words.len()..].join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    }
    unknown.extend(out.words.drain(2..));
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(out)
}

/// Model, endpoint, format and coordinate space: command line, environment, mios.toml, default; empty never wins.
fn resolve(given: [Option<String>; 4], table: &toml::Value) -> [String; 4] {
    let port = std::env::var("MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|_| "8500".into());
    let endpoint = format!("http://localhost:{port}/v1");
    let defaults = ["qwen3-vl:4b", &endpoint, "auto", "image"];
    let mut settings = std::array::from_fn(|i| {
        let (_, _, variable, keys) = SETTINGS[i];
        let configured = keys.iter().filter_map(|key| at(table, key)?.as_str());
        // `--format auto` hands the choice back to the configuration.
        let asked = given[i].clone().filter(|text| i != 2 || text != "auto");
        asked
            .into_iter()
            .chain(std::env::var(variable).ok())
            .chain(configured.map(str::to_owned))
            .find(|text| !text.is_empty())
            .unwrap_or_else(|| defaults[i].to_owned())
    });
    let [model, endpoint, format, _] = &mut settings;
    endpoint.truncate(endpoint.trim_end_matches('/').len());
    if format == "auto" {
        let model = model.to_lowercase();
        let action = ["ui-tars", "uitars", "gui-actor", "grounding"];
        let action = action.iter().any(|part| model.contains(part));
        *format = if action { "uitars" } else { "json" }.into();
    }
    settings
}

/// Width and height from a PNG header; None for anything else.
fn png_size(image: &[u8]) -> Option<(f64, f64)> {
    let side = |from: usize| {
        Some(f64::from(u32::from_be_bytes(
            image.get(from..from + 4)?.try_into().ok()?,
        )))
    };
    (image.starts_with(b"\x89PNG\r\n\x1a\n") && image.get(12..16)? == b"IHDR")
        .then(|| Some((side(16)?, side(20)?)))?
        .filter(|size| size.0 > 0.0 && size.1 > 0.0)
}

fn answer(x: i64, y: i64, confidence: f64, reasoning: String) -> Json {
    Json::Dict(vec![
        ("x".into(), Json::Int(x)),
        ("y".into(), Json::Int(y)),
        ("confidence".into(), Json::Float(confidence)),
        ("reasoning".into(), Json::Str(reasoning)),
    ])
}

/// Coordinates from an action reply: a point, or the centre of a box.
fn parse_action(content: &str, size: Option<(f64, f64)>, coord_space: &str) -> Outcome<Json> {
    let head = |limit| content.trim().chars().take(limit).collect::<String>();
    let mut found = None;
    for pattern in [
        r"start_box='?\(([^)]+)\)'?",
        r"<point>([^<]+)</point>",
        r"\(([0-9.,\s]+)\)",
    ] {
        found = found.or(Regex::new(pattern)?.captures(content));
    }
    let numbers = found.map_or(Ok(Vec::new()), |c| {
        Regex::new("[0-9.]+")?
            .find_iter(&c[1])
            .map(|n| {
                n.as_str()
                    .parse::<f64>()
                    .map_err(|e| format!("bad coordinate in reply: {e}: {}", head(120)).into())
            })
            .collect::<Outcome<Vec<f64>>>()
    })?;
    let (mut x, mut y) = match numbers[..] {
        [left, top, right, bottom, ..] => ((left + right) / 2.0, (top + bottom) / 2.0),
        [x, y, ..] => (x, y),
        _ => {
            return Ok(answer(
                -1,
                -1,
                0.0,
                format!("no coords in reply: {}", head(120)),
            ))
        }
    };
    if let (Some((width, height)), "thousand") = (size, coord_space) {
        (x, y) = (x / 1000.0 * width, y / 1000.0 * height);
    }
    let pixel = |value: f64| value.round_ties_even() as i64;
    Ok(answer(pixel(x), pixel(y), 0.9, head(160)))
}

/// The first flat JSON object in the reply, with numbers accepted as text too.
fn parse_object(content: &str) -> Outcome<Json> {
    let found = Regex::new(r"\{[^{}]*\}")?
        .find(content)
        .ok_or_else(|| format!("could not parse JSON from model reply:\n{content}"))?;
    let reply = Json::parse(found.as_str())
        .map_err(|e| format!("bad JSON in model reply: {e}\n{content}"))?;
    let bad = |key: &str| format!("bad {key} in model reply:\n{content}");
    let pixel = |key: &str| match reply.get(key) {
        None => Ok(-1),
        Some(Json::Int(value)) => Ok(*value),
        Some(Json::Float(value)) => Ok(*value as i64),
        Some(Json::Bool(value)) => Ok(i64::from(*value)),
        Some(Json::Str(text)) => text.trim().parse().map_err(|_| bad(key)),
        Some(_) => Err(bad(key)),
    };
    let confidence = match reply.get("confidence") {
        None => 0.0,
        Some(Json::Int(value)) => *value as f64,
        Some(Json::Float(value)) => *value,
        Some(Json::Bool(value)) => f64::from(u8::from(*value)),
        Some(Json::Str(text)) => text.trim().parse().map_err(|_| bad("confidence"))?,
        Some(_) => return Err(bad("confidence").into()),
    };
    let reasoning = match reply.get("reasoning") {
        None => String::new(),
        Some(Json::Str(text)) => text.clone(),
        Some(Json::Null) => "None".into(),
        Some(other) => other.dumps(false, false),
    };
    Ok(answer(pixel("x")?, pixel("y")?, confidence, reasoning))
}

/// For an http endpoint urllib reads http_proxy (else HTTP_PROXY) and no other proxy setting; the HTTP
/// library would also send the screenshot through a proxy meant for https. Call before any thread starts.
fn keep_http_proxy_only() {
    let proxy = std::env::var("http_proxy").or_else(|_| std::env::var("HTTP_PROXY"));
    for kind in ["http_proxy", "https_proxy", "all_proxy"] {
        std::env::remove_var(kind);
        std::env::remove_var(kind.to_uppercase());
    }
    if let Some(proxy) = proxy.ok().filter(|proxy| !proxy.is_empty()) {
        std::env::set_var("http_proxy", proxy);
    }
}

/// Through http_proxy an http request goes by curl, which forwards it as urllib does and obeys no_proxy;
/// the HTTP library would ask the proxy for a CONNECT tunnel instead.
fn post(url: &str, body: &[u8]) -> Outcome<Reply> {
    let json = ("Content-Type", "application/json");
    if url.starts_with("https://") || std::env::var_os("http_proxy").is_none() {
        return http("POST", url, &[json], Some(body), TIMEOUT);
    }
    let limit = TIMEOUT.as_secs().to_string();
    #[rustfmt::skip]
    let command = [
        "curl", "-qsS", "--globoff", "--max-time", &limit, "-H", "Content-Type: application/json", "-H", "Expect:",
        "--data-binary", "@-", "-w", "\n%{http_code}", "--url", url,
    ];
    let done = run(&command, Some(body), Some(TIMEOUT + Duration::from_secs(2)))?;
    if done.code != 0 {
        return Err(String::from_utf8_lossy(&done.stderr).trim().into());
    }
    let cut = done.stdout.iter().rposition(|byte| *byte == b'\n');
    let (body, status) = done.stdout.split_at(cut.ok_or("curl gave no status")?);
    Ok(Reply {
        status: std::str::from_utf8(&status[1..])?.parse()?,
        body: body.to_vec(),
    })
}

fn ground(
    screenshot: &str,
    query: &str,
    [model, endpoint, format, coord_space]: &[String; 4],
) -> Outcome<Json> {
    let path = Path::new(screenshot);
    if !path.is_file() {
        return Err(format!("screenshot not found: {screenshot}").into());
    }
    let image = std::fs::read(path).map_err(|e| format!("cannot read {screenshot}: {e}"))?;
    let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
    let kind = if extension == "jpg" || extension == "jpeg" {
        "jpeg"
    } else {
        "png"
    };
    let action = format == "uitars";
    let (prompt, lead) = if action {
        (ACTION_PROMPT, "Click the following element")
    } else {
        (JSON_PROMPT, "Element to find")
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(&image);
    let request = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": prompt},
            {"role": "user", "content": [
                {"type": "text", "text": format!("{lead}: {query}")},
                {"type": "image_url", "image_url": {"url": format!("data:image/{kind};base64,{encoded}")}},
            ]},
        ],
        "max_tokens": 200,
        "temperature": 0.1,
        "stream": false,
    });
    let unreachable = |why: String| format!("vision endpoint {endpoint} unreachable: {why}");
    let reply = post(
        &format!("{endpoint}/chat/completions"),
        &serde_json::to_vec(&request)?,
    )
    .map_err(|e| unreachable(e.to_string()))?;
    if !(200..300).contains(&reply.status) {
        return Err(unreachable(format!("HTTP Error {}", reply.status)).into());
    }
    let body: serde_json::Value = serde_json::from_slice(&reply.body)
        .map_err(|e| format!("vision endpoint {endpoint} sent no JSON: {e}"))?;
    let content = body
        .pointer("/choices/0/message/content")
        .and_then(|content| content.as_str())
        .filter(|content| !content.is_empty())
        .ok_or_else(|| format!("vision model returned no content: {body}"))?;
    if action {
        parse_action(content, png_size(&image), coord_space)
    } else {
        parse_object(content)
    }
}

/// The merged mios.toml; a layer that cannot be read or parsed is named on stderr and only that layer is left out.
fn settings_table() -> toml::Value {
    use mios_resolver::layers::{merge_layer_files, resolve_layer_paths};
    config()
        .or_else(|_| {
            let mut layers = resolve_layer_paths(None);
            layers.retain(|layer| {
                merge_layer_files(&[layer])
                    .map_err(|error| eprintln!("mios-pc-vision: mios.toml layer skipped: {error}"))
                    .is_ok()
            });
            merge_layer_files(&layers)
        })
        .unwrap_or_else(|_| toml::Value::Table(Default::default()))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args = match parse(args) {
        Ok(args) if args.help => {
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Ok(args) => args,
        Err(error) => {
            eprintln!("{USAGE}\nmios-pc-vision: error: {error}");
            return 2;
        }
    };
    let settings = resolve(args.values, &settings_table());
    if !settings[1].starts_with("https://") {
        keep_http_proxy_only();
    }
    match ground(&args.words[0], &args.words[1], &settings) {
        Ok(result) if args.pretty => println!("{}", result.pretty(2, false, true)),
        Ok(result) => println!("{}", result.dumps(false, true)),
        Err(error) => {
            let [model, endpoint, format, _] = settings;
            let report = [
                ("error", error.to_string()),
                ("model", model),
                ("endpoint", endpoint),
                ("format", format),
            ];
            let report = report.map(|(key, value)| (key.to_owned(), Json::Str(value)));
            eprintln!("{}", Json::Dict(report.into()).dumps(false, true));
            return 1;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_arguments_settings_and_replies() {
        let words = |line: &[&str]| parse(&line.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        #[rustfmt::skip]
        let args = words(&["a.png", "--mod=m", "--pretty", "- the button", "--format", "json"]).unwrap();
        assert_eq!(args.words, ["a.png", "- the button"]);
        assert_eq!((args.values[0].as_deref(), args.pretty), (Some("m"), true));
        #[rustfmt::skip]
        let refused = [
            (&["a"][..], "the following arguments are required: query"),
            (&["a", "b", "c"], "unrecognized arguments: c"),
            (&["a", "b", "--model", "--pretty"], "argument --model: expected one argument"),
            (&["a", "b", "--coord-space", "x"], "argument --coord-space: invalid choice: 'x' (choose from 'image', 'thousand')"),
        ];
        for (line, error) in refused {
            assert_eq!(words(line).unwrap_err(), error, "{line:?}");
        }

        let table: toml::Value = toml::from_str(
            "[ai]\nvision_grounding_model = \"UI-TARS\"\nvision_grounding_endpoint = \"http://h/v1//\"",
        )
        .unwrap();
        let auto = Some("auto".to_owned());
        #[rustfmt::skip]
        let resolved = [
            ("--format auto defers", [None, None, auto.clone(), None], ["UI-TARS", "http://h/v1", "uitars", "image"]),
            ("options win", [auto, None, None, Some("thousand".into())], ["auto", "http://h/v1", "json", "thousand"]),
        ];
        for (label, given, settings) in resolved {
            assert_eq!(resolve(given, &table), settings, "{label}");
        }

        #[rustfmt::skip]
        let replies = [
            ("centre of a box", parse_action("Action: click(start_box='(10,20,31,41)')", None, "image"),
                Some(r#"{"x": 20, "y": 30, "confidence": 0.9, "reasoning": "Action: click(start_box='(10,20,31,41)')"}"#)),
            ("point in thousandths", parse_action("<point>500 250</point>", Some((1920.0, 1080.0)), "thousand"),
                Some(r#"{"x": 960, "y": 270, "confidence": 0.9, "reasoning": "<point>500 250</point>"}"#)),
            ("no coordinates", parse_action("none", None, "image"),
                Some(r#"{"x": -1, "y": -1, "confidence": 0.0, "reasoning": "no coords in reply: none"}"#)),
            ("fenced object", parse_object("```json\n{\"x\": 81.9, \"y\": \"56\", \"confidence\": 1}\n```"),
                Some(r#"{"x": 81, "y": 56, "confidence": 1.0, "reasoning": ""}"#)),
            ("true and null", parse_object(r#"{"x": true, "y": 2, "confidence": true, "reasoning": null}"#),
                Some(r#"{"x": 1, "y": 2, "confidence": 1.0, "reasoning": "None"}"#)),
            ("no object", parse_object("no object"), None),
            ("not JSON", parse_object("{x: 1}"), None),
            ("x is a word", parse_object(r#"{"x": "left"}"#), None),
        ];
        for (label, reply, found) in replies {
            let reply = reply.ok().map(|reply| reply.dumps(false, true));
            assert_eq!(reply.as_deref(), found, "{label}");
        }
    }

    #[test]
    fn grounds_through_the_endpoint_and_reports_its_errors() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1", server.server_addr());
        let mut settings = ["m".into(), endpoint, "json".into(), "image".into()];
        let worker = std::thread::spawn(move || {
            let mut request = server.recv().unwrap();
            let sent: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
            let body = r#"{"choices":[{"message":{"content":"{\"x\":1,\"y\":2}"}}]}"#;
            request
                .respond(tiny_http::Response::from_string(body))
                .unwrap();
            let failing = server.recv().unwrap();
            failing.respond(tiny_http::Response::empty(503)).unwrap();
            sent
        });
        let image = tempfile::Builder::new().suffix(".JPG").tempfile().unwrap();
        std::fs::write(image.path(), "abc").unwrap();
        let path = image.path().to_str().unwrap();
        let found = ground(path, "the OK button", &settings).unwrap();
        assert_eq!(found, answer(1, 2, 0.0, String::new()));
        settings[2] = "uitars".into();
        let error = ground(path, "q", &settings).unwrap_err().to_string();
        assert!(error.ends_with("unreachable: HTTP Error 503"), "{error}");
        let sent = worker.join().unwrap();
        let parts = &sent["messages"][1]["content"];
        assert_eq!(parts[0]["text"], "Element to find: the OK button");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,YWJj");
    }
}
