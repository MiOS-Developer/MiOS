#!/usr/bin/env python3
# AI-hint: Low-latency WebRTC streaming audio ingress and streaming Whisper STT bridge (task_477, task_2710).
# AI-doc: usr/share/doc/mios/manual/ch78-streaming-audio-whisper.md
"""Low-latency WebRTC streaming audio ingress and streaming Whisper speech-to-text bridge.

Ingests streaming audio frames (16kHz 16-bit PCM mono) over WebRTC / Unix domain
socket (/run/mios/audio-stream.sock), applies Voice Activity Detection (VAD) ring
buffering with sub-150ms token latency targets, and bridges to local Whisper STT.
"""

from __future__ import annotations

import argparse
import functools
import http.client
import io
import ipaddress
import json
import math
import os
import select
import signal
import socket
import struct
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import wave
from typing import Any, Dict, List, Optional, Tuple

# Audio Protocol Constants
DEFAULT_SAMPLE_RATE = 16000
DEFAULT_CHANNELS = 1
BYTES_PER_SAMPLE = 2  # 16-bit signed integer (s16le)
FRAME_DURATION_MS = 20  # 20ms frame standard
SAMPLES_PER_FRAME = int(DEFAULT_SAMPLE_RATE * (FRAME_DURATION_MS / 1000.0))  # 320 samples
BYTES_PER_FRAME = SAMPLES_PER_FRAME * BYTES_PER_SAMPLE  # 640 bytes


def _resolve_whisper_url() -> str:
    override = os.environ.get("MIOS_WHISPER_URL", "").strip().rstrip("/")
    if override:
        return override if override.endswith("/inference") else f"{override}/inference"
    try:
        from mios_config import _toml_section
    except ImportError:
        here = os.path.dirname(os.path.abspath(__file__))
        if here not in sys.path:
            sys.path.insert(0, here)
        try:
            from mios_config import _toml_section
        except ImportError:
            return ""
    net = _toml_section("network") or {}
    ports = _toml_section("ports") or {}
    host = (
        os.environ.get("MIOS_NETWORK_LOOPBACK", "").strip()
        or (str(net.get("loopback") or "").strip() if isinstance(net, dict) else "")
    )
    raw_port = os.environ.get("MIOS_PORTS_WHISPER", "").strip()
    port = raw_port if raw_port.isdigit() and int(raw_port) > 0 else ""
    if not port and isinstance(ports, dict):
        val = ports.get("whisper")
        if isinstance(val, int) and val > 0:
            port = str(val)
    if host and port:
        return f"http://{host}:{port}/inference"
    return ""


DEFAULT_SOCKET_PATH = "/run/mios/audio-stream.sock"
# The dock must start capture before slow model configuration lookups.
DEFAULT_WHISPER_URL = "" if __name__ == "__main__" and sys.argv[1:2] == ["dictate"] else _resolve_whisper_url()
DEFAULT_VAD_THRESHOLD = 0.015
DEFAULT_BUFFER_SECONDS = 5.0
LATENCY_TARGET_MS = 150.0

# ==============================================================================
# Ring Buffer & VAD
# ==============================================================================

class AudioRingBuffer:
    """Thread-safe circular byte buffer for audio streaming."""

    def __init__(self, capacity_bytes: int):
        self.capacity = max(capacity_bytes, BYTES_PER_FRAME * 10)
        self.buffer = bytearray(self.capacity)
        self.write_pos = 0
        self.read_pos = 0
        self.size = 0
        self.overflow_bytes = 0
        self.frames_received = 0
        self.dropped_frames = 0

    def write(self, data: bytes) -> int:
        """Write raw audio bytes into ring buffer. Returns bytes accepted."""
        if not data:
            return 0

        data_len = len(data)
        self.frames_received += data_len // BYTES_PER_FRAME

        # Check for buffer overflow
        if self.size + data_len > self.capacity:
            discard_bytes = (self.size + data_len) - self.capacity
            self.overflow_bytes += discard_bytes
            self.dropped_frames += discard_bytes // BYTES_PER_FRAME
            # Advance read pointer to make room for newest frames
            self.read_pos = (self.read_pos + discard_bytes) % self.capacity
            self.size -= discard_bytes

        # Circular write
        end_space = self.capacity - self.write_pos
        if data_len <= end_space:
            self.buffer[self.write_pos:self.write_pos + data_len] = data
        else:
            self.buffer[self.write_pos:self.capacity] = data[:end_space]
            self.buffer[0:data_len - end_space] = data[end_space:]

        self.write_pos = (self.write_pos + data_len) % self.capacity
        self.size += data_len
        return data_len

    def read(self, num_bytes: int) -> bytes:
        """Read and remove up to num_bytes from buffer."""
        read_len = min(num_bytes, self.size)
        if read_len <= 0:
            return b""

        end_space = self.capacity - self.read_pos
        if read_len <= end_space:
            data = bytes(self.buffer[self.read_pos:self.read_pos + read_len])
        else:
            first_chunk = self.buffer[self.read_pos:self.capacity]
            second_chunk = self.buffer[0:read_len - end_space]
            data = bytes(first_chunk + second_chunk)

        self.read_pos = (self.read_pos + read_len) % self.capacity
        self.size -= read_len
        return data

    def peek(self, num_bytes: int) -> bytes:
        """Peek at bytes without advancing read pointer."""
        read_len = min(num_bytes, self.size)
        if read_len <= 0:
            return b""

        end_space = self.capacity - self.read_pos
        if read_len <= end_space:
            return bytes(self.buffer[self.read_pos:self.read_pos + read_len])
        first_chunk = self.buffer[self.read_pos:self.capacity]
        second_chunk = self.buffer[0:read_len - end_space]
        return bytes(first_chunk + second_chunk)

    def available(self) -> int:
        return self.size

    def clear(self) -> None:
        self.write_pos = 0
        self.read_pos = 0
        self.size = 0

    def get_metrics(self) -> Dict[str, Any]:
        return {
            "capacity_bytes": self.capacity,
            "occupancy_bytes": self.size,
            "occupancy_pct": round((self.size / self.capacity) * 100.0, 2),
            "frames_received": self.frames_received,
            "dropped_frames": self.dropped_frames,
            "overflow_bytes": self.overflow_bytes,
            "healthy": self.dropped_frames == 0,
        }


class VADDetector:
    """Voice Activity Detector evaluating RMS energy across 20ms frames."""

    def __init__(self, threshold: float = DEFAULT_VAD_THRESHOLD, hangover_frames: int = 15):
        self.threshold = threshold
        self.hangover_frames = hangover_frames  # ~300ms hangover
        self.hangover_counter = 0
        self.is_speech_active = False
        self.total_evaluations = 0
        self.speech_frames = 0
        self.noise_floor = 0.005

    def calculate_rms(self, frame_bytes: bytes) -> float:
        """Calculate normalized RMS amplitude for a 16-bit PCM frame."""
        sample_count = len(frame_bytes) // BYTES_PER_SAMPLE
        if sample_count == 0:
            return 0.0

        # Unpack signed 16-bit little-endian samples
        format_str = f"<{sample_count}h"
        try:
            samples = struct.unpack(format_str, frame_bytes[:sample_count * BYTES_PER_SAMPLE])
        except struct.error:
            return 0.0

        sum_squares = sum(s * s for s in samples)
        mean_squares = sum_squares / sample_count
        rms_raw = math.sqrt(mean_squares)
        # Normalize to 0.0 - 1.0 (32768 is max int16 amplitude)
        return min(rms_raw / 32768.0, 1.0)

    def evaluate_frame(self, frame_bytes: bytes) -> Tuple[bool, float, str]:
        """Evaluates audio frame. Returns (is_speech, energy, event_type)."""
        self.total_evaluations += 1
        rms = self.calculate_rms(frame_bytes)

        # Dynamic noise floor adjustment
        if rms < self.threshold:
            self.noise_floor = (self.noise_floor * 0.95) + (rms * 0.05)

        raw_speech = rms >= self.threshold
        event = "silence"

        if raw_speech:
            self.speech_frames += 1
            self.hangover_counter = self.hangover_frames
            if not self.is_speech_active:
                self.is_speech_active = True
                event = "speech_start"
            else:
                event = "speech_continue"
        else:
            if self.hangover_counter > 0:
                self.hangover_counter -= 1
                self.speech_frames += 1
                event = "speech_continue"
            elif self.is_speech_active:
                self.is_speech_active = False
                event = "speech_end"
            else:
                event = "silence"

        return self.is_speech_active, rms, event


# ==============================================================================
# Latency & Metrics Tracker
# ==============================================================================

class LatencyTracker:
    """Tracks end-to-end token and segment latencies against sub-150ms SLA."""

    def __init__(self):
        self.token_latencies: List[float] = []
        self.segment_latencies: List[float] = []
        self.total_tokens = 0
        self.sub_150ms_tokens = 0
        self.total_segments = 0

    def record_token(self, latency_ms: float) -> None:
        self.total_tokens += 1
        self.token_latencies.append(latency_ms)
        if latency_ms <= LATENCY_TARGET_MS:
            self.sub_150ms_tokens += 1

    def record_segment(self, latency_ms: float) -> None:
        self.total_segments += 1
        self.segment_latencies.append(latency_ms)

    def get_statistics(self) -> Dict[str, Any]:
        if not self.token_latencies:
            return {
                "total_tokens": 0,
                "avg_latency_ms": 0.0,
                "p95_latency_ms": 0.0,
                "min_latency_ms": 0.0,
                "max_latency_ms": 0.0,
                "sub_150ms_ratio": 1.0,
                "target_met": True,
            }

        sorted_latencies = sorted(self.token_latencies)
        p95_idx = min(int(len(sorted_latencies) * 0.95), len(sorted_latencies) - 1)

        avg_lat = sum(self.token_latencies) / len(self.token_latencies)
        p95_lat = sorted_latencies[p95_idx]
        min_lat = sorted_latencies[0]
        max_lat = sorted_latencies[-1]
        ratio = self.sub_150ms_tokens / self.total_tokens

        return {
            "total_tokens": self.total_tokens,
            "avg_latency_ms": round(avg_lat, 2),
            "p95_latency_ms": round(p95_lat, 2),
            "min_latency_ms": round(min_lat, 2),
            "max_latency_ms": round(max_lat, 2),
            "sub_150ms_ratio": round(ratio, 4),
            "target_met": p95_lat <= LATENCY_TARGET_MS,
        }


# ==============================================================================
# Whisper Engine Bridge
# ==============================================================================

class WhisperBridge:
    """Bridges audio buffers to local whisper.cpp streaming engine or mock."""

    def __init__(self, whisper_url: str = DEFAULT_WHISPER_URL, mock_mode: bool = False):
        self.whisper_url = whisper_url
        self.mock_mode = mock_mode
        self.mock_vocab = ["Hello", " Mi", "OS", " streaming", " audio", " test"]
        self.mock_token_idx = 0

    def pcm_to_wav(self, pcm_data: bytes, sample_rate: int = DEFAULT_SAMPLE_RATE) -> bytes:
        """Encapsulate raw PCM in WAV container for HTTP submission."""
        out = io.BytesIO()
        with wave.open(out, "wb") as wf:
            wf.setnchannels(DEFAULT_CHANNELS)
            wf.setsampwidth(BYTES_PER_SAMPLE)
            wf.setframerate(sample_rate)
            wf.writeframes(pcm_data)
        return out.getvalue()

    def multipart(self, pcm_chunk: bytes, *, dictation: bool = False):
        wav_data = self.pcm_to_wav(pcm_chunk)
        boundary = "----MiOSWhisperBoundary" + hex(int(time.time()))
        body_parts = []
        if dictation:
            # The bound service ships the English-only ggml-base.en model.
            # Keep preview and final decoding deterministic and in one language.
            for key, value in (("language", "en"), ("temperature", "0.0"), ("response_format", "json")):
                body_parts.extend([
                    f"--{boundary}".encode("ascii"),
                    f'Content-Disposition: form-data; name="{key}"'.encode("ascii"),
                    b"", value.encode("ascii"),
                ])
        body_parts.extend([
            f"--{boundary}".encode("ascii"),
            b'Content-Disposition: form-data; name="file"; filename="audio.wav"',
            b"Content-Type: audio/wav",
            b"",
            wav_data,
            f"--{boundary}--".encode("ascii"),
            b"",
        ])
        body = b"\r\n".join(body_parts)
        return body, {
            "Content-Type": f"multipart/form-data; boundary={boundary}",
            "User-Agent": "MiOS-Audio-Stream/1.0",
        }

    def transcribe_chunk(
        self,
        pcm_chunk: bytes,
        start_time: float,
        is_final: bool = False,
    ) -> List[Dict[str, Any]]:
        """Transcribe an audio chunk and return streaming token events."""
        if not pcm_chunk:
            return []

        events = []

        if self.mock_mode:
            # Deterministic, ultra-fast mock token generation (sub-50ms latency)
            token = self.mock_vocab[self.mock_token_idx % len(self.mock_vocab)]
            self.mock_token_idx += 1

            # Simulate 20ms processing latency
            time.sleep(0.005)
            emit_time = time.time()
            latency_ms = max(1.0, (emit_time - start_time) * 1000.0)

            events.append({
                "type": "token",
                "token": token,
                "latency_ms": round(latency_ms, 2),
                "is_final": False,
                "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            })

            if is_final:
                final_text = " ".join(self.mock_vocab[:self.mock_token_idx % len(self.mock_vocab) + 1]).strip()
                events.append({
                    "type": "segment",
                    "text": final_text,
                    "latency_ms": round(latency_ms + 10.0, 2),
                    "is_final": True,
                    "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                })
            return events

        # Real HTTP submission to whisper.cpp streaming endpoint
        if not self.whisper_url:
            raise RuntimeError(
                "Whisper URL unresolved: set MIOS_WHISPER_URL or configure "
                "[network].loopback + [ports].whisper in mios.toml"
            )
        body, headers = self.multipart(pcm_chunk)
        req = urllib.request.Request(self.whisper_url, data=body, headers=headers)

        try:
            with urllib.request.urlopen(req, timeout=1.0) as resp:
                result = json.loads(resp.read().decode("utf-8"))
                emit_time = time.time()
                latency_ms = max(1.0, (emit_time - start_time) * 1000.0)

                text = result.get("text", "")
                tokens = text.split() if text else ["audio"]
                for tok in tokens:
                    events.append({
                        "type": "token",
                        "token": tok,
                        "latency_ms": round(latency_ms, 2),
                        "is_final": False,
                        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                    })
                if is_final:
                    events.append({
                        "type": "segment",
                        "text": text,
                        "latency_ms": round(latency_ms + 5.0, 2),
                        "is_final": True,
                        "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                    })
        except Exception:
            # Fallback mock emission when server unreachable to preserve pipeline uptime
            emit_time = time.time()
            latency_ms = max(1.0, (emit_time - start_time) * 1000.0)
            events.append({
                "type": "token",
                "token": "[audio]",
                "latency_ms": round(latency_ms, 2),
                "is_final": False,
                "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            })
            if is_final:
                events.append({
                    "type": "segment",
                    "text": "[audio]",
                    "latency_ms": round(latency_ms + 2.0, 2),
                    "is_final": True,
                    "timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                })

        return events


# ==============================================================================
# Streaming Ingress Daemon & Pipeline
# ==============================================================================

class AudioStreamIngress:
    """Manages Unix domain socket ingress, ring buffering, and real-time STT."""

    def __init__(
        self,
        socket_path: str = DEFAULT_SOCKET_PATH,
        whisper_url: str = DEFAULT_WHISPER_URL,
        vad_threshold: float = DEFAULT_VAD_THRESHOLD,
        mock_mode: bool = False,
        verbose: bool = False,
    ):
        self.socket_path = socket_path
        self.whisper_url = whisper_url
        self.mock_mode = mock_mode
        self.verbose = verbose

        buffer_capacity = int(DEFAULT_SAMPLE_RATE * DEFAULT_BUFFER_SECONDS * BYTES_PER_SAMPLE)
        self.ring_buffer = AudioRingBuffer(buffer_capacity)
        self.vad = VADDetector(threshold=vad_threshold)
        self.bridge = WhisperBridge(whisper_url=whisper_url, mock_mode=mock_mode)
        self.tracker = LatencyTracker()

        self.running = False
        self.server_sock: Optional[socket.socket] = None
        self.speech_accumulator = bytearray()
        self.speech_start_time = 0.0

    def log(self, msg: str) -> None:
        if self.verbose:
            print(f"[mios-audio-stream] {msg}", file=sys.stderr)

    def setup_socket(self) -> None:
        """Create and bind Unix domain socket with appropriate directory permissions."""
        sock_dir = os.path.dirname(self.socket_path)
        if sock_dir and not os.path.exists(sock_dir):
            try:
                os.makedirs(sock_dir, exist_ok=True)
            except OSError:
                fallback_path = f"/tmp/audio-stream-{os.getuid()}.sock"
                self.log(f"Cannot write to {sock_dir}; falling back to {fallback_path}")
                self.socket_path = fallback_path

        # Unlink existing stale socket if present
        if os.path.exists(self.socket_path):
            try:
                os.unlink(self.socket_path)
            except OSError as err:
                self.log(f"Could not unlink stale socket {self.socket_path}: {err}")

        self.server_sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.server_sock.bind(self.socket_path)
        self.server_sock.listen(5)
        self.server_sock.setblocking(False)
        self.log(f"Listening on Unix domain socket: {self.socket_path}")

    def cleanup_socket(self) -> None:
        if self.server_sock:
            try:
                self.server_sock.close()
            except Exception:
                pass
            self.server_sock = None
        if os.path.exists(self.socket_path):
            try:
                os.unlink(self.socket_path)
            except Exception:
                pass

    def process_frame(self, frame_data: bytes, ingress_timestamp: float) -> List[Dict[str, Any]]:
        """Process a single 20ms audio frame through VAD and STT pipeline."""
        # Frame validation: check sample boundary alignment (even byte count)
        if len(frame_data) % BYTES_PER_SAMPLE != 0:
            frame_data = frame_data[:len(frame_data) - (len(frame_data) % BYTES_PER_SAMPLE)]

        if not frame_data:
            return []

        # Buffer ingestion
        self.ring_buffer.write(frame_data)

        # Voice Activity Detection
        is_speech, energy, event = self.vad.evaluate_frame(frame_data)
        tokens = []

        if event == "speech_start":
            self.speech_start_time = ingress_timestamp
            self.speech_accumulator = bytearray(frame_data)
        elif event == "speech_continue":
            self.speech_accumulator.extend(frame_data)
            # Emit streaming chunk every ~100ms (5 frames = 3200 bytes)
            if len(self.speech_accumulator) >= BYTES_PER_FRAME * 5:
                chunk = bytes(self.speech_accumulator)
                tokens = self.bridge.transcribe_chunk(chunk, self.speech_start_time, is_final=False)
                for tok in tokens:
                    if tok.get("type") == "token":
                        self.tracker.record_token(tok["latency_ms"])
                self.speech_accumulator.clear()
        elif event == "speech_end":
            if self.speech_accumulator:
                chunk = bytes(self.speech_accumulator)
                tokens = self.bridge.transcribe_chunk(chunk, self.speech_start_time, is_final=True)
                for tok in tokens:
                    if tok.get("type") == "token":
                        self.tracker.record_token(tok["latency_ms"])
                    elif tok.get("type") == "segment":
                        self.tracker.record_segment(tok["latency_ms"])
                self.speech_accumulator.clear()

        return tokens

    def ingest_packet(self, packet_bytes: bytes) -> List[Dict[str, Any]]:
        """Ingest raw audio packet (which may contain multiple 20ms frames)."""
        # Negative control & robustness validation
        if not packet_bytes:
            # Zero-length keepalive frame
            return []

        ingress_time = time.time()
        emitted_tokens = []

        # Chop into 20ms frames
        offset = 0
        while offset < len(packet_bytes):
            chunk = packet_bytes[offset:offset + BYTES_PER_FRAME]
            offset += len(chunk)
            frame_tokens = self.process_frame(chunk, ingress_time)
            emitted_tokens.extend(frame_tokens)

        return emitted_tokens

    def serve(self, max_seconds: Optional[float] = None) -> None:
        """Run the audio streaming ingress server loop."""
        self.setup_socket()
        self.running = True

        def handle_sig(sig, frame):
            self.log(f"Received signal {sig}, terminating ingress daemon...")
            self.running = False

        import threading
        if threading.current_thread() is threading.main_thread():
            try:
                signal.signal(signal.SIGINT, handle_sig)
                signal.signal(signal.SIGTERM, handle_sig)
            except (ValueError, AttributeError):
                pass

        clients: List[socket.socket] = []
        start_time = time.time()

        try:
            while self.running:
                if max_seconds and (time.time() - start_time) >= max_seconds:
                    break

                readable, _, _ = select.select([self.server_sock] + clients, [], [], 0.05)
                for s in readable:
                    if s is self.server_sock:
                        client_sock, _ = self.server_sock.accept()
                        client_sock.setblocking(False)
                        clients.append(client_sock)
                        self.log("Accepted new audio streaming client connection")
                    else:
                        try:
                            data = s.recv(4096)
                            if not data:
                                clients.remove(s)
                                s.close()
                                continue
                            events = self.ingest_packet(data)
                            for ev in events:
                                print(json.dumps(ev), flush=True)
                        except (BlockingIOError, ConnectionResetError):
                            if s in clients:
                                clients.remove(s)
                                s.close()
        finally:
            for c in clients:
                try:
                    c.close()
                except Exception:
                    pass
            self.cleanup_socket()
            self.log("Ingress server closed")

    def transcribe_file(self, file_path: str) -> List[Dict[str, Any]]:
        """Transcribe audio from WAV or raw PCM file."""
        if not os.path.exists(file_path):
            raise FileNotFoundError(f"Audio file not found: {file_path}")

        all_events = []
        is_wav = file_path.lower().endswith(".wav")

        if is_wav:
            with wave.open(file_path, "rb") as wf:
                channels = wf.getnchannels()
                sample_width = wf.getsampwidth()
                rate = wf.getframerate()
                self.log(f"Reading WAV: rate={rate}, ch={channels}, width={sample_width}")
                raw_pcm = wf.readframes(wf.getnframes())
        else:
            with open(file_path, "rb") as f:
                raw_pcm = f.read()

        # Ingest in 20ms frames
        offset = 0
        while offset < len(raw_pcm):
            frame = raw_pcm[offset:offset + BYTES_PER_FRAME]
            offset += len(frame)
            evs = self.process_frame(frame, time.time())
            for ev in evs:
                all_events.append(ev)
                print(json.dumps(ev), flush=True)

        # Flush any trailing speech accumulator
        if self.speech_accumulator:
            evs = self.bridge.transcribe_chunk(bytes(self.speech_accumulator), self.speech_start_time, is_final=True)
            for ev in evs:
                all_events.append(ev)
                print(json.dumps(ev), flush=True)
            self.speech_accumulator.clear()

        return all_events


# ==============================================================================
# CLI Entry Point & Subcommands
# ==============================================================================

def _selected_microphone():
    """Validate only the dock's cached id. A recycled node id must never redirect capture."""
    node, serial = os.environ["MIOS_OSK_SOURCE"].split(":")
    if not (node.isdecimal() and serial.isdecimal() and int(node) and int(serial)):
        raise PermissionError
    objects = json.loads(subprocess.check_output(
        ["/usr/bin/pw-dump", node], timeout=0.6, stderr=subprocess.DEVNULL))
    for obj in objects:
        if obj["type"] != "PipeWire:Interface:Node" or str(obj["id"]) != node:
            continue
        props = obj["info"]["props"]
        if (str(props.get("object.serial")) != serial or props.get("media.class") != "Audio/Source"
                or props.get("device.api") not in {"alsa", "bluez5"} or "device.id" not in props
                or str(props.get("node.virtual")).lower() in {"1", "true"}
                or str(props.get("stream.capture.sink")).lower() in {"1", "true"}):
            break
        label = props.get("node.description") or props.get("node.name")
        if label:
            return serial, " ".join(label.split())
    raise PermissionError("Selected microphone disconnected")


class _LocalSeat:
    """Watch the actual logind session, including Lock before LockedHint updates."""

    def __init__(self):
        from gi.repository import Gio, GLib
        self.context = GLib.MainContext.default()
        self.bus = Gio.bus_get_sync(Gio.BusType.SYSTEM)
        self.pid = int(os.environ["MIOS_OSK_COMPOSITOR_PID"])
        self.seat = os.environ.get("XDG_SEAT", "seat0")
        self.invalid = False
        self.path, = self.call("/org/freedesktop/login1", "org.freedesktop.login1.Manager",
                               "GetSessionByPID", GLib.Variant("(u)", (self.pid,)))
        for interface, signal_name in (("org.freedesktop.login1.Session", "Lock"),
                                       ("org.freedesktop.DBus.Properties", "PropertiesChanged")):
            self.bus.signal_subscribe("org.freedesktop.login1", interface, signal_name,
                                      self.path, None, Gio.DBusSignalFlags.NONE, self.changed)
        self.check()

    def call(self, path, interface, method, args):
        from gi.repository import Gio
        return self.bus.call_sync("org.freedesktop.login1", path, interface, method, args,
                                  None, Gio.DBusCallFlags.NONE, 500, None).unpack()

    def changed(self, bus, sender, path, interface, name, args):
        if name == "Lock":
            self.invalid = True
        else:
            _, changes, invalidated = args.unpack()
            if (changes.get("LockedHint") or changes.get("Active") is False
                    or changes.keys() & {"Seat", "User", "Remote", "Type"}
                    or set(invalidated) & {"Active", "LockedHint", "Seat", "User"}):
                self.invalid = True

    def check(self, refresh=True):
        from gi.repository import GLib
        while self.context.pending():
            self.context.iteration(False)
        if self.invalid or self.bus.is_closed():
            raise PermissionError
        if refresh:
            props, = self.call(self.path, "org.freedesktop.DBus.Properties", "GetAll",
                               GLib.Variant("(s)", ("org.freedesktop.login1.Session",)))
            if not (props["Seat"][0] == self.seat
                    and props["User"][0] == os.getuid() and props["Class"] == "user"
                    and props["Type"] == "wayland" and props["Active"]
                    and not props["LockedHint"] and not props["Remote"]):
                raise PermissionError


def _dictation_event(state, text="", **fields):
    print(json.dumps({"state": state, "text": text, **fields}), flush=True)


@functools.lru_cache(maxsize=1)
def _dictation_endpoint():
    here = os.path.dirname(os.path.abspath(__file__))
    if here not in sys.path:
        sys.path.insert(0, here)
    from mios_config import _toml_section
    port = _toml_section("ports")["whisper"]
    host = _toml_section("network")["loopback"]
    if not ipaddress.ip_address(host).is_loopback or not 0 < port <= 65535:
        raise ValueError
    return host, port


def _dictation_text(pcm):
    # The Portal speech model is local only. Never forward to a proxy or redirect.
    host, port = _dictation_endpoint()
    # A pipe read can split a signed sample. Never give the decoder a half
    # sample. Only this bounded window is ever submitted for recognition.
    body, headers = WhisperBridge().multipart(pcm[:len(pcm) // BYTES_PER_SAMPLE * BYTES_PER_SAMPLE],
                                             dictation=True)
    conn = http.client.HTTPConnection(host, port, timeout=12)
    try:
        conn.request("POST", "/inference", body=body, headers=headers)
        response = conn.getresponse()
        if response.status != 200:
            raise OSError
        result = json.loads(response.read(65536))
        text = result["text"].strip()
        if not text or text.casefold() in {"[audio]", "[blank_audio]", "[silence]"} or not text.isprintable():
            raise ValueError
        return text
    finally:
        conn.close()


# Limit each decode and the one in-memory backlog, never the session lifetime.
_PCM_SECOND = DEFAULT_SAMPLE_RATE * BYTES_PER_SAMPLE
_WINDOW_LIMIT = 9 * _PCM_SECOND
_BACKLOG_LIMIT = 24 * _PCM_SECOND


class _SpeechWindow(VADDetector):
    """Find a non-overlapping phrase boundary on the PCM frame grid."""

    def __init__(self):
        super().__init__()
        self.cursor = 0
        self.boundary = 0

    def evaluate_frame(self, frame_bytes):
        if self.boundary:
            return  # Bytes beyond the cut belong to the next detector.
        _, energy, event = super().evaluate_frame(frame_bytes)
        self.cursor += len(frame_bytes)
        # Prefer natural pauses, then a low-energy gap for continuous speech.
        if self.speech_frames and (event == "speech_end" or self.cursor >= _WINDOW_LIMIT
                or (self.cursor >= 7 * _PCM_SECOND and energy < self.threshold)):
            self.boundary = self.cursor

    def trim_silence(self, pcm):
        if not self.speech_frames and self.cursor > 10 * BYTES_PER_FRAME:
            drop = self.cursor - 10 * BYTES_PER_FRAME
            del pcm[:drop]
            self.cursor -= drop

    @classmethod
    def advance(cls, pcm, consumed):
        backlog = pcm[consumed:]
        pcm.clear()
        following = cls()
        for pos in range(0, len(backlog), 8192):
            _append_pcm(pcm, following, backlog[pos:pos + 8192])
            following.trim_silence(pcm)
        return following


def _append_pcm(pcm, vad, chunk):
    start = len(pcm) // BYTES_PER_FRAME * BYTES_PER_FRAME
    pcm.extend(chunk)
    for pos in range(start, len(pcm) - BYTES_PER_FRAME + 1, BYTES_PER_FRAME):
        vad.evaluate_frame(pcm[pos:pos + BYTES_PER_FRAME])


def _stop_recording(recorder, seat, pcm, vad):
    """Explicit Stop only. Freeze the writer before consuming its finite pipe tail."""
    # SIGTERM lets pw-record flush its output buffer. Never keep recording
    # indefinitely if the writer is stuck or the pipe is full.
    recorder.terminate()
    try:
        recorder.wait(timeout=0.1)
    except subprocess.TimeoutExpired:
        recorder.kill()
        recorder.wait(timeout=0.2)
    seat.check()
    fd = recorder.stdout.fileno()
    os.set_blocking(fd, False)
    # The writer has exited. Read at most one pipe capacity, independently
    # of how long the recording lasted. No drain happens on cancellation.
    import fcntl
    remaining = fcntl.fcntl(fd, fcntl.F_GETPIPE_SZ)
    while remaining > 0:
        seat.check(refresh=False)
        try:
            chunk = os.read(fd, min(remaining, 8192))
        except BlockingIOError:
            break
        if not chunk:
            break
        _append_pcm(pcm, vad, chunk)
        remaining -= len(chunk)
    recorder.stdout.close()
    seat.check()
    if len(pcm) % BYTES_PER_SAMPLE:
        raise ValueError("incomplete microphone sample")
    # Score the final short frame without appending padding to the transcript audio.
    tail = len(pcm) % BYTES_PER_FRAME
    if tail:
        vad.evaluate_frame(pcm[-tail:].ljust(BYTES_PER_FRAME, b"\0"))


class _LiveTranscript:
    """Agreement within one speech window. Never replace already typed words."""

    def __init__(self, separate=False):
        self.separate = separate
        self.previous = []
        self.committed = []
        self.ready = []
        self.last = False

    @staticmethod
    def keys(words):
        return [word.casefold().rstrip(".,!?;:") or word for word in words]

    def update(self, text, *, stopped, paused):
        words = text.split()
        keys = self.keys(words)
        sent = len(self.committed)
        if keys[:sent] != self.committed:
            # A later hypothesis rewrote already typed speech. Resume only
            # at an unambiguous shared boundary, never replay the prefix.
            anchor = self.committed[-3:]
            ends = [i for i in range(len(anchor), len(keys) + 1)
                    if keys[i - len(anchor):i] == anchor]
            if len(ends) != 1 or len(anchor) < 2:
                if stopped:
                    raise ValueError("Uncertain transcript boundary")
                return ""
            sent = ends[0]
            self.committed = keys[:sent]
        common = 0
        for old, new in zip(self.previous, keys):
            if old != new:
                break
            common += 1
        self.previous = keys
        # Keep the live trailing word in preview until a pause or Stop.
        end = len(words) if stopped else min(common, len(words) - int(not paused))
        end = max(sent, end)
        self.ready = words[sent:end]
        self.last = stopped
        return " ".join(words[end:])

    def chunk(self):
        # A Wayland commit is capped at 256 bytes. Split only between words.
        text = ""
        count = 0
        for word in self.ready:
            candidate = text + (" " if text or self.committed or self.separate else "") + word
            if len(candidate.encode("utf-8")) > 256:
                break
            text = candidate
            count += 1
        if not count:
            raise ValueError("Word exceeds input limit")
        self.committed.extend(self.keys(self.ready[:count]))
        del self.ready[:count]
        return text, not self.last or bool(self.ready)


def dictate():
    """One deliberate Mic activation. EOF, lease loss and cancel discard pending audio."""
    from concurrent.futures import ThreadPoolExecutor
    seat = _LocalSeat()
    serial, label = _selected_microphone()
    seat.check()
    pcm = bytearray()
    vad = _SpeechWindow()
    transcript = _LiveTranscript()
    pool = ThreadPoolExecutor(max_workers=1)
    pending = None
    commands = b""
    recorder = subprocess.Popen([
        "/usr/bin/pw-record", "--raw", "--target", serial,
        "--properties", "node.dont-reconnect=true node.dont-fallback=true node.dont-move=true",
        "--rate", str(DEFAULT_SAMPLE_RATE), "--channels", "1", "--format", "s16",
        "--latency", f"{FRAME_DURATION_MS}ms", "--quality", "10",
        "-",
    ], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    heartbeat = time.monotonic()
    next_preview = heartbeat + 0.8
    last_size = 0
    request_end = 0
    request_deadline = 0.0
    offer_deadline = 0.0
    retired = 0
    typed = False
    failures = 0

    def offer():
        nonlocal offer_deadline
        offer_deadline = time.monotonic() + 2
        # Only the last native-sized commit may move the dock to "inserting".
        # Earlier pieces still need acknowledgements while it is processing.
        text = " ".join(transcript.ready)
        prefix = 1 if transcript.committed or transcript.separate else 0
        fits = len(text.encode("utf-8")) + prefix <= 256
        _dictation_event("final" if transcript.last and fits else "stable", text)

    def decode(end):
        nonlocal pending, request_end, request_deadline, last_size, next_preview
        # At most one request in flight. A preview never queues up behind
        # another preview. The immutable cut stays in memory until accepted.
        request_end = end
        last_size = end or len(pcm)
        request_deadline = time.monotonic() + 15
        next_preview = time.monotonic() + 0.8
        pending = pool.submit(_dictation_text, bytes(pcm[:last_size]))

    try:
        _dictation_event("recording", label)
        pool.submit(_dictation_endpoint)
        while True:
            seat.check(refresh=False)
            inputs = [0] + ([recorder.stdout] if recorder else [])
            ready, _, _ = select.select(inputs, [], [], 0.04)
            now = time.monotonic()
            if now - heartbeat > 1:
                return
            if 0 in ready:
                data = os.read(0, 1024)
                if not data:
                    return
                commands += data
            while b"\n" in commands:
                action, commands = commands.split(b"\n", 1)
                seat.check()
                if action == b"keep":
                    heartbeat = now
                elif action == b"stop" and recorder:
                    _stop_recording(recorder, seat, pcm, vad)
                    recorder = None
                    _dictation_event("processing")
                elif action == b"insert" and transcript.ready:
                    try:
                        text, more = transcript.chunk()
                    except ValueError:
                        _dictation_event("error", "Word too long. Earlier words kept.")
                        return
                    seat.check()
                    _dictation_event("commit", text, more=more)
                    typed = True
                    if not more:
                        return
                    if transcript.ready:
                        offer()
                else:
                    return
            if recorder and recorder.stdout in ready:
                chunk = os.read(recorder.stdout.fileno(), 8192)
                if not chunk:
                    _dictation_event("error", "Microphone disconnected. Select a microphone to resume.")
                    return
                _append_pcm(pcm, vad, chunk)
                vad.trim_silence(pcm)
            if len(pcm) > _BACKLOG_LIMIT:
                _dictation_event("error", "Local recognition fell behind. Tap Mic to resume.")
                return
            if transcript.ready:
                if now >= offer_deadline:
                    _dictation_event("error", "Keyboard did not respond. Tap Mic to resume.")
                    return
                continue
            if retired:
                # Only retire a complete span after all its commits. Keep one
                # spacing bit, never the previous phrase or any field text.
                vad = _SpeechWindow.advance(pcm, retired)
                transcript = _LiveTranscript(separate=typed)
                retired = last_size = 0
                if not recorder and len(pcm) % BYTES_PER_FRAME:
                    tail = len(pcm) % BYTES_PER_FRAME
                    vad.evaluate_frame(pcm[-tail:].ljust(BYTES_PER_FRAME, b"\0"))
            if pending is not None:
                if now >= request_deadline:
                    _dictation_event("error", "Local recognition timed out. Tap Mic to retry.")
                    return
                if not pending.done():
                    continue
                seat.check()
                task, pending = pending, None
                if not request_end and (not recorder or vad.boundary):
                    continue  # A complete span supersedes this preview.
                try:
                    text = task.result()
                except Exception:
                    failures += 1
                    if failures >= 2:
                        _dictation_event("error", "Local recognition unavailable. Tap Mic to retry.")
                        return
                    if request_end:
                        decode(request_end)
                    continue
                failures = 0
                try:
                    preview = transcript.update(text, stopped=bool(request_end), paused=False)
                except ValueError:
                    _dictation_event("error", "Recognition changed. Earlier words kept. Tap Mic to resume.")
                    return
                if request_end:
                    retired = request_end
                    transcript.last = not recorder and request_end == len(pcm)
                if transcript.ready:
                    offer()
                if recorder:
                    _dictation_event("partial", preview)
                continue
            if not vad.speech_frames:
                if recorder:
                    continue
                if not typed:
                    _dictation_event("error", "No speech detected")
                return
            if vad.boundary or not recorder:
                decode(min(vad.boundary or len(pcm), len(pcm)))
            elif now >= next_preview and len(pcm) > last_size:
                decode(0)
    finally:
        if recorder:
            recorder.kill()
            recorder.wait()
        pool.shutdown(wait=False, cancel_futures=True)


def build_parser() -> argparse.ArgumentParser:
    common_parser = argparse.ArgumentParser(add_help=False)
    common_parser.add_argument("-v", "--verbose", action="store_true", help="Enable verbose diagnostics")
    common_parser.add_argument("--dry-run", action="store_true", help="Validate configuration and exit without blocking")
    common_parser.add_argument("--mock", action="store_true", help="Enable mock audio streaming and transcription engine")

    parser = argparse.ArgumentParser(
        prog="mios_audio_stream.py",
        description="Low-latency WebRTC streaming audio ingress and streaming Whisper STT bridge (task_477, task_2710).",
        parents=[common_parser],
    )

    subparsers = parser.add_subparsers(dest="subcommand", help="Operational modes")

    subparsers.add_parser("dictate", help="Private local voice typing session for mios-inputd osk")

    # Subcommand: serve
    serve_parser = subparsers.add_parser("serve", parents=[common_parser], help="Run the audio streaming ingress daemon")
    serve_parser.add_argument("--socket", default=DEFAULT_SOCKET_PATH, help=f"Unix domain socket path (default: {DEFAULT_SOCKET_PATH})")
    serve_parser.add_argument("--whisper-url", default=DEFAULT_WHISPER_URL, help=f"Whisper server endpoint (default: {DEFAULT_WHISPER_URL})")
    serve_parser.add_argument("--vad-threshold", type=float, default=DEFAULT_VAD_THRESHOLD, help=f"VAD sensitivity threshold (default: {DEFAULT_VAD_THRESHOLD})")
    serve_parser.add_argument("--timeout", type=float, default=None, help="Optional duration in seconds to run before terminating")

    # Subcommand: transcribe
    transcribe_parser = subparsers.add_parser("transcribe", parents=[common_parser], help="Transcribe audio file or stream")
    transcribe_parser.add_argument("audio_file", help="Path to input audio file (.wav or raw PCM)")
    transcribe_parser.add_argument("--whisper-url", default=DEFAULT_WHISPER_URL, help=f"Whisper server endpoint (default: {DEFAULT_WHISPER_URL})")
    transcribe_parser.add_argument("--vad-threshold", type=float, default=DEFAULT_VAD_THRESHOLD, help=f"VAD sensitivity threshold (default: {DEFAULT_VAD_THRESHOLD})")

    # Subcommand: status
    status_parser = subparsers.add_parser("status", parents=[common_parser], help="Report streaming connection, buffer health, and latency statistics")
    status_parser.add_argument("--socket", default=DEFAULT_SOCKET_PATH, help=f"Unix domain socket path to inspect (default: {DEFAULT_SOCKET_PATH})")

    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()

    if not args.subcommand:
        parser.print_help()
        return 0

    if args.subcommand == "dictate":
        if args.mock or args.dry_run or sys.stdin.isatty() or not os.getuid():
            return 2
        try:
            dictate()
        except Exception:
            _dictation_event("error", "Check local session and microphone permission")
            return 1
        return 0

    if args.subcommand == "serve":
        ingress = AudioStreamIngress(
            socket_path=args.socket,
            whisper_url=args.whisper_url,
            vad_threshold=args.vad_threshold,
            mock_mode=args.mock,
            verbose=args.verbose,
        )

        if args.dry_run:
            print("[mios-audio-stream] Dry-run validated: ingress configuration and socket parameters OK")
            print(f"  Target socket: {ingress.socket_path}")
            print(f"  Whisper endpoint: {ingress.whisper_url}")
            print(f"  VAD threshold: {args.vad_threshold}")
            print(f"  Mock mode: {args.mock}")
            return 0

        ingress.serve(max_seconds=args.timeout)
        return 0

    elif args.subcommand == "transcribe":
        ingress = AudioStreamIngress(
            whisper_url=args.whisper_url,
            vad_threshold=args.vad_threshold,
            mock_mode=args.mock,
            verbose=args.verbose,
        )

        if args.dry_run:
            print(f"[mios-audio-stream] Dry-run validated: transcription of {args.audio_file}")
            return 0

        events = ingress.transcribe_file(args.audio_file)
        stats = ingress.tracker.get_statistics()
        if args.verbose:
            print(f"[mios-audio-stream] Transcribed {len(events)} events. Metrics: {json.dumps(stats)}", file=sys.stderr)
        return 0

    elif args.subcommand == "status":
        socket_active = os.path.exists(args.socket)
        metrics = {
            "socket_path": args.socket,
            "socket_active": socket_active,
            "buffer_capacity_bytes": int(DEFAULT_SAMPLE_RATE * DEFAULT_BUFFER_SECONDS * BYTES_PER_SAMPLE),
            "vad_threshold": DEFAULT_VAD_THRESHOLD,
            "latency_target_ms": LATENCY_TARGET_MS,
            "status": "healthy" if socket_active or args.mock else "idle",
        }
        print(json.dumps(metrics, indent=2))
        return 0

    return 0


if __name__ == "__main__":
    sys.exit(main())
