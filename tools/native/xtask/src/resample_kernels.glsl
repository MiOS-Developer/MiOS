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
