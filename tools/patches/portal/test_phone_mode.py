# AI-hint: Unit tests for the reference phone_mode planner: aspect, pixel budget, even sizes, no upsampling and input validation.
# AI-related: tools/patches/portal/phone_mode.py
# AI-doc: tools/patches/portal/README.md
import math
import unittest

from phone_mode import phone_mode


class PrivatePhoneModeTest(unittest.TestCase):
    def test_portrait_and_landscape_keep_aspect_and_budget(self):
        for css_w, css_h, dpr in [(390, 844, 3), (393, 852, 3), (844, 390, 3),
                                  (412, 915, 2.6), (240, 2048, 4)]:
            w, h, rate = phone_mode(css_w, css_h, dpr)
            self.assertLessEqual(w * h, 700000)
            self.assertEqual((w % 2, h % 2, rate), (0, 0, 15))
            self.assertLess(abs(w * css_h - h * css_w), 2 * max(css_w, css_h))
            self.assertLessEqual(w, 840 if css_w <= css_h else 1818)
            self.assertLessEqual(h, 1818 if css_w <= css_h else 840)

    def test_does_not_upsample_a_low_dpi_phone(self):
        self.assertEqual(phone_mode(390, 844, 1), (390, 844, 15))

    def test_refuses_unusable_input(self):
        for args in [(390, 0, 3), (390, 2050, 3), (390, 844, float("nan")),
                     (390, 844, math.inf), (True, 844, 3), (390, 844, 9)]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                phone_mode(*args)


if __name__ == "__main__":
    unittest.main()
