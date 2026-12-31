#!/usr/bin/env python3
# AI-hint: Test audio and miosd runners that tests/test-stress.py loads; the wake word cases themselves are in the Rust module.
# AI-related: tests/test-stress.py, src/mios-rs/mios-runtime/src/port/wakeword.rs, tools/lib/miosd.sh
from __future__ import annotations

import functools
import json
import math
import os
import random
import struct
import subprocess
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))

SAMPLE_RATE = 16000
FRAME_SIZE = 480  # 30 ms


def run_tool(tool: str, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    """Run a tool that is compiled into miosd; skip the test when no build has it."""
    done = subprocess.run([os.path.join(_ROOT, "tools", "lib", "miosd.sh"), tool, *args],
                          capture_output=True, text=True, timeout=60, env={**os.environ, **(env or {})})
    if done.returncode == 127:
        raise unittest.SkipTest(done.stderr.strip())
    return done


def tool_json(tool: str, *args: str, env: dict | None = None) -> dict:
    """The --json report of a run that must succeed."""
    done = run_tool(tool, *args, "--json", env=env)
    if done.returncode != 0:
        raise AssertionError(f"{tool} {args} exited {done.returncode}: {done.stdout}{done.stderr}")
    return json.loads(done.stdout)


def pcm(samples: list[float]) -> bytes:
    return struct.pack(f"<{len(samples)}h", *[int(max(-1.0, min(1.0, s)) * 32767.0) for s in samples])


def process(samples: list[float], *args: str) -> dict:
    """The tool's report on these samples; pipeline_status describes the last whole frame."""
    with tempfile.NamedTemporaryFile(prefix="mios-wake-test-", suffix=".pcm") as fh:
        fh.write(pcm(samples))
        fh.flush()
        return tool_json("wakeword.py", "--process-pcm", fh.name, *args)


@functools.lru_cache(maxsize=None)
def synthesize_test_audio(
    audio_type: str,
    duration_sec: float = 1.5,
    snr_noise_level: float = 0.02,
    sample_rate: int = SAMPLE_RATE,
) -> list[float]:
    """
    Generate synthetic test audio signals:
    - 'wake_phrase': Phonetic signature for 'Hey MiOS' (/heɪ/ -> /m/ -> /aɪ/ -> /ɒs/) with harmonic formants.
    - 'negative_speech': General non-wake human conversational speech.
    - 'ambient_noise': Stationary background microphone hiss & fan noise.
    - 'silence': Near zero ambient baseline.
    """
    total_samples = int(duration_sec * sample_rate)
    samples = [0.0] * total_samples

    rng = random.Random(42)

    for i in range(total_samples):
        noise = (rng.random() * 2.0 - 1.0) * snr_noise_level
        samples[i] = noise

    if audio_type == "silence":
        return [s * 0.05 for s in samples]

    if audio_type == "ambient_noise":
        for i in range(total_samples):
            t = i / float(sample_rate)
            hum = 0.04 * math.sin(2.0 * math.pi * 120.0 * t) + 0.02 * math.sin(2.0 * math.pi * 60.0 * t)
            samples[i] += hum
        return samples

    if audio_type == "negative_speech":
        for i in range(total_samples):
            t = i / float(sample_rate)
            envelope = math.sin(math.pi * (i / float(total_samples))) ** 2
            pitch_harmonics = (
                math.sin(2.0 * math.pi * 130.0 * t) +
                0.7 * math.sin(2.0 * math.pi * 260.0 * t) +
                0.5 * math.sin(2.0 * math.pi * 390.0 * t) +
                0.8 * math.sin(2.0 * math.pi * 800.0 * t) +
                0.6 * math.sin(2.0 * math.pi * 1200.0 * t)
            )
            samples[i] += pitch_harmonics * 0.25 * envelope
        return samples

    if audio_type == "wake_phrase":
        dur = max(0.5, duration_sec)
        for i in range(total_samples):
            t = i / float(sample_rate)
            t_rel = t / dur
            val = 0.0

            if t_rel < 0.25:
                # 'Hey'
                env = math.sin(math.pi * (t_rel / 0.25))
                val = (
                    0.5 * math.sin(2.0 * math.pi * 160.0 * t) +
                    0.8 * math.sin(2.0 * math.pi * 550.0 * t) +
                    0.9 * math.sin(2.0 * math.pi * 2000.0 * t)
                ) * env * 0.35
            elif t_rel < 0.45:
                # 'M'
                env = math.sin(math.pi * ((t_rel - 0.25) / 0.20))
                val = (
                    0.6 * math.sin(2.0 * math.pi * 150.0 * t) +
                    0.9 * math.sin(2.0 * math.pi * 250.0 * t)
                ) * env * 0.30
            elif t_rel < 0.75:
                # 'y' /aɪ/
                p = (t_rel - 0.45) / 0.30
                env = math.sin(math.pi * p)
                f1 = 750.0 - 300.0 * p
                f2 = 1200.0 + 900.0 * p
                val = (
                    0.5 * math.sin(2.0 * math.pi * 155.0 * t) +
                    0.8 * math.sin(2.0 * math.pi * f1 * t) +
                    0.9 * math.sin(2.0 * math.pi * f2 * t)
                ) * env * 0.35
            else:
                # 'OS' /ɒs/
                p = (t_rel - 0.75) / 0.25
                env = math.sin(math.pi * p)
                sibilance = (rng.random() * 2.0 - 1.0) * 0.7 + 0.3 * math.sin(2.0 * math.pi * 6000.0 * t)
                val = (
                    0.4 * math.sin(2.0 * math.pi * 600.0 * t) +
                    0.8 * sibilance
                ) * env * 0.35

            samples[i] += val

        return samples

    return samples
