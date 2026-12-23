#!/usr/bin/env python3
"""Regression for the authored Living Wallpaper gradient's HDR presentation."""
import math
import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
SHADER = ROOT / 'usr/share/mios/wallpaper/shaders/ocean-present-hdr.frag'
SDR = SHADER.with_name('ocean-present.frag')

def pq(value):
    m1, m2 = 2610/16384, 2523/32
    c1, c2, c3 = 3424/4096, 2413/128, 2392/128
    p = (max(value,0)/10000)**m1
    return ((c1+c2*p)/(1+c3*p))**m2

def linear(value):
    return value/12.92 if value <= .04045 else ((value+.055)/1.055)**2.4

class HdrGradient(unittest.TestCase):
    def test_original_wave_and_grade(self):
        source = SHADER.read_text()
        original = SDR.read_text()
        start = '  vec2 uv='
        end = '  col *= 0.99;'
        def authored(src):
            return src[src.index(start):src.index(end)+len(end)]
        self.assertEqual(authored(source), authored(original))
        self.assertNotIn('normalize(Ld+vec3', source)
        self.assertNotIn('headroom*highlight', source)
        self.assertIn('ShaderEffectSource.RGBA16F', (SHADER.parents[1]/'MeshGradient.qml').read_text())

    def test_monotone_code_ramps(self):
        for low,high in ((.004,.02),(.02,.08),(.08,.3),(.3,.7)):
            codes=[1023*pq(linear(low+(high-low)*i/2559)*203) for i in range(2560)]
            self.assertTrue(all(a<=b for a,b in zip(codes,codes[1:])))
            self.assertGreater(len(set(round(c) for c in codes)), 40)
            self.assertLess(max(b-a for a,b in zip(codes,codes[1:])), 1)

    def test_dither_at_output_precision(self):
        source=SHADER.read_text()
        encoded=source[source.index('vec3 encoded=pq(nits);'):source.index('fragColor=vec4(encoded,1.0);')]
        self.assertIn('/1023.0', encoded)
        self.assertNotIn('/300.0', encoded)
        self.assertIn('maximum>0.0 && s>0.0', encoded)
        for r1,r2 in ((0,1),(1,0),(.5,.5)):
            self.assertLessEqual(abs(r1-r2)/1023, 1/1023)
        old_span=1023*(pq(linear(.004+1/600)*203)-pq(linear(.004-1/600)*203))
        self.assertGreater(old_span, 10)

    def test_hdr_reference_and_peak(self):
        self.assertLess(pq(0),1/1023)
        self.assertAlmostEqual(pq(203),.5807,delta=.001)
        self.assertAlmostEqual(pq(603),.6962,delta=.001)
        self.assertIn('u_peak_nits/max(maximum,1e-8)',SHADER.read_text())

if __name__ == '__main__':
    unittest.main()
