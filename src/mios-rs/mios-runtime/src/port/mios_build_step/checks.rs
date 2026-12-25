// AI-hint: Build steps for the last checks, lint and the build libraries: an INI check, a stand-in chat server, and taking a kernel module's signature off.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, automation/99-postcheck.sh, automation/lib/module-sign.sh
use super::Step;
use crate::support::{Json, Outcome};
use std::{collections::HashSet, fs, process::Command, thread};

pub const STEPS: &[Step] = &[
    ("ini-check", |args| told("ini-check", ini_check(args))),
    ("chat-stub", |args| told("chat-stub", chat_stub(args))),
    ("module-unsign", |args| {
        told("module-unsign", module_unsign(args))
    }),
];

fn told(step: &str, result: Outcome<i32>) -> i32 {
    result.unwrap_or_else(|e| {
        eprintln!("mios-build-step {step}: {e}");
        1
    })
}

/// FILE SECTION.KEY...: FILE is a well-formed INI file, repeats nothing and has every key.
fn ini_check(args: &[String]) -> Outcome<i32> {
    let (file, wanted) = args.split_first().ok_or("needs FILE SECTION.KEY...")?;
    let text = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
    let found = ini_keys(&text).map_err(|e| format!("{file}: {e}"))?;
    if let Some(key) = wanted.iter().find(|key| !found.contains(*key)) {
        return Err(format!("{file}: missing required key {key}").into());
    }
    println!("  {file} parses cleanly with all required sections/keys");
    Ok(0)
}

/// Every `[section]` and `section.key`, read as Python's strict configparser does: keys in lower case, `=` or `:`
/// after them, and a line indented deeper than its key goes on with the value.
fn ini_keys(text: &str) -> Result<HashSet<String>, String> {
    let (mut found, mut section, mut in_value, mut depth) =
        (HashSet::new(), String::new(), false, 0);
    for (n, line) in (1..).zip(text.lines()) {
        let body = line.trim();
        if body.is_empty() || body.starts_with(['#', ';']) {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if in_value && indent > depth {
            continue;
        }
        depth = indent;
        let header = body
            .strip_prefix('[')
            .and_then(|rest| Some(rest.rsplit_once(']')?.0));
        let name = if let Some(name) = header.filter(|name| !name.is_empty()) {
            (section, in_value) = (name.to_owned(), false);
            format!("[{name}]")
        } else {
            let key = body
                .split_once(['=', ':'])
                .map_or("", |(key, _)| key.trim_end());
            if section.is_empty() || key.is_empty() {
                return Err(format!(
                    "line {n} is neither a [section] nor a key = value of one"
                ));
            }
            in_value = true;
            format!("{section}.{}", key.to_lowercase())
        };
        if !found.insert(name.clone()) {
            return Err(format!("line {n} repeats {name}"));
        }
    }
    Ok(found)
}

/// TEXT COMMAND...: runs COMMAND with MIOS_AI_ENDPOINT on a loopback server that answers every chat with TEXT.
fn chat_stub(args: &[String]) -> Outcome<i32> {
    let [text, program, rest @ ..] = args else {
        return Err("needs TEXT COMMAND...".into());
    };
    let server = tiny_http::Server::http("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", server.server_addr());
    let answer = format!(
        r#"{{"choices": [{{"message": {{"content": {}}}}}]}}"#,
        Json::Str(text.clone()).dumps(false, true)
    );
    thread::spawn(move || {
        for mut request in server.incoming_requests() {
            std::io::copy(request.as_reader(), &mut std::io::sink()).ok();
            let json = tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap();
            request
                .respond(tiny_http::Response::from_string(answer.as_str()).with_header(json))
                .ok();
        }
    });
    let done = Command::new(program)
        .args(rest)
        .env("MIOS_AI_ENDPOINT", endpoint)
        .status();
    Ok(done
        .map_err(|e| format!("{program}: {e}"))?
        .code()
        .unwrap_or(1))
}

/// FILE: takes the appended signature off a kernel module; a module without one is left alone.
fn module_unsign(args: &[String]) -> Outcome<i32> {
    let [file] = args else {
        return Err("needs FILE".into());
    };
    let module = fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let Some(signed) = module.strip_suffix(b"~Module signature appended~\n") else {
        return Ok(0);
    };
    // struct module_signature: algo, hash, id_type, signer_len, key_id_len, pad[3], sig_len (be32)
    let sizes = signed.split_last_chunk::<12>().and_then(|(rest, info)| {
        let signature = u32::from_be_bytes([info[8], info[9], info[10], info[11]]) as usize;
        rest.len()
            .checked_sub(signature + usize::from(info[3]) + usize::from(info[4]))
    });
    let length = sizes.ok_or_else(|| format!("{file}: its signature is longer than the module"))?;
    fs::write(file, &module[..length]).map_err(|e| format!("{file}: {e}"))?;
    Ok(0)
}
