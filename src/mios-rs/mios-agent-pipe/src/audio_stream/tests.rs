// AI-hint: Tables over the voice typing session: phrase windows, agreed words, the session bus, the microphone, the speech service and the keyboard's commands.
// AI-related: src/mios-rs/mios-agent-pipe/src/audio_stream.rs, src/mios-rs/mios-tests/src/audio_video_gpu/speech_to_text.rs
use super::*;
use std::{io::BufRead, net::TcpListener, os::fd::OwnedFd};

fn tone(level: i16, samples: usize) -> Vec<u8> {
    level.to_le_bytes().repeat(samples)
}

fn hex(text: &str) -> Vec<u8> {
    let pairs = text.as_bytes().chunks(2);
    pairs
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn sound_is_cut_into_phrases_and_words_are_typed_once() {
    type Parts<'a> = &'a [(i16, usize)];
    // (speech frames, cursor, boundary, bytes kept)
    let rows: [(&str, Parts, [usize; 4]); 11] = [
        (
            "a pause",
            &[(4096, 16000), (0, 16000)],
            [65, 42240, 42240, 64000],
        ),
        ("below the threshold", &[(491, 16000)], [0, 6400, 0, 6400]),
        ("at the threshold", &[(492, 16000)], [50, 32000, 0, 32000]),
        ("the loudest sample", &[(-32768, 320)], [1, 640, 0, 640]),
        (
            "no pause at all",
            &[(4096, 160000)],
            [450, 288000, 288000, 320000],
        ),
        (
            "a quiet moment late",
            &[(4096, 112320), (0, 320), (4096, 9000)],
            [352, 225280, 225280, 243280],
        ),
        (
            "the first late moment",
            &[(4096, 111680), (0, 320), (4096, 9000)],
            [350, 224000, 224000, 242000],
        ),
        (
            "silence first",
            &[(0, 48000), (4096, 1000)],
            [3, 14720, 0, 14800],
        ),
        ("a short frame", &[(4096, 319)], [0, 0, 0, 638]),
        (
            "still the same phrase",
            &[(4096, 320), (0, 4800)],
            [16, 10240, 0, 10240],
        ),
        (
            "the phrase ends",
            &[(4096, 320), (0, 5120)],
            [16, 10880, 10880, 10880],
        ),
    ];
    for (label, parts, want) in rows {
        let sound: Vec<u8> = parts
            .iter()
            .flat_map(|(level, n)| tone(*level, *n))
            .collect();
        let (mut pcm, mut window) = (vec![], Window::default());
        for chunk in sound.chunks(8192) {
            window.append(&mut pcm, chunk);
            window.trim_silence(&mut pcm);
        }
        let got = [window.speech, window.cursor, window.boundary, pcm.len()];
        assert_eq!(got, want, "{label}");
    }

    // Unaligned reads of a long run: the pieces neither overlap nor lose the short end.
    let run: Vec<u8> = (0..RATE as usize * 42 + 33)
        .flat_map(|i| (4096 + (i % 97) as i16).to_le_bytes())
        .collect();
    let (mut pcm, mut window, mut taken) = (vec![], Window::default(), 0);
    for chunk in run.chunks(8191) {
        window.append(&mut pcm, chunk);
        if window.boundary > 0 {
            let cut = window.boundary;
            assert!(cut <= WINDOW_LIMIT && pcm[..cut] == run[taken..taken + cut]);
            taken += cut;
            window = Window::advance(&mut pcm, cut);
        }
    }
    assert!(taken > 30 * SECOND && pcm == run[taken..], "a long run");
    let (mut pcm, mut window) = (vec![], Window::default());
    for _ in 0..200 {
        window.append(&mut pcm, &[0; 8192]);
        window.trim_silence(&mut pcm);
        assert!(pcm.len() < 11 * FRAME && window.speech == 0, "silence");
    }

    // Each step: a reading, whether it is the last of its window, the open rest (None: refused), what is typed.
    type Step<'a> = (&'a str, bool, Option<&'a str>, &'a [(&'a str, bool)]);
    let (b256, b257) = ("b".repeat(256), "b".repeat(257));
    let (long, pair) = (
        format!("a {b256}"),
        format!("{} {}", "b".repeat(200), "c".repeat(60)),
    );
    let rows: [(&str, bool, &[Step]); 12] = [
        (
            "agreed words, then the rest",
            false,
            &[
                ("Front senator", false, Some("Front senator"), &[]),
                ("Front center.", false, Some("center."), &[("Front", true)]),
                ("Front center.", false, Some("center."), &[]),
                (
                    "Front center. Left.",
                    true,
                    Some(""),
                    &[(" center. Left.", false)],
                ),
            ],
        ),
        (
            "after an earlier phrase",
            true,
            &[("Next phrase", true, Some(""), &[(" Next phrase", false)])],
        ),
        (
            "case and punctuation do not matter",
            false,
            &[
                ("One, TWO. three", false, Some("One, TWO. three"), &[]),
                (
                    "one two! three",
                    false,
                    Some("three"),
                    &[("one two!", true)],
                ),
                ("ONE Two: three", true, Some(""), &[(" three", false)]),
            ],
        ),
        (
            "folded letters",
            false,
            &[
                ("Straße x", false, Some("Straße x"), &[]),
                ("STRASSE x", false, Some("x"), &[("STRASSE", true)]),
            ],
        ),
        (
            "only punctuation",
            false,
            &[
                ("... a", false, Some("... a"), &[]),
                ("... a", false, Some("a"), &[("...", true)]),
            ],
        ),
        (
            "found again behind new words",
            false,
            &[
                ("a b c d", false, Some("a b c d"), &[]),
                ("a b c d", false, Some("d"), &[("a b c", true)]),
                ("so, A b C. d e", true, Some(""), &[(" d e", false)]),
            ],
        ),
        (
            "two places, still talking",
            false,
            &[
                ("a b c d", false, Some("a b c d"), &[]),
                ("a b c d", false, Some("d"), &[("a b c", true)]),
                ("q a b c a b c e", false, Some(""), &[]),
                ("x y", true, None, &[]),
            ],
        ),
        (
            "one typed word is no anchor",
            false,
            &[
                ("a b", false, Some("a b"), &[]),
                ("a b", false, Some("b"), &[("a", true)]),
                ("x a b", true, None, &[]),
            ],
        ),
        (
            "a word as long as a commit",
            false,
            &[(&b256, true, Some(""), &[(&b256, false)])],
        ),
        (
            "a longer one",
            false,
            &[(&b257, true, Some(""), &[("", false)])],
        ),
        (
            "its space counts",
            false,
            &[(&long, true, Some(""), &[("a", true), ("", false)])],
        ),
        (
            "split between words",
            false,
            &[(
                &pair,
                true,
                Some(""),
                &[(&pair[..200], true), (&pair[200..], false)],
            )],
        ),
    ];
    for (label, separate, steps) in rows {
        let mut transcript = Transcript {
            separate,
            ..Default::default()
        };
        for (text, stopped, open, typed) in steps {
            let got = transcript.update(text, *stopped);
            assert_eq!(got.as_deref(), *open, "{label}: {text}");
            for want in *typed {
                // An empty text stands for the refusal of a word that is too long.
                let got = transcript.chunk().unwrap_or_default();
                assert_eq!((got.0.as_str(), got.1), *want, "{label}: {text}");
                if want.0.is_empty() {
                    transcript.ready.clear();
                }
            }
            assert!(transcript.ready.is_empty(), "{label}: {text}");
        }
    }
}

/// Messages as another D-Bus implementation writes them. The answers are to call 0x11223344, of user 0x55667788.
const REPLY: &str = "6c0201018401000009000000180000000801670005617b73767d00000000000005017500030000007c010000000000000400000053656174000428736f290000050000007365617430000000020000002f730000000000000400000055736572000428756f290000e8030000020000002f75000000000000060000004163746976650001620000000100000000000000040000005479706500017300070000007761796c616e64000900000054696d657374616d700001740000000000000000cb04fb711f01000005000000536d616c6c00016e0000feff040000004761696e0001640000000000000000000000e03f040000004c69737400066128756179290000000018000000070000000200000001020000000000000800000000000000030000004d61700005617b73767d00001300000000000000010000006b0001730000000002000000c3bc000000000000060000005369676e6564000178000000fbffffffffffffff010000005900017900090000000000000200000047670001670005617b73767d0000000000000000010000004900016900000000f9ffffff01000000510001710000ffff";
const SIGNAL: &str = "6c04010131000000020000006200000001016f00020000002f70000000000000020173001f0000006f72672e667265656465736b746f702e444275732e50726f7065727469657300080167000873617b73767d6173000000030173001100000050726f706572746965734368616e6765640000000000000001000000780000001400000000000000060000004163746976650001620000000000000009000000040000005365617400";
const CALL: &str = "6c0100010d000000050000005300000001016f00020000002f700000000000000201730003000000612e62000000000006017300160000006f72672e667265656465736b746f702e6c6f67696e31000008016700027573000301730002000000476f000000000000921000000400000072756c6500";

const NAME: &str =
    "6c02010109000000090000001000000008016700017300000501750044332211040000003a312e3700";
const PATH: &str = "6c02010107000000090000001000000008016700016f00000501750044332211020000002f7000";
const SESSION_IS: &str = "6c020101cc00000009000000180000000801670005617b73767d0000000000000501750044332211c4000000000000000400000053656174000428736f290000050000007365617430000000020000002f730000000000000400000055736572000428756f29000088776655020000002f7500000000000005000000436c6173730001730000000004000000757365720000000000000000040000005479706500017300070000007761796c616e64000600000041637469766500016200000001000000000000000a0000004c6f636b656448696e74000162000000000000000600000052656d6f746500016200000000000000";
const ERROR: &str = "6c0301010700000009000000200000000401730005000000612e622e4300000008016700017300000501750044332211020000006e6f00";
/// Sent to one connection: Lock, and a body of a kind that is not read.
const DIRECT_LOCK: &str = "6c04010100000000020000005500000001016f00020000002f70000000000000020173001e0000006f72672e667265656465736b746f702e6c6f67696e312e53657373696f6e000006017300040000003a312e370000000003017300040000004c6f636b00000000";
const DIRECT_ODD: &str = "6c04010112000000020000006400000001016f00020000002f70000000000000020173001e0000006f72672e667265656465736b746f702e6c6f67696e312e53657373696f6e000006017300040000003a312e37000000000801670005617b69737d00000000000003017300030000004f646400000000000a0000000000000001000000010000007800";
const LOCK: &str = "6c04010100000000020000004500000001016f00020000002f70000000000000020173001e0000006f72672e667265656465736b746f702e6c6f67696e312e53657373696f6e000003017300040000004c6f636b00000000";

/// A bus that gives these answers, one for each call, and closes after the last if `close`.
fn bus(answers: Vec<String>, close: bool) -> UnixStream {
    let (ours, mut bus) = UnixStream::pair().unwrap();
    std::thread::spawn(move || -> Option<()> {
        let mut lines = std::io::BufReader::new(bus.try_clone().unwrap());
        let mut line = String::new();
        lines.read_line(&mut line).ok()?;
        let uid: String = own_uid()
            .to_string()
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(line, format!("\0AUTH EXTERNAL {uid}\r\n"));
        bus.write_all(b"OK 0123\r\n").ok()?;
        let mut begin = [0; 7];
        lines.read_exact(&mut begin).ok()?;
        let (mut input, mut chunk) = (vec![], [0; 4096]);
        for (at, answer) in answers.iter().enumerate() {
            while message(&mut input).unwrap().is_none() {
                let count = lines.read(&mut chunk).ok().filter(|n| *n > 0)?;
                input.extend(&chunk[..count]);
            }
            let wire = |number: u32| number.to_le_bytes().map(|b| format!("{b:02x}")).concat();
            if at == 0 && close {
                // A new connection may wait longer than any later answer.
                std::thread::sleep(Seat::PATIENCE * 6 / 5);
            }
            let answer = answer.replace("44332211", &wire(at as u32 + 1));
            bus.write_all(&hex(&answer.replace("88776655", &wire(own_uid()))))
                .ok()?;
        }
        while !close && lines.read(&mut chunk).ok()? > 0 {}
        Some(())
    });
    ours
}

#[test]
fn the_microphone_stays_open_only_for_the_session_in_front() {
    let reply = message(&mut hex(REPLY)).unwrap().unwrap();
    let want = json!([{"Seat": ["seat0", "/s"], "User": [1000, "/u"], "Active": true, "Type": "wayland",
        "Timestamp": 1234567890123u64, "Small": -2, "Gain": 0.5, "List": [[7, [1, 2]], [8, []]], "Map": {"k": "ü"},
        "Signed": -5, "Y": 9, "Gg": "a{sv}", "I": -7, "Q": 65535}]);
    assert_eq!((reply.kind, reply.answers, json!(reply.body)), (2, 3, want));
    let call = [LOGIN, "/p", "a.b", "Go"];
    let mut ours = call_bytes(5, call, &[Arg::Number(4242), Arg::Text("rule")]);
    assert_eq!(message(&mut ours), message(&mut hex(CALL)), "a call");
    assert!(ours.is_empty());
    // A message in pieces waits for its end; a damaged one ends the connection.
    for cut in 0..hex(SIGNAL).len() {
        assert_eq!(
            message(&mut hex(SIGNAL)[..cut].to_vec()),
            Ok(None),
            "{cut} bytes"
        );
    }
    for (label, at, byte) in [
        ("byte order", 0, b'B'),
        ("too large", 7, 0x7f),
        ("a length", 120, 0xff),
    ] {
        let mut bytes = hex(SIGNAL);
        bytes[at] = byte;
        assert_eq!(message(&mut bytes), Err(()), "{label}");
    }

    for kind in ["a()", "()", "a{", "a", "(u", "z"] {
        let (bytes, at) = (&[8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], 0);
        let got = Wire { bytes, at }.value(&mut kind.as_bytes(), 9);
        assert_eq!(got, None, "{kind}");
    }

    let fine = json!({"Seat": ["seat0", "/s"], "User": [own_uid(), "/u"], "Class": "user", "Type": "wayland",
        "Active": true, "LockedHint": false, "Remote": false});
    assert!(allowed(&fine, "seat0"));
    for (name, value) in [
        ("Seat", json!(["seat1", "/s"])),
        ("User", json!([own_uid() + 1, "/u"])),
        ("Class", json!("greeter")),
        ("Type", json!("tty")),
        ("Active", json!(false)),
        ("LockedHint", json!(true)),
        ("Remote", json!(true)),
    ] {
        let mut session = fine.clone();
        session[name] = value;
        assert!(!allowed(&session, "seat0"), "{name}");
        session.as_object_mut().unwrap().remove(name);
        assert!(!allowed(&session, "seat0"), "no {name}");
    }
    for (changes, gone, want) in [
        (json!({"LockedHint": true}), json!([]), true),
        (json!({"Active": false}), json!([]), true),
        (json!({"Seat": ["seat0", "/s"]}), json!([]), true),
        (json!({"Type": "wayland"}), json!([]), true),
        (json!({"Remote": false}), json!([]), true),
        (json!({}), json!(["IdleHint", "Active"]), true),
        (json!({}), json!(["User"]), true),
        (
            json!({"LockedHint": false, "Active": true, "IdleHint": true}),
            json!([]),
            false,
        ),
        (json!({}), json!(["Type", "Remote"]), false),
    ] {
        let mut signal = message(&mut hex(SIGNAL)).unwrap().unwrap();
        signal.body = vec![json!("any"), changes.clone(), gone.clone()];
        assert_eq!(revokes(&signal), want, "{changes} {gone}");
        signal.name = "a.b.Unlock".into();
        assert!(!revokes(&signal));
    }

    let other = LOCK.replace("2f7000", "2f7100");
    let with = |signal: &str| format!("{SESSION_IS}{signal}");
    let locked = SESSION_IS.replacen(
        "48696e7400016200000000000000",
        "48696e7400016200000001000000",
        1,
    );
    for (label, state, close, opens, [plain, asked]) in [
        ("in front", SESSION_IS.to_owned(), false, true, [true, true]),
        ("locked", locked, false, false, [false; 2]),
        ("no session", ERROR.into(), false, false, [false; 2]),
        ("locked later", with(LOCK), false, true, [false; 2]),
        ("switched later", with(SIGNAL), false, true, [false; 2]),
        (
            "another session locked",
            with(&other),
            false,
            true,
            [true, true],
        ),
        (
            "another program says so",
            with(DIRECT_LOCK),
            false,
            true,
            [true, true],
        ),
        (
            "another program sends more",
            with(DIRECT_ODD),
            false,
            true,
            [true, true],
        ),
        ("the bus is gone", SESSION_IS.into(), true, true, [false; 2]),
    ] {
        let answers = [NAME, PATH, NAME, NAME, &state, SESSION_IS];
        let asked_for = if close { 5 } else { 6 };
        let stream = bus(
            answers[..asked_for].iter().map(|a| a.to_string()).collect(),
            close,
        );
        let seat = Seat::open(stream, 4242, "seat0".into());
        assert_eq!(seat.is_some(), opens, "{label}");
        let Some(mut seat) = seat else { continue };
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(seat.check(false).is_some(), plain, "{label}");
        assert_eq!(seat.check(true).is_some(), asked, "{label}, asked");
    }
    let place = tempfile::tempdir().unwrap();
    let _bus = std::os::unix::net::UnixListener::bind(place.path().join("a_bus")).unwrap();
    let place = place.path().display();
    for (address, there) in [
        (format!("unix:path={place}/a_bus"), true),
        (format!("unix:path={place}/a%5fbus,guid=12"), true),
        (format!("unix:guid=12,path={place}/a_bus"), true),
        (
            format!("tcp:host=::1;unix:path={place}/none;unix:path={place}/a_bus"),
            true,
        ),
        (format!("unix:path={place}/none"), false),
        (format!("{place}/a_bus"), false),
        (String::new(), false),
    ] {
        assert_eq!(system_bus(&address).is_some(), there, "{address}");
    }
    let silent = bus(vec![NAME.into()], false);
    assert!(
        Seat::open(silent, 4242, "seat0".into()).is_none(),
        "no answer"
    );
}

#[test]
fn only_the_chosen_microphone_is_heard() {
    let props = json!({"object.serial": 812, "media.class": "Audio/Source", "device.api": "alsa", "device.id": null,
        "node.description": " Desk  Mic ", "node.name": "input"});
    let node = json!({"id": 57, "type": "PipeWire:Interface:Node", "info": {"props": props}});
    let (gone, good) = (json!("-"), Some("Desk Mic"));
    for (name, value, want) in [
        ("object.serial", json!("812"), good),
        ("object.serial", json!(813), None),
        ("object.serial", gone.clone(), None),
        ("media.class", json!("Audio/Sink"), None),
        ("device.api", json!("bluez5"), good),
        ("device.api", json!("jack"), None),
        ("device.id", gone.clone(), None),
        ("node.virtual", json!(true), None),
        ("node.virtual", json!("TRUE"), None),
        ("node.virtual", json!("false"), good),
        ("stream.capture.sink", json!(1), None),
        ("node.description", gone.clone(), Some("input")),
        ("node.description", json!("  "), Some("")),
        ("node.description", json!(5), None),
    ] {
        let mut node = node.clone();
        let props = node["info"]["props"].as_object_mut().unwrap();
        props.insert(name.into(), value.clone());
        props.retain(|_, value| *value != gone);
        let listed = json!([{"type": "PipeWire:Interface:Core"}, node]).to_string();
        assert_eq!(
            described(listed.as_bytes(), "57", "812").as_deref(),
            want,
            "{name} {value}"
        );
    }
    for listed in [
        "",
        "{}",
        "[]",
        "[1]",
        r#"[{"id": 57}]"#,
        r#"[{"type": "PipeWire:Interface:Node"}]"#,
    ] {
        assert_eq!(described(listed.as_bytes(), "57", "812"), None, "{listed}");
    }
    for source in [
        "", "57", "0:812", "57:0", "a:b", "57:812:1", "-57:812", "57: 812",
    ] {
        assert_eq!(microphone(source), None, "{source}");
    }
}

#[test]
fn the_speech_service_is_asked_on_this_machine_only() {
    for (toml, want) in [
        (
            "[network]\nloopback = '127.0.0.1'\n[ports]\nwhisper = 8178",
            Some("http://127.0.0.1:8178/inference"),
        ),
        (
            "[network]\nloopback = '::1'\n[ports]\nwhisper = 65535",
            Some("http://[::1]:65535/inference"),
        ),
        (
            "[network]\nloopback = '10.1.2.3'\n[ports]\nwhisper = 8178",
            None,
        ),
        (
            "[network]\nloopback = 'localhost'\n[ports]\nwhisper = 8178",
            None,
        ),
        (
            "[network]\nloopback = '127.0.0.1'\n[ports]\nwhisper = 0",
            None,
        ),
        (
            "[network]\nloopback = '127.0.0.1'\n[ports]\nwhisper = 65536",
            None,
        ),
        (
            "[network]\nloopback = '127.0.0.1'\n[ports]\nwhisper = '8178'",
            None,
        ),
        ("[ports]\nwhisper = 8178", None),
    ] {
        assert_eq!(service(toml).find().as_deref(), want, "{toml}");
    }
    let sized = |body: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    for (label, reply, want) in [
        (
            "words",
            sized(r#"{"text": " One two.\n"}"#),
            Some("One two."),
        ),
        (
            "accents",
            sized(r#"{"text": "\u00fcber \ud83d\ude00"}"#),
            Some("über 😀"),
        ),
        ("no sound", sized(r#"{"text": " [BLANK_AUDIO]\n"}"#), None),
        ("silence", sized(r#"{"text": "[Silence]"}"#), None),
        ("empty", sized(r#"{"text": "  "}"#), None),
        ("two lines", sized(r#"{"text": "a\nb"}"#), None),
        ("a hidden space", sized(r#"{"text": "a\u00a0b"}"#), None),
        ("half a letter", sized(r#"{"text": "a \ud800"}"#), None),
        ("no text", sized("{}"), None),
        ("a number", sized(r#"{"text": 5}"#), None),
        ("no JSON", sized("<html>"), None),
        (
            "up to the end",
            "HTTP/1.1 200 OK\r\n\r\n{\"text\": \"open\"}".into(),
            Some("open"),
        ),
        (
            "whole but cut short",
            "HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n{\"text\": \"whole\"}".into(),
            Some("whole"),
        ),
        (
            "cut short",
            "HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n{\"text\": \"who".into(),
            None,
        ),
        (
            "a cut stream",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n11\r\n{\"text\": \"whole\"}\r\n"
                .into(),
            None,
        ),
        (
            "too long",
            sized(&format!("{}{{\"text\": \"late\"}}", " ".repeat(65536))),
            None,
        ),
        (
            "just short enough",
            sized(&format!("{}{{\"text\": \"fits\"}}", " ".repeat(65519))),
            Some("fits"),
        ),
        (
            "another status",
            "HTTP/1.1 201 OK\r\nContent-Length: 15\r\n\r\n{\"text\": \"yes\"}".into(),
            None,
        ),
        (
            "sent elsewhere",
            "HTTP/1.1 307 Go\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n".into(),
            None,
        ),
        ("nothing", String::new(), None),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (mut asked, mut chunk) = (vec![], [0; 4096]);
            while !asked.ends_with(b"--\r\n") {
                let count = stream.read(&mut chunk).unwrap();
                asked.extend(&chunk[..count]);
            }
            stream.write_all(reply.as_bytes()).unwrap();
            asked
        });
        let mut service = service(&format!(
            "[network]\nloopback = '127.0.0.1'\n[ports]\nwhisper = {port}"
        ));
        // The odd byte is half a sample.
        assert_eq!(
            service.recognise(b"\x01\x02\x03\x04\x05").as_deref(),
            want,
            "{label}"
        );
        let asked = server.join().unwrap();
        let asked: String = asked.iter().map(|b| *b as char).collect();
        let boundary = asked
            .split("boundary=")
            .nth(1)
            .unwrap()
            .split("\r\n")
            .next()
            .unwrap();
        assert!(
            boundary.starts_with("----MiOSWhisperBoundary0x"),
            "{boundary}"
        );
        let field = |name: &str, value: &str| {
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
        };
        let form = [
            field("language", "en"),
            field("temperature", "0.0"),
            field("response_format", "json"),
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n"),
            "Content-Type: audio/wav\r\n\r\nRIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\u{80}\x3e\0\0\0\x7d\0\0".into(),
            format!("\x02\0\x10\0data\x04\0\0\0\x01\x02\x03\x04\r\n--{boundary}--\r\n"),
        ];
        assert!(asked.starts_with("POST /inference HTTP/1.1\r\n"), "{asked}");
        assert!(
            asked.ends_with(&format!("\r\n\r\n{}", form.concat())),
            "{asked:?}"
        );
    }
}

fn service(toml: &str) -> Service {
    Service {
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap(),
        app: App::for_test(toml, &[]),
        url: None,
    }
}

/// The keyboard: notes every event and answers it with the next command that waits for such an event.
struct Keyboard {
    commands: Option<std::io::PipeWriter>,
    answers: Vec<(&'static str, &'static str)>,
    seen: Vec<String>,
    line: Vec<u8>,
}

impl Write for Keyboard {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.line.extend(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let event: Value = serde_json::from_slice(&std::mem::take(&mut self.line))?;
        let state = event["state"].as_str().unwrap();
        let more = event
            .get("more")
            .map_or(String::new(), |more| format!(" more={more}"));
        self.seen
            .push(format!("{state} {}{more}", event["text"].as_str().unwrap()));
        if let Some(at) = self.answers.iter().position(|(on, _)| *on == state) {
            match self.answers.remove(at).1 {
                "close" => self.commands = None,
                command => self
                    .commands
                    .as_mut()
                    .unwrap()
                    .write_all(command.as_bytes())?,
            }
        }
        Ok(())
    }
}

#[test]
fn a_session_runs_until_stop_or_the_first_fault() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, parts: &[Vec<u8>]| {
        std::fs::write(dir.path().join(name), parts.concat()).unwrap()
    };
    file("phrase", &[tone(4096, 4800), tone(0, 6400)]);
    // No zero byte, so that the shell can hold it: a busy machine must not miss the time a recorder has to end.
    file("words", &[tone(0x1010, 3200)]);
    file("odd", &[tone(0x1010, 3200), vec![0x10]]);
    file("quiet", &[tone(0, 6400)]);
    file("long", &[tone(4096, 30 * RATE as usize)]);
    let long = "b".repeat(257);
    let typed = [
        "recording mic",
        "stable one two",
        "partial ",
        "commit one two more=true",
    ];
    let insert = ("stable", "insert\n");
    type Row<'a> = (
        &'a str,
        &'a str,                            // the recorder, after it noted its number
        &'a [Option<&'a str>], // what the recogniser makes of each piece; the last stays
        &'a [(&'static str, &'static str)], // commands by the event they answer
        usize,                 // checks of the seat until it is refused
        Option<&'static str>,  // the events after `typed`, or all when they begin with "="
    );
    const WAIT: &str = "cat phrase; exec sleep 30";
    let rows: &[Row] = &[
        (
            "stopped in silence",
            WAIT,
            &[Some("one two")],
            &[insert, ("commit", "stop\n")],
            9999,
            Some("processing "),
        ),
        (
            "words after the last phrase",
            "w=$(cat words); trap 'printf %s \"$w\"; exit' TERM; cat phrase; while :; do sleep 0.02; done",
            &[Some("one two"), Some("last, words")],
            &[insert, ("commit", "stop\n"), ("final", "insert\n")],
            9999,
            Some("processing |final last, words|commit  last, words more=false"),
        ),
        (
            "locked while it stops",
            "w=$(cat words); trap '>stopped; printf %s \"$w\"; exit' TERM; cat phrase; while :; do sleep 0.02; done",
            &[Some("one two"), Some("last, words")],
            &[insert, ("commit", "stop\n"), ("final", "insert\n")],
            9999,
            None,
        ),
        (
            "half a sample at the end",
            "w=$(cat odd); trap 'printf %s \"$w\"; exit' TERM; cat phrase; while :; do sleep 0.02; done",
            &[Some("one two")],
            &[insert, ("commit", "stop\n")],
            9999,
            None,
        ),
        (
            "a recorder that ignores Stop",
            "trap '' TERM; cat phrase; while :; do sleep 0.02; done",
            &[Some("one two")],
            &[insert, ("commit", "stop\n")],
            9999,
            Some("processing "),
        ),
        (
            "one failure",
            WAIT,
            &[None, Some("one two")],
            &[insert, ("commit", "stop\n")],
            9999,
            Some("processing "),
        ),
        (
            "two failures",
            WAIT,
            &[None, None, Some("one two")],
            &[],
            9999,
            Some("=recording mic|error Local recognition unavailable. Tap Mic to retry."),
        ),
        (
            "the microphone is gone",
            "exit 0",
            &[None],
            &[],
            9999,
            Some("=recording mic|error Microphone disconnected. Select a microphone to resume."),
        ),
        (
            "only silence",
            "cat quiet; exec sleep 30",
            &[None],
            &[("recording", "stop\n")],
            9999,
            Some("=recording mic|processing |error No speech detected"),
        ),
        (
            "too slow",
            "cat long; exec sleep 30",
            &[Some("wait")],
            &[],
            9999,
            Some("=recording mic|error Local recognition fell behind. Tap Mic to resume."),
        ),
        (
            "a word too long",
            WAIT,
            &[Some(&long)],
            &[insert],
            9999,
            Some("=recording mic|stable LONG|partial |error Word too long. Earlier words kept."),
        ),
        (
            "insert with nothing to insert",
            WAIT,
            &[None],
            &[("recording", "insert\n")],
            9999,
            Some("=recording mic"),
        ),
        (
            "an unknown command",
            WAIT,
            &[None],
            &[("recording", "keep\nstart\n")],
            9999,
            Some("=recording mic"),
        ),
        (
            "two stops",
            "cat quiet; exec sleep 30",
            &[None],
            &[("recording", "stop\nstop\n")],
            9999,
            Some("=recording mic|processing "),
        ),
        (
            "the keyboard is gone",
            WAIT,
            &[None],
            &[("recording", "close")],
            9999,
            Some("=recording mic"),
        ),
        (
            "the keyboard is silent",
            "exec sleep 30",
            &[None],
            &[],
            9999,
            Some("=recording mic"),
        ),
        ("locked at once", WAIT, &[None], &[], 0, None),
    ];
    for (label, script, replies, answers, checks, then) in rows {
        let (input, commands) = std::io::pipe().unwrap();
        if !label.starts_with("the keyboard is") {
            let mut commands = commands.try_clone().unwrap();
            std::thread::spawn(move || {
                while commands.write_all(b"keep\n").is_ok() {
                    std::thread::sleep(Duration::from_millis(300));
                }
            });
        }
        let mut keyboard = Keyboard {
            commands: Some(commands),
            answers: answers.to_vec(),
            seen: vec![],
            line: vec![],
        };
        let mut recorder = Command::new("sh");
        recorder
            .args(["-c", &format!("echo $$ >pid; {script}")])
            .current_dir(&dir);
        let [pid, stopped] = ["pid", "stopped"].map(|name| dir.path().join(name));
        let _ = (std::fs::remove_file(&pid), std::fs::remove_file(&stopped));
        let mut left = *checks;
        let mut seat = |_: bool| {
            left = left.checked_sub(1)?;
            (!stopped.exists()).then_some(())
        };
        let mut replies: Vec<Option<String>> = replies.iter().map(|r| r.map(Into::into)).collect();
        let recognise = move |_: &[u8]| {
            if replies[0].as_deref() == Some("wait") {
                std::thread::sleep(Duration::from_secs(3));
            }
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                replies[0].clone()
            }
        };
        let input = File::from(OwnedFd::from(input));
        let ended = dictate(
            &input,
            &mut keyboard,
            &mut seat,
            recorder,
            "mic",
            move || Some(recognise),
        );
        let mut want = if *checks == 0 {
            vec!["recording mic"]
        } else {
            typed.to_vec()
        };
        match then {
            Some(all) if all.starts_with('=') => want = all[1..].split('|').collect(),
            more => want.extend(more.iter().flat_map(|more| more.split('|'))),
        }
        let seen: Vec<_> = keyboard
            .seen
            .iter()
            .map(|line| line.replace(&long, "LONG"))
            .collect();
        assert_eq!(seen, want, "{label}");
        assert_eq!(ended.is_some(), then.is_some(), "{label}");
        if let Ok(pid) = std::fs::read_to_string(pid) {
            // SAFETY: signal 0 only asks whether the process is there.
            let there = unsafe { libc::kill(pid.trim().parse().unwrap(), 0) } == 0;
            assert!(!there, "{label}: the recorder is still there");
        }
    }
}
