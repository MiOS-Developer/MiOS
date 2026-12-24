// AI-hint: Analytic outward window capture shadow mask. Logical pixels, premultiplied output.
// Build: qsb --glsl "300es,330" -O -o capture-glow-soft.frag.qsb capture-glow-soft.frag
#version 440
layout(location = 0) in vec2 qt_TexCoord0;
layout(location = 0) out vec4 fragColor;
layout(std140, binding = 0) uniform buf {
    mat4 qt_Matrix;
    float qt_Opacity;
    vec2 u_windowSize;
    float u_bloom;
    float u_width;
    float u_radius;
    float u_phase;
    float u_shadowOpacity;
    vec4 u_color;
};

void main() {
    vec2 size = max(u_windowSize, vec2(1.0));
    float bloom = max(u_bloom, 0.001);
    float radius = clamp(u_radius, 0.0, min(size.x, size.y) * 0.5);
    vec2 p = (qt_TexCoord0 - vec2(0.5)) * (size + 2.0 * bloom);
    vec2 q = abs(p) - (size * 0.5 - vec2(radius));
    // Signed rounded-rectangle distance; window content must remain untouched.
    float sd = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    float aa = clamp(fwidth(sd), 0.01, 2.0);
    // A broad, gentle rise AND fall; deliberately no solid core/rim stroke.
    float innerFade = min(bloom * 0.5, max(aa, min(bloom * 0.34, u_width * 1.5)));
    float outside = smoothstep(0.0, innerFade, sd);
    float feather = 1.0 - smoothstep(innerFade, bloom, sd);
    // Exterior-only shadow, zero alpha at both seam and padded outer boundary.
    float angle = atan(p.x, -p.y) / 6.283185307179586;
    float orbit = fract(angle - u_phase);
    float comet = 1.0 - smoothstep(0.0, 0.4, min(orbit, 1.0 - orbit));
    float a = clamp(outside * feather * clamp(u_shadowOpacity, 0.0, 0.35)
                    * (0.5 + 0.5 * comet) * u_color.a * qt_Opacity, 0.0, 0.35);
    fragColor = vec4(u_color.rgb * a, a);
}
