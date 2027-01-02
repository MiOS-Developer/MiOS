// AI-hint: What the monitor asks of the operating system: child programs that stop with their view, private files, the terminal and host facts.
// AI-related: tools/native/mios-mon/src/sys/unix.rs, tools/native/mios-mon/src/sys/windows.rs, tools/native/mios-mon/src/sys/threads.rs, tools/native/mios-mon/src/sys/guest.rs
mod guest;
#[cfg(any(windows, test))]
mod threads;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
pub use guest::running_distros;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use {threads::*, windows::*};

use std::{
    io,
    process::{Command, Stdio},
};

const OUTPUT_LIMIT: usize = 64 << 20;

/// Children of a view, written once for each platform's `Halt`: that one supplies `wait`, `read` and `exited`.
macro_rules! children {
    () => {
        impl Halt {
            /// Exit code and stdout of COMMAND; None when it could not run, outlived LIMIT or the view ended.
            pub fn output(
                &self,
                command: &mut Command,
                input: &str,
                limit: Duration,
            ) -> Option<(i32, String)> {
                let until = Instant::now() + limit;
                let stdin = if input.is_empty() {
                    Stdio::null()
                } else {
                    Stdio::piped()
                };
                let mut child = super::piped(command.stdin(stdin)).ok()?;
                let mut out = Vec::new();
                let ended = self.read(&mut child, input.as_bytes(), Some(until), |chunk| {
                    out.extend_from_slice(chunk);
                    out.len() <= super::OUTPUT_LIMIT
                }) && exited(&mut child, until);
                if !ended {
                    let _ = child.kill();
                }
                let status = child.wait().ok()?;
                let text = String::from_utf8_lossy(&out).into_owned();
                ended.then(|| (status.code().unwrap_or(-1), text))
            }
            /// Gives ACCEPT each line COMMAND prints, without its newline, until the output or the view ends, a
            /// line is longer than MAX bytes or ACCEPT returns false. The program is then stopped. With MESSAGES the
            /// lines hold what it prints to stderr too, except on Windows.
            pub fn follow(
                &self,
                command: &mut Command,
                messages: bool,
                max: usize,
                mut accept: impl FnMut(&[u8]) -> bool,
            ) -> io::Result<()> {
                let start = if messages {
                    super::merged
                } else {
                    super::piped
                };
                let mut child = start(command.stdin(Stdio::null()))?;
                let mut line = Vec::new();
                let whole = self.read(&mut child, b"", None, |chunk| {
                    chunk.split_inclusive(|b| *b == b'\n').all(|part| {
                        line.extend_from_slice(part);
                        line.len() <= max
                            && (line.pop_if(|b| *b == b'\n').is_none() || {
                                let more = accept(&line);
                                line.clear();
                                more
                            })
                    })
                });
                if whole && !line.is_empty() {
                    accept(&line);
                }
                terminate(&mut child);
                if !exited(&mut child, Instant::now() + Duration::from_secs(5)) {
                    let _ = child.kill();
                }
                child.wait().map(drop)
            }
        }
    };
}
use children;

fn piped(command: &mut Command) -> io::Result<std::process::Child> {
    command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
}
#[cfg(unix)]
fn merged(command: &mut Command) -> io::Result<std::process::Child> {
    let (out, both) = io::pipe()?;
    let child = command.stdout(both.try_clone()?).stderr(both).spawn();
    // The output ends only once COMMAND has let go of the pipe too.
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = child?;
    child.stdout = Some(std::os::fd::OwnedFd::from(out).into());
    Ok(child)
}
/// A child's output is read there with calls that an anonymous pipe refuses.
#[cfg(windows)]
use piped as merged;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    macro_rules! children_end {
        ($name:ident, $backend:ident) => {
            #[test]
            fn $name() {
                let (stop, halt) = $backend::stop_signal().unwrap();
                let start = Instant::now();
                let sh = |script: &str| {
                    let mut sh = Command::new("sh");
                    sh.args(["-c", script]);
                    sh
                };
                for (script, printed) in [
                    ("printf ok; exit 3", Some((3, "ok"))),
                    ("exec sleep 20", None),
                    ("printf ok; exec sleep 20 >&-", None),
                ] {
                    let got = halt.output(&mut sh(script), "", Duration::from_millis(400));
                    assert_eq!(got, printed.map(|(c, t)| (c, t.to_owned())), "{script}");
                }
                assert_eq!(
                    halt.output(&mut Command::new("/nonexistent"), "", Duration::ZERO),
                    None
                );
                // More input and output than a pipe holds passes through.
                let text = "0123456789abcde\n".repeat(20_000);
                let echoed = halt.output(&mut Command::new("cat"), &text, Duration::from_secs(20));
                assert!(echoed == Some((0, text)));
                for (script, messages, max, last, lines) in [
                    ("printf 'a\\n\\nb'", false, 9, "", &["a", "", "b"][..]),
                    (
                        "printf 'a\\nlonger\\nb\\n'; exec sleep 20",
                        true,
                        4,
                        "",
                        &["a"],
                    ),
                    (
                        "printf 'a\\nb\\nc\\n'; exec sleep 20",
                        false,
                        9,
                        "b",
                        &["a", "b"],
                    ),
                    ("echo a >&2; echo b", false, 9, "", &["b"]),
                    ("echo a >&2; echo b", true, 9, "", &["a", "b"]),
                ] {
                    let mut got = Vec::new();
                    halt.follow(&mut sh(script), messages, max, |line| {
                        got.push(String::from_utf8(line.to_vec()).unwrap());
                        line != last.as_bytes() || last.is_empty()
                    })
                    .unwrap();
                    assert_eq!(got, lines, "{script}");
                }
                assert!(!halt.wait(Duration::ZERO));
                let other = halt.try_clone().unwrap();
                let end = std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    drop(stop);
                });
                let slept = halt.output(&mut sh("exec sleep 30"), "", Duration::from_secs(30));
                assert_eq!(slept, None);
                end.join().unwrap();
                assert!(other.wait(Duration::from_secs(30)));
                assert!(start.elapsed() < Duration::from_secs(20));
            }
        };
    }
    children_end!(children_end_with_their_view, unix);
    children_end!(children_end_with_their_view_without_poll, threads);
}
