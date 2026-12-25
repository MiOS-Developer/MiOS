// AI-hint: Runs shader lines taken from the Hypr3D patches as JavaScript: the wallpaper wrap, the sharpening filter, the CRT curve and the CRT scanlines.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/room_effects.rs, usr/share/mios/hyprland/patches/hypr3d-mios-ssaa.patch, usr/share/mios/hyprland/patches/hypr3d-mios-edge-quality.patch, usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");

const glsl = {
  ...Object.fromEntries(["abs", "min", "max", "sqrt", "cos", "floor"].map((f) => [f, Math[f]])),
  atan: Math.atan2, vec3: Number, vec4: Number,
  fract: (x) => x - Math.floor(x),
  mod: (x, y) => x - y * Math.floor(x / y),
  mix: (a, b, t) => a + (b - a) * t,
  clamp: (x, a, b) => Math.min(b, Math.max(a, x)),
  // A vector used in arithmetic stands for its component `i`; both components are run in turn.
  vec2: (x, y, i = 0) => ({ x, y, valueOf: () => (i ? y : x) }),
};

// The shader from the line with `from` through the line with `to`, after the patch ("+") or before it ("-").
function shader(name, from, to, args, result, side = "+") {
  const patch = readFileSync(`usr/share/mios/hyprland/patches/hypr3d-mios-${name}.patch`, "utf8");
  const code = patch.split("\n").filter((l) => l[0] === side || l[0] === " ").map((l) => l.slice(1).replace(/\/\/.*/, ""));
  const start = code.findIndex((l) => l.includes(from));
  const end = code.findIndex((l, i) => i >= start && l.includes(to));
  assert(start >= 0 && end >= start, `${name}: ${from} ... ${to}`);
  const body = code.slice(start, end + 1).join("\n").replace(/\b(float|vec[234]) (?=\w+ *[=,])/g, "let ");
  return new Function("glsl", ...args, `with (glsl) { ${body}\n${result} }`).bind(null, glsl);
}
const near = (a, b, why) => assert(Math.abs(a - b) < 1e-6, `${why}: ${a}, not ${b}`);
const turn = (f) => Array.from({ length: 360 }, (_, i) => f(i));
const steps = (u) => u.map((v, i) => u[(i + 1) % u.length] - v);
const turns = (u) => steps(u).map(Math.sign).filter((s, i, all) => s !== all.at(i - 1)).length;
const largest = (u) => Math.max(...steps(u).map(Math.abs));

// The live wallpaper appears once round the horizon.
const wrap = shader("ssaa", "float azimuth", "around = 6.28", ["ray", "liveMirror"], "} return u;");
const u = (mirror, times = 1) => (deg) => {
  const a = ((deg * Math.PI) / 180) * times;
  return wrap({ x: Math.sin(a), z: -Math.cos(a) }, mirror);
};
const mirrored = turn(u(1));
[[0, 0.5], [90, 1], [180, 0.5], [270, 0]].forEach(([deg, want]) => near(mirrored[deg], want, `mirror at ${deg}`));
assert.equal(turns(mirrored), 2, "one rise in front, one mirrored fall behind");
assert(largest(mirrored) < 1 / 180 + 1e-9, "the mirrored wallpaper has no seam");
assert(largest(turn(u(0))) > 0.9, "the repeated wallpaper joins behind");
assert(turns(turn(u(1, 4))) > 2, "a wallpaper shown four times is noticed");

// Sharpening never darkens the pixel beside light text.
const cas = (side) => {
  const run = shader("edge-quality", "vec3 mn = ", "return vec4(clamp(", ["c", "n", "w", "e", "s", "uSharpen"], "", side);
  return (c, n, w, e, s) => run({ rgb: c, a: 1 }, n, w, e, s, 0.25);
};
for (const light of [1, 0.87]) {
  assert(cas("+")(0.12, light, 0.12, 0.12, 0.12) >= 0.12 - 1e-9, `no dark outline beside ${light}`);
  assert(cas("-")(0.12, light, 0.12, 0.12, 0.12) < 0.12 - 0.01, `the old filter drew one beside ${light}`);
}
assert(Math.abs(cas("+")(0.4, 0.5, 0.35, 0.4, 0.42) - 0.4) > 5e-4, "mid-tones are still sharpened");

// The tube keeps the centre and pushes the corners out of the picture.
const curve = shader("crt", "float aspect = fullSize.x", "sample_coord = distorted", ["cc", "fullSize", "uCrtRadius", "sample_coord"], "return sample_coord;");
for (const i of [0, 1]) {
  const at = (p) => curve(glsl.vec2((p - 0.5) * 2, (p - 0.5) * 2, i), { x: 1920, y: 1080 }, 3.2, 0);
  near(at(0.5), 0.5, "centre");
  assert(at(0.75) > 0.75 && at(0.75) < 1, "a point near the edge moves outwards");
  assert(at(0.98) > 1, "the corner is outside the tube");
}

// Scanlines follow physical pixels, so the render scale does not change them.
const lines = shader("crt", "if (uCrtScanlines != 0)", "C.rgb = clamp(C.rgb * scan", ["C", "gl_FragCoord", "uSceneScale", "uCrtScanlines", "uCrtScanlineWeight", "uCrtDotmask"], "} return C.rgb;");
const pixel = (x, y, scale, on = 1) => lines({ rgb: 0.5 }, { x: x * scale, y: y * scale }, scale, on, 0.5, 0.25);
for (const scale of [1, 2, 4]) {
  assert(pixel(0, 10, scale) < pixel(0, 10.5, scale), "dark and light rows alternate");
  assert(pixel(0, 10, scale) < pixel(1, 10, scale), "dark and light columns alternate");
  for (const [x, y] of [[0, 10], [1, 10], [0, 10.5]]) {
    near(pixel(x, y, scale), pixel(x, y, 1), `scale ${scale}`);
    assert.equal(pixel(x, y, scale, 0), 0.5, "scanlines off change nothing");
  }
}
