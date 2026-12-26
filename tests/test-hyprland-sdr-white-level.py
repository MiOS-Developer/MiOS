#!/usr/bin/env python3
"""Exact per-output SDR white preference, legacy scaling, and HDR separation."""
from pathlib import Path
import os
import re
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
PATCH_PATH = 'usr/share/mios/hyprland/patches/hyprland-sdr-white-level.patch'
PATCH = (ROOT / PATCH_PATH).read_text()
CONFIG = tomllib.loads((ROOT / 'usr/share/mios/mios.toml').read_text())
ADDED = '\n'.join(line[1:] for line in PATCH.splitlines()
                  if line.startswith('+') and not line.startswith('+++'))


class SDRWhiteLevel(unittest.TestCase):
    def test_ssot_patch_order_and_ci_registration(self):
        compositor = CONFIG['desktop']['hyprland']['compositor']
        self.assertEqual(compositor['patches'][-1], PATCH_PATH)
        self.assertTrue(compositor['patches'][-2].endswith('hyprland-focus-dwell.patch'))
        self.assertEqual(compositor['release_tag'], 'mios8')
        self.assertIn('tests/test-hyprland-sdr-white-level.py',
                      CONFIG['ci']['tiers']['unit'])

    def test_native_header_exact_code(self):
        section = next(s for s in PATCH.split('diff --git ')
                       if 'a/src/helpers/cm/SDRWhiteLevel.hpp b/src/helpers/cm/SDRWhiteLevel.hpp' in s)
        header = '\n'.join(line[1:] for line in section.splitlines()
                           if line.startswith('+') and not line.startswith('+++'))
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'SDRWhiteLevel.hpp').write_text(header + '\n')
            (root / 'check.cpp').write_text(r'''
#include "SDRWhiteLevel.hpp"
#include <cassert>
#include <cmath>
#include <limits>
using namespace NColorManagement;
int main() {
    assert(effectiveHDRSDRWhite(200,2,603,603)==400);
    assert(effectiveHDRSDRWhite(200,1,603,603)==200);
    assert(effectiveHDRSDRWhite(100,1.5,1000,750)==150);
    assert(effectiveHDRSDRWhite(200,2,1000,300)==299);
    assert(effectiveHDRSDRWhite(200,3,500,603)==499);
    assert(effectiveHDRSDRWhite(200,100000,603,603)==602);
    assert(effectiveHDRSDRWhite(.01f,.01f,603,603)==1);
    assert(!effectiveHDRSDRWhite(200,2,0,603));
    assert(!effectiveHDRSDRWhite(200,2,603,0));
    assert(!effectiveHDRSDRWhite(200,2,603,1));
    assert(!effectiveHDRSDRWhite(0,2,603,603));
    assert(!effectiveHDRSDRWhite(std::numeric_limits<float>::quiet_NaN(),2,603,603));
    assert(effectiveHDRSDRWhite(200,-1,603,603)==200);
    assert(effectiveHDRSDRWhite(200,std::numeric_limits<float>::infinity(),603,603)==200);
    assert(std::abs(scaledHDRSDRMinimum(.2f,200,400)-.4f)<1e-6);
    assert(scaledHDRSDRMinimum(1,0,400)==0);
    assert(scaledHDRSDRMinimum(-1,200,400)==0);
}
''')
            subprocess.run([os.environ.get('CXX', 'c++'), '-std=c++23', '-Wall', '-Wextra',
                            '-Werror', 'check.cpp', '-o', 'check'], cwd=root, check=True, timeout=30)
            subprocess.run([str(root / 'check')], check=True, timeout=5)

    def test_preferred_only_and_feedback_invalidation(self):
        self.assertIn('preferredHDRDescription(monitor->getAutoHDRImageDescription', ADDED)
        self.assertIn('luminances.reference = *white;', ADDED)
        self.assertIn('return description->with(luminances);', ADDED)
        self.assertIn('value.masteringLuminances.max', ADDED)
        self.assertIn('value.transferFunction != CM_TRANSFER_FUNCTION_ST2084_PQ', ADDED)
        self.assertIn('PROTO::colorManagement->recheckFeedbacks()', ADDED)
        self.assertIn('oldBrightness != m_sdrBrightness', ADDED)
        self.assertIn('m_currentPreferredId = RESOURCE->m_settings->id()', ADDED)
        self.assertIn('if (!m_surface->m_enteredOutputs.empty())', ADDED)
        self.assertNotIn('m_imageDescription = description->with', ADDED)
        self.assertNotIn('.reference = sc<uint32_t>', ADDED)

    def test_legacy_mapping_before_pq_and_no_hdr_gain(self):
        self.assertIn('const auto white = needsSDRmod && sdrMaxLuminance > 0', ADDED)
        self.assertIn('.srcTFRange      = {.min = adjustedMin, .max = adjustedMax}', ADDED)
        self.assertIn('.sdrBrightnessMultiplier = 1.0f', ADDED)
        self.assertIn('settings.srcTFRange.min, settings.srcTFRange.max, settings.sdrSaturation', ADDED)
        m1, m2 = 2610/16384, 2523/32
        c1, c2, c3 = 3424/4096, 2413/128, 2392/128

        def pq(nits):
            p = (nits/10000)**m1
            return ((c1+c2*p)/(1+c3*p))**m2

        def inv_pq(code):
            p = code**(1/m2)
            return 10000*(max(p-c1, 0)/(c2-c3*p))**(1/m1)

        self.assertGreater(2*pq(200), 1)
        self.assertLess(pq(203), pq(400))
        self.assertLess(pq(400), pq(603))
        self.assertAlmostEqual(inv_pq(pq(400)), 400, places=4)
        # Authored PQ stays absolute even when the SDR multiplier changes.
        self.assertAlmostEqual(inv_pq(pq(500)), 500, places=4)


if __name__ == '__main__':
    unittest.main()
