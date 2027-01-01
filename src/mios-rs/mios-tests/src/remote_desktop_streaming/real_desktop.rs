// AI-hint: Opt-in checks of the native RDP server on a real desktop session: its colours as an RDP client decodes them, who may sign in and over which TLS, and the certificate helper. They make one headless output and leave everything else as it was.
// AI-related: src/mios-rdp-server/crates/mios-rdp-server/src/main.rs, src/mios-rdp-server/crates/mios-rdp-priv/src/main.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming/rdp_server.rs
use super::{rdp_server, stage::*};
use crate::support::*;
use serde_json::{from_str, json, Value};
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const OUTPUT: &str = "HEADLESS-MIOS-SCALETEST";
const PORT: u16 = 18301;
const USER: &str = "mios-rdp-test";
const CLIENT: &[&str] = &["/sec:tls", "/gfx:AVC420", "/size:1100x2080", "-clipboard"];
const HELPER: &str = "/run/mios-rdp-priv.sock";

pub fn var(name: &str) -> String {
    std::env::var(name)
        .unwrap_or_else(|_| panic!("{name} is not set: run this from the desktop session"))
}
pub fn wait(seconds: f64) {
    thread::sleep(Duration::from_secs_f64(seconds));
}
/// Waits for a program to end, and ends it when the time is up.
pub fn ends(child: &mut Child, seconds: f64, signal: &str) {
    let limit = Instant::now() + Duration::from_secs_f64(seconds);
    while Instant::now() < limit {
        if child.try_wait().unwrap().is_some() {
            return;
        }
        wait(0.1);
    }
    let _ = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status();
    let limit = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > limit {
            let _ = child.kill();
        }
        wait(0.1);
    }
}
fn hyprctl(args: &[&str]) -> String {
    String::from_utf8(Command::new("hyprctl").args(args).output().unwrap().stdout).unwrap()
}
fn outputs() -> Vec<Value> {
    from_str(&hyprctl(&["-j", "monitors", "all"])).unwrap()
}
fn test_output() -> bool {
    outputs()
        .iter()
        .any(|m| m["name"].as_str().unwrap().starts_with(OUTPUT))
}
/// What a check must leave as it found it.
fn surroundings() -> Vec<String> {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    let mut found = vec![mounts.matches("fuse.portal").count().to_string()];
    for own in outputs()
        .iter()
        .filter(|m| !m["name"].as_str().unwrap().starts_with(OUTPUT))
    {
        let keys = ["name", "width", "height", "scale", "x", "y", "transform"];
        let rate = own["refreshRate"].as_f64().unwrap().round();
        found.push(format!("{:?} {rate}", keys.map(|key| own[key].to_string())));
    }
    for device in ["@DEFAULT_AUDIO_SINK@", "@DEFAULT_AUDIO_SOURCE@"] {
        let told = Command::new("wpctl").args(["inspect", device]).output();
        let told = told
            .map(|t| String::from_utf8_lossy(&t.stdout).into_owned())
            .unwrap_or_default();
        found.push(
            told.lines()
                .next()
                .unwrap_or("none")
                .split(',')
                .next()
                .unwrap()
                .into(),
        );
    }
    found
}
/// Runs a check and then compares its surroundings.
pub fn unchanged<T>(check: impl FnOnce() -> T) -> T {
    let before = surroundings();
    assert!(!test_output(), "an earlier test output is still there");
    let result = check();
    assert_eq!(surroundings(), before);
    assert!(!test_output(), "the test output is still there");
    let watchdog = fs::read_to_string("/sys/class/watchdog/watchdog0/state");
    assert!(
        watchdog.is_ok_and(|state| state.trim() == "inactive"),
        "the machine's watchdog was started"
    );
    result
}

/// A private server on this machine, with a certificate and a user of its own, and the programs that use it.
pub struct Session {
    dir: tempfile::TempDir,
    pub server: Option<Child>,
    pub others: Vec<Child>,
    display: String,
}
impl Session {
    pub fn new(more: Value) -> Session {
        let program =
            std::env::var("MIOS_RDP_BIN").expect("MIOS_RDP_BIN: the server's test-auth build");
        let mut session = Session {
            dir: tempfile::tempdir().unwrap(),
            server: None,
            others: vec![],
            display: String::new(),
        };
        let at = |name: &str| session.at(name);
        let request = [
            "req", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days", "3",
        ];
        let mut made = run("openssl")
            .args(request)
            .args(["-subj", "/CN=mios-rdp-test", "-keyout"]);
        made = made.args([
            at("key.pem").as_os_str(),
            "-out".as_ref(),
            at("cert.pem").as_os_str(),
        ]);
        made.ok().unwrap();
        let mut random = [0; 18];
        File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut random)
            .unwrap();
        write(
            &at("pw"),
            &random.map(|byte| format!("{byte:02x}")).concat(),
        );
        let mut settings = json!({
            "listen": format!("127.0.0.1:{PORT}"), "operator_uid": uid(), "runtime_dir": var("XDG_RUNTIME_DIR"),
            "stats_path": at("stats.json"), "allow_loopback": true, "tailscale_cidrs": [], "allow_lan": false,
            "tls_source": "files", "cert_file": at("cert.pem"), "key_file": at("key.pem"),
            "tls_protocols": "TLSv1.2, TLSv1.3", "auth": "test", "test_user": USER, "test_password_file": at("pw"),
            "mode": "virtual", "virtual_output": OUTPUT, "virtual_attach": "20000x20000",
            "virtual_workspace": "scaletest", "virtual_initial_mode": "1100x2080", "keep_virtual_output": false,
            "linger_seconds": 0, "target_hz": 90, "min_hz": 30, "refresh_pacing": "adaptive", "output_scale": true,
            "virtual_scale": "auto", "hints_dir": at(""), "primary_output": outputs()[0]["name"], "keyboard_layout": "us",
            "display_service": [repo().join("tools/lib/miosd.sh"), "mios-rdp-rfb-bridge", "--display-service"],
            "input": false, "native": {"frames_in_flight": 3, "max_width": 4096, "max_height": 4096},
            "redirect": {"clipboard": "off", "touch": false, "pen": false},
            "naming": {"touch_device": "MiOS Remote Touch test", "pen_device": "MiOS Remote Pen test"},
        });
        for (key, value) in more.as_object().unwrap() {
            match value.as_object() {
                Some(part) => settings[key].as_object_mut().unwrap().extend(part.clone()),
                None => settings[key] = value.clone(),
            }
        }
        write(&at("native.json"), &settings.to_string());
        let mut server = Command::new(program);
        server
            .arg("--config")
            .arg(at("native.json"))
            .env_remove("DISPLAY");
        server.stdout(File::create(at("server.log")).unwrap());
        server.stderr(File::options().append(true).open(at("server.log")).unwrap());
        session.server = Some(server.spawn().unwrap());
        // Looking for the listener by connecting would be a connection of its own.
        until("the server listens", || {
            let sockets = Command::new("ss").arg("-ltn").output().unwrap().stdout;
            String::from_utf8_lossy(&sockets).contains(&format!("127.0.0.1:{PORT} "))
        })
        .unwrap_or_else(|why| panic!("{why}: {}", session.log()));
        session
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    pub fn text(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap()
    }
    pub fn log(&self) -> String {
        self.text("server.log")
    }
    /// A screen for the RDP client that is a file here.
    pub fn screen(&mut self) {
        let free = |n: &u32| !Path::new(&format!("/tmp/.X{n}-lock")).exists();
        self.display = format!(":{}", (90..99).find(free).expect("no free X display"));
        fs::create_dir(self.at("screen")).unwrap();
        let mut screen = Command::new("Xvfb");
        screen.args([
            &self.display,
            "-screen",
            "0",
            "2400x2400x24",
            "-nolisten",
            "tcp",
            "-fbdir",
        ]);
        screen
            .arg(self.at("screen"))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        self.others.push(screen.spawn().unwrap());
        wait(1.0);
    }
    fn client(&self, password: &str) -> Child {
        self.client_with(password, |client| _ = client.args(CLIENT))
    }
    pub fn client_with(&self, password: &str, more: impl FnOnce(&mut Command)) -> Child {
        let mut client = Command::new("xfreerdp");
        client.args([
            format!("/v:127.0.0.1:{PORT}"),
            format!("/u:{USER}"),
            format!("/p:{password}"),
        ]);
        client.arg("/cert:ignore").env("DISPLAY", &self.display);
        client
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE");
        client
            .stdout(File::create(self.at("client.log")).unwrap())
            .stderr(Stdio::null());
        more(&mut client);
        client.spawn().unwrap()
    }
    pub fn stats(&self) -> Value {
        from_str(&fs::read_to_string(self.at("stats.json")).unwrap_or_default()).unwrap_or_default()
    }
    /// Whether a client is on the output within 15 seconds.
    pub fn attached(&self) -> bool {
        let start = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs_f64();
        for _ in 0..60 {
            let stats = self.stats();
            if stats["attached"] == true && stats["time"].as_f64() > Some(start) {
                return true;
            }
            wait(0.25);
        }
        false
    }
    /// A terminal full of colour bars on the output: eight colours, and sixteen greys in its last third.
    fn colour_bars(&mut self) {
        let bars = r#"bars=("255;255;255" "255;255;0" "0;255;255" "0;255;0" "255;0;255" "255;0;0" "0;0;255" "0;0;0")
for i in {0..15}; do greys+=("$((16 * i));$((16 * i));$((16 * i))"); done
while size=$(stty size); do
    if [[ $size != "$last" ]]; then
        last=$size; read -r rows columns <<<"$size"; whole=$'\e[?25l\e[H'
        for ((row = 0; row < rows; row++)); do
            for ((x = 0; x < columns; x++)); do
                if ((row < rows * 2 / 3)); then colour=${bars[x * 8 / columns]}; else colour=${greys[x * 16 / columns]}; fi
                whole+=$'\e[48;2;'"${colour}m "
            done
            whole+=$'\e[0m'; ((row == rows - 1)) || whole+=$'\r\n'
        done
        printf %s "$whole"
    fi
    sleep 0.5
done"#;
        hyprctl(&[
            "eval",
            r#"hl.window_rule({name = "mios-scaletest-ws", match = {class = "^(mios-scaletest)$"}, workspace = "name:scaletest silent"})"#,
        ]);
        let mut window = Command::new("alacritty");
        window.args(["--class", "mios-scaletest", "-e", "bash", "-c", bars]);
        self.others.push(
            window
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait(4.5);
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        while let Some(mut other) = self.others.pop() {
            ends(&mut other, 0.0, "-TERM");
        }
        if let Some(mut server) = self.server.take() {
            ends(&mut server, 0.0, "-TERM");
        }
    }
}

type Rgb = [f64; 3];
struct Picture {
    width: usize,
    pixels: Vec<[u8; 3]>,
}
impl Picture {
    /// Reads the output of `grim -t ppm`.
    fn of_ppm(raw: &[u8]) -> Picture {
        let mut words = raw.splitn(4, |byte| byte.is_ascii_whitespace());
        let mut word = || words.next().unwrap();
        assert_eq!(word(), b"P6");
        let width = String::from_utf8_lossy(word()).parse().unwrap();
        word();
        let pixels = word().strip_prefix(b"255\n").unwrap();
        Picture {
            width,
            pixels: pixels.as_chunks().0.to_vec(),
        }
    }
    /// Reads Xvfb's screen file, a window dump with four bytes a pixel.
    fn of_xwd(raw: &[u8]) -> Picture {
        let field =
            |n: usize| u32::from_be_bytes(raw[n * 4..n * 4 + 4].try_into().unwrap()) as usize;
        let (width, height, line) = (field(4), field(5), field(12));
        let rows = &raw[field(0) + field(19) * 12..][..line * height];
        let row = |r: &[u8]| {
            r.as_chunks::<4>()
                .0
                .iter()
                .take(width)
                .map(|p| [p[2], p[1], p[0]])
                .collect::<Vec<_>>()
        };
        Picture {
            width,
            pixels: rows.chunks_exact(line).flat_map(row).collect(),
        }
    }
    /// The mean colour of the 24 by 24 pixels around a place.
    fn around(&self, x: usize, y: usize) -> Rgb {
        let mut sum = [0.0; 3];
        for row in y - 12..y + 12 {
            for pixel in &self.pixels[row * self.width + x - 12..][..24] {
                (0..3).for_each(|i| sum[i] += f64::from(pixel[i]));
            }
        }
        sum.map(|total| total / 576.0)
    }
}
fn lab(colour: Rgb) -> Rgb {
    let [r, g, b] = colour.map(|part| match part / 255.0 {
        u if u <= 0.04045 => u / 12.92,
        u => ((u + 0.055) / 1.055).powf(2.4),
    });
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let [x, y, z] = [x, y, z].map(|t| match t {
        t if t > 216.0 / 24389.0 => t.cbrt(),
        t => (24389.0 / 27.0 * t + 16.0) / 116.0,
    });
    [116.0 * y - 16.0, 500.0 * (x - y), 200.0 * (y - z)]
}
/// The CIEDE2000 difference of two L*a*b* colours.
fn difference([l1, a1, b1]: Rgb, [l2, a2, b2]: Rgb) -> f64 {
    let seventh = |c: f64| (c.powi(7) / (c.powi(7) + 25f64.powi(7))).sqrt();
    let g = 0.5 * (1.0 - seventh((a1.hypot(b1) + a2.hypot(b2)) / 2.0));
    let (a1, a2) = ((1.0 + g) * a1, (1.0 + g) * a2);
    let (c1, c2) = (a1.hypot(b1), a2.hypot(b2));
    let hue = |a: f64, b: f64| b.atan2(a).to_degrees().rem_euclid(360.0);
    let (h1, h2) = (hue(a1, b1), hue(a2, b2));
    let (sum, apart, grey) = (h1 + h2, h2 - h1, c1 * c2 == 0.0);
    let turn = match apart {
        _ if grey => 0.0,
        d if d > 180.0 => d - 360.0,
        d if d < -180.0 => d + 360.0,
        d => d,
    };
    let middle = match apart.abs() {
        _ if grey => sum,
        d if d <= 180.0 => sum / 2.0,
        _ if sum < 360.0 => (sum + 360.0) / 2.0,
        _ => (sum - 360.0) / 2.0,
    };
    let (light, chroma) = ((l1 + l2) / 2.0 - 50.0, (c1 + c2) / 2.0);
    let wave =
        |size: f64, times: f64, shift: f64| size * (times * middle + shift).to_radians().cos();
    let t = 1.0 - wave(0.17, 1.0, -30.0) + wave(0.24, 2.0, 0.0) + wave(0.32, 3.0, 6.0)
        - wave(0.20, 4.0, -63.0);
    let dl = (l2 - l1) / (1.0 + 0.015 * light * light / (20.0 + light * light).sqrt());
    let dc = (c2 - c1) / (1.0 + 0.045 * chroma);
    let dh = 2.0 * (c1 * c2).sqrt() * (turn / 2.0).to_radians().sin() / (1.0 + 0.015 * chroma * t);
    let twist = (60.0 * (-((middle - 275.0) / 25.0).powi(2)).exp())
        .to_radians()
        .sin();
    (dl * dl + dc * dc + dh * dh - 2.0 * seventh(chroma) * twist * dc * dh).sqrt()
}
/// The largest difference between the bars on the output and the ones an RDP client draws.
fn worst_colour(matrix: &str) -> f64 {
    unchanged(|| {
        let mut session = Session::new(json!({"native": {"color_matrix": matrix}}));
        session.screen();
        let client = session.client(&session.text("pw"));
        session.others.push(client);
        assert!(session.attached(), "{}", session.log());
        session.colour_bars();
        let shot = Command::new("grim")
            .args(["-t", "ppm", "-o", OUTPUT, "-"])
            .output()
            .unwrap();
        assert!(shot.status.success());
        wait(0.3);
        // The client's window is at the corner of its screen.
        let shown = Picture::of_ppm(&shot.stdout);
        let decoded = Picture::of_xwd(&fs::read(session.at("screen/Xvfb_screen0")).unwrap());
        let places = [700, 900, 1100]
            .into_iter()
            .flat_map(|y| (0..8).map(move |bar| (70 + 137 * bar, y)));
        let apart =
            places.map(|(x, y)| difference(lab(shown.around(x, y)), lab(decoded.around(x, y))));
        apart.fold(0.0, f64::max)
    })
}

/// Asks for an RDP connection over TLS and gives what openssl says of it; an error when the server gives no answer.
/// `hold` keeps the connection open and silent until that is done.
fn tls(port: u16, limit: &[&str], hold: impl FnOnce()) -> Res<String> {
    let relay = TcpListener::bind("127.0.0.1:0")?;
    let mut openssl = Command::new("openssl");
    openssl
        .args([
            "s_client",
            "-connect",
            &relay.local_addr()?.to_string(),
            "-cipher",
            "ALL:@SECLEVEL=0",
        ])
        .args(limit);
    let mut openssl = openssl
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let asked = || -> Res<()> {
        let near = relay.accept()?.0;
        let mut far = TcpStream::connect(("127.0.0.1", port))?;
        far.set_read_timeout(Some(Duration::from_secs(10)))?;
        let cookie = b"Cookie: mstshash=mios-probe\r\n";
        let length = cookie.len() as u8 + 14;
        far.write_all(
            &[
                &[3, 0, 0, length + 5, length, 0xe0, 0, 0, 0, 0, 0],
                &cookie[..],
                &[1, 0, 8, 0, 1, 0, 0, 0],
            ]
            .concat(),
        )?;
        let mut answer = [0; 19];
        far.read_exact(&mut answer)?;
        assert_eq!(
            (answer[11], answer[15]),
            (2, 1),
            "it does not take TLS: {answer:?}"
        );
        far.set_read_timeout(None)?;
        for (mut from, mut to) in [(near.try_clone()?, far.try_clone()?), (far, near)] {
            thread::spawn(move || {
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(Shutdown::Both);
            });
        }
        Ok(())
    };
    let answer = asked();
    if answer.is_ok() {
        hold();
    } else {
        openssl.kill()?;
    }
    drop(openssl.stdin.take());
    let told = openssl.wait_with_output()?;
    answer.map(|_| String::from_utf8_lossy(&[told.stdout, told.stderr].concat()).into_owned())
}

pub const CASES: &[Case] = &[
    ("colour differences are the published ones", || {
        for (one, other, apart) in [
            ([50.0, 2.6772, -79.7751], [50.0, 0.0, -82.7485], 2.0425),
            ([50.0, 2.49, -0.001], [50.0, -2.49, 0.0009], 7.1792),
            ([50.0, 2.5, 0.0], [50.0, 0.0, -2.5], 4.3065),
            ([50.0, 0.0, 0.0], [50.0, -1.0, 2.0], 2.3669),
            (
                [60.2574, -34.0099, 36.2677],
                [60.4626, -34.1751, 39.4387],
                1.2644,
            ),
            (
                [22.7233, 20.0904, -46.694],
                [23.0331, 14.973, -42.5619],
                2.0373,
            ),
            ([2.0776, 0.0795, -1.135], [0.9033, -0.0636, -0.5514], 0.9082),
        ] {
            let found = difference(one, other);
            assert!((found - apart).abs() < 1e-4, "{one:?} {other:?}: {found}");
        }
        let (white, red) = (lab([255.0; 3]), lab([255.0, 0.0, 0.0]));
        assert!(
            white
                .iter()
                .zip([100.0, 0.0, 0.0])
                .all(|(a, b)| (a - b).abs() < 0.02),
            "{white:?}"
        );
        assert!(
            red.iter()
                .zip([53.23, 80.11, 67.22])
                .all(|(a, b)| (a - b).abs() < 0.02),
            "{red:?}"
        );
        Ok(())
    }),
    ("both kinds of picture are read the same", || {
        let mut ppm = b"P6\n30 30\n255\n".to_vec();
        let mut header = [0u32; 25];
        (header[0], header[4], header[5], header[12], header[19]) = (100, 30, 30, 124, 2);
        let mut xwd: Vec<u8> = header
            .iter()
            .flat_map(|field| field.to_be_bytes())
            .collect();
        xwd.resize(100 + 2 * 12, 9);
        for y in 0..30 {
            for x in 0..30 {
                let pixel = if x < 15 { [200, 100, y] } else { [0, 100, y] };
                ppm.extend(pixel);
                xwd.extend([pixel[2], pixel[1], pixel[0], 0]);
            }
            xwd.extend([7; 4]);
        }
        for picture in [Picture::of_ppm(&ppm), Picture::of_xwd(&xwd)] {
            assert_eq!(
                (picture.pixels.len(), picture.around(15, 15)),
                (900, [100.0, 100.0, 14.5])
            );
        }
        Ok(())
    }),
];

#[test]
#[ignore = "needs the desktop session, FreeRDP and MIOS_RDP_BIN: cargo test -p mios-tests -- --ignored real_rdp"]
fn real_rdp_colours_are_the_ones_of_the_desktop() {
    let right = worst_colour("bt709-full");
    assert!(right <= 3.0, "{right}");
    let wrong = worst_colour("bt601-limited");
    assert!(
        wrong > 2.0 * right,
        "another matrix must show: {wrong} {right}"
    );
}

#[test]
#[ignore = "needs the desktop session, FreeRDP and MIOS_RDP_BIN: cargo test -p mios-tests -- --ignored real_rdp"]
fn real_rdp_sign_in_is_refused_until_it_is_right() {
    unchanged(|| {
        let mut session = Session::new(json!({}));
        session.screen();
        let own = tls(PORT, &[], || ()).unwrap();
        assert!(
            own.contains("New, TLSv1.3,") && own.contains(session.text("cert.pem").trim()),
            "{own}"
        );
        let old = tls(PORT, &["-tls1"], || ()).unwrap();
        assert!(
            old.contains("Cipher is (NONE)") && !old.contains("no protocols available"),
            "{old}"
        );
        // A peer that says nothing after TLS gets no screen.
        tls(PORT, &[], || {
            wait(3.0);
            let log = session.log();
            assert!(
                !log.contains("capture session created") && !log.contains("remote output attached"),
                "{log}"
            );
        })
        .unwrap();
        for (password, seconds) in [
            ("definitely-wrong", 8.0),
            (session.text("pw").as_str(), 6.0),
        ] {
            ends(&mut session.client(password), seconds, "-INT");
        }
        let log = session.log();
        assert!(
            [
                "refused by PAM/group check",
                "Credential validation rejected"
            ]
            .iter()
            .any(|w| log.contains(w)),
            "{log}"
        );
        assert!(log.contains("refused: authentication backoff"), "{log}");
        wait(2.5);
        let mut client = session.client(&session.text("pw"));
        let attached = session.attached();
        ends(&mut client, 0.0, "-INT");
        assert!(attached, "{}", session.log());
        wait(1.5);
        ends(&mut session.client(""), 8.0, "-INT");
        assert!(
            session.log().contains("refused: empty credentials"),
            "{}",
            session.log()
        );
    });
    unchanged(|| {
        let session = Session::new(json!({"allow_loopback": false}));
        let _ = tls(PORT, &[], || ());
        assert!(
            session.log().contains("refused before X.224"),
            "{}",
            session.log()
        );
    });
}

/// What the certificate helper answers, and whether anything came with it.
fn ask_for_key(helper: &Path) -> (String, bool) {
    // The standard library has no sockets that keep messages apart.
    unsafe {
        let socket = OwnedFd::from_raw_fd(libc::socket(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
        ));
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        address.sun_family = libc::AF_UNIX as _;
        for (to, from) in address
            .sun_path
            .iter_mut()
            .zip(helper.as_os_str().as_encoded_bytes())
        {
            *to = *from as _;
        }
        let size = size_of::<libc::sockaddr_un>() as _;
        assert_eq!(
            libc::connect(socket.as_raw_fd(), (&raw const address).cast(), size),
            0,
            "{helper:?}"
        );
        assert_eq!(
            libc::send(socket.as_raw_fd(), c"TLS-KEY".as_ptr().cast(), 7, 0),
            7
        );
        let (mut text, mut more) = ([0u8; 256], [0u64; 8]);
        let mut part = libc::iovec {
            iov_base: text.as_mut_ptr().cast(),
            iov_len: text.len(),
        };
        let mut message: libc::msghdr = std::mem::zeroed();
        (message.msg_iov, message.msg_iovlen) = (&raw mut part, 1);
        (message.msg_control, message.msg_controllen) =
            (more.as_mut_ptr().cast(), size_of_val(&more) as _);
        let got = libc::recvmsg(socket.as_raw_fd(), &raw mut message, 0);
        assert!(got >= 0, "{}", std::io::Error::last_os_error());
        (
            String::from_utf8_lossy(&text[..got as usize]).into_owned(),
            message.msg_controllen > 0,
        )
    }
}

/// The helper that holds the certificate's key gives it to the server program alone.
#[test]
#[ignore = "needs an installed native RDP server and its operator: cargo test -p mios-tests -- --ignored real_rdp"]
fn real_rdp_key_is_given_to_the_server_alone() {
    assert_eq!(
        setting(&["remote", "rdp", "operator_uid"]).as_integer(),
        Some(uid().into())
    );
    assert_eq!(
        ask_for_key(Path::new(HELPER)),
        ("DENY unauthorized caller exe".into(), false)
    );
    let dir = tempfile::tempdir().unwrap();
    let settings = json!({
        "listen": "127.0.0.1:0", "bind_device": null, "tls_source": "priv", "auth": "priv", "priv_socket": HELPER,
        "display_service": ["/bin/false"], "stats_path": dir.path().join("stats.json"),
    });
    write(&dir.path().join("native.json"), &settings.to_string());
    let server = run(rdp_server::built()).args([
        "--config".as_ref(),
        dir.path().join("native.json").as_os_str(),
    ]);
    let done = server.limit(15).done().unwrap();
    let told = done.out + &done.err;
    assert!(
        told.contains("TLS certificate loaded sha256=")
            && !told.contains("priv sentinel refused TLS-KEY"),
        "{told}"
    );
}

#[test]
#[ignore = "needs an installed MiOS: cargo test -p mios-tests -- --ignored real_rdp"]
fn real_rdp_pam_files_are_installed() {
    for path in ["/usr/lib/pam.d/mios-rdp", "/etc/pam.d/mios-rdp"] {
        assert_eq!(mode(Path::new(path)), 0o644, "{path}");
        has(&fs::read_to_string(path).unwrap(), rdp_server::PAM).unwrap();
    }
}
