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
