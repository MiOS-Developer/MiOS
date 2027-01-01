// AI-hint: Tests of the speech-to-text bridge: audio from a socket, a file or the keyboard's microphone button becomes words.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/audio_video_gpu.rs, usr/lib/mios/agent-pipe/mios_audio_stream.py, usr/share/doc/mios/manual/ch78-streaming-audio-whisper.md
use crate::support::*;
use serde_json::{json, Value};
use std::{
    error::Error, f64::consts::TAU, fs, io::Write, os::unix::fs::PermissionsExt,
    os::unix::net::UnixStream, path::Path, thread, time::Duration,
};

pub const CASES: &[Case] = &[
    (
        "the speech program explains itself and checks its settings",
        command_line,
    ),
    ("speech in a file becomes words within 150 ms", words),
    ("speech sent to the socket becomes words", socket),
    (
        "the Whisper address comes from the settings or is refused",
        address,
    ),
    (
        "the audio buffer keeps the newest sound and counts the rest",
        buffer,
    ),
    (
        "stopping keeps the last sound, and a lost session drops it",
        stopping,
    ),
    ("live words are typed once they are certain", live_words),
    ("long speech is cut into windows without loss", windows),
    (
        "the Whisper service is set up as its own container",
        service,
    ),
];

const PROGRAM: &str = "usr/lib/mios/agent-pipe/mios_audio_stream.py";

/// The program with these arguments, started as the on-screen keyboard does.
fn speech(args: &[&str]) -> Run {
    run("python3").args(["-I", "-B", PROGRAM]).args(args)
}

/// What a piece of Python that uses the program's own parts prints.
fn parts(code: &str) -> Result<Value, Box<dyn Error>> {
    let start = "import json, os, struct, sys\nsys.path.insert(0, 'usr/lib/mios/agent-pipe')\n\
                 import mios_audio_stream as mas\n";
    let out = run("python3").args(["-B", "-c", &format!("{start}{code}")]);
    Ok(serde_json::from_str(&out.ok()?)?)
}

/// A 440 Hz tone, loud enough to count as speech: 16000 samples of 16 bits a second.
fn tone(seconds: f64) -> Vec<u8> {
    let sample = |n: u32| (0.4 * 32767.0 * (TAU * 440.0 * f64::from(n) / 16000.0).sin()) as i16;
    let count = (seconds * 16000.0) as u32;
    (0..count).flat_map(|n| sample(n).to_le_bytes()).collect()
}

/// The events the program printed, one a line.
fn events(out: &str) -> Result<Vec<Value>, Box<dyn Error>> {
    let events = out.lines().map(serde_json::from_str);
    Ok(events.collect::<Result<_, _>>()?)
}

fn is_word(event: &Value) -> bool {
    event["type"] == "token" && event["token"].is_string() && event["latency_ms"].is_number()
}

/// Whether this is a number, and a smaller one.
fn below(value: &Value, limit: f64) -> bool {
    value.as_f64().is_some_and(|value| value < limit)
}

fn command_line() -> Check {
    let mode = fs::metadata(repo().join(PROGRAM))?.permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "not executable");
    has(&speech(&["-h"]).ok()?, &["usage:", "serve"])?;
    for args in [
        &["serve", "--dry-run"][..],
        &["transcribe", "--dry-run", "/dev/null"],
    ] {
        has(&speech(args).ok()?, &["Dry-run validated"])?;
    }
    let status: Value = serde_json::from_str(&speech(&["status"]).ok()?)?;
    assert_eq!(status["socket_path"], "/run/mios/audio-stream.sock");
    assert_eq!(status["latency_target_ms"], 150.0);
    Ok(())
}

fn words() -> Check {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("sound.pcm");
    let file = file.to_str().unwrap();
    let hear = |sound: &[u8]| {
        fs::write(file, sound)?;
        speech(&["transcribe", "--mock", "-v", file]).done()
    };
    let done = hear(&tone(0.35))?;
    let heard = events(&done.out)?;
    assert!(heard.iter().any(is_word), "{heard:?}");
    assert_eq!(heard.last().unwrap()["type"], "segment", "{heard:?}");
    // The times below leave out the last word, which is heard when the file ends.
    let mut words = heard.iter().filter(|event| event["type"] == "token");
    assert!(
        words.all(|word| below(&word["latency_ms"], 150.0)),
        "{heard:?}"
    );
    let (_, times) = done.err.split_once("Metrics: ").ok_or("no times")?;
    let times: Value = serde_json::from_str(times)?;
    assert!(times["total_tokens"].as_u64() > Some(0), "{times}");
    assert!(below(&times["p95_latency_ms"], 150.0), "{times}");
    assert!(times["sub_150ms_ratio"].as_f64() >= Some(0.95), "{times}");

    // Nothing, half a sample too many, and silence.
    for quiet in [0, 641, 3200] {
        let done = hear(&vec![0; quiet])?;
        assert_eq!((done.code, &*done.out), (0, ""), "{quiet}: {}", done.err);
    }
    let gone = "FileNotFoundError: Audio file not found: /no/a.wav";
    speech(&["transcribe", "--mock", "/no/a.wav"]).refused(gone)?;
    Ok(())
}

fn socket() -> Check {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("audio.sock");
    let at = path.to_str().unwrap();
    let server = speech(&["serve", "--mock", "--timeout", "3", "--socket", at]);
    let server = thread::spawn(move || server.done().map_err(|e| e.to_string()));
    let client = (0..400).find_map(|_| {
        thread::sleep(Duration::from_millis(50));
        UnixStream::connect(&path).ok()
    });
    // Dropped after sending, as a client that hangs up.
    let sent = client.map(|mut client| client.write_all(&tone(0.3)));
    let done = server.join().unwrap()?;
    sent.ok_or_else(|| format!("no socket in 20 s: {}", done.err))??;
    assert_eq!(done.code, 0, "{}", done.err);
    let heard = events(&done.out)?;
    assert!(heard.iter().any(is_word), "{heard:?}");
    assert!(!path.exists(), "the socket was left behind");
    Ok(())
}

fn address() -> Check {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    // The settings reader itself refuses a file without this port.
    let ports = "[ports]\nagent_pipe = 80\n";
    let network = "[network]\nloopback = \"127.0.0.9\"\n";
    write(&at("full.toml"), &format!("{network}{ports}whisper = 81\n"));
    write(&at("no-port.toml"), &format!("{network}{ports}"));
    write(&at("no-host.toml"), &format!("{ports}whisper = 81\n"));
    fs::write(at("sound.pcm"), tone(0.35))?;
    let with = |mut run: Run, settings: &Path, vars: &[(&str, &str)]| {
        run = run
            .env("MIOS_TOML", settings)
            .env("MIOS_VENDOR_TOML", settings);
        for layer in [
            "HOST_TOML",
            "USER_TOML",
            "VENDOR_TOML_D",
            "HOST_TOML_D",
            "USER_TOML_D",
        ] {
            run = run.env(&format!("MIOS_{layer}"), at("none"));
        }
        vars.iter()
            .fold(run, |run, (name, value)| run.env(name, value))
    };
    let port = ("MIOS_PORTS_WHISPER", "82");
    let host = ("MIOS_NETWORK_LOOPBACK", "localhost");
    for (settings, vars, wanted) in [
        ("full.toml", &[][..], "http://127.0.0.9:81/inference"),
        ("full.toml", &[port], "http://127.0.0.9:82/inference"),
        ("full.toml", &[port, host], "http://localhost:82/inference"),
        (
            "full.toml",
            &[port, ("MIOS_WHISPER_URL", "http://127.0.0.1:83")],
            "http://127.0.0.1:83/inference",
        ),
        (
            "full.toml",
            &[("MIOS_WHISPER_URL", "http://127.0.0.1:83/inference")],
            "http://127.0.0.1:83/inference",
        ),
        ("no-port.toml", &[], ""),
        ("no-host.toml", &[], ""),
    ] {
        let shown = with(speech(&["serve", "--dry-run"]), &at(settings), vars).ok()?;
        has(&shown, &[&format!("Whisper endpoint: {wanted}\n")])
            .map_err(|e| format!("{settings} {vars:?}: {e}\n{shown}"))?;
    }
    let sound = at("sound.pcm");
    let lost = speech(&["transcribe", sound.to_str().unwrap()]);
    with(lost, &at("no-port.toml"), &[]).refused("RuntimeError: Whisper URL unresolved")?;

    let shipped = [["network", "loopback"], ["ports", "whisper"]].map(|path| setting(&path));
    let (host, port) = (shipped[0].as_str().unwrap(), shipped[1].to_string());
    let shown = with(
        speech(&["serve", "--dry-run"]),
        &repo().join("usr/share/mios/mios.toml"),
        &[],
    );
    let wanted = format!("Whisper endpoint: http://{host}:{port}/inference\n");
    has(&shown.ok()?, &[&wanted])?;
    lacks(text(PROGRAM), &[&port])
}

fn buffer() -> Check {
    let seen = parts(
        "ring = mas.AudioRingBuffer(32000)
new = ring.get_metrics()
sound = b'\\x01\\x02' * 1600
wrote = [ring.write(sound), ring.available()]
back = [ring.read(3200) == sound, ring.available()]
for fill in b'\\x03\\x04', b'\\x05\\x06':
    ring.write(fill * 16500)
over = ring.get_metrics()
newest, sound = mas.AudioRingBuffer(32000), bytes(n % 251 for n in range(40000))
for at in range(0, 40000, 1000):
    newest.write(sound[at:at + 1000])
print(json.dumps([new['capacity_bytes'], new['occupancy_bytes'], wrote, back,
    over['dropped_frames'] > 0, over['occupancy_bytes'] <= 32000, newest.peek(40000) == sound[8000:]]))",
    )?;
    assert_eq!(
        seen,
        json!([32000, 0, [3200, 3200], [true, 0], true, true, true])
    );
    Ok(())
}

/// The stop button and the last bytes can come together, with half a sample already read.
fn stopping() -> Check {
    let seen = parts(
        "from unittest.mock import Mock
sound = struct.pack('<h', 4096) * (mas.SAMPLES_PER_FRAME + 32)
for lost in False, True:
    recorder, seat, pcm, voice = Mock(), Mock(), bytearray(sound[:1]), mas.VADDetector()
    reader, writer = os.pipe()
    os.write(writer, sound[1:])
    os.close(writer)
    recorder.stdout = os.fdopen(reader, 'rb')
    seat.check.side_effect = PermissionError if lost else None
    try:
        mas._stop_recording(recorder, seat, pcm, voice)
        refused = False
    except PermissionError:
        refused = True
    recorder.stdout.close()
    kept = 'all' if pcm == sound else 'none' if pcm == sound[:1] else len(pcm)
    print(',' if lost else '[', json.dumps([refused, kept, voice.speech_frames]))
print(']')",
    )?;
    assert_eq!(seen, json!([[false, "all", 2], [true, "none", 0]]));
    Ok(())
}

fn live_words() -> Check {
    // What was recognised, whether recording stopped and paused; then what stays a preview,
    // and what is typed with whether more follows.
    let steps = json!([
        ["Front senator", false, false, "Front senator", null],
        ["Front center.", false, false, "center.", ["Front", true]],
        ["Front center.", false, true, "", [" center.", true]],
        ["Front center. Left.", true, false, "", [" Left.", false]],
    ]);
    // A second phrase starts with a space.
    let next = json!([["Next phrase", true, true, "", [" Next phrase", false]]]);
    for (steps, separate) in [(steps, "False"), (next, "True")] {
        let seen = parts(&format!(
            "live, seen = mas._LiveTranscript(separate={separate}), []
for text, stopped, paused, *_ in json.loads('{steps}'):
    preview = live.update(text, stopped=stopped, paused=paused)
    seen.append([text, stopped, paused, preview, live.chunk() if live.ready else None])
print(json.dumps(seen))"
        ))?;
        assert_eq!(seen, steps);
    }
    Ok(())
}

fn windows() -> Check {
    let seen = parts(
        "count = mas.DEFAULT_SAMPLE_RATE * 42 + 33
sound = struct.pack(f'<{count}h', *(4096 + n % 997 for n in range(count)))
pcm, window, sizes, taken, same = bytearray(), mas._SpeechWindow(), [], 0, True
for at in range(0, len(sound), 8191):
    mas._append_pcm(pcm, window, sound[at:at + 8191])
    if size := window.boundary:
        same &= pcm[:size] == sound[taken:taken + size]
        taken += size
        sizes.append(size)
        window = mas._SpeechWindow.advance(pcm, size)
rest = sound[taken:] == pcm
pcm, silence, most = bytearray(), mas._SpeechWindow(), 0
for _ in range(200):
    mas._append_pcm(pcm, silence, bytes(8192))
    silence.trim_silence(pcm)
    most = max(most, len(pcm))
print(json.dumps({'sizes': sizes, 'whole': [same, rest], 'silence': most, 'speech': silence.speech_frames}))",
    )?;
    let second = 32000;
    let sizes: Vec<u64> = serde_json::from_value(seen["sizes"].clone())?;
    assert!(sizes.iter().all(|&size| size <= 9 * second), "{sizes:?}");
    assert!(sizes.iter().sum::<u64>() > 30 * second, "{sizes:?}");
    assert_eq!(
        seen["whole"],
        json!([true, true]),
        "sound was lost or doubled"
    );
    // Of silence only the last frames of 640 bytes stay.
    assert!(below(&seen["silence"], 11.0 * 640.0), "{seen}");
    assert_eq!(seen["speech"], 0);
    Ok(())
}

fn service() -> Check {
    let unit = setting(&["containers", "mios-whisper"]);
    for section in ["Unit", "Container", "Install", "Service"] {
        assert!(unit.get(section).is_some(), "no [{section}]");
    }
    let value = |key| unit["Container"][key].as_str().unwrap();
    assert_eq!(value("ContainerName"), "mios-whisper");
    assert_eq!(value("Pod"), "mios-ai.pod");
    has(value("Image"), &["whisper.cpp"])?;
    has(value("HealthCmd"), &["curl"])
}
