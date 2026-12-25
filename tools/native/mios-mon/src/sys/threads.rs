// AI-hint: The monitor's stop signal and child output with threads and channels, for Windows, where pipes cannot be polled.
// AI-related: tools/native/mios-mon/src/sys/mod.rs, tools/native/mios-mon/src/sys/windows.rs
use std::{
    io::{self, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        mpsc::{sync_channel, RecvTimeoutError},
        Arc, Condvar, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

type Signal = Arc<(Mutex<bool>, Condvar)>;
/// Ends its `Halt`s when dropped.
pub struct Stop(Signal);
impl Drop for Stop {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.0 .1.notify_all();
    }
}
pub struct Halt(Signal);
pub fn stop_signal() -> io::Result<(Stop, Halt)> {
    let signal = Signal::default();
    Ok((Stop(signal.clone()), Halt(signal)))
}
/// How soon a blocked read notices the stop signal.
const TICK: Duration = Duration::from_millis(50);
impl Halt {
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Halt(self.0.clone()))
    }
    /// True when the view ended before TIME passed.
    pub fn wait(&self, time: Duration) -> bool {
        let ended = self.0 .0.lock().unwrap_or_else(PoisonError::into_inner);
        let waited = self.0 .1.wait_timeout_while(ended, time, |ended| !*ended);
        *waited.unwrap_or_else(PoisonError::into_inner).0
    }
    /// Feeds INPUT to CHILD and its output to TAKE; true at the end of the output, false when TAKE refuses more,
    /// UNTIL passes or the view ends. Its threads are not joined: a grandchild can hold the pipe open.
    fn read(
        &self,
        child: &mut Child,
        input: &[u8],
        until: Option<Instant>,
        mut take: impl FnMut(&[u8]) -> bool,
    ) -> bool {
        let (stdin, Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return false;
        };
        if let Some(mut pipe) = stdin {
            let input = input.to_vec();
            thread::spawn(move || pipe.write_all(&input));
        }
        let (tx, rx) = sync_channel::<Vec<u8>>(4);
        thread::spawn(move || {
            let mut chunk = [0; 16384];
            while let Ok(n @ 1..) = stdout.read(&mut chunk) {
                if tx.send(chunk[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        loop {
            let left = until.map_or(TICK, |t| t.saturating_duration_since(Instant::now()));
            match rx.recv_timeout(left.min(TICK)) {
                Ok(chunk) if !take(&chunk) => return false,
                Err(RecvTimeoutError::Disconnected) => return true,
                Err(RecvTimeoutError::Timeout) if left.is_zero() => return false,
                _ if self.wait(Duration::ZERO) => return false,
                _ => (),
            }
        }
    }
}
fn exited(child: &mut Child, until: Instant) -> bool {
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}
/// Windows has no polite request to end.
fn terminate(child: &mut Child) {
    let _ = child.kill();
}
super::children!();
