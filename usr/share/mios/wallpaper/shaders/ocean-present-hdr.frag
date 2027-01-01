// AI-hint: Native (Qt RHI) port of the PRES pass of usr/share/mios/branding/living-wallpaper.html -- the calm-ocean
//          presentation of the advected colour field (gentle wave normal from the height channel + ambient swell,
//          mode grade, sub-LSB dither, login spill from the centre). Upscales the low-resolution field bilinearly;
//          the height-gradient taps use the HTML's reference grid (u_ref) so shading strength matches the HTML.
// AI-related: usr/share/mios/wallpaper/MeshGradient.qml, usr/share/mios/wallpaper/shaders/ocean-sim.frag
// Build: qsb --glsl "300es,330" -O -o ocean-present-hdr.frag.qsb ocean-present-hdr.frag
#version 440

layout(location = 0) in vec2 qt_TexCoord0;
layout(location = 0) out vec4 fragColor;

layout(std140, binding = 0) uniform buf {
    mat4 qt_Matrix;
    float qt_Opacity;
    float u_time;
    float u_asp;
    float u_dark;      // 1 = dark grade, 0 = light grade ([theme].mode)
    float u_intro;     // 0..1 login spill progress
    vec2 u_ref;        // HTML reference sim grid (texels)
    float u_hdr;       // 1: BT.2020 PQ, 2: extended linear sRGB
    float u_reference_nits; // from verified output description
    float u_peak_nits;      // from verified output description
    float u_exposure;       // SSOT diffuse exposure, not monitor SDR brightness
};
layout(binding = 1) uniform sampler2D u_field;

vec4 fieldAt(vec2 uvGL) { return texture(u_field, vec2(uvGL.x, 1.0 - uvGL.y)); }

float hash21(vec2 p){ p=fract(p*vec2(123.34,345.45)); p+=dot(p,p+34.345); return fract(p.x*p.y); }

// IEC sRGB EOTF (the legacy palette and present grade are sRGB).
vec3 srgbToLinear(vec3 c) {
    c=max(c,vec3(0.0));
    return mix(c/12.92, pow((c+0.055)/1.055,vec3(2.4)), greaterThan(c,vec3(0.04045)));
}
// Linear BT.709/sRGB -> linear BT.2020, D65, column-major GLSL matrix.
const mat3 toBt2020 = mat3(0.6274040,0.0690970,0.0163916,
                           0.3292820,0.9195400,0.0880132,
                           0.0433136,0.0113612,0.8955950);
// SMPTE ST 2084 absolute PQ encoder: input cd/m².
vec3 pq(vec3 nits) {
    const float m1=2610.0/16384.0, m2=2523.0/32.0;
    const float c1=3424.0/4096.0, c2=2413.0/128.0, c3=2392.0/128.0;
    vec3 p=pow(clamp(nits/10000.0,0.0,1.0),vec3(m1));
    return pow((c1+c2*p)/(1.0+c3*p),vec3(m2));
}
void main(){
  vec2 uv=vec2(qt_TexCoord0.x, 1.0 - qt_TexCoord0.y);
  vec2 tx=1.35/u_ref;
  float hL=fieldAt(uv-vec2(tx.x,0.0)).a;
  float hR=fieldAt(uv+vec2(tx.x,0.0)).a;
  float hD=fieldAt(uv-vec2(0.0,tx.y)).a;
  float hU=fieldAt(uv+vec2(0.0,tx.y)).a;
  vec2 gb=vec2(hR-hL, hU-hD);
  vec2 pw=vec2(uv.x*u_asp, uv.y);
  float p1=dot(pw,vec2(3.1,1.7))+u_time*0.33, p2=dot(pw,vec2(-1.9,3.3))-u_time*0.26;
  vec2 gs=0.5*cos(p1)*vec2(3.1,1.7)+0.4*cos(p2)*vec2(-1.9,3.3);
  vec2 grad=gb*2.2 + gs*0.05;
  vec3 Nrm=normalize(vec3(-grad, 1.0));
  vec2 wuv=uv + gb*0.10 + gs*0.004;
  vec3 col=fieldAt(wuv).rgb;
  vec3 Ld=normalize(vec3(-0.30,0.50,0.81));
  float diff=0.5+0.5*dot(Nrm,Ld);
  col *= mix(0.93, 1.08, diff);
  // GRADE (mode-aware tone only), verbatim from the HTML
  float _L = dot(col, vec3(0.299,0.587,0.114));
  col = pow(max(col,0.0), vec3(mix(1.04, 1.32, u_dark)));
  col *= mix(1.0, 0.68, u_dark);
  float _knee = mix(0.70, 0.50, u_dark);
  col = col / (1.0 + max(vec3(0.0), col - _knee) * mix(0.9, 2.2, u_dark));
  col = mix(col, col * mix(0.95, 0.70, u_dark), smoothstep(0.55, 0.95, _L));
  col *= 0.99;
  float _d=length((uv-0.5)*vec2(u_asp,1.0));
  float _front=u_intro*1.25;
  // smoothstep(_front, _front-0.18, _d) of the HTML, written out (GLSL leaves edge0 >= edge1 undefined)
  float s=clamp((_d-_front)/(-0.18), 0.0, 1.0); s=s*s*(3.0-2.0*s);
  if (u_hdr > 0.5 && u_reference_nits > 0.0 && u_peak_nits > u_reference_nits
      && u_peak_nits <= 10000.0) {
    // Keep the original advected palette, grades and wave illumination. Do
    // not synthesize a specular highlight or alter the scene spatially.
    // Decode the authored grade without an 8-bit intermediate; preserve
    // any authored over-reference values until the real output peak.
    vec3 nits=srgbToLinear(col*s)*u_reference_nits*clamp(u_exposure,0.5,4.0);
    if (u_hdr < 1.5) nits=toBt2020*nits;
    float maximum=max(max(nits.r,nits.g),nits.b);
    // One hue-preserving, monotone shoulder across the whole authored field.
    // Identity below 75% of real output peak; continuous unit slope at knee.
    float knee=u_peak_nits*0.75;
    float room=u_peak_nits-knee;
    if (maximum>knee) {
        float rolled=knee+room*(1.0-exp(-(maximum-knee)/room));
        nits*=rolled/maximum;
    }
    if (u_hdr > 1.5) {
        // scRGB encoding unit, not a monitor setting. Retain extended highlights.
        const float scRGBUnitNits=80.0;
        fragColor=vec4(nits/scRGBUnitNits,1.0);
        return;
    }
    vec3 encoded=pq(nits);
    // Triangular dither in final 10-bit PQ code values, not the nonlinear
    // source sRGB values. Stable screen-space noise avoids temporal shimmer.
    float dither=(hash21(gl_FragCoord.xy)-hash21(gl_FragCoord.yx+vec2(127.1,311.7)))/1023.0;
    // Don't light up a genuinely black login backdrop; respect peak gamut.
    if (maximum>0.0 && s>0.0)
        encoded=clamp(encoded+vec3(dither),vec3(0.0),pq(vec3(u_peak_nits)));
    fragColor=vec4(encoded,1.0);
  } else {
    // Preserve the original SDR dither and grade exactly.
    col+=(hash21(gl_FragCoord.xy+fract(u_time))-0.5)/300.0;
    fragColor=vec4(clamp(col*s,0.0,1.0),1.0);
  }
}
