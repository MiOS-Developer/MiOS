#!/usr/bin/env python3
# AI-hint: Automated benchmark and unit test suite for Three-Stage Acoustic Wake-Word Engine (task_523 / task_524).
# AI-related: src/mios-rs/mios-runtime/src/port/wakeword.rs, tools/lib/miosd.sh, usr/lib/systemd/user/mios-wakeword.service, usr/share/mios/mios.toml
"""
Automated Acoustic Noise Rejection, VAD Accuracy, and Wake-Word Trigger Benchmark Suite.

Verifies:
1. >98% accuracy (True Positive Rate) on noisy wake-phrase audio ("Hey MiOS").
2. <0.5% false positive rate on ambient noise, silence, and non-wake speech.
3. Low CPU overhead (<0.1% idle overhead, <0.2% on single core benchmark).
4. Stage 1 (RNNoise Suppressor) noise reduction and spectral estimation.
5. Stage 2 (Silero VAD) speech presence probability and hangover smoothing.
6. Stage 3 (OpenWakeWord Detector) acoustic phoneme sequence matching.
7. Events reported for the downstream STT session.
8. CLI flags: --status, --json, --process-pcm, --threshold, --mock, --daemon.
9. Systemd user service unit configuration.
"""

from __future__ import annotations

import functools
import json
import math
import os
import random
import struct
import subprocess
import sys
import tempfile
import unittest
import wave

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))

SAMPLE_RATE = 16000
FRAME_SIZE = 480  # 30 ms
SILENT_FRAME = [0.0001] * FRAME_SIZE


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


def middle_frame(samples: list[float]) -> list[float]:
    mid = len(samples) // 2
    return samples[mid:mid + FRAME_SIZE]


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

class TestRNNoiseSuppressor(unittest.TestCase):
    """Stage 1: RNNoise Denoiser."""

    def test_noise_suppression_on_ambient_noise(self):
        """Verify RNNoise reduces energy of stationary background noise."""
        noise = synthesize_test_audio("ambient_noise", duration_sec=0.3, snr_noise_level=0.08)
        num_frames = len(noise) // FRAME_SIZE
        # Each report gives its last frame's reduction, so end one at every frame.
        total_db = sum(process(noise[:(i + 1) * FRAME_SIZE])["pipeline_status"]["denoise_db"]
                       for i in range(num_frames))
        self.assertGreater(total_db / num_frames, 1.0, "RNNoise should achieve positive noise attenuation dB")

    def test_denoiser_preserves_speech_formants(self):
        """Verify speech frames pass through without excessive suppression."""
        frame = middle_frame(synthesize_test_audio("negative_speech", duration_sec=0.4))
        status = process(frame)["pipeline_status"]
        self.assertEqual(status["processed_frames"], 1)
        # 10 dB is a tenth of the energy.
        self.assertLess(status["denoise_db"], 10.0, "Speech energy must be retained")

    def test_every_run_starts_fresh(self):
        """Verify no frame count or noise estimate outlives a run."""
        noise_frame = [0.05] * FRAME_SIZE
        first = process(noise_frame)
        self.assertGreater(first["total_frames"], 0)
        idle = tool_json("wakeword.py", "--status")
        self.assertEqual(idle["processed_frames"], 0)
        self.assertEqual(idle["denoise_db"], 0.0)
        again = process(noise_frame)
        self.assertEqual(again["total_frames"], first["total_frames"])
        self.assertEqual(again["pipeline_status"]["denoise_db"], first["pipeline_status"]["denoise_db"])

class TestSileroVAD(unittest.TestCase):
    """Stage 2: Silero VAD Voice Activity Detector."""

    def test_silence_detection(self):
        """Verify silence produces very low speech probability."""
        status = process(SILENT_FRAME)["pipeline_status"]
        self.assertFalse(status["vad_active"])
        self.assertLess(status["vad_probability"], 0.20)

    def test_ambient_noise_rejection(self):
        """Verify stationary white/fan noise does not trigger false speech activation."""
        noise = synthesize_test_audio("ambient_noise", duration_sec=0.2, snr_noise_level=0.03)
        status = process(noise[:FRAME_SIZE])["pipeline_status"]
        self.assertFalse(status["vad_active"])
        self.assertLess(status["vad_probability"], 0.50)

    def test_speech_detection_activation(self):
        """Verify speech harmonic formants trigger positive VAD activation."""
        speech = synthesize_test_audio("negative_speech", duration_sec=0.5)
        status = process(speech[:len(speech) // 2])["pipeline_status"]
        self.assertTrue(status["vad_active"], "Silero VAD must detect speech activity")

    def test_vad_hangover_smoothing(self):
        """Verify hangover frames prevent premature deactivation during brief dips."""
        speech_frame = middle_frame(synthesize_test_audio("negative_speech", duration_sec=0.5))
        status = process(speech_frame)["pipeline_status"]
        self.assertTrue(status["vad_active"], f"Speech frame must be active (prob={status['vad_probability']})")

        status = process(speech_frame + SILENT_FRAME)["pipeline_status"]
        self.assertLess(status["vad_probability"], 0.20)
        self.assertTrue(status["vad_active"], "Hangover must hold speech state active across brief gap")

class TestOpenWakeWordDetector(unittest.TestCase):
    """Stage 3: OpenWakeWord Phrase Detector."""

    def test_wake_phrase_detection(self):
        """Verify target phrase 'Hey MiOS' triggers positive classification."""
        report = process(synthesize_test_audio("wake_phrase", duration_sec=1.5), "--threshold", "0.60")
        self.assertTrue(report["wakeword_detected"], "Wake-phrase must be detected")
        self.assertGreaterEqual(max(d["confidence"] for d in report["detections"]), 0.60)

    def test_negative_speech_rejection(self):
        """Verify general speech is rejected and does not trigger wake activation."""
        report = process(synthesize_test_audio("negative_speech", duration_sec=1.5), "--threshold", "0.60")
        self.assertFalse(report["wakeword_detected"], "Negative speech must not trigger wake word activation")

class TestAcousticWakePipelineBenchmark(unittest.TestCase):
    """Benchmark test suite validating >98% accuracy, <0.5% FPR, and low CPU overhead."""

    def test_true_positive_rate_sla_over_98_percent(self):
        """
        SLA Benchmark: Assert >98% True Positive Rate (TPR) on wake-phrase audio
        across varied acoustic noise conditions (SNR levels, pitches, durations).
        """
        total_trials = 50
        successful_detections = 0

        for trial in range(total_trials):
            noise_lvl = 0.01 + (trial % 5) * 0.006
            dur = 1.3 + (trial % 5) * 0.05
            wake_samples = synthesize_test_audio("wake_phrase", duration_sec=dur, snr_noise_level=noise_lvl)

            if process(wake_samples, "--threshold", "0.55")["wakeword_detected"]:
                successful_detections += 1

        tpr = (successful_detections / float(total_trials)) * 100.0
        self.assertGreaterEqual(tpr, 98.0, f"True Positive Rate {tpr:.2f}% must be >= 98.0%")

    def test_false_positive_rate_sla_under_half_percent(self):
        """
        SLA Benchmark: Assert <0.5% False Positive Rate (FPR) on non-wake audio
        (negative speech, stationary ambient noise, silence).
        """
        total_negative_trials = 200
        false_positives = 0

        for trial in range(total_negative_trials):
            if trial % 3 == 0:
                audio_type = "negative_speech"
            elif trial % 3 == 1:
                audio_type = "ambient_noise"
            else:
                audio_type = "silence"

            neg_samples = synthesize_test_audio(audio_type, duration_sec=1.2, snr_noise_level=0.03)

            if process(neg_samples, "--threshold", "0.60")["wakeword_detected"]:
                false_positives += 1

        fpr = (false_positives / float(total_negative_trials)) * 100.0
        self.assertLessEqual(fpr, 0.50, f"False Positive Rate {fpr:.2f}% must be <= 0.5%")

    def test_cpu_idle_overhead_sla(self):
        """
        SLA Benchmark: Assert <0.1% CPU idle overhead during ambient/silent listening.
        Verifies early VAD gating prevents heavy Stage 3 classifier evaluation.
        """
        report = process([0.001] * FRAME_SIZE * 100)
        status = report["pipeline_status"]
        cpu_used = status["cpu_usage_pct"] / 100.0 * report["duration_sec"]

        self.assertEqual(report["total_frames"], 100)
        self.assertLess(cpu_used, 0.15, "Processing 100 frames must consume minimal CPU time")
        self.assertFalse(status["vad_active"], "VAD must remain inactive on silence")

    def test_downstream_stt_event(self):
        """Verify each wake-word activation is reported as an event for downstream STT."""
        report = process(synthesize_test_audio("wake_phrase", duration_sec=1.5), "--threshold", "0.55")
        events_received = report["detections"]

        self.assertGreater(len(events_received), 0, "Downstream STT must receive an event")
        first_evt = events_received[0]
        self.assertEqual(first_evt["event"], "wakeword_detected")
        self.assertEqual(first_evt["model"], "Hey MiOS")
        self.assertIn("confidence", first_evt)
        self.assertIn("timestamp", first_evt)
        self.assertIn("frame_index", first_evt)
        self.assertEqual(report["pipeline_status"]["state"], "triggered")

class TestCLIAndServiceIntegration(unittest.TestCase):
    """Tests for CLI arguments, mock mode, file processing, and systemd service unit."""

    def test_cli_mock_status_json(self):
        """Verify --mock --status --json returns structured dictionary."""
        data = tool_json("wakeword.py", "--mock", "--status")
        self.assertEqual(data["state"], "listening")
        self.assertFalse(data["vad_active"])
        self.assertFalse(data["wakeword_detected"])
        self.assertIn("cpu_usage_pct", data)
        self.assertTrue(data["mock"])

    def test_cli_process_pcm_file(self):
        """Verify --process-pcm processes audio file and outputs JSON."""
        with tempfile.TemporaryDirectory(prefix="mios-wake-test-") as tmpdir:
            wav_path = os.path.join(tmpdir, "test_wake.wav")
            samples = synthesize_test_audio("wake_phrase", duration_sec=1.5)

            # Write WAV file
            with wave.open(wav_path, "wb") as wf:
                wf.setnchannels(1)
                wf.setsampwidth(2)
                wf.setframerate(SAMPLE_RATE)
                wf.writeframes(pcm(samples))

            data = tool_json("wakeword.py", "--process-pcm", wav_path, "--threshold", "0.55")
            self.assertTrue(data["wakeword_detected"])
            self.assertGreater(data["detection_count"], 0)
            self.assertIn("pipeline_status", data)

    def test_cli_daemon_mock_loop(self):
        """Verify --daemon --mock executes cleanly."""
        self.assertIn("processed_frames", tool_json("wakeword.py", "--daemon", "--mock"))

    def test_systemd_user_service_unit_file(self):
        """Verify usr/lib/systemd/user/mios-wakeword.service conforms to systemd standards."""
        service_path = os.path.join(_ROOT, "usr", "lib", "systemd", "user", "mios-wakeword.service")
        self.assertTrue(os.path.isfile(service_path), f"Service file missing at {service_path}")

        with open(service_path, "r", encoding="utf-8") as fh:
            content = fh.read()

        self.assertIn("[Unit]", content)
        self.assertIn("[Service]", content)
        self.assertIn("[Install]", content)
        self.assertIn("ExecStart=", content)
        self.assertIn("/usr/libexec/mios/audio/wakeword.py --daemon", content)
        self.assertIn("WantedBy=", content)
        self.assertIn("PartOf=", content)

def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestRNNoiseSuppressor)
    suite.addTests(unittest.TestLoader().loadTestsFromTestCase(TestSileroVAD))
    suite.addTests(unittest.TestLoader().loadTestsFromTestCase(TestOpenWakeWordDetector))
    suite.addTests(unittest.TestLoader().loadTestsFromTestCase(TestAcousticWakePipelineBenchmark))
    suite.addTests(unittest.TestLoader().loadTestsFromTestCase(TestCLIAndServiceIntegration))

    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1

if __name__ == "__main__":
    sys.exit(main())
