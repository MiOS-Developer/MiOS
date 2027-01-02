// AI-hint: Trains, checks and exports the 2x learned upscaler of the glass backdrop (tasks 3926-3931): a 304-weight kernel predictor that rebuilds half-resolution glass from a quarter-resolution sample.
// AI-related: usr/share/mios/hyprland/glass-scaler/weights.txt, usr/share/mios/hyprland/glass-scaler/manifest.json,
// AI-related: usr/share/mios/hyprland/patches/hyprglass-backdrop-reconstruction.patch, usr/share/doc/mios/framerate.md
#![forbid(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Every training picture is generated here, so no third-party image or weight is involved. Only IEEE + - * / and sqrt are
//! used: the same seed gives the same bits on every machine, and --check proves the committed files came from this code.
//!
//! The network predicts sixteen weights that sum to one, so its output is a weighted mean of nearby backdrop pixels:
//! any brightness scale, wide-gamut colour and premultiplied alpha pass through it unchanged.

use std::path::Path;

pub const WEIGHTS: &str = "usr/share/mios/hyprland/glass-scaler/weights.txt";
pub const SCENES: usize = 20_000;
pub const SEED: u32 = 1;
const USAGE: &str = "usage: xtask glass-scaler [--root DIR] [--check | --glsl | --score]\n";

/// native picture, half density, quarter density
pub(crate) const N: usize = 128;
const HF: usize = N / 2;
const Q: usize = N / 4;
const H: usize = 8;
/// 16 x H inputs, H biases, 16 x H outputs, 16 biases, then the blur's share of both biases
const P: usize = 304;
const O1: usize = 128;
const O2: usize = 136;
const O3: usize = 264;
const O4: usize = 280;
const O5: usize = 288;
/// the blur of the "mios" preset in native pixels: 4 x blur_strength x sqrt(blur_iterations)
const SHIP: f64 = std::f64::consts::SQRT_2;
/// the blur the network was trained for
pub const SIGMA: [f64; 2] = [0.85, 2.0];

const K1: [f64; 4] = [-0.0703125, 0.8671875, 0.2265625, -0.0234375];
const K0: [f64; 4] = [0.0, 0.75, 0.25, 0.0];

/// Held out: the network never sees these shapes.
const GLYPHS: [&[u8; 35]; 8] = [
    b"01110100011000111111100011000110001",
    b"11111100001000011110100001000011111",
    b"00000011111000101111000010000101110",
    b"10001110111010110101100011000110001",
    b"00000000000111110000011100000111110",
    b"11110100011000111110101001001010001",
    b"01110100011000101110100011000101110",
    b"10000100001001010100110001010010010",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Lines,
    Shapes,
    Noise,
    Cells,
    Glyphs,
}
pub(crate) const KINDS: [Kind; 5] = [
    Kind::Lines,
    Kind::Shapes,
    Kind::Noise,
    Kind::Cells,
    Kind::Glyphs,
];

// ---------------------------------------------------------------- numbers

pub(crate) struct Rng([u32; 4]);
impl Rng {
    pub(crate) fn new(seed: u32) -> Rng {
        let mut r = Rng([seed ^ 0x9E37_79B9, 0x243F_6A88, 0x85A3_08D3, 0x1319_8A2E]);
        for _ in 0..16 {
            r.next();
        }
        r
    }
    fn next(&mut self) -> u32 {
        let [s, a, b, mut t] = self.0;
        t ^= t << 11;
        t ^= t >> 8;
        self.0 = [t ^ s ^ (s >> 19), s, a, b];
        self.0[0]
    }
    pub(crate) fn unit(&mut self) -> f64 {
        f64::from(self.next()) / 4_294_967_296.0
    }
    pub(crate) fn range(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.unit()
    }
    pub(crate) fn below(&mut self, n: u32) -> i32 {
        (self.unit() * f64::from(n)).floor() as i32
    }
    fn direction(&mut self) -> [f64; 2] {
        loop {
            let x = self.range(-1.0, 1.0);
            let y = self.range(-1.0, 1.0);
            let r = x * x + y * y;
            if r > 0.01 && r <= 1.0 {
                let q = r.sqrt();
                return [x / q, y / q];
            }
        }
    }
}

pub(crate) fn smooth(u: f64) -> f64 {
    u * u * (3.0 - 2.0 * u)
}

/// exp(-v) for v >= 0, from exact operations only.
fn exp_neg(mut v: f64) -> f64 {
    let mut n = 0;
    while v > 0.0625 {
        v *= 0.5;
        n += 1;
    }
    let (mut t, mut s) = (1.0, 1.0);
    for i in 1..=8 {
        t = t * (-v) / f64::from(i);
        s += t;
    }
    for _ in 0..n {
        s = s * s;
    }
    s
}

// ---------------------------------------------------------------- pictures

struct Lattice {
    n: usize,
    g: Vec<f64>,
}
impl Lattice {
    fn new(r: &mut Rng, n: usize) -> Lattice {
        Lattice {
            n,
            g: (0..(n + 2) * (n + 2)).map(|_| r.unit()).collect(),
        }
    }
    fn at(&self, px: usize, py: usize) -> f64 {
        let x = px as f64 * self.n as f64 / N as f64;
        let y = py as f64 * self.n as f64 / N as f64;
        let (i, j) = (x.floor(), y.floor());
        let (u, v) = (smooth(x - i), smooth(y - j));
        let (i, j, w) = (i as usize, j as usize, self.n + 2);
        let g = &self.g;
        (g[j * w + i] * (1.0 - u) + g[j * w + i + 1] * u) * (1.0 - v)
            + (g[(j + 1) * w + i] * (1.0 - u) + g[(j + 1) * w + i + 1] * u) * v
    }
}

fn put(a: &mut [f64], x: i32, y: i32, v: f64, c: f64) {
    if (0..N as i32).contains(&x) && (0..N as i32).contains(&y) {
        let at = &mut a[y as usize * N + x as usize];
        *at = *at * (1.0 - c) + v * c;
    }
}

pub(crate) fn scene(r: &mut Rng, kind: Kind) -> Vec<f64> {
    let n = N as i32;
    let mut a = vec![0.0; N * N];
    let u = r.unit();
    let lo = u * u * 0.5;
    let u = r.range(0.2, 1.0);
    let bright = if r.unit() < 0.2 {
        r.range(1.0, 10.0)
    } else {
        1.0
    };
    let hi = u * u * bright;
    if kind == Kind::Noise {
        let octaves: Vec<Lattice> = [4, 8, 16, 32, 64].map(|n| Lattice::new(r, n)).into();
        let p = r.range(0.4, 0.9);
        for y in 0..N {
            for x in 0..N {
                let (mut v, mut w, mut t) = (0.0, 1.0, 0.0);
                for q in &octaves {
                    v += w * q.at(x, y);
                    t += w;
                    w *= p;
                }
                v /= t;
                a[y * N + x] = lo + (hi - lo) * (v * v);
            }
        }
        return a;
    }
    let cells = 2 + r.below(3) as usize;
    let f = Lattice::new(r, cells);
    for y in 0..N {
        for x in 0..N {
            a[y * N + x] = lo * (0.6 + 0.8 * f.at(x, y));
        }
    }
    match kind {
        Kind::Glyphs => {
            let z = 1 + r.below(3);
            for y in (2..n).step_by(9 * z as usize) {
                for x in (2..n).step_by(6 * z as usize) {
                    let g = GLYPHS[r.below(8) as usize];
                    for j in 0..7 * z {
                        for i in 0..5 * z {
                            if g[((j / z) * 5 + i / z) as usize] == b'1' {
                                put(&mut a, x + i, y + j, hi, 1.0);
                            }
                        }
                    }
                }
            }
        }
        Kind::Cells => {
            let z = 1 + r.below(3);
            let gw = 3 + r.below(5);
            let gh = 5 + r.below(6);
            let sp = 1 + r.below(3);
            let y0 = r.below(6);
            for y in (y0..n).step_by(((gh + sp) * z) as usize) {
                let x0 = r.below(6);
                for x in (x0..n).step_by(((gw + sp) * z) as usize) {
                    if r.unit() < 0.1 {
                        continue;
                    }
                    let mut g = vec![false; (gw * gh) as usize];
                    for _ in 0..2 + r.below(4) {
                        let mut i = r.below(gw as u32);
                        let mut j = r.below(gh as u32);
                        let down = r.unit() < 0.5;
                        for _ in 0..2 + r.below(7) {
                            if (0..gw).contains(&i) && (0..gh).contains(&j) {
                                g[(j * gw + i) as usize] = true;
                            }
                            if down {
                                j += 1;
                            } else {
                                i += 1;
                            }
                            if r.unit() < 0.15 {
                                i += r.below(3) - 1;
                            }
                        }
                    }
                    let soft = r.unit() < 0.5;
                    for j in 0..gh * z {
                        for i in 0..gw * z {
                            if g[((j / z) * gw + i / z) as usize] {
                                let c = if soft { r.range(0.55, 1.0) } else { 1.0 };
                                put(&mut a, x + i, y + j, hi, c);
                            }
                        }
                    }
                }
            }
        }
        _ => {
            let count = if kind == Kind::Lines {
                30 + r.below(60)
            } else {
                4 + r.below(14)
            };
            for _ in 0..count {
                let v = if r.unit() < 0.6 {
                    hi
                } else {
                    lo + (hi - lo) * r.unit()
                };
                if kind == Kind::Lines {
                    line(r, &mut a, v);
                } else {
                    shape(r, &mut a, v);
                }
            }
        }
    }
    a
}

fn line(r: &mut Rng, a: &mut [f64], v: f64) {
    let n = N as f64;
    let mut x = r.range(0.0, n);
    let mut y = r.range(0.0, n);
    let mut d = [[1.0, 0.0], [0.0, 1.0]][r.below(2) as usize];
    if r.unit() < 0.5 {
        d = r.direction();
    }
    let length = r.range(6.0, 52.0).floor() as i32;
    let w = r.range(0.5, 1.8);
    let b = if r.unit() < 0.5 {
        r.range(-0.06, 0.06)
    } else {
        0.0
    };
    let c = (1.0 - b * b) / (1.0 + b * b);
    let s = 2.0 * b / (1.0 + b * b);
    let reach = (w + 1.0).ceil() as i32;
    for _ in 0..length {
        x += d[0] * 0.5;
        y += d[1] * 0.5;
        d = [d[0] * c - d[1] * s, d[0] * s + d[1] * c];
        let (x0, y0) = ((x + 0.5).floor(), (y + 0.5).floor());
        for j in -reach..=reach {
            for i in -reach..=reach {
                let dx = x0 + f64::from(i) - x;
                let dy = y0 + f64::from(j) - y;
                let k = (w + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if k > 0.0 {
                    put(a, x0 as i32 + i, y0 as i32 + j, v, k);
                }
            }
        }
    }
}

fn shape(r: &mut Rng, a: &mut [f64], v: f64) {
    let n = N as f64;
    let cx = r.range(0.0, n);
    let cy = r.range(0.0, n);
    let w = r.range(3.0, 40.0);
    let h = r.range(3.0, 40.0);
    let d = if r.unit() < 0.5 {
        r.direction()
    } else {
        [1.0, 0.0]
    };
    let round = r.unit() < 0.4;
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f64 - cx, y as f64 - cy);
            let px = d[0] * fx + d[1] * fy;
            let py = d[0] * fy - d[1] * fx;
            let e = if round {
                (px * px + py * py).sqrt() - w / 2.0
            } else {
                let (ex, ey) = (px.abs() - w / 2.0, py.abs() - h / 2.0);
                if ex > ey {
                    ex
                } else {
                    ey
                }
            };
            let k = (0.5 - e).clamp(0.0, 1.0);
            if k > 0.0 {
                put(a, x as i32, y as i32, v, k);
            }
        }
    }
}

/// The plugin's blur (gaussianblur.frag), one horizontal and one vertical pass.
fn blur(a: &[f64], n: usize, radius: f64) -> Vec<f64> {
    let sigma = radius / 3.0;
    let iv = 0.5 / (sigma * sigma);
    let taps = (radius.ceil() as i32).min(8);
    let mut w = vec![1.0];
    let mut total = 1.0;
    for i in 1..=taps {
        let e = exp_neg(f64::from(i * i) * iv);
        w.push(e);
        total += 2.0 * e;
    }
    let edge = n as i32 - 1;
    let mut from = a.to_vec();
    for down in [false, true] {
        let mut out = vec![0.0; n * n];
        for y in 0..n {
            for x in 0..n {
                let mut v = 0.0;
                for i in -taps..=taps {
                    let q = w[i.unsigned_abs() as usize];
                    v += q * if down {
                        from[(y as i32 + i).clamp(0, edge) as usize * n + x]
                    } else {
                        from[y * n + (x as i32 + i).clamp(0, edge) as usize]
                    };
                }
                out[y * n + x] = v / total;
            }
        }
        from = out;
    }
    from
}

fn halve(a: &[f64], n: usize) -> Vec<f64> {
    let m = n / 2;
    let mut o = vec![0.0; m * m];
    for y in 0..m {
        for x in 0..m {
            o[y * m + x] = (a[2 * y * n + 2 * x]
                + a[2 * y * n + 2 * x + 1]
                + a[(2 * y + 1) * n + 2 * x]
                + a[(2 * y + 1) * n + 2 * x + 1])
                / 4.0;
        }
    }
    o
}

struct Sample {
    /// native glass, seen at half density: what the network should rebuild
    truth: Vec<f64>,
    /// the quarter-density sample it gets
    low: Vec<f64>,
    /// what sampling at half density gives, for comparison
    half: Vec<f64>,
}

/// `encoded`: an SDR output blends gamma-encoded values, an HDR one linear light.
fn sample(r: &mut Rng, kind: Kind, sigma: f64, encoded: bool) -> Sample {
    let mut a = scene(r, kind);
    if encoded {
        for v in &mut a {
            *v = v.sqrt();
        }
    }
    let h = halve(&a, N);
    Sample {
        truth: halve(&blur(&a, N, 3.0 * sigma), N),
        low: blur(&halve(&h, HF), Q, 3.0 * sigma / 4.0),
        half: blur(&h, HF, 3.0 * sigma / 2.0),
    }
}

// ---------------------------------------------------------------- the network

struct Patch {
    p: [f64; 16],
    /// mean-free and range-normalized: the same picture at any brightness gives the same kernel
    x: [f64; 16],
    f: [f64; 16],
    lo: f64,
    hi: f64,
    mean: f64,
    range: f64,
    k: f64,
}

/// The 4 x 4 texels around half-density pixel (ox, oy), mirrored so that it always lies between texel 1 (its own) and 2.
fn patch(low: &[f64], ox: usize, oy: usize) -> Patch {
    let side = |o: usize| (o & 1) as i32 * 2 - 1;
    let (dx, dy, cx, cy) = (side(ox), side(oy), (ox >> 1) as i32, (oy >> 1) as i32);
    let at = |c: i32, d: i32, i: usize| (c + d * (i as i32 - 1)).clamp(0, Q as i32 - 1) as usize;
    let p: [f64; 16] = std::array::from_fn(|q| low[at(cy, dy, q / 4) * Q + at(cx, dx, q % 4)]);
    let (mut lo, mut hi, mut mean) = (p[0], p[0], 0.0);
    for v in p {
        if v < lo {
            lo = v;
        }
        if v > hi {
            hi = v;
        }
        mean += v;
    }
    mean /= 16.0;
    let range = hi - lo;
    let k = if range > 1e-9 { 1.0 / range } else { 0.0 };
    Patch {
        p,
        x: p.map(|v| (v - mean) * k),
        f: p.map(|v| ((v - lo) * k).sqrt() - 0.5),
        lo,
        hi,
        mean,
        range,
        k,
    }
}

fn base(k: [f64; 4]) -> [f64; 16] {
    std::array::from_fn(|q| k[q / 4] * k[q % 4])
}

struct Pass {
    z: [f64; H],
    h: [f64; H],
    y: f64,
}

fn forward(w: &[f64], t: &Patch, s: f64) -> Pass {
    let bicubic = base(K1);
    let (mut z, mut h, mut d) = ([0.0; H], [0.0; H], [0.0; 16]);
    for a in 0..H {
        let mut v = w[O1 + a] + w[O4 + a] * s;
        for i in 0..16 {
            v += w[a * 16 + i] * t.f[i];
        }
        z[a] = v;
        h[a] = if v > 0.0 { v } else { 0.1 * v };
    }
    let mut mean = 0.0;
    for o in 0..16 {
        let mut v = w[O3 + o] + w[O5 + o] * s;
        for a in 0..H {
            v += w[O2 + o * H + a] * h[a];
        }
        d[o] = v;
        mean += v;
    }
    mean /= 16.0;
    let mut y = 0.0;
    for i in 0..16 {
        y += (bicubic[i] + d[i] - mean) * t.x[i];
    }
    Pass { z, h, y }
}

pub fn train(scenes: usize, seed: u32) -> Vec<f64> {
    let mut r = Rng::new(seed);
    let mut w = vec![0.0; P];
    for v in &mut w[..O1] {
        *v = r.range(-0.6, 0.6);
    }
    let (mut g, mut m, mut v2) = (vec![0.0; P], vec![0.0; P], vec![0.0; P]);
    let (mut c1, mut c2) = (1.0, 1.0);
    for it in 0..scenes {
        let sigma = r.range(SIGMA[0], SIGMA[1]);
        let kind = [
            Kind::Lines,
            Kind::Shapes,
            Kind::Noise,
            Kind::Cells,
            Kind::Cells,
        ][r.below(5) as usize];
        let encoded = r.unit() < 0.5;
        let s = (sigma - SHIP) * 2.0;
        let pic = sample(&mut r, kind, sigma, encoded);
        let q = 1.0 - it as f64 / scenes as f64;
        let rate = 0.004 * (0.02 + 0.98 * smooth(q));
        for _ in 0..4 {
            g.fill(0.0);
            let mut n = 0;
            for _ in 0..160 {
                let ox = 4 + r.below(HF as u32 - 8) as usize;
                let oy = 4 + r.below(HF as u32 - 8) as usize;
                let t = patch(&pic.low, ox, oy);
                if t.range < 1e-5 {
                    continue;
                }
                n += 1;
                let out = forward(&w, &t, s);
                let want = pic.truth[oy * HF + ox];
                // the visible size of an error, softly capped so a few bright edges do not decide everything
                let seen = if encoded {
                    t.range
                } else {
                    t.range * 0.5 / (if want > 0.003 { want } else { 0.003 }).sqrt()
                };
                let sc = (if seen < 3.0 { seen } else { 3.0 }) / (1.0 + seen / 3.0);
                let e = (out.y - (want - t.mean) * t.k) * sc * sc;
                let mut mx = 0.0;
                for x in t.x {
                    mx += x;
                }
                mx /= 16.0;
                for o in 0..16 {
                    let go = e * (t.x[o] - mx);
                    g[O3 + o] += go;
                    g[O5 + o] += go * s;
                    for a in 0..H {
                        g[O2 + o * H + a] += go * out.h[a];
                    }
                }
                for a in 0..H {
                    let mut v = 0.0;
                    for o in 0..16 {
                        v += w[O2 + o * H + a] * (e * (t.x[o] - mx));
                    }
                    if out.z[a] <= 0.0 {
                        v *= 0.1;
                    }
                    g[O1 + a] += v;
                    g[O4 + a] += v * s;
                    for i in 0..16 {
                        g[a * 16 + i] += v * t.f[i];
                    }
                }
            }
            if n == 0 {
                continue;
            }
            c1 *= 0.9;
            c2 *= 0.999;
            for i in 0..P {
                let v = g[i] / f64::from(n);
                m[i] = 0.9 * m[i] + 0.1 * v;
                v2[i] = 0.999 * v2[i] + 0.001 * v * v;
                w[i] -= rate * (m[i] / (1.0 - c1)) / ((v2[i] / (1.0 - c2)).sqrt() + 1e-8);
            }
        }
    }
    w
}

const HEADER: &str = "\
# AI-hint: The numbers of the network that upscales the glass backdrop. Written by xtask glass-scaler; do not edit.
# AI-related: tools/native/xtask/src/glass_scaler.rs, usr/share/mios/hyprland/glass-scaler/manifest.json
";

/// A comment, then one weight per line, six decimals: what is hashed, committed and compiled into the shader.
pub fn write(w: &[f64]) -> String {
    let numbers = w.iter().map(|v| format!("{v:.6}\n"));
    HEADER.to_owned() + &numbers.collect::<String>()
}

pub fn read(text: &str) -> Result<Vec<f64>, String> {
    let w = text
        .lines()
        .skip_while(|l| l.starts_with('#'))
        .map(|l| l.parse::<f64>().map_err(|e| format!("{l:?}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    if w.len() != P || w.iter().any(|v| !v.is_finite() || v.abs() > 100.0) {
        return Err(format!("expected {P} finite weights, got {}", w.len()));
    }
    Ok(w)
}

// ---------------------------------------------------------------- score

#[derive(Debug)]
pub struct Score {
    kind: Kind,
    sigma: f64,
    /// PSNR against native glass in dB: bilinear, bicubic, learned, and sampling at half density instead
    psnr: [f64; 4],
}

pub fn score(w: &[f64], sigma: f64) -> Vec<Score> {
    let (linear, cubic) = (base(K0), base(K1));
    KINDS
        .iter()
        .enumerate()
        .map(|(n, &kind)| {
            let mut r = Rng::new(1000 + n as u32 + (sigma * 100.0).floor() as u32);
            let (mut e, mut count) = ([0.0; 4], 0u32);
            for i in 0..24 {
                let encoded = i % 2 == 1;
                let pic = sample(&mut r, kind, sigma, encoded);
                let seen = |v: f64| {
                    let v = if v > 0.0 { v } else { 0.0 };
                    if encoded {
                        v
                    } else {
                        v.sqrt()
                    }
                };
                for oy in 4..HF - 4 {
                    for ox in 4..HF - 4 {
                        let t = patch(&pic.low, ox, oy);
                        let want = seen(pic.truth[oy * HF + ox]);
                        let mix =
                            |k: &[f64; 16]| k.iter().zip(t.p).map(|(k, p)| k * p).sum::<f64>();
                        let net = t.mean + t.range * forward(w, &t, (sigma - SHIP) * 2.0).y;
                        let got = [
                            mix(&linear),
                            mix(&cubic).clamp(t.lo, t.hi),
                            net.clamp(t.lo, t.hi),
                            pic.half[oy * HF + ox],
                        ];
                        for (e, v) in e.iter_mut().zip(got) {
                            let d = seen(v) - want;
                            *e += d * d;
                        }
                        count += 1;
                    }
                }
            }
            Score {
                kind,
                sigma,
                psnr: e.map(|v| -10.0 * (v / f64::from(count)).log10()),
            }
        })
        .collect()
}

/// At the shipped blur the network must beat bicubic on edges and not lose on held-out text. Fine noise it may get a
/// little worse than bicubic, as long as the error stays below 0.6 % of the range (45 dB).
pub fn accept(scores: &[Score]) -> Result<(), String> {
    for s in scores {
        let [_, cubic, net, _] = s.psnr;
        let gain = match s.kind {
            Kind::Lines | Kind::Shapes => 1.5,
            Kind::Cells => 0.3,
            Kind::Noise | Kind::Glyphs => 0.0,
        };
        if net < cubic + gain && !(s.kind == Kind::Noise && net >= 45.0) {
            return Err(format!(
                "{:?} at blur {:.2}: learned {net:.2} dB, bicubic {cubic:.2} dB, needed a gain of {gain}",
                s.kind, s.sigma
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- shader

/// `rows` x `cols` blocks of a weight matrix as GLSL: column-major 4 x 4, so one block times one vec4 is four dot products.
pub(crate) fn mat4s(w: &[f64], rows: usize, cols: usize, offset: usize, width: usize) -> String {
    let block = |row: usize, col: usize| {
        let v: Vec<String> = (0..4)
            .flat_map(|c| (0..4).map(move |r| (r, c)))
            .map(|(r, c)| format!("{:.6}", w[offset + (row * 4 + r) * width + col * 4 + c]))
            .collect();
        format!("    mat4({})", v.join(", "))
    };
    let v: Vec<String> = (0..rows)
        .flat_map(|r| (0..cols).map(move |c| (r, c)))
        .map(|(r, c)| block(r, c))
        .collect();
    v.join(",\n")
}

pub(crate) fn vec4s(w: &[f64], offset: usize, n: usize) -> String {
    let v: Vec<String> = (0..n)
        .map(|i| {
            let v: Vec<String> = (0..4)
                .map(|c| format!("{:.6}", w[offset + i * 4 + c]))
                .collect();
            format!("    vec4({})", v.join(", "))
        })
        .collect();
    v.join(",\n")
}

pub fn glsl(w: &[f64]) -> String {
    format!(
        "const mat4 W1[8] = mat4[8](\n{}\n);\nconst vec4 B1[2] = vec4[2](\n{}\n);\nconst vec4 S1[2] = vec4[2](\n{}\n);\nconst mat4 W2[8] = mat4[8](\n{}\n);\nconst vec4 B2[4] = vec4[4](\n{}\n);\nconst vec4 S2[4] = vec4[4](\n{}\n);\n",
        mat4s(w, 2, 4, 0, 16),
        vec4s(w, O1, 2),
        vec4s(w, O4, 2),
        mat4s(w, 4, 2, O2, H),
        vec4s(w, O3, 4),
        vec4s(w, O5, 4),
    )
}

pub fn run(args: &[String]) -> i32 {
    let mut root = ".".to_string();
    let mut mode = "train";
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--root" => match it.next() {
                Some(r) => root = r.clone(),
                None => {
                    eprint!("{USAGE}");
                    return 2;
                }
            },
            "--check" => mode = "check",
            "--glsl" => mode = "glsl",
            "--score" => mode = "score",
            _ => {
                eprint!("{USAGE}");
                return 2;
            }
        }
    }
    let file = Path::new(&root).join(WEIGHTS);
    let done = (|| -> Result<(), String> {
        let committed =
            || std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()));
        match mode {
            "glsl" => print!("{}", glsl(&read(&committed()?)?)),
            "score" => {
                let w = read(&committed()?)?;
                for sigma in [1.0, SHIP, 1.8] {
                    for s in score(&w, sigma) {
                        let [linear, cubic, net, half] = s.psnr;
                        println!("blur {sigma:.2} {:<7} bilinear {linear:.2} bicubic {cubic:.2} learned {net:.2} half-density {half:.2} dB", format!("{:?}", s.kind));
                    }
                }
                accept(&score(&w, SHIP))?;
            }
            _ => {
                let text = write(&train(SCENES, SEED));
                accept(&score(&read(&text)?, SHIP))?;
                if mode == "check" {
                    if committed()? != text {
                        return Err(format!("{WEIGHTS} is not what {SCENES} scenes with seed {SEED} give; regenerate with `cargo run --release -p xtask -- glass-scaler --root ../..`"));
                    }
                    println!("[glass-scaler] the committed weights were trained by this code");
                } else {
                    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
                    println!("[glass-scaler] wrote {}", file.display());
                }
            }
        }
        Ok(())
    })();
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[glass-scaler] {e}");
            1
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }
    fn committed() -> Vec<f64> {
        read(&std::fs::read_to_string(root().join(WEIGHTS)).unwrap()).unwrap()
    }

    #[test]
    fn exp_matches_the_library() {
        for i in 0..400 {
            let v = f64::from(i) * 0.05;
            assert!((exp_neg(v) - (-v).exp()).abs() < 1e-12, "{v}");
        }
    }

    #[test]
    fn a_short_training_is_reproducible_and_finite() {
        let a = write(&train(40, 7));
        assert_eq!(a, write(&train(40, 7)));
        assert_ne!(a, write(&train(40, 8)));
        assert_eq!(read(&a).unwrap().len(), P);
    }

    #[test]
    fn the_committed_weights_beat_bicubic_at_the_shipped_blur() {
        accept(&score(&committed(), SHIP)).unwrap();
    }

    #[test]
    fn plain_bicubic_is_refused() {
        // no learned correction at all: the gate has to notice
        assert!(accept(&score(&vec![0.0; P], SHIP)).is_err());
    }

    #[test]
    fn brightness_scale_passes_through_and_flat_areas_stay_flat() {
        let w = committed();
        let mut r = Rng::new(3);
        let pic = sample(&mut r, Kind::Lines, SHIP, false);
        let bright: Vec<f64> = pic.low.iter().map(|v| v * 64.0).collect();
        for o in [10, 21, 32, 43] {
            let (a, b) = (patch(&pic.low, o, 30), patch(&bright, o, 30));
            let (a, b) = (
                a.mean + a.range * forward(&w, &a, 0.0).y,
                b.mean + b.range * forward(&w, &b, 0.0).y,
            );
            assert!((a * 64.0 - b).abs() < 1e-6 * b.abs().max(1.0), "{a} {b}");
        }
        let flat = vec![12.5; Q * Q];
        let t = patch(&flat, 20, 20);
        assert_eq!(t.mean + t.range * forward(&w, &t, 0.0).y, 12.5);
    }

    /// The weights reach the compositor inside the plugin patch: both must be the same numbers.
    #[test]
    fn the_shader_in_the_patch_carries_the_committed_weights() {
        let patch = std::fs::read_to_string(
            root().join("usr/share/mios/hyprland/patches/hyprglass-backdrop-reconstruction.patch"),
        )
        .unwrap();
        let added: String = patch
            .lines()
            .filter_map(|l| l.strip_prefix('+'))
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(
            added.contains(&glsl(&committed())),
            "regenerate the patch's weights with `xtask glass-scaler --glsl`"
        );
    }

    #[test]
    fn the_manifest_describes_this_training() {
        let text = std::fs::read_to_string(
            root().join("usr/share/mios/hyprland/glass-scaler/manifest.json"),
        )
        .unwrap();
        let m: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(m["weights"]["count"], P);
        assert_eq!(m["training"]["scenes"], SCENES);
        assert_eq!(m["training"]["seed"], SEED);
        assert_eq!(m["training"]["blur_sigma_px"], serde_json::json!(SIGMA));
    }

    #[test]
    fn a_damaged_weight_file_is_refused() {
        let good = write(&committed());
        assert!(read(&good).is_ok());
        assert!(read(&good[..good.len() / 2]).is_err());
        assert!(read(&good.replacen("0.", "x.", 1)).is_err());
        let mut w = committed();
        w[3] = 1e9;
        assert!(read(&write(&w)).is_err());
    }
}
