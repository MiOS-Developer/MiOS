<!-- AI-hint: Native RDP speaker (MS-RDPEA/RDPSND) and microphone (MS-RDPEAI) forwarding through session-owned PipeWire-Pulse nodes: format negotiation, latency gate, silence idle, cleanup, audio-server restart recovery and reproducible private-lab verification. -->
<!-- AI-related: src/mios-rdp-server/crates/mios-rdp-server/src/remote_audio.rs, src/mios-rdp-server/crates/mios-rdp-server/src/redirect.rs, usr/share/mios/mios.toml, usr/share/mios/configurator/mios.html, tests/fixtures/mios-rdp/speaker.py, tests/fixtures/mios-rdp/microphone.py -->

# Remote audio

The native MiOS RDP server forwards audio in both directions. Each direction
uses session-owned PipeWire-Pulse nodes that belong to the RDP connection. The
server never changes the default sink or source and never opens a physical audio
device.

## Speaker (server to client)

When the client enables remote audio playback (Windows App: **Device & audio
redirection → Play sound on this device**; FreeRDP: `/sound`), the RDPSND channel
negotiates PCM. The server offers 16-bit PCM at 48 kHz stereo, 44.1 kHz stereo,
48 kHz mono, 44.1 kHz mono and 22.05 kHz stereo, in that order. It streams the
first of these formats that the client also accepts.

For each connection, the server then creates a sink named
`mios-remote-speaker-<server-pid>-<generation>`, described as
`MiOS-Remote-Speaker`. The sink uses the negotiated rate and channel count.
Applications choose it like any other output device. PipeWire resamples into
it. The server reads `speaker_packet_ms` packets from the sink's private FIFO
and sends each packet as a wave.

* **Bounded queue and latency.** The sink FIFO holds no more than two packets'
  worth of stale audio (16 KiB minimum). Older samples are discarded when the
  sink opens. Every Wave Confirm from the client advances the stream clock. New
  waves are withheld (`latency_dropped`) while more than
  `speaker_max_latency_ms` of sent audio is unconfirmed. Audio therefore skips
  ahead after a network stall instead of staying late. Before its first
  confirm, a client gets a start-up window of `max(4 × speaker_max_latency_ms,
  1 s)`. A client that falls past its window and stops confirming, or never
  confirms at all, gets only probe waves: the first after one start-up window,
  then at doubling intervals up to 8 s. The queue toward a stalled connection
  therefore stays a few packets long. The first confirm for a probe resumes
  normal streaming at once. MS-RDPEA requires a confirm for every wave, so a
  conforming client never sees probing.
* **Silence and underruns.** After `speaker_idle_ms` of exact digital silence,
  the server stops sending (`idle_packets`). It resumes with the first audible
  packet. With `0`, it always streams. A poll period with no samples from the
  sink counts as a source gap (`source_gaps`). The tail of a sound shorter
  than a packet is then sent once, padded with silence, so endings are neither
  lost nor played late.
* **Cleanup.** When the client closes the channel or disconnects, or the
  server receives SIGTERM, the sink worker stops. It unloads only the module
  it verifiably owns, matched by module ID, module type and its exact FIFO.
  Then it removes the FIFO and its directory. Shutdown waits for these workers.

The `speaker` object in the session statistics JSON reports readiness, the sink,
the format, waves/bytes sent, latency drops, idle packets, source gaps, the
unconfirmed backlog, recoveries and errors. The
`device_forwarding.audio_output` capability is `implemented: true`.

## Microphone (client to server)

MS-RDPEAI microphone forwarding accepts 48 kHz 16-bit PCM, mono or stereo, and
downmixes stereo. It writes to a per-connection
`mios-remote-microphone-<pid>-<generation>` pipe source through a bounded queue.

The client's microphone records only while an application reads that source.
Once formats are negotiated, the source is published, so applications and
pickers list it, but no Open PDU (`MSG_SNDIN_OPEN`) is sent. Every
`microphone_poll_ms` the server reads the PipeWire graph behind the audio
server (`<runtime>/pipewire-0` next to `<runtime>/pulse/native`). When a link
from the source reaches an application, it sends Open. Passive links do not
count: an echo canceller or other filter that only listens in case its own
output is used (`link.passive`, `node.passive`) counts only while an
application reads that filter's output (`node.link-group`). When no
application has read the source for `microphone_idle_stop_ms` (default
3000 ms), the server closes the AUDIO_INPUT channel. MS-RDPEAI has no stop
message; closing the channel is how a server ends recording. The source stays
listed. The next reader makes the server create a new AUDIO_INPUT channel, and
the server sends Open once that channel's formats are negotiated. A client that
refuses Open or closes the channel itself ends the source for the connection.
`microphone.client_capture` in the statistics JSON shows whether the client
records.

## Audio-server restart recovery

PipeWire-Pulse removes every pipe module when it restarts or crashes. The
speaker worker detects this as its FIFO's writer hanging up. The microphone
worker detects it as `POLLERR` on its write end, polled even while no packets
arrive. Each worker then recreates its sink or source under the same name, on
a new FIFO. The client connection stays up. Applications reconnect to the same
device name.

Recovery tries `audio_recovery_attempts` times, `audio_recovery_interval_ms`
apart, for each outage. A successful reopen resets the budget. `0` disables
recovery. `microphone.recoveries` and `speaker.recoveries` count successful
recreations. In normal sessions, PipeWire-Pulse is socket-activated, so the
first control call after a crash starts it again.

## Configuration

| SSOT key | Purpose |
| --- | --- |
| `remote.rdp.redirect.audio_output` | Permit speaker forwarding (default `true`). The client still decides. |
| `remote.rdp.redirect.microphone` | Permit microphone forwarding. |
| `remote.rdp.native.audio_control_program` | PipeWire-Pulse control executable (`pactl`). |
| `remote.rdp.native.audio_server` | `""` = the operator's PipeWire-Pulse socket; `unix:/<socket>` = an isolated audio server. |
| `remote.rdp.native.audio_recovery_attempts`, `audio_recovery_interval_ms` | Restart recovery budget and interval. |
| `remote.rdp.native.speaker_packet_ms` | Wave size, 10–100 ms. |
| `remote.rdp.native.speaker_max_latency_ms` | Unconfirmed-audio ceiling before waves are withheld. |
| `remote.rdp.native.speaker_idle_ms` | Silence before streaming pauses; `0` = always stream. |
| `remote.rdp.native.microphone_queue_packets` | Bounded 10 ms microphone queue. |
| `remote.rdp.native.microphone_poll_ms` | How often the source is checked for applications reading it, 250–2000 ms. |
| `remote.rdp.native.microphone_idle_stop_ms` | How long the client microphone stays open after the last reader, 0–60000 ms. |
| `remote.rdp.naming.speaker_sink_prefix`, `microphone_source_prefix` | Per-connection node name prefixes. |

Every key appears in the configurator under **Native server**. A changed value
takes effect after the native RDP listener restarts. The desktop does not need
a restart.

## Verification

`tests/fixtures/mios-rdp/speaker.py` is opt-in and runs as the desktop operator
with `MIOS_RDP_NATIVE_LIVE=1`. Set `MIOS_RDP_BIN` to a private test-auth build
and pass `--nested-descriptor <owned session.json>` and `--report <path>`. The
fixture starts two private PipeWire stacks. Lab A is the server's audio server
and lab B is FreeRDP's. Each stack has its own runtime directory, home and
state, no session bus, and no hardware monitors. The operator's PipeWire-Pulse
is only read, to confirm its defaults are unchanged.

| Case | Expectation |
| --- | --- |
| `speaker` | A 440 Hz tone played into the session sink reaches FreeRDP's playback sink (RMS > 1000). Silence before the tone, sink cleanup and attached-server SIGTERM are checked. |
| `speaker-disabled` | Negative control: with `audio_output = false`, no sink is created and the client receives silence. |
| `restart` | Microphone and speaker work, lab A's `pipewire-pulse` is restarted, both nodes come back under the same names, and the tone and microphone signal pass again. |
| `restart-norecovery` | Negative control: with `audio_recovery_attempts = 0`, neither node returns. The code before recovery behaved the same way. |
| `mic-restart` | Microphone only (speaker permission off): the source is recreated under the same name and the synthetic signal reaches it again. |
| `default-priority` | With the configured defaults cleared, WirePlumber still never picks a session node as the default sink or source. |

Run the same fixture against a build without this code (the pre-speaker
`main`, `--pulse-namespace` for binaries that ignore `audio_server`) as the
negative control: `speaker` never gets a sink, and `mic-restart` never gets its
source back.

`redirect.rs` has an ignored unit test,
`microphone_rdpeai_opens_only_for_native_readers`. It takes
`MIOS_REMOTE_MIC_LIVE=1` and `MIOS_REMOTE_MIC_RUNTIME=<lab runtime>` (a private
PipeWire and PipeWire-Pulse, never `/run/user/<uid>`). It checks that no Open
is sent before a reader, that a `parec` reader opens the microphone and
receives the tone, that the channel closes only after
`microphone_idle_stop_ms` once the reader stops, that a returning reader
creates a new channel and that the source is removed when the connection ends.

`remote_audio.rs` also has an ignored unit test,
`speaker_sink_tone_reaches_rdpsnd_waves_in_private_lab`. It takes
`MIOS_REMOTE_AUDIO_LAB=unix:/…/pulse/native` and checks the sink-to-wave path
without a network session.

Protocol references: [MS-RDPEA](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpea/),
[MS-RDPEAI](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-rdpeai/).
Native nodes: [PipeWire pipe-sink/pipe-source](https://docs.pipewire.org/page_pulse_module_pipe_sink.html).
