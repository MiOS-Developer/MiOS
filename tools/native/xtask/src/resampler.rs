// AI-hint: Trains, checks and exports the MiOS resampler (tasks 3876-3975): one 352-weight network that draws a picture at
//          any other size, from three times larger to a little smaller, for windows, nested sessions and the 3D room. Every
//          training picture is generated here, so no third-party image or weight is involved. Only IEEE + - * / and sqrt
//          are used: the same seed gives the same bits on every machine, and --check proves the committed files came from
//          this code.
// AI-related: usr/share/mios/hyprland/resampler/weights.txt, usr/share/mios/hyprland/resampler/resample.glsl,
// AI-related: usr/share/mios/hyprland/resampler/manifest.json, tools/native/xtask/src/resample.glsl,
// AI-related: usr/share/mios/hyprland/patches/hyprland-mios-resample.patch, usr/share/doc/mios/framerate.md
#![forbid(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! An output pixel is a weighted mean of the 4 x 4 source pixels around it. The plain weights are Catmull-Rom when the
//! picture grows and area coverage when it shrinks; the network moves them along edges. They always sum to one, so any
//! brightness, wide-gamut colour and premultiplied alpha pass through unchanged. From 1.75 source pixels per output
//! pixel on, the plain area mean is already right and the network is not used.

use crate::glass_scaler::{mat4s, scene, smooth, vec4s, Kind, Rng, KINDS, N};
use std::path::Path;

pub const WEIGHTS: &str = "usr/share/mios/hyprland/resampler/weights.txt";
pub const SHADER: &str = "usr/share/mios/hyprland/resampler/resample.glsl";
pub const SCENES: usize = 16_000;
pub const SEED: u32 = 1;
/// source pixels per output pixel the network was trained for
pub const RATIO: [f64; 2] = [1.0 / 3.0, 2.0];
/// from here on only the area mean is used
pub const GATE: f64 = 1.75;
const USAGE: &str = "usage: xtask resampler [--root DIR] [--check | --glsl | --score]\n";

const H: usize = 8;
/// where the pixel lies between two texels, twice, and the size ratio
const C: usize = 3;
/// 16 x H inputs, H biases, H x C conditions, 16 x H outputs, 16 biases, 16 x C conditions
const O1: usize = 16 * H;
const O2: usize = O1 + H;
const O3: usize = O2 + H * C;
const O4: usize = O3 + 16 * H;
const O5: usize = O4 + 16;
const P: usize = O5 + 16 * C;

// ---------------------------------------------------------------- pictures

/// Sums over every rectangle that starts at the top left corner, so the mean of any area costs four reads.
struct Areas(Vec<f64>);
impl Areas {
    fn new(a: &[f64]) -> Areas {
        let w = N + 1;
        let mut s = vec![0.0; w * w];
        for y in 0..N {
            let mut row = 0.0;
            for x in 0..N {
                row += a[y * N + x];
                s[(y + 1) * w + x + 1] = s[y * w + x + 1] + row;
            }
        }
        Areas(s)
    }
    fn to(&self, x: f64, y: f64) -> f64 {
        let n = N as f64;
        let (x, y) = (x.clamp(0.0, n), y.clamp(0.0, n));
        let i = (x.floor() as usize).min(N - 1);
        let j = (y.floor() as usize).min(N - 1);
        let (u, v, w) = (x - i as f64, y - j as f64, N + 1);
        let s = &self.0;
        (s[j * w + i] * (1.0 - u) + s[j * w + i + 1] * u) * (1.0 - v)
            + (s[(j + 1) * w + i] * (1.0 - u) + s[(j + 1) * w + i + 1] * u) * v
    }
    fn mean(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
        (self.to(x1, y1) - self.to(x0, y1) - self.to(x1, y0) + self.to(x0, y0))
            / ((x1 - x0) * (y1 - y0))
    }
    /// The picture as `n` x `n` pixels, each `step` picture pixels wide.
    fn pixels(&self, n: usize, step: f64) -> Vec<f64> {
        let edge = |i: usize| i as f64 * step;
        (0..n * n)
            .map(|i| {
                let (x, y) = (i % n, i / n);
                self.mean(edge(x), edge(y), edge(x + 1), edge(y + 1))
            })
            .collect()
    }
}

struct Sample {
    /// what drawing the picture at the output size gives
    truth: Vec<f64>,
    n: usize,
    /// the picture at the source size
    source: Vec<f64>,
    m: usize,
}

/// `unit`: picture pixels per output pixel. `r`: source pixels per output pixel. `encoded`: an SDR output blends
/// gamma-encoded values, an HDR one linear light.
fn sample(rng: &mut Rng, kind: Kind, unit: f64, r: f64, encoded: bool) -> Sample {
    let mut a = scene(rng, kind);
    if encoded {
        for v in &mut a {
            *v = v.sqrt();
        }
    }
    let s = Areas::new(&a);
    let q = unit / r;
    let n = (N as f64 / unit).floor() as usize;
    let m = (N as f64 / q).floor() as usize;
    Sample {
        truth: s.pixels(n, unit),
        n,
        source: s.pixels(m, q),
        m,
    }
}

// ---------------------------------------------------------------- kernels

fn cubic(t: f64) -> [f64; 4] {
    let w = |x: f64| {
        let x = x.abs();
        if x < 1.0 {
            (1.5 * x - 2.5) * x * x + 1.0
        } else if x < 2.0 {
            ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
        } else {
            0.0
        }
    };
    [w(t + 1.0), w(t), w(1.0 - t), w(2.0 - t)]
}

/// The share of each of four texels in a pixel `r` texels wide.
fn cover(f: f64, r: f64) -> [f64; 4] {
    std::array::from_fn(|i| {
        let (mut a, mut b) = (i as f64 - 1.5, i as f64 - 0.5);
        if f - r / 2.0 > a {
            a = f - r / 2.0;
        }
        if f + r / 2.0 < b {
            b = f + r / 2.0;
        }
        if b > a {
            (b - a) / r
        } else {
            0.0
        }
    })
}

struct Patch {
    p: [f64; 16],
    /// mean-free and range-normalized: the same picture at any brightness gives the same kernel
    x: [f64; 16],
    f: [f64; 16],
    /// the plain kernel
    b: [f64; 16],
    c: [f64; C],
    /// how much of the network's correction applies at this ratio
    gate: f64,
    lo: f64,
    hi: f64,
    mean: f64,
    range: f64,
    k: f64,
}

/// The 4 x 4 texels around output pixel (ox, oy), mirrored so that it always lies between texel 1 (the nearest) and 2.
fn patch(source: &[f64], m: usize, ox: usize, oy: usize, r: f64) -> Patch {
    let axis = |o: usize| {
        let at = (o as f64 + 0.5) * r - 0.5;
        let c = (at + 0.5).floor();
        let f = at - c;
        if f < 0.0 {
            (c as i32, -f, -1)
        } else {
            (c as i32, f, 1)
        }
    };
    let ((cx, fx, dx), (cy, fy, dy)) = (axis(ox), axis(oy));
    let at = |c: i32, d: i32, i: usize| (c + d * (i as i32 - 1)).clamp(0, m as i32 - 1) as usize;
    let p: [f64; 16] = std::array::from_fn(|q| source[at(cy, dy, q / 4) * m + at(cx, dx, q % 4)]);
    let t = (r - 1.0).clamp(0.0, 1.0);
    let wide = if r > 1.0 { r } else { 1.0 };
    let line = |f: f64| -> [f64; 4] {
        let (a, b) = (cubic(f), cover(f, wide));
        std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t)
    };
    let (kx, ky) = (line(fx), line(fy));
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
        b: std::array::from_fn(|q| kx[q % 4] * ky[q / 4]),
        c: [fx * 4.0 - 1.0, fy * 4.0 - 1.0, 3.0 * (r - 1.0) / (r + 1.0)],
        gate: ((GATE - r) * 2.0).clamp(0.0, 1.0),
        lo,
        hi,
        mean,
        range,
        k,
    }
}

fn bilinear(source: &[f64], m: usize, x: f64, y: f64) -> f64 {
    let (i, j) = (x.floor(), y.floor());
    let (u, v) = (x - i, y - j);
    let at = |a: f64, b: f64| {
        let side = |v: f64| v.clamp(0.0, m as f64 - 1.0) as usize;
        source[side(b) * m + side(a)]
    };
    (at(i, j) * (1.0 - u) + at(i + 1.0, j) * u) * (1.0 - v)
        + (at(i, j + 1.0) * (1.0 - u) + at(i + 1.0, j + 1.0) * u) * v
}

/// Much smaller: two to four filtered reads per axis, spread over the area the pixel covers.
fn shrink(source: &[f64], m: usize, ox: usize, oy: usize, r: f64) -> f64 {
    let taps = (r * 0.5 + 0.25).ceil().clamp(2.0, 4.0);
    let at = |o: usize, i: usize| (o as f64 + 0.5) * r - 0.5 + ((i as f64 + 0.5) / taps - 0.5) * r;
    let n = taps as usize;
    let mut sum = 0.0;
    for j in 0..n {
        for i in 0..n {
            sum += bilinear(source, m, at(ox, i), at(oy, j));
        }
    }
    sum / (taps * taps)
}

// ---------------------------------------------------------------- the network

struct Pass {
    z: [f64; H],
    h: [f64; H],
    y: f64,
}

fn forward(w: &[f64], t: &Patch) -> Pass {
    let (mut z, mut h, mut d) = ([0.0; H], [0.0; H], [0.0; 16]);
    for a in 0..H {
        let mut v = w[O1 + a];
        for i in 0..C {
            v += w[O2 + a * C + i] * t.c[i];
        }
        for i in 0..16 {
            v += w[a * 16 + i] * t.f[i];
        }
        z[a] = v;
        h[a] = if v > 0.0 { v } else { 0.1 * v };
    }
    let mut mean = 0.0;
    for o in 0..16 {
        let mut v = w[O4 + o];
        for i in 0..C {
            v += w[O5 + o * C + i] * t.c[i];
        }
        for a in 0..H {
            v += w[O3 + o * H + a] * h[a];
        }
        d[o] = v;
        mean += v;
    }
    mean /= 16.0;
    let mut y = 0.0;
    for i in 0..16 {
        y += (t.b[i] + t.gate * (d[i] - mean)) * t.x[i];
    }
    Pass { z, h, y }
}

/// What the shader draws for this pixel.
fn draw(w: &[f64], t: &Patch) -> f64 {
    (t.mean + t.range * forward(w, t).y).clamp(t.lo, t.hi)
}

pub fn train(scenes: usize, seed: u32) -> Vec<f64> {
    let mut rng = Rng::new(seed);
    let mut w = vec![0.0; P];
    for v in &mut w[..O1] {
        *v = rng.range(-0.5, 0.5);
    }
    let (mut g, mut m, mut v2) = (vec![0.0; P], vec![0.0; P], vec![0.0; P]);
    let (mut c1, mut c2) = (1.0, 1.0);
    for it in 0..scenes {
        let unit = rng.range(2.0, 3.5);
        let r = if rng.unit() < 0.55 {
            rng.range(RATIO[0], 1.0)
        } else {
            rng.range(1.0, RATIO[1])
        };
        let kind = [
            Kind::Lines,
            Kind::Shapes,
            Kind::Noise,
            Kind::Cells,
            Kind::Cells,
        ][rng.below(5) as usize];
        let encoded = rng.unit() < 0.7;
        let pic = sample(&mut rng, kind, unit, r, encoded);
        let q = 1.0 - it as f64 / scenes as f64;
        let rate = 0.004 * (0.02 + 0.98 * smooth(q));
        for _ in 0..4 {
            g.fill(0.0);
            let mut n = 0;
            for _ in 0..160 {
                let ox = 3 + rng.below(pic.n as u32 - 6) as usize;
                let oy = 3 + rng.below(pic.n as u32 - 6) as usize;
                let t = patch(&pic.source, pic.m, ox, oy, r);
                if t.range < 1e-5 {
                    continue;
                }
                n += 1;
                let out = forward(&w, &t);
                let want = pic.truth[oy * pic.n + ox];
                // the visible size of an error, softly capped so a few bright edges do not decide everything
                let seen = if encoded {
                    t.range
                } else {
                    t.range * 0.5 / (if want > 0.003 { want } else { 0.003 }).sqrt()
                };
                let sc = (if seen < 3.0 { seen } else { 3.0 }) / (1.0 + seen / 3.0);
                let e = (out.y - (want - t.mean) * t.k) * sc * sc * t.gate;
                let mut mx = 0.0;
                for x in t.x {
                    mx += x;
                }
                mx /= 16.0;
                for o in 0..16 {
                    let go = e * (t.x[o] - mx);
                    g[O4 + o] += go;
                    for i in 0..C {
                        g[O5 + o * C + i] += go * t.c[i];
                    }
                    for a in 0..H {
                        g[O3 + o * H + a] += go * out.h[a];
                    }
                }
                for a in 0..H {
                    let mut v = 0.0;
                    for o in 0..16 {
                        v += w[O3 + o * H + a] * (e * (t.x[o] - mx));
                    }
                    if out.z[a] <= 0.0 {
                        v *= 0.1;
                    }
                    g[O1 + a] += v;
                    for i in 0..C {
                        g[O2 + a * C + i] += v * t.c[i];
                    }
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

const HEAD: &str = "# AI-hint: Weights of the resampler (drawing windows at another size), one per line; written by `xtask resampler` (tools/native/xtask/src/resampler.rs).\n";

/// One weight per line, six decimals: what is hashed, committed and written into the shader.
pub fn write(w: &[f64]) -> String {
    let lines: String = w.iter().map(|v| format!("{v:.6}\n")).collect();
    HEAD.to_owned() + &lines
}

pub fn read(text: &str) -> Result<Vec<f64>, String> {
    let w = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.parse::<f64>().map_err(|e| format!("{l:?}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;
    if w.len() != P || w.iter().any(|v| !v.is_finite() || v.abs() > 100.0) {
        return Err(format!("expected {P} finite weights, got {}", w.len()));
    }
    Ok(w)
}

// ---------------------------------------------------------------- score

pub const SCORED: [f64; 7] = [0.5, 0.667, 0.8, 1.1, 1.25, 1.5, 3.0];

#[derive(Debug)]
pub struct Score {
    kind: Kind,
    ratio: f64,
    /// PSNR in dB against drawing at the output size: one bilinear read, the plain kernels, the network
    psnr: [f64; 3],
}

pub fn score(w: &[f64], ratio: f64) -> Vec<Score> {
    KINDS
        .iter()
        .enumerate()
        .map(|(number, &kind)| {
            let mut rng = Rng::new(1000 + number as u32 + (ratio * 100.0).floor() as u32);
            let (mut e, mut count) = ([0.0; 3], 0u32);
            for i in 0..8 {
                let encoded = i % 4 != 3;
                let unit = rng.range(2.0, 3.5);
                let pic = sample(&mut rng, kind, unit, ratio, encoded);
                let seen = |v: f64| {
                    let v = if v > 0.0 { v } else { 0.0 };
                    if encoded {
                        v
                    } else {
                        v.sqrt()
                    }
                };
                for oy in 3..pic.n - 3 {
                    for ox in 3..pic.n - 3 {
                        let at = |o: usize| (o as f64 + 0.5) * ratio - 0.5;
                        let one = bilinear(&pic.source, pic.m, at(ox), at(oy));
                        let (plain, net) = if ratio < GATE {
                            let t = patch(&pic.source, pic.m, ox, oy, ratio);
                            let v: f64 = t.b.iter().zip(t.p).map(|(k, p)| k * p).sum();
                            (v.clamp(t.lo, t.hi), draw(w, &t))
                        } else {
                            let v = shrink(&pic.source, pic.m, ox, oy, ratio);
                            (v, v)
                        };
                        let want = seen(pic.truth[oy * pic.n + ox]);
                        for (e, v) in e.iter_mut().zip([one, plain, net]) {
                            let d = seen(v) - want;
                            *e += d * d;
                        }
                        count += 1;
                    }
                }
            }
            Score {
                kind,
                ratio,
                psnr: e.map(|v| -10.0 * (v / f64::from(count)).log10()),
            }
        })
        .collect()
}

/// Edges must gain over the plain kernels wherever the network runs. Fine noise may lose a little to them, never to the
/// one bilinear read the compositor used before. Much smaller pictures must lose the shimmer of that single read.
pub fn accept(scores: &[Score]) -> Result<(), String> {
    for s in scores {
        let [one, plain, net] = s.psnr;
        let need = if s.ratio >= GATE {
            one + 8.0
        } else {
            let gain = if s.ratio < 1.4 { 1.0 } else { 0.3 };
            match s.kind {
                Kind::Lines | Kind::Shapes => plain + gain,
                Kind::Cells => plain + 0.1,
                Kind::Glyphs => plain - 0.5,
                Kind::Noise => one - 0.5,
            }
        };
        if net < need {
            return Err(format!(
                "{:?} at {} source pixels per pixel: learned {net:.2} dB, needed {need:.2} (one read {one:.2}, plain {plain:.2})",
                s.kind, s.ratio
            ));
        }
    }
    Ok(())
}

fn scores(w: &[f64]) -> Vec<Score> {
    SCORED.iter().flat_map(|&r| score(w, r)).collect()
}

// ---------------------------------------------------------------- shader

/// The one file every user of the network reads: constants, the plain kernels, then `miosResample`.
pub fn glsl(w: &[f64]) -> String {
    // C columns of four rows each
    let conditions = |offset: usize, n: usize| {
        let v: Vec<String> = (0..n)
            .map(|i| {
                let v: Vec<String> = (0..C)
                    .flat_map(|c| (0..4).map(move |r| (r, c)))
                    .map(|(r, c)| format!("{:.6}", w[offset + (i * 4 + r) * C + c]))
                    .collect();
                format!("    mat3x4({})", v.join(", "))
            })
            .collect();
        v.join(",\n")
    };
    format!(
        "// MiOS resampler: one small trained network for every size ratio. Written by `cargo run --release -p xtask -- resampler`\n\
         // from tools/native/xtask/src/resampler.rs; do not edit. The compositor and the 3D room read this file at start.\n\
         const mat4 MIOS_RS_W1[8] = mat4[8](\n{}\n);\nconst vec4 MIOS_RS_B1[2] = vec4[2](\n{}\n);\nconst mat3x4 MIOS_RS_C1[2] = mat3x4[2](\n{}\n);\n\
         const mat4 MIOS_RS_W2[8] = mat4[8](\n{}\n);\nconst vec4 MIOS_RS_B2[4] = vec4[4](\n{}\n);\nconst mat3x4 MIOS_RS_C2[4] = mat3x4[4](\n{}\n);\n\n{}\n{}",
        mat4s(w, 2, 4, 0, 16),
        vec4s(w, O1, 2),
        conditions(O2, 2),
        mat4s(w, 4, 2, O3, H),
        vec4s(w, O4, 4),
        conditions(O5, 4),
        include_str!("resample_kernels.glsl"),
        include_str!("resample.glsl"),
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
    let at = |file: &str| Path::new(&root).join(file);
    let load = |file: &str| {
        std::fs::read_to_string(at(file)).map_err(|e| format!("{}: {e}", at(file).display()))
    };
    let save = |file: &str, text: &str| {
        std::fs::write(at(file), text).map_err(|e| format!("{}: {e}", at(file).display()))
    };
    let done = (|| -> Result<(), String> {
        match mode {
            // the shader text changed, the network did not
            "glsl" => {
                save(SHADER, &glsl(&read(&load(WEIGHTS)?)?))?;
                println!("[resampler] wrote {SHADER}");
            }
            "score" => {
                let all = scores(&read(&load(WEIGHTS)?)?);
                for s in &all {
                    let [one, plain, net] = s.psnr;
                    println!(
                        "{:<5} {:<7} one read {one:.2} plain {plain:.2} learned {net:.2} dB",
                        s.ratio,
                        format!("{:?}", s.kind)
                    );
                }
                accept(&all)?;
            }
            _ => {
                let text = write(&train(SCENES, SEED));
                let w = read(&text)?;
                accept(&scores(&w))?;
                if mode == "check" {
                    if load(WEIGHTS)? != text || load(SHADER)? != glsl(&w) {
                        return Err(format!("{WEIGHTS} or {SHADER} is not what {SCENES} scenes with seed {SEED} give; regenerate with `cargo run --release -p xtask -- resampler --root ../..`"));
                    }
                    println!("[resampler] the committed weights and shader were made by this code");
                } else {
                    save(WEIGHTS, &text)?;
                    save(SHADER, &glsl(&w))?;
                    println!("[resampler] wrote {WEIGHTS} and {SHADER}");
                }
            }
        }
        Ok(())
    })();
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("[resampler] {e}");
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
    fn load(file: &str) -> String {
        std::fs::read_to_string(root().join(file)).unwrap()
    }
    fn committed() -> Vec<f64> {
        read(&load(WEIGHTS)).unwrap()
    }

    #[test]
    fn a_short_training_is_reproducible_and_finite() {
        let a = write(&train(30, 7));
        assert_eq!(a, write(&train(30, 7)));
        assert_ne!(a, write(&train(30, 8)));
        assert_eq!(read(&a).unwrap().len(), P);
    }

    #[test]
    fn the_committed_weights_pass_and_no_network_does_not() {
        accept(&scores(&committed())).unwrap();
        assert!(accept(&score(&vec![0.0; P], 0.8)).is_err());
    }

    #[test]
    fn every_kernel_sums_to_one() {
        for i in 0..=10 {
            let f = f64::from(i) * 0.05;
            assert!((cubic(f).iter().sum::<f64>() - 1.0).abs() < 1e-12);
            for r in [1.0, 1.3, 1.75, 2.0] {
                assert!((cover(f, r).iter().sum::<f64>() - 1.0).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn brightness_scale_passes_through_and_flat_areas_stay_flat() {
        let w = committed();
        let mut rng = Rng::new(3);
        for r in [0.5, 0.9, 1.4] {
            let pic = sample(&mut rng, Kind::Lines, 2.5, r, false);
            let bright: Vec<f64> = pic.source.iter().map(|v| v * 64.0).collect();
            for o in [5, 16, 27, 40] {
                let a = draw(&w, &patch(&pic.source, pic.m, o, 30, r));
                let b = draw(&w, &patch(&bright, pic.m, o, 30, r));
                assert!((a * 64.0 - b).abs() < 1e-6 * b.abs().max(1.0), "{a} {b}");
            }
            let flat = vec![12.5; pic.m * pic.m];
            assert_eq!(draw(&w, &patch(&flat, pic.m, 20, 20, r)), 12.5);
            assert!((shrink(&flat, pic.m, 20, 20, r + 2.0) - 12.5).abs() < 1e-12);
        }
    }

    #[test]
    fn the_packaged_shader_is_what_this_code_writes() {
        assert_eq!(
            load(SHADER),
            glsl(&committed()),
            "regenerate it with `xtask resampler --glsl`"
        );
    }

    #[test]
    fn the_manifest_describes_this_network() {
        let m: serde_json::Value =
            serde_json::from_str(&load("usr/share/mios/hyprland/resampler/manifest.json")).unwrap();
        assert_eq!(m["weights"]["count"], P);
        assert_eq!(m["training"]["scenes"], SCENES);
        assert_eq!(m["training"]["seed"], SEED);
        assert_eq!(m["score"]["ratios"], serde_json::json!(SCORED));
        for s in scores(&committed()) {
            let row = SCORED.iter().position(|r| *r == s.ratio).unwrap();
            let name = format!("{:?}", s.kind).to_lowercase();
            for (i, v) in s.psnr.into_iter().enumerate() {
                let stated = m["score"][&name][row][i].as_f64().unwrap();
                assert!(
                    (stated - v).abs() < 0.02,
                    "{name} {}: {stated} {v}",
                    s.ratio
                );
            }
        }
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
