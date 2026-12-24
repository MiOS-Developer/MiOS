#!/usr/bin/env python3
import importlib.util
import hashlib
import json
import tempfile
from pathlib import Path
import unittest

fixture = Path(__file__).parent / "fixtures/qs-hdr/verify-fp16-trace.py"
spec = importlib.util.spec_from_file_location("fp16_trace", fixture)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
FP16 = int.from_bytes(b"AB4H", "little")
TRACE = f"""
MIOS_FP16_RHI actual=1 supported=1 premul=1
 -> wp_color_manager_v1#25.create_parametric_creator(new id wp_image_description_creator_params_v1#38)
 -> wp_image_description_creator_params_v1#38.set_primaries_named(1)
 -> wp_image_description_creator_params_v1#38.set_tf_named(5)
 -> wp_image_description_creator_params_v1#38.create(new id wp_image_description_v1#39)
 -> wp_color_manager_v1#25.get_surface(new id wp_color_management_surface_v1#40, wl_surface#35)
wp_image_description_v1#39.ready(3)
 -> wp_color_management_surface_v1#40.set_image_description(wp_image_description_v1#39, 0)
 -> zwp_linux_buffer_params_v1#77.create_immed(new id wl_buffer#78, 8, 8, {FP16}, 0)
 -> wl_surface#35.attach(wl_buffer#78, 0, 0)
 -> wp_presentation#48.feedback(wl_surface#35, new id wp_presentation_feedback#98)
 -> wl_surface#35.commit()
wp_presentation_feedback#98.presented(0,1,2,3,4,5,6)
"""

class ProbeAdmission(unittest.TestCase):
    def test_same_surface_fp16_linear_presented(self):
        self.assertTrue(module.verified(TRACE))
    def test_hdr10_and_opaque_fp16_are_not_alpha_safe(self):
        for fourcc in (b"AB30", b"XB4H", b"XR30", b"AR24"):
            with self.subTest(fourcc=fourcc):
                self.assertFalse(module.verified(TRACE.replace(str(FP16), str(int.from_bytes(fourcc,"little")))))
    def test_sdr_backend_even_if_trace_has_format(self):
        self.assertFalse(module.verified(TRACE.replace("actual=1","actual=0")))
        self.assertFalse(module.verified(TRACE.replace("premul=1","premul=0")))
    def test_other_surface_or_wrong_color_description(self):
        self.assertFalse(module.verified(TRACE.replace("get_surface(new id wp_color_management_surface_v1#40, wl_surface#35)", "get_surface(new id wp_color_management_surface_v1#40, wl_surface#36)")))
        self.assertFalse(module.verified(TRACE.replace("set_tf_named(5)","set_tf_named(11)")))
        self.assertFalse(module.verified(TRACE.replace("set_primaries_named(1)","set_primaries_named(6)")))
    def test_not_ready_or_not_committed_or_discarded(self):
        self.assertFalse(module.verified(TRACE.replace(".ready(3)",".failed(0, no)")))
        self.assertFalse(module.verified(TRACE.replace(" -> wl_surface#35.commit()","")))
        self.assertFalse(module.verified(TRACE.replace(".presented(0,1,2,3,4,5,6)",".discarded()")))
    def test_windows_scrgb_description_factory(self):
        start = TRACE.index(" -> wp_color_manager_v1#25.create_parametric_creator")
        end = TRACE.index(" -> wp_color_manager_v1#25.get_surface")
        self.assertTrue(module.verified(TRACE[:start] + " -> wp_color_manager_v1#25.create_windows_scrgb(new id wp_image_description_v1#39)\n" + TRACE[end:]))
    def test_unset_description_or_destroy_buffer_before_commit(self):
        self.assertFalse(module.verified(TRACE.replace(" -> wl_surface#35.commit()", " -> wp_color_management_surface_v1#40.unset_image_description()\n -> wl_surface#35.commit()")))
        self.assertFalse(module.verified(TRACE.replace(" -> wl_surface#35.attach", " -> wl_buffer#78.destroy()\n -> wl_surface#35.attach")))

def load_fixture(filename):
    fixture = Path(__file__).parent / "fixtures/qs-hdr" / filename
    spec = importlib.util.spec_from_file_location(filename, fixture)
    result = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(result)
    return result

capture = load_fixture("capture-alpha-ramp.py")
ramp = load_fixture("verify-alpha-ramp.py")

class AlphaRampAdmission(unittest.TestCase):
    def test_capture_only_exact_test_layers(self):
        base = {"namespace":"mios-fp16-ramp-backdrop","x":2528,"y":1424,"w":32,"h":16}
        front = dict(base, namespace="mios-fp16-ramp-overlay")
        tree = {"HDMI-A-1":{"levels":{"2":[base],"3":[front]}}}
        self.assertEqual(capture.geometry(tree), ("HDMI-A-1",(2528,1424,32,16)))
        tree["HDMI-A-1"]["levels"]["3"].append(dict(front, namespace="unrelated"))
        self.assertIsNone(capture.geometry(tree))
        tree["HDMI-A-1"]["levels"]["3"] = []
        self.assertIsNone(capture.geometry(tree))
    def test_alpha_precision_and_background_controls(self):
        upper = [0,10,20,30,40,50,60,70]
        lower = [220,199,178,157,136,115,94,70]
        self.assertTrue(ramp.verified(upper,lower))
        self.assertFalse(ramp.verified([0,0,23,23,47,47,70,70],[220,220,170,170,120,120,70,70]))
        self.assertFalse(ramp.verified(upper,[x+16 for x in lower]))
        self.assertFalse(ramp.verified(upper,list(reversed(lower))))

class NativeSourceContract(unittest.TestCase):
    def test_default_off_and_source_gate(self):
        root=Path(__file__).parents[1]
        policy=(root/"usr/share/mios/mios.toml").read_text()
        self.assertIn("[desktop.hyprland.native_hdr]\nenabled = false",policy)
        glass=(root/"usr/share/mios/quickshell/Glass.qml").read_text()
        self.assertIn('nativeHdrOptIn: loaded && table("desktop.hyprland.native_hdr").enabled === true',glass)
        base=root/"src/quickshell/hdr"
        state=(base/"surface-admission.hpp").read_text()
        self.assertIn("evidence.alphaBearingImagePresented && luminance",state)
        self.assertIn("Paint::TransparentProbe",state)
        self.assertIn("Paint::RecreateSdr",state)
        self.assertIn("srgbToLinear(c[i])",state)
        observer=(base/"wayland-surface-observer.hpp").read_text()
        self.assertIn("get_surface_feedback(colors.manager,platform->wlSurface())",observer)
        self.assertNotIn("wp_color_manager_v1_get_surface(",observer)
        self.assertIn("output==self->mExpectedOutput",observer)
        adapter=(base/"quickshell-window-candidate.hpp").read_text()
        self.assertIn("mDeadline.start(5000)",adapter)
        self.assertIn("QPointer<QuickshellWindowCandidate> guiGuard",adapter)
        self.assertIn("QObject::disconnect(mRenderConnection)",adapter)
        self.assertIn("afterRendering,window,[window,token,guiGuard]",adapter)
        patch=(base/"quickshell-dacfa9d-native-hdr.patch").read_text()
        self.assertIn("Build the MiOS per-surface FP16 admission adapter",patch)
        self.assertIn('adapter" OFF',patch)
        # Actual Fedora CMake generation failed when generated C protocol
        # sources inherited the shared C++ PCH. Separate PIC C library and
        # preserve upstream PCH reuse only in the default-off build.
        self.assertIn("add_library(mios-hdr-wayland-protocols STATIC",patch)
        self.assertIn("POSITION_INDEPENDENT_CODE ON",patch)
        self.assertIn("if (NOT MIOS_NATIVE_HDR_BRIDGE)",patch)
        self.assertNotIn('target_sources(quickshell-window PRIVATE "${header}" "${code}")',patch)
        self.assertIn("emit hdrLinearActiveChanged(); // color-space dependent bindings first",patch)
        glow=(base/"mios-glow-linear-authoring-501b.patch").read_text()
        self.assertIn("nativeHdrLinearAuthored: true",glow)
        self.assertIn("if (halo.hdrLinearActive)",glow)

    def test_exact_032_port_contract(self):
        base=Path(__file__).parents[1]/"src/quickshell/hdr"
        patch=(base/"quickshell-4f508be-native-hdr.patch").read_text()
        self.assertIn('adapter" OFF',patch)
        self.assertIn("if (NOT MIOS_NATIVE_HDR_BRIDGE)",patch)
        self.assertIn("add_library(mios-hdr-wayland-protocols STATIC",patch)
        self.assertIn("Q_PROPERTY(bool hdrLinearActive",patch)
        self.assertIn("bool nativeHdrPermitted = false;",patch)
        self.assertIn("bool nativeHdrLinearAuthored = false;",patch)
        self.assertIn("&& mColor.alpha()==0 && mUpdatesEnabled",patch)
        self.assertLess(patch.index("setGraphicsConfiguration(graphicsConfig)"),
                        patch.index("candidate->prepare"))
        self.assertNotIn("-\tthis->window->setGraphicsConfiguration(graphicsConfig)",patch)
        self.assertIn("mHdrState->epoch!=epoch",patch)
        self.assertIn("Retire the old native surface before painting encoded SDR",patch)
        self.assertIn("4f508be500dea6e5732cc3d50382a0048b17e7b1",(base/"README.md").read_text())


def load_private_gate():
    path = Path(__file__).parents[1] / "src/quickshell/hdr/packaging/verify-private-canary.py"
    spec = importlib.util.spec_from_file_location("private_canary", path)
    gate = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(gate)
    return gate


class PrivateCanaryGate(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.receipts = Path(self.scratch.name)
        self.stage = self.receipts / "qt-hdr-stage"
        self.gate = load_private_gate()
        self.manifest = json.loads(self.gate.MANIFEST.read_text())
        self.manifest["binaries"] = {}
        for name in self.gate.BINARIES:
            path = self.stage / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
            self.manifest["binaries"][name] = hashlib.sha256(path.read_bytes()).hexdigest()
        self.manifest["files"] = {}
        fixtures = {
            "qt-nested-final.log":
                "MIOS_QT_NESTED_WAYLAND_RECEIPT_ABI_SDR_ONLY_PASS\n"
                "MIOS_QT_NESTED_LINEAR_RESULT=21 (not a physical HDR claim)\n"
                "MIOS_QT_NESTED_ABI_PROOF_COMPLETE\n",
            "qt-nested7-systemd-receipt.txt":
                "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
            "qt-abi-retry.log":
                "MIOS_QT_TARGET_ABI_RETRY_COMPLETE\n"
                "Removed dynamic-symbol ABI count: 0\nAdded dynamic-symbol ABI count: 0\n",
            "qt-hdr-stage/sha256": "".join(
                f"{sha}  /receipts/qt-hdr-stage/{name}\n"
                for name, sha in self.manifest["binaries"].items()),
            "qt-nested-proof/stock.log":
                "MIOS_QT_QPA_LOADED_PATH stock plugin=0 library=0\n"
                "MIOS_QT_NESTED_PLAIN_WAYLAND_PASS stock abi=0 no unsolicited HDR epoch\n",
            "qt-nested-proof/candidate.log":
                "MIOS_QT_QPA_LOADED_PATH private plugin=1 library=1\n"
                "MIOS_QT_NESTED_PLAIN_WAYLAND_PASS candidate abi=1 no unsolicited HDR epoch\n",
            "qt-nested-proof/linear-receipt.log":
                "MIOS_QT_QPA_LOADED_PATH private plugin=1 library=1\n"
                "MIOS_FP16_RHI actual=0 supported=0 premul=1\n"
                "MIOS_QT_LINEAR_CAPABILITY_UNPROVEN epoch=1 assigned=0 rhi=4\n",
            "qt-nested-proof/linear-exit-status": "21\n",
            "qt-nested-proof/isolated-candidate/qt.conf":
                "[Paths]\nPlugins=/receipts/qt-hdr-stage/plugins\n",
        }
        for name, value in fixtures.items():
            self.change(name, value)

    def change(self, name, value):
        path = self.receipts / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value)
        self.manifest["files"][name] = hashlib.sha256(path.read_bytes()).hexdigest()

    def verify(self):
        self.gate.verify(self.receipts, self.stage, self.manifest)

    def test_exact_sdr_abi_and_unsupported_linear_is_admitted(self):
        self.verify()

    def test_stock_plugin_regression_denied_even_if_rehashed(self):
        name = "qt-nested-proof/candidate.log"
        self.change(name, (self.receipts/name).read_text().replace("plugin=1","plugin=0"))
        with self.assertRaises(ValueError):
            self.verify()

    def test_substituted_binary_denied(self):
        (self.stage/"plugins/platforms/libqwayland.so").write_text("different")
        with self.assertRaisesRegex(ValueError, "SHA256 mismatch"):
            self.verify()

    def test_modified_receipt_denied(self):
        with (self.receipts/"qt-nested-final.log").open("a") as out:
            out.write("forged\n")
        with self.assertRaisesRegex(ValueError, "SHA256 mismatch"):
            self.verify()

    def test_different_linear_result_denied_even_if_rehashed(self):
        self.change("qt-nested-proof/linear-exit-status", "0\n")
        with self.assertRaisesRegex(ValueError, "unexpected linear"):
            self.verify()

    def test_source_recipe_cannot_provide_public_qt(self):
        root = self.gate.MANIFEST.parent
        spec = (root/"mios-qtwayland-hdr-private.spec").read_text()
        script = (root/"package-qt-private.sh").read_text()
        self.assertIn("__provides_exclude_from", spec)
        self.assertIn("verify-private-canary.py", script)
        self.assertNotIn("/receipts/qt-nested.log", script)
        self.assertIn("CANARY-SCOPE.json", spec)
        self.assertIn("SDR_ABI_ONLY", script)


if __name__ == "__main__":
    unittest.main()
