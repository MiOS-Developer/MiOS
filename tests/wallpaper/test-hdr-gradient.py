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
        linear_path=source[source.index('if (u_hdr > 1.5)'):source.index('vec3 encoded=pq(nits);')]
        self.assertIn('nits/scRGBUnitNits', linear_path)
        self.assertIn('return;', linear_path)
        self.assertNotIn('dither', linear_path)
        self.assertIn('if (u_hdr < 1.5) nits=toBt2020*nits;', source)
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
        self.assertIn('float knee=u_peak_nits*0.75',SHADER.read_text())

    def test_exposure_preserves_hue_and_bounds(self):
        peak=603.0
        knee=peak*.75
        room=peak-knee
        roll=lambda n: n if n<=knee else knee+room*(1-math.exp(-(n-knee)/room))
        self.assertAlmostEqual(roll(knee),knee)
        self.assertAlmostEqual((roll(knee+.001)-roll(knee))/.001,1,places=5)
        self.assertEqual(roll(203*2),406)
        values=[roll(n) for n in range(10001)]
        self.assertTrue(all(a<=b<=peak for a,b in zip(values,values[1:])))
        for rgb in ((10,30,100),(300,400,700),(1,0,2)):
            maximum=max(rgb)*2
            out=[v*2*roll(maximum)/maximum for v in rgb]
            self.assertLessEqual(max(out),peak)
            for a,b in zip(rgb,out):
                self.assertAlmostEqual(a/max(rgb),b/max(out))
        self.assertIn('u_reference_nits*clamp(u_exposure,0.5,4.0)',SHADER.read_text())
        self.assertIn('hdrExposure: host.hdrExposure', (SHADER.parents[1]/'Host.qml').read_text())

if __name__ == '__main__':
    unittest.main()
