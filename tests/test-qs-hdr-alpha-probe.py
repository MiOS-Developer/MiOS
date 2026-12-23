#!/usr/bin/env python3
import importlib.util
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

if __name__ == "__main__":
    unittest.main()
