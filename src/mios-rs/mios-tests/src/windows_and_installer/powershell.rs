// AI-hint: Tests of the PowerShell scripts, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/windows_and_installer/powershell/wallpaper.ps1, usr/share/mios/windows/Set-MiOSWallpaper.ps1, usr/share/mios/mios.toml
use crate::support::*;

const SSOT: &str = "usr/share/mios/mios.toml";
const WALLPAPER: &str = "usr/share/mios/windows/Set-MiOSWallpaper.ps1";
const LOW_POWER: &str = r"C:\Windows\Web\MiOS\MiOS-Wallpaper.exe
C:\Windows\Web\MiOS\MiOS-Wallpaper-Service.exe
C:\Windows\Web\MiOS\mios-wallpaperd.exe
C:\ProgramData\mios\igpu\bin\llama-server.exe
C:\ProgramData\mios\igpu\bin\rpc-server.exe
C:\ProgramData\mios\igpu\bin\ggml-rpc-server.exe";
const WEBVIEW: &str = r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.0\msedgewebview2.exe
C:\Program Files (x86)\Microsoft\EdgeWebView\Application\1.1\msedgewebview2.exe
C:\Program Files\Microsoft\EdgeWebView\Application\1.0\msedgewebview2.exe
C:\Users\person\AppData\Local\Microsoft\EdgeWebView\Application\2.0\msedgewebview2.exe";
/// The keys of [colors] in the order of the page's a0 to a15, bg and fg, with the script's own colors.
const COLORS: &str =
    "ansi_0_black 282262 ansi_1_red DC271B ansi_2_green 3E7765 ansi_3_yellow F35C15 \
    ansi_4_blue 1A407F ansi_5_magenta 734F39 ansi_6_cyan B7C9D7 ansi_7_white E7DFD3 \
    ansi_8_bright_black 948E8E ansi_9_bright_red FF6B5C ansi_10_bright_green 5FAA8E \
    ansi_11_bright_yellow FF8540 ansi_12_bright_blue 3D6BA8 ansi_13_bright_magenta 9D7660 \
    ansi_14_bright_cyan E0E0E0 ansi_15_bright_white FFFFFF bg 282262 fg E7DFD3";

/// The page's address with these [colors]; a color that is not in them is the script's own.
fn wallpaper_url(colors: &toml::Table, mode: &str) -> String {
    let words: Vec<&str> = COLORS.split_whitespace().collect();
    let pairs = words.chunks(2).enumerate().map(|(i, pair)| {
        let color = colors.get(pair[0]).map_or(pair[1], |c| c.as_str().unwrap());
        let slot = if i < 16 {
            format!("a{i}")
        } else {
            pair[0].into()
        };
        format!("{slot}={}", color.trim_start_matches('#'))
    });
    let query = pairs.collect::<Vec<_>>().join("&");
    format!("file:///C:/Windows/Web/MiOS/living-wallpaper.html?{query}{mode}")
}

const CASES: &[Case] = &[(
    "the wallpaper script writes the page's address from [colors] and asks for the low-power GPU",
    || {
        if !installed("pwsh") {
            return skip("PowerShell (pwsh) is not installed");
        }
        let one = |color: &str| format!("[colors]\nansi_0_black = \"{color}\"\n");
        let users = r"Registry::HKEY_USERS\.DEFAULT Registry::HKEY_USERS\S-1-5-21-1-1000";
        for (label, mode, query, colors, set) in [
            ("shipped", "auto", "", text(SSOT).to_string(), "webview"),
            ("no settings", "auto", "", String::new(), ""),
            ("dark", "dark", "&mode=dark", one("#112233"), "switched-off"),
            (
                "light",
                "light",
                "&mode=light",
                one("112233"),
                "webview broken-hive",
            ),
        ] {
            let dir = tree(&[
                WALLPAPER,
                "installation/mios-common.ps1",
                "automation/lib/MiOS.Toml.psm1",
            ]);
            if !colors.is_empty() {
                write(&dir.path().join(SSOT), &colors);
            }
            let fixture = repo()
                .join("src/mios-rs/mios-tests/src/windows_and_installer/powershell/wallpaper.ps1");
            let said = run("pwsh")
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .args([&fixture])
                .args([
                    "-Tree",
                    dir.path().to_str().unwrap(),
                    "-Mode",
                    mode,
                    "-Set",
                    set,
                ])
                .limit(120)
                .ok()?;
            let mut writes: Vec<&str> = said.lines().filter(|l| l.starts_with("WRITE")).collect();

            let parsed: toml::Table = colors.parse()?;
            let none = toml::Table::new();
            let table = parsed
                .get("colors")
                .map_or(&none, |c| c.as_table().unwrap());
            let url = wallpaper_url(table, query);
            let mut wanted = vec![format!(
                r"WRITE|HKLM:\SOFTWARE\MiOS|WallpaperUrl|String|{url}"
            )];
            if !set.contains("switched-off") {
                wanted.push(r"WRITE|HKLM:\SOFTWARE\MiOS\Wallpaper|Enabled|DWord|1".into());
            }
            let hives = "HKCU:".split(' ').chain(users.split(' '));
            for hive in hives.filter(|h| !(set.contains("broken-hive") && h.ends_with("DEFAULT"))) {
                let webview = if set.contains("webview") { WEBVIEW } else { "" };
                for program in LOW_POWER.lines().chain(webview.lines()) {
                    let key = format!(r"{hive}\Software\Microsoft\DirectX\UserGpuPreferences");
                    wanted.push(format!("WRITE|{key}|{program}|String|GpuPreference=1;"));
                }
            }
            writes.sort_unstable();
            wanted.sort_unstable();
            assert_eq!(writes, wanted, "{label}:\n{said}");
        }
        Ok(())
    },
)];
#[test]
fn powershell() {
    table(CASES);
}
