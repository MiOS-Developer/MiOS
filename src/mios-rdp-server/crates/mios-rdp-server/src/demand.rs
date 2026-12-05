// AI-hint: On-demand client capture for redirected cameras and microphones: a client device opens only while a local application reads its PipeWire node and closes a configured delay after the last reader. Readers are found in the PipeWire graph; passive links (filters such as echo cancellation that only listen in case someone wants their output) count only when their own output is read.
// AI-related: remote_camera.rs, redirect.rs, config.rs, usr/share/mios/mios.toml, usr/share/doc/mios/remote-camera.md, usr/share/doc/mios/remote-audio.md
// AI-functions: Demand, read_graph, node_id, node_has_reader

use serde_json::Value;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Open/close decision for one client device. Opens as soon as an application
/// reads; closes only after `idle_stop` without any reader, so a picker preview
/// or a call that briefly reconnects does not toggle the client device.
#[derive(Debug)]
pub(crate) struct Demand {
    open: bool,
    idle_since: Option<Instant>,
    idle_stop: Duration,
}

impl Demand {
    pub(crate) fn new(idle_stop_ms: u64) -> Self {
        Self { open: false, idle_since: None, idle_stop: Duration::from_millis(idle_stop_ms) }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Feeds one observation. `Some(true)`: open the client device now;
    /// `Some(false)`: close it now; `None`: nothing changes.
    pub(crate) fn update(&mut self, reading: bool, now: Instant) -> Option<bool> {
        if reading {
            self.idle_since = None;
            if self.open {
                return None;
            }
            self.open = true;
            return Some(true);
        }
        if !self.open {
            return None;
        }
        let since = *self.idle_since.get_or_insert(now);
        if now.duration_since(since) < self.idle_stop {
            return None;
        }
        self.open = false;
        self.idle_since = None;
        Some(false)
    }
}

/// Runs the graph inspector (`pw-dump`) against one PipeWire runtime and
/// returns its output, bounded in size and time. `None` when `cancelled`
/// turned true while waiting.
pub(crate) fn read_graph(
    program: &str,
    runtime: &std::path::Path,
    args: &[&str],
    limit: usize,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<Option<Vec<u8>>> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .env("PIPEWIRE_RUNTIME_DIR", runtime)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| -> anyhow::Result<Option<Vec<u8>>> {
        let mut output = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("graph pipe missing"))?;
        set_nonblocking(output.as_raw_fd())?;
        let mut result = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if cancelled() {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                anyhow::bail!("PipeWire graph inspection timed out");
            }
            let mut bytes = [0u8; 8192];
            match output.read(&mut bytes) {
                Ok(0) => {
                    if let Some(status) = child.try_wait()? {
                        if !status.success() {
                            anyhow::bail!("PipeWire graph inspection failed");
                        }
                        return Ok(Some(result));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(n) => {
                    if result.len() + n > limit {
                        anyhow::bail!("PipeWire graph response exceeds bound");
                    }
                    result.extend_from_slice(&bytes[..n]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => return Err(e.into()),
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn set_nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    let flags = nix_fcntl(fd, libc::F_GETFL, 0)?;
    nix_fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK).map(|_| ())
}

#[allow(unsafe_code)]
fn nix_fcntl(fd: std::os::fd::RawFd, cmd: libc::c_int, arg: libc::c_int) -> std::io::Result<libc::c_int> {
    // SAFETY: fcntl on a pipe descriptor this module owns; integer arguments only.
    let r = unsafe { libc::fcntl(fd, cmd, arg) };
    if r < 0 { Err(std::io::Error::last_os_error()) } else { Ok(r) }
}

/// The PipeWire id of the node named `name` in a pw-dump array.
pub(crate) fn node_id(objects: &[Value], name: &str) -> Option<u64> {
    objects.iter().find_map(|v| {
        (v["type"] == "PipeWire:Interface:Node" && v["info"]["props"]["node.name"] == name)
            .then(|| v["id"].as_u64())
            .flatten()
    })
}

/// True when an application reads node `id`: a link leaves it towards a node
/// that is not passive. A passive link (`link.passive`, or a `node.passive`
/// peer) counts only when a node of the peer's `node.link-group` (the output
/// side of the same filter) is read in turn. Bounded by the graph size.
pub(crate) fn node_has_reader(objects: &[Value], id: u64) -> bool {
    let mut seen = BTreeSet::new();
    read_from(objects, id, &mut seen)
}

fn read_from(objects: &[Value], id: u64, seen: &mut BTreeSet<u64>) -> bool {
    if !seen.insert(id) {
        return false;
    }
    let node = |id: u64| {
        objects
            .iter()
            .find(|v| v["type"] == "PipeWire:Interface:Node" && v["id"].as_u64() == Some(id))
    };
    let truthy = |v: &Value| v.as_bool() == Some(true) || v.as_str() == Some("true");
    for link in objects.iter().filter(|v| v["type"] == "PipeWire:Interface:Link") {
        let info = &link["info"];
        if info["output-node-id"].as_u64() != Some(id) || info["state"] == "error" {
            continue;
        }
        let Some(peer_id) = info["input-node-id"].as_u64() else { continue };
        let Some(peer) = node(peer_id) else { continue };
        let props = &peer["info"]["props"];
        if !truthy(&info["props"]["link.passive"]) && !truthy(&props["node.passive"]) {
            return true;
        }
        let Some(group) = props["node.link-group"].as_str() else { continue };
        let members: Vec<u64> = objects
            .iter()
            .filter(|v| {
                v["type"] == "PipeWire:Interface:Node"
                    && v["info"]["props"]["node.link-group"] == group
                    && v["id"].as_u64() != Some(peer_id)
            })
            .filter_map(|v| v["id"].as_u64())
            .collect();
        if members.into_iter().any(|member| read_from(objects, member, seen)) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn demand_opens_at_once_and_closes_only_after_the_idle_delay() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        let mut d = Demand::new(3000);
        assert_eq!(d.update(false, t), None, "no reader: the client device stays closed");
        assert!(!d.is_open());
        assert_eq!(d.update(true, t), Some(true));
        assert_eq!(d.update(true, t + ms(100)), None);
        assert_eq!(d.update(false, t + ms(200)), None);
        assert_eq!(d.update(false, t + ms(3100)), None, "within the delay");
        assert_eq!(d.update(true, t + ms(3150)), None, "a returning reader keeps it open");
        assert_eq!(d.update(false, t + ms(3200)), None);
        assert_eq!(d.update(false, t + ms(6199)), None);
        assert_eq!(d.update(false, t + ms(6200)), Some(false));
        assert!(!d.is_open());
        assert_eq!(d.update(false, t + ms(9000)), None);
        let mut now = Demand::new(0);
        assert_eq!(now.update(true, t), Some(true));
        assert_eq!(now.update(false, t), Some(false));
        assert_eq!(now.update(true, t), Some(true), "the next reader opens it again");
    }

    fn node(id: u64, name: &str, extra: Value) -> Value {
        let mut props = json!({"node.name": name});
        props.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({"id": id, "type": "PipeWire:Interface:Node", "info": {"state": "running", "props": props}})
    }
    fn link(from: u64, to: u64, passive: bool) -> Value {
        let props = if passive { json!({"link.passive": true}) } else { json!({}) };
        json!({"id": 1000 + from * 10 + to, "type": "PipeWire:Interface:Link", "info": {"output-node-id": from, "input-node-id": to, "state": "active", "props": props}})
    }

    #[test]
    fn readers_are_applications_not_passive_filters() {
        let ec = json!({"node.link-group": "echo-cancel-1", "node.passive": true});
        let ec_out = json!({"node.link-group": "echo-cancel-1"});
        let mut graph = vec![
            node(10, "mios-remote-microphone-1-1", json!({})),
            node(20, "echo-cancel-capture", ec),
            node(21, "echo-cancel-source", ec_out),
            node(30, "parec", json!({})),
            link(10, 20, true),
        ];
        assert_eq!(node_id(&graph, "mios-remote-microphone-1-1"), Some(10));
        assert_eq!(node_id(&graph, "missing"), None);
        assert!(!node_has_reader(&graph, 10), "an idle echo canceller is no reader");
        graph.push(link(21, 30, false));
        assert!(node_has_reader(&graph, 10), "an application reading the filter's output reads the microphone");
        graph.pop();
        graph.push(link(10, 30, false));
        assert!(node_has_reader(&graph, 10), "an application reading the source directly");
        graph.pop();
        graph.push(link(10, 30, true));
        assert!(!node_has_reader(&graph, 10), "a passive monitor link is no reader");
        // Cycles through link groups terminate.
        graph.push(link(21, 20, true));
        assert!(!node_has_reader(&graph, 10));
        assert!(!node_has_reader(&[], 10));
    }
}
