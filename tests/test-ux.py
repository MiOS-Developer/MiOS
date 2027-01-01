#!/usr/bin/env python3
# AI-hint: Tests of the ux Python tools that nothing in MiOS runs: audio cues, focus audio, biometric lock, clipboard, editor config, first boot, fonts, GNOME extension, status bar, notifications.
"""Tests of the unused tools in usr/libexec/mios/ux. The rest is in src/mios-rs/mios-tests/src/theme_and_apps/ux.rs."""

from __future__ import annotations

import json
import os
import sys
import unittest

# ======================================================================
# from tests/test-ux.py  (prefix af_)
# ======================================================================
"""Unit and integration test suite for AudioFeedbackEngine and audio_feedback CLI."""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

af__HERE = os.path.dirname(os.path.abspath(__file__))
af__ROOT = os.path.normpath(os.path.join(af__HERE, ".."))
af__TARGET_PATH = os.path.join(af__ROOT, "usr", "libexec", "mios", "ux", "audio_feedback.py")

af_spec = importlib.util.spec_from_file_location("audio_feedback", af__TARGET_PATH)
if af_spec and af_spec.loader:
    audio_feedback = importlib.util.module_from_spec(af_spec)
    sys.modules[af_spec.name] = audio_feedback
    af_spec.loader.exec_module(audio_feedback)
else:
    raise ImportError(f"Could not load module from {af__TARGET_PATH}")

class af_TestAudioFeedback(unittest.TestCase):
    """Test suite for event chord synthesis, PCM rendering, and audio feedback cues."""

    def test_event_chord_map_completeness(self):
        self.assertIn("completed", audio_feedback.EVENT_CHORD_MAP)
        self.assertIn("started", audio_feedback.EVENT_CHORD_MAP)
        self.assertIn("requires_input", audio_feedback.EVENT_CHORD_MAP)
        self.assertIn("warning", audio_feedback.EVENT_CHORD_MAP)
        self.assertIn("failed", audio_feedback.EVENT_CHORD_MAP)
        for name, data in audio_feedback.EVENT_CHORD_MAP.items():
            self.assertIn("freqs", data)
            self.assertIn("duration", data)
            self.assertIn("decay", data)

    def test_synthesize_event_pcm(self):
        with tempfile.TemporaryDirectory(prefix="mios-audio-test-") as tmpdir:
            wav_path = os.path.join(tmpdir, "completed.wav")
            samples = audio_feedback.synthesize_event_pcm("completed", wav_path, volume=0.5, sample_rate=22050)
            self.assertGreater(samples, 100)
            self.assertTrue(os.path.isfile(wav_path))
            self.assertGreater(os.path.getsize(wav_path), 200)

    def test_engine_synthesize_all_mock(self):
        engine = audio_feedback.AudioFeedbackEngine(volume_pct=60, mock=True)
        res = engine.synthesize_all("/tmp/sounds")
        self.assertEqual(len(res), len(audio_feedback.EVENT_CHORD_MAP))
        self.assertIn("completed", res)

    def test_play_cue_mock(self):
        engine = audio_feedback.AudioFeedbackEngine(volume_pct=75, mock=True)
        res = engine.play_cue("started")
        self.assertTrue(res["played"])
        self.assertEqual(res["event"], "started")
        self.assertEqual(res["backend"], "mock_pcm")
        self.assertEqual(res["volume_pct"], 75)

    def test_play_cue_unknown_event_raises(self):
        engine = audio_feedback.AudioFeedbackEngine(mock=True)
        with self.assertRaises(ValueError):
            engine.play_cue("unknown_event_xyz")

    def test_cli_play_event_mock(self):
        test_args = ["audio_feedback.py", "--event", "completed", "--volume", "50", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = audio_feedback.main()
            self.assertEqual(exit_code, 0)

    def test_cli_synthesize_to_mock(self):
        test_args = ["audio_feedback.py", "--synthesize-to", "/tmp/mios-cues", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = audio_feedback.main()
            self.assertEqual(exit_code, 0)

def af_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(af_TestAudioFeedback)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import patch


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import patch


# ======================================================================
# from tests/test-ux.py  (prefix ecg_)
# ======================================================================
"""Unit and integration test suite for EditorConfigGen and editor_config_gen CLI."""


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import patch

ecg__HERE = os.path.dirname(os.path.abspath(__file__))
ecg__ROOT = os.path.normpath(os.path.join(ecg__HERE, ".."))
ecg__TARGET_PATH = os.path.join(ecg__ROOT, "usr", "libexec", "mios", "ux", "editor_config_gen.py")

ecg_spec = importlib.util.spec_from_file_location("editor_config_gen", ecg__TARGET_PATH)
if ecg_spec and ecg_spec.loader:
    editor_config_gen = importlib.util.module_from_spec(ecg_spec)
    sys.modules[ecg_spec.name] = editor_config_gen
    ecg_spec.loader.exec_module(editor_config_gen)
else:
    raise ImportError(f"Could not load module from {ecg__TARGET_PATH}")

class ecg_TestEditorConfigGen(unittest.TestCase):
    """Test suite for developer editor (VS Code, Cursor, Continue) local AI redirection generation."""

    def test_editor_config_gen_init(self):
        gen = editor_config_gen.EditorConfigGen(
            inference_endpoint="http://localhost:11450/v1",
            embed_model="nomic-embed-text",
            mock=True,
        )
        self.assertTrue(gen.agent_endpoint.startswith("http://localhost:"))
        self.assertEqual(gen.inference_endpoint, "http://localhost:11450/v1")
        self.assertTrue(len(gen.default_model) > 0)
        self.assertEqual(gen.embed_model, "nomic-embed-text")

    def test_render_vscode_settings(self):
        gen = editor_config_gen.EditorConfigGen(mock=True)
        vscode = gen.render_vscode_settings()
        self.assertIn("github.copilot.advanced", vscode)
        self.assertIn("openai.apiBase", vscode)
        self.assertIn("openai.model", vscode)
        self.assertEqual(vscode["openai.apiBase"], gen.agent_endpoint)
        self.assertEqual(vscode["openai.model"], gen.default_model)

    def test_render_cursor_settings(self):
        gen = editor_config_gen.EditorConfigGen(mock=True)
        cursor = gen.render_cursor_settings()
        self.assertIn("cursor.general.openAiBaseUrl", cursor)
        self.assertIn("cursor.general.customModels", cursor)
        custom_models = [m["name"] for m in cursor["cursor.general.customModels"]]
        self.assertIn(gen.default_model, custom_models)
        self.assertIn("mios-llm-light", custom_models)

    def test_render_continue_config(self):
        gen = editor_config_gen.EditorConfigGen(mock=True)
        cont = gen.render_continue_config()
        self.assertIn("models", cont)
        self.assertIn("tabAutocompleteModel", cont)
        self.assertIn("embeddingsProvider", cont)
        self.assertEqual(cont["embeddingsProvider"]["model"], "nomic-embed-text")

    def test_generate_all_targets(self):
        gen = editor_config_gen.EditorConfigGen(mock=True)
        res = gen.generate(target="all")
        self.assertEqual(res["status"], "success")
        self.assertIn("vscode", res["configurations"])
        self.assertIn("cursor", res["configurations"])
        self.assertIn("continue", res["configurations"])
        self.assertEqual(len(res["files"]), 3)

    def test_check_mock(self):
        gen = editor_config_gen.EditorConfigGen(mock=True)
        check_res = gen.check("mock-settings.json")
        self.assertEqual(check_res["status"], "compliant")
        self.assertTrue(check_res["local_endpoint"])
        self.assertFalse(check_res["cloud_keys_detected"])

    def check_real_config(self, content):
        with patch.object(editor_config_gen, "mios_toml", None):
            gen = editor_config_gen.EditorConfigGen()
        with tempfile.TemporaryDirectory(prefix="mios-editor-check-") as tmp:
            path = os.path.join(tmp, "settings.json")
            with open(path, "w", encoding="utf-8") as fh:
                json.dump(content, fh)
            return gen.check(path)

    def test_check_accepts_all_generated_routes(self):
        with patch.object(editor_config_gen, "mios_toml", None):
            gen = editor_config_gen.EditorConfigGen()
        for config in (gen.render_vscode_settings(), gen.render_cursor_settings(),
                       gen.render_continue_config()):
            with self.subTest(config=config):
                self.assertEqual(self.check_real_config(config)["status"], "compliant")

    def test_check_rejects_each_unapproved_endpoint(self):
        for endpoint in ("https://unapproved.invalid/v1", "http://localhost.evil.invalid/v1",
                         "http://localhost:9999/v1", "http://localhost:8700/v1?forward=external",
                         "http://user:pass@localhost:8700/v1", "not-a-url", 8700):
            with self.subTest(endpoint=endpoint):
                result = self.check_real_config({
                    "openai.apiBase": "http://localhost:8700/v1",
                    "models": [{"apiBase": endpoint}],
                })
                self.assertEqual(result["status"], "non-compliant")
                self.assertFalse(result["local_endpoint"])
                self.assertEqual(result["invalid_endpoint_fields"], ["models[0].apiBase"])

    def test_check_localhost_in_prose_is_not_an_endpoint(self):
        result = self.check_real_config({"description": "connect to localhost"})
        self.assertEqual(result["status"], "non-compliant")
        self.assertFalse(result["local_endpoint"])

    def test_check_local_placeholder_key_is_allowed(self):
        result = self.check_real_config({
            "openai.apiBase": "http://localhost:8700/v1",
            "openai.apiKey": "sk-local-fixture",
        })
        self.assertEqual(result["status"], "compliant")
        self.assertFalse(result["cloud_keys_detected"])

    def test_check_rejects_credential_without_echoing_it(self):
        key = "sk-" + "synthetic-cloud-fixture"
        result = self.check_real_config({
            "openai.apiBase": "http://localhost:8700/v1", "openai.apiKey": key,
        })
        self.assertEqual(result["status"], "non-compliant")
        self.assertTrue(result["cloud_keys_detected"])
        self.assertNotIn(key, json.dumps(result))

    def test_check_ignores_unrelated_schema_and_prose(self):
        result = self.check_real_config({
            "openai.apiBase": "http://localhost:8700/v1",
            "$schema": "https://schemas.invalid/editor.json",
            "description": "Use a sk-local placeholder for localhost",
        })
        self.assertEqual(result["status"], "compliant")

    def test_cli_generate_all_mock(self):
        test_args = ["editor_config_gen.py", "--generate", "--target", "all", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = editor_config_gen.main()
            self.assertEqual(exit_code, 0)

    def test_cli_target_vscode_mock(self):
        test_args = ["editor_config_gen.py", "--generate", "--target", "vscode", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = editor_config_gen.main()
            self.assertEqual(exit_code, 0)

    def test_cli_check_mock(self):
        test_args = ["editor_config_gen.py", "--check", "settings.json", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = editor_config_gen.main()
            self.assertEqual(exit_code, 0)

def ecg_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(ecg_TestEditorConfigGen)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch


# ======================================================================
# from tests/test-ux.py  (prefix fa_)
# ======================================================================
"""Unit and integration test suite for FocusAudioSynthesizer and focus_audio CLI."""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch

fa__HERE = os.path.dirname(os.path.abspath(__file__))
fa__ROOT = os.path.normpath(os.path.join(fa__HERE, ".."))
fa__TARGET_PATH = os.path.join(fa__ROOT, "usr", "libexec", "mios", "ux", "focus_audio.py")

fa_spec = importlib.util.spec_from_file_location("focus_audio", fa__TARGET_PATH)
if fa_spec and fa_spec.loader:
    focus_audio = importlib.util.module_from_spec(fa_spec)
    sys.modules[fa_spec.name] = focus_audio
    fa_spec.loader.exec_module(focus_audio)
else:
    raise ImportError(f"Could not load module from {fa__TARGET_PATH}")

class fa_TestFocusAudio(unittest.TestCase):
    """Test suite for offline ambient soundscapes and binaural beat PCM synthesis."""

    def test_available_presets(self):
        presets = focus_audio.AVAILABLE_PRESETS
        self.assertIn("pink_noise", presets)
        self.assertIn("brown_noise", presets)
        self.assertIn("white_noise", presets)
        self.assertIn("rain", presets)
        self.assertIn("ocean", presets)
        self.assertIn("binaural_alpha", presets)
        self.assertIn("binaural_theta", presets)

        # Binaural presets must be stereo (2 channels)
        self.assertEqual(presets["binaural_alpha"].channels, 2)
        self.assertEqual(presets["binaural_theta"].channels, 2)
        # Noise presets are mono (1 channel)
        self.assertEqual(presets["pink_noise"].channels, 1)

    def test_synthesize_pcm_mono_and_stereo(self):
        synth = focus_audio.FocusAudioSynthesizer(sample_rate=22050, mock=True)

        # Mono test
        mono_pcm, mono_ch = synth.synthesize_pcm("pink_noise", duration_sec=0.5, volume_pct=50)
        self.assertEqual(mono_ch, 1)
        self.assertEqual(len(mono_pcm), int(22050 * 0.5 * 1 * 2))

        # Stereo test
        stereo_pcm, stereo_ch = synth.synthesize_pcm("binaural_alpha", duration_sec=0.5, volume_pct=50)
        self.assertEqual(stereo_ch, 2)
        self.assertEqual(len(stereo_pcm), int(22050 * 0.5 * 2 * 2))

    def test_export_wav_real_and_mock(self):
        # Real write test
        synth_real = focus_audio.FocusAudioSynthesizer(sample_rate=22050, mock=False)
        with tempfile.TemporaryDirectory(prefix="mios-focus-test-") as tmpdir:
            wav_path = os.path.join(tmpdir, "pink.wav")
            res = synth_real.export_wav("pink_noise", wav_path, duration_sec=0.2)
            self.assertEqual(res["status"], "success")
            self.assertTrue(os.path.isfile(wav_path))
            self.assertGreater(os.path.getsize(wav_path), 500)

        # Mock test
        synth_mock = focus_audio.FocusAudioSynthesizer(sample_rate=22050, mock=True)
        res_mock = synth_mock.export_wav("pink_noise", "/tmp/mock.wav", duration_sec=0.2)
        self.assertEqual(res_mock["status"], "success")
        self.assertTrue(res_mock["mock"])

    def test_play_mock(self):
        synth = focus_audio.FocusAudioSynthesizer(mock=True)
        res = synth.play("rain", duration_sec=1.0)
        self.assertEqual(res["status"], "success")
        self.assertEqual(res["backend"], "mock")

    def test_cli_list_presets(self):
        test_args = ["focus_audio.py", "--list-presets", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = focus_audio.main()
            self.assertEqual(exit_code, 0)

    def test_cli_synthesize_preset_mock(self):
        test_args = ["focus_audio.py", "--preset", "brown_noise", "--duration", "0.5", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = focus_audio.main()
            self.assertEqual(exit_code, 0)

    def test_cli_export_wav_mock(self):
        with tempfile.TemporaryDirectory(prefix="mios-focus-cli-") as tmpdir:
            out_file = os.path.join(tmpdir, "ocean.wav")
            test_args = ["focus_audio.py", "--preset", "ocean", "--out", out_file, "--mock", "--json"]
            with patch.object(sys, "argv", test_args):
                exit_code = focus_audio.main()
                self.assertEqual(exit_code, 0)

def fa_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(fa_TestFocusAudio)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import patch


# ======================================================================
# from tests/test-ux.py  (prefix ge_)
# ======================================================================
"""Unit and integration test suite for GnomeExtensionManager and gnome_extension CLI."""


import importlib.util
import json
import os
import sys
import unittest
from unittest.mock import patch

ge__HERE = os.path.dirname(os.path.abspath(__file__))
ge__ROOT = os.path.normpath(os.path.join(ge__HERE, ".."))
ge__TARGET_PATH = os.path.join(ge__ROOT, "usr", "libexec", "mios", "ux", "gnome_extension.py")

ge_spec = importlib.util.spec_from_file_location("gnome_extension", ge__TARGET_PATH)
if ge_spec and ge_spec.loader:
    gnome_extension = importlib.util.module_from_spec(ge_spec)
    sys.modules[ge_spec.name] = gnome_extension
    ge_spec.loader.exec_module(gnome_extension)
else:
    raise ImportError(f"Could not load module from {ge__TARGET_PATH}")

class ge_TestGnomeExtension(unittest.TestCase):
    """Test suite for GNOME Shell extension metadata, stylesheet, and GJS asynchronous code generation."""

    def test_manager_init_and_palette(self):
        manager = gnome_extension.GnomeExtensionManager(mock=True)
        self.assertEqual(manager.uuid, "mios-status@mios-dev.org")
        palette = manager._get_palette()
        self.assertIn("bg", palette)
        self.assertIn("accent", palette)
        self.assertIn("cursor", palette)

    def test_render_metadata(self):
        manager = gnome_extension.GnomeExtensionManager(mock=True)
        meta = manager.render_metadata()
        self.assertEqual(meta["uuid"], "mios-status@mios-dev.org")
        self.assertEqual(meta["name"], "MiOS Agent Status")
        self.assertIn("45", meta["shell-version"])
        self.assertIn("46", meta["shell-version"])
        self.assertIn("47", meta["shell-version"])
        self.assertIn("48", meta["shell-version"])

    def test_render_stylesheet(self):
        manager = gnome_extension.GnomeExtensionManager(mock=True)
        css = manager.render_stylesheet()
        self.assertIn(".mios-status-button", css)
        self.assertIn(".mios-status-icon", css)
        self.assertIn(".mios-status-menu", css)
        self.assertIn(".mios-quick-link", css)

    def test_render_extension_js(self):
        manager = gnome_extension.GnomeExtensionManager(mock=True)
        js = manager.render_extension_js()
        self.assertIn("import Soup from 'gi://Soup';", js)
        self.assertIn("const MiOSStatusIndicator = GObject.registerClass(", js)
        self.assertIn("export default class MiOSStatusExtension extends Extension", js)
        self.assertIn("enable()", js)
        self.assertIn("disable()", js)

    def test_generate_and_validate_mock(self):
        manager = gnome_extension.GnomeExtensionManager(mock=True)
        gen_res = manager.generate()
        self.assertEqual(gen_res["status"], "success")
        self.assertEqual(len(gen_res["files"]), 3)

        val_res = manager.validate()
        self.assertEqual(val_res["status"], "valid")
        self.assertEqual(len(val_res["errors"]), 0)

    def test_install_mock(self):
        manager = gnome_extension.GnomeExtensionManager(mock=True)
        inst_res = manager.install(user_mode=True)
        self.assertEqual(inst_res["status"], "success")
        self.assertTrue(inst_res["user_mode"])

    def test_cli_generate_mock(self):
        test_args = ["gnome_extension.py", "--generate", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = gnome_extension.main()
            self.assertEqual(exit_code, 0)

    def test_cli_validate_mock(self):
        test_args = ["gnome_extension.py", "--validate", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = gnome_extension.main()
            self.assertEqual(exit_code, 0)

    def test_cli_install_mock(self):
        test_args = ["gnome_extension.py", "--install", "--user", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = gnome_extension.main()
            self.assertEqual(exit_code, 0)

def ge_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(ge_TestGnomeExtension)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1
import json
import os
import sys
import tempfile
import unittest
from unittest.mock import patch
import json
import os
import unittest


# ======================================================================
# from tests/test-ux.py  (prefix sb_)
# ======================================================================
"""Unit and integration test suite for StatusBarEngine and status_bar CLI."""
import json
import os
import unittest

sb__HERE = os.path.dirname(os.path.abspath(__file__))
sb__ROOT = os.path.normpath(os.path.join(sb__HERE, ".."))
sb__TARGET_PATH = os.path.join(sb__ROOT, "usr", "libexec", "mios", "ux", "status_bar.py")

sb_spec = importlib.util.spec_from_file_location("status_bar", sb__TARGET_PATH)
if sb_spec and sb_spec.loader:
    status_bar = importlib.util.module_from_spec(sb_spec)
    sys.modules[sb_spec.name] = status_bar
    sb_spec.loader.exec_module(status_bar)
else:
    raise ImportError(f"Could not load module from {sb__TARGET_PATH}")

class sb_TestStatusBar(unittest.TestCase):
    """Test suite for AI brain status bar streaming and QML component generation."""

    def test_status_bar_state_dataclass(self):
        state = status_bar.StatusBarState(
            model_id="Qwen2.5-Coder-7B",
            agent_status="thinking",
            token_rate_tps=42.5,
        )
        self.assertEqual(state.model_id, "Qwen2.5-Coder-7B")
        self.assertEqual(state.agent_status, "thinking")
        self.assertEqual(state.token_rate_tps, 42.5)

    def test_engine_init_and_palette(self):
        engine = status_bar.StatusBarEngine(mock=True)
        self.assertTrue(engine.mock)
        self.assertIn("bg", engine.palette)
        self.assertIn("accent", engine.palette)
        self.assertIn("success", engine.palette)

    def test_fetch_snapshot_mock(self):
        engine = status_bar.StatusBarEngine(mock=True)
        snapshot = engine.fetch_snapshot()
        self.assertEqual(snapshot.model_id, "Qwen2.5-Coder-7B-Instruct-GGUF")
        self.assertEqual(snapshot.agent_status, "deliberating")
        self.assertEqual(snapshot.token_rate_tps, 34.8)
        self.assertEqual(snapshot.vram_used_mb, 5640)
        self.assertEqual(snapshot.vram_total_mb, 16384)
        self.assertTrue(snapshot.endpoint_healthy)

    def test_generate_qml(self):
        engine = status_bar.StatusBarEngine(mock=True)
        qml = engine.generate_qml()
        self.assertIn("import QtQuick 2.15", qml)
        self.assertIn("import QtQuick.Layouts 1.15", qml)
        self.assertIn("Rectangle {", qml)
        self.assertIn("property string modelName:", qml)
        self.assertIn("property string agentStatus:", qml)
        self.assertIn("property real tokenRate:", qml)

    def test_run_stream(self):
        engine = status_bar.StatusBarEngine(mock=True)
        snaps = engine.run_stream(interval_sec=0.01, max_iterations=2)
        self.assertEqual(len(snaps), 2)
        self.assertEqual(snaps[0]["model_id"], "Qwen2.5-Coder-7B-Instruct-GGUF")

    def test_cli_snapshot_mock(self):
        test_args = ["status_bar.py", "--snapshot", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = status_bar.main()
            self.assertEqual(exit_code, 0)

    def test_cli_stream_mock(self):
        test_args = ["status_bar.py", "--stream", "--count", "2", "--interval", "0.01", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = status_bar.main()
            self.assertEqual(exit_code, 0)

    def test_cli_generate_qml_mock(self):
        test_args = ["status_bar.py", "--generate-qml", "AiStatus.qml", "--mock", "--json"]
        with patch.object(sys, "argv", test_args):
            exit_code = status_bar.main()
            self.assertEqual(exit_code, 0)

def sb_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(sb_TestStatusBar)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


def main() -> int:
    rc = 0 if unittest.main(argv=[sys.argv[0]], exit=False).result.wasSuccessful() else 1
    return rc


if __name__ == "__main__":
    sys.exit(main())
