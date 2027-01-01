// MiOS resampler: one small trained network for every size ratio. Written by `cargo run --release -p xtask -- resampler`
// from tools/native/xtask/src/resampler.rs; do not edit. The compositor and the 3D room read this file at start.
const mat4 MIOS_RS_W1[8] = mat4[8](
    mat4(-0.044144, -0.023599, -0.013262, 0.084896, 0.028070, 0.127535, 0.033278, 0.333438, -0.130190, 0.019004, 0.044498, -0.099416, -0.037568, -0.044152, -0.013385, 0.057086),
    mat4(-0.133898, 0.014917, 0.095230, 0.189173, 0.214636, -1.187960, -1.264509, 0.678763, -1.778490, -0.281381, 0.010579, 0.450278, -0.170151, 0.030397, -0.006878, -0.141397),
    mat4(0.081036, -0.054737, -0.042234, -0.245908, -0.043958, 0.018472, -0.185890, 0.585729, 0.123402, 0.005182, 0.038599, 0.023708, 0.072535, 0.023856, -0.027888, -0.016474),
    mat4(-0.071723, -0.029530, 0.010620, 0.068297, -0.059406, -0.020236, 0.033007, -0.129416, 0.009765, -0.016089, 0.038890, -0.090362, -0.042192, -0.033039, -0.022729, 0.070077),
    mat4(0.010943, -0.060659, -0.017394, -0.037037, -0.017877, -0.147940, -0.072419, -0.085299, 0.133622, -0.186385, -0.001425, -0.217732, -0.062551, -0.165704, -0.103149, -0.048695),
    mat4(-0.121699, 0.028878, -0.779393, 0.324023, 0.135356, 0.723348, 0.425796, 0.144169, 0.402889, 0.076448, -0.266333, 0.220100, 0.242767, -0.342455, -0.066810, -0.103197),
    mat4(0.006234, -0.177314, -0.703551, -0.202677, -0.133684, -1.137529, 0.414383, 0.398179, -1.409976, 0.201190, 0.099025, -0.284730, 0.021752, -0.133565, -0.151523, 0.061389),
    mat4(-0.096328, 0.123522, 0.016150, 0.079969, 0.328151, -0.101190, -0.367041, -0.482118, -0.028678, 0.105403, -0.187814, 0.095414, 0.045827, -0.037483, -0.042092, -0.019377)
);
const vec4 MIOS_RS_B1[2] = vec4[2](
    vec4(-0.822507, -0.251046, -0.208286, -0.476109),
    vec4(-0.658460, -0.827657, -0.665141, -0.283269)
);
const mat3x4 MIOS_RS_C1[2] = mat3x4[2](
    mat3x4(0.415676, 0.339050, -0.047714, 0.052379, -0.000510, -0.051469, 0.345353, 0.098154, -0.329990, -0.168373, -0.195608, -0.223215),
    mat3x4(0.227898, 0.032707, 0.170275, 0.037351, 0.269576, 0.316275, 0.096305, 0.060225, -0.225663, -0.352066, -0.200386, -0.080292)
);
const mat4 MIOS_RS_W2[8] = mat4[8](
    mat4(-0.052101, -0.002898, 0.000945, -0.035395, 0.022292, 0.046648, 0.056765, 0.034851, 0.005813, 0.242174, 0.023189, -0.011903, 0.065770, 0.303514, 0.148103, 0.013419),
    mat4(-0.003095, 0.000860, 0.038961, -0.029255, -0.029177, 0.007512, -0.183987, -0.145258, 0.121997, 0.125612, 0.144750, 0.111508, 0.084861, -0.157463, 0.001236, 0.014879),
    mat4(-0.039580, -0.391736, 0.498726, 0.008879, 0.239734, 0.124648, -0.558503, 0.127525, 0.044995, 0.116615, 0.031407, -0.036709, 0.247958, 0.070390, -0.305135, 0.120514),
    mat4(0.028686, -0.234458, -0.112485, 0.080119, 0.068778, -0.103212, -0.189194, -0.127454, -0.438725, 0.274350, 0.395250, 0.084705, 0.103054, 0.257606, 0.053965, 0.034678),
    mat4(0.007568, -0.191198, -0.054677, -0.020861, 0.028283, 0.192150, -0.005938, 0.055750, 0.063951, -0.598889, -0.014463, -0.002950, 0.097346, -0.379535, -0.153782, 0.021617),
    mat4(-0.005062, -0.319116, 0.427056, 0.042687, 0.012344, 0.915161, -0.046479, -0.084566, -0.005981, 0.081694, 0.122269, 0.155518, 0.134889, -0.173549, 0.336677, -0.004033),
    mat4(-0.040609, -0.019266, -0.026123, -0.035841, 0.036459, -0.018493, -0.001155, 0.031290, -0.012744, 0.104755, 0.011223, -0.031032, -0.007089, 0.126476, 0.046095, 0.009833),
    mat4(0.023124, 0.090737, 0.049314, -0.005581, 0.012580, 0.000141, 0.004384, -0.016123, 0.068904, 0.213422, 0.165600, 0.093669, -0.087418, 0.084486, -0.221255, -0.027862)
);
const vec4 MIOS_RS_B2[4] = vec4[4](
    vec4(0.001563, -0.036399, -0.022380, -0.013043),
    vec4(-0.072303, 0.035583, 0.069885, -0.024934),
    vec4(-0.013802, 0.072224, 0.044361, -0.017806),
    vec4(-0.005110, -0.003170, -0.001436, 0.005483)
);
const mat3x4 MIOS_RS_C2[4] = mat3x4[4](
    mat3x4(0.003960, 0.009125, -0.023735, 0.012849, 0.002542, -0.046716, -0.002646, 0.016425, -0.015562, 0.052873, -0.006297, -0.020059),
    mat3x4(-0.010492, 0.013145, 0.062043, -0.035129, -0.000838, 0.005661, 0.023635, 0.003198, 0.021661, -0.157911, -0.004542, -0.026186),
    mat3x4(-0.001556, 0.003296, -0.016006, -0.002821, -0.018401, 0.104250, -0.016134, 0.008978, -0.000250, -0.027723, 0.016697, -0.022762),
    mat3x4(0.003230, 0.015556, 0.001049, 0.009375, 0.017610, -0.037417, 0.000122, 0.019520, -0.025685, -0.018867, -0.029292, -0.020210)
);

// Catmull-Rom weights of four texels; the pixel lies `t` past the second one.
vec4 miosResampleCubic(float t) {
    vec4 x = vec4(t + 1.0, t, 1.0 - t, 2.0 - t);
    return vec4(((-0.5 * x.x + 2.5) * x.x - 4.0) * x.x + 2.0, (1.5 * x.y - 2.5) * x.y * x.y + 1.0,
                (1.5 * x.z - 2.5) * x.z * x.z + 1.0, ((-0.5 * x.w + 2.5) * x.w - 4.0) * x.w + 2.0);
}

// The share of each of four texels in a pixel `r` texels wide.
vec4 miosResampleCover(float t, float r) {
    vec4 left = vec4(-1.5, -0.5, 0.5, 1.5);
    return max(min(left + 1.0, vec4(t + 0.5 * r)) - max(left, vec4(t - 0.5 * r)), 0.0) / r;
}

// Draws a picture at another size. `uv`: where this pixel lies in the source; `clip`: the part of the source that is
// shown (min uv, max uv); `learned`: 0 uses the plain kernels only. Each result is a weighted mean of source pixels with
// weights that sum to one, held inside their range, so transparency, wide gamut and light above white pass through.
// Call it outside of any branch: the size ratio comes from screen derivatives.
vec4 miosResample(sampler2D source, vec2 uv, vec4 clip, float learned) {
    vec2 size = vec2(textureSize(source, 0));
    // source pixels per drawn pixel, along the source's own axes (a turned picture needs nothing else)
    vec2 ratio = max((abs(dFdx(uv)) + abs(dFdy(uv))) * size, vec2(1e-3));
    float most = max(ratio.x, ratio.y);

    if (most >= 1.75) {
        // Drawn much smaller: the mean of the area one pixel covers, two to four taps along each axis.
        ivec2 taps = clamp(ivec2(ceil(ratio * 0.5 + 0.25)), ivec2(2), ivec2(4));
        vec2 inset = 0.5 / size;
        vec4 sum = vec4(0.0);
        for (int y = 0; y < taps.y; ++y)
            for (int x = 0; x < taps.x; ++x) {
                vec2 at = uv + ((vec2(float(x), float(y)) + 0.5) / vec2(taps) - 0.5) * ratio / size;
                sum += textureLod(source, clamp(at, clip.xy + inset, clip.zw - inset), 0.0);
            }
        return sum / float(taps.x * taps.y);
    }

    vec2 place = uv * size - 0.5;
    vec2 nearest = floor(place + 0.5);
    vec2 f = place - nearest;
    // mirrored so that the pixel always lies between texel 1 (the nearest one) and texel 2
    vec2 side = mix(vec2(-1.0), vec2(1.0), greaterThanEqual(f, vec2(0.0)));
    f = abs(f);
    ivec2 first = ivec2(floor(clip.xy * size + 0.5));
    ivec2 last = max(ivec2(floor(clip.zw * size + 0.5)) - 1, first);

    mat4 texels[4];
    vec4 v[4];
    vec4 low = vec4(1e30), high = vec4(-1e30);
    for (int j = 0; j < 4; ++j) {
        mat4 t;
        for (int i = 0; i < 4; ++i) {
            ivec2 at = ivec2(nearest + side * vec2(float(i - 1), float(j - 1)));
            t[i] = texelFetch(source, clamp(at, first, last), 0);
            low = min(low, t[i]);
            high = max(high, t[i]);
        }
        texels[j] = t;
        v[j] = vec4(0.2126, 0.7152, 0.0722, 0.0) * t;
    }

    vec2 blend = clamp(ratio - 1.0, 0.0, 1.0);
    vec4 kx = mix(miosResampleCubic(f.x), miosResampleCover(f.x, max(ratio.x, 1.0)), blend.x);
    vec4 ky = mix(miosResampleCubic(f.y), miosResampleCover(f.y, max(ratio.y, 1.0)), blend.y);
    vec4 k[4] = vec4[4](kx * ky.x, kx * ky.y, kx * ky.z, kx * ky.w);

    vec4 a = min(min(v[0], v[1]), min(v[2], v[3]));
    vec4 b = max(max(v[0], v[1]), max(v[2], v[3]));
    float dark = min(min(a.x, a.y), min(a.z, a.w));
    float span = max(max(b.x, b.y), max(b.z, b.w)) - dark;
    float gate = learned * clamp((1.75 - most) * 2.0, 0.0, 1.0);
    if (gate > 0.0 && span > 1e-6) {
        float r = 0.5 * (ratio.x + ratio.y);
        vec3 c = vec3(f * 4.0 - 1.0, 3.0 * (r - 1.0) / (r + 1.0));
        vec4 h0 = MIOS_RS_B1[0] + MIOS_RS_C1[0] * c;
        vec4 h1 = MIOS_RS_B1[1] + MIOS_RS_C1[1] * c;
        for (int j = 0; j < 4; ++j) {
            vec4 q = sqrt(max((v[j] - dark) / span, 0.0)) - 0.5;
            h0 += MIOS_RS_W1[j] * q;
            h1 += MIOS_RS_W1[4 + j] * q;
        }
        h0 = max(h0, 0.1 * h0);
        h1 = max(h1, 0.1 * h1);
        vec4 d[4];
        for (int j = 0; j < 4; ++j)
            d[j] = MIOS_RS_B2[j] + MIOS_RS_C2[j] * c + MIOS_RS_W2[2 * j] * h0 + MIOS_RS_W2[2 * j + 1] * h1;
        float mean = dot(d[0] + d[1] + d[2] + d[3], vec4(0.0625));
        for (int j = 0; j < 4; ++j)
            k[j] += gate * (d[j] - mean);
    }

    vec4 sum = vec4(0.0);
    for (int j = 0; j < 4; ++j)
        sum += texels[j] * k[j];
    return clamp(sum, low, high);
}
