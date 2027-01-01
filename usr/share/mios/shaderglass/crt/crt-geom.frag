#version 300 es
precision highp float;
precision highp int;
uniform sampler2D tex;
in vec2 v_texcoord;
// Array initializers flattened in row-major order for GLSL ES 3.0.
out vec4 fragColor;
// MIOS_BODY_BEGIN
/* MIOS_SCANLINE_SVG
<svg xmlns="http://www.w3.org/2000/svg" width="1" height="2" viewBox="0 0 1 2">
  <rect width="1" height="1" fill="black"/>
</svg>
*/
// MIOS_SCANLINE_CONSTANTS
const float miosPeriod = 2.0, miosStripe = 1.0;
float miosSVGIntegral(float p) {
    return floor(p / miosPeriod) * miosStripe + min(mod(p, miosPeriod), miosStripe);
}
float miosSVGScan(float pixel, float footprint) {
    float w = max(footprint, 0.001);
    float p = mod(pixel, miosPeriod);
    return clamp((miosSVGIntegral(p + w * 0.5) - miosSVGIntegral(p - w * 0.5)) / w, 0.0, 1.0);
}
// Native adapter for ShaderGlass v1.3.2 crt / crt-geom.
// Original source: https://github.com/libretro/slang-shaders/blob/a4f3aeec04fcb2624ec6df5dd17e38f9b575eab9/crt/shaders/crt-geom.slang
// Original source SHA256 6533ad97601445f35a1b4f25ad54974ee9983fef0337ffec11c9c372226dbb58
// Preset: crtGeom_one pass, filter_linear=false, scale_type=viewport.
// Changes: binding/entrypoint adaptation only, fixed SSOT params; the original
// vertex precomputation is evaluated in the fragment adapter because values
// are uniform except UV, with no alteration to CRT geometry/filter equations.
/*
    CRT-interlaced

    Copyright (C) 2010-2012 cgwg, Themaister and DOLLS

    This program is free software; you can redistribute it and/or modify it
    under the terms of the GNU General Public License as published by the Free
    Software Foundation; either version 2 of the License, or (at your option)
    any later version.

    (cgwg gave their consent to have the original version of this shader
    distributed under the GPL in this message:

    http://board.byuu.org/viewtopic.php?p=26075#p26075

    "Feel free to distribute my shaders under the GPL. After all, the
    barrel distortion code was taken from the Curvature shader, which is
    under the GPL."
    )
    This shader variant is pre-configured with screen curvature
*/

// Comment the next line to disable interpolation in linear gamma (and
// gain speed).
struct MiosCRTRegisters {
    uint FrameCount;
    float CRTgamma; float monitorgamma; float d; float R; float cornersize; float cornersmooth;
    float x_tilt; float y_tilt; float overscan_x; float overscan_y; float mask_type; float DOTMASK;
    float DOTMASK_brightboost; float SHARPER; float scanline_weight; float CURVATURE; float interlace_detect;
    float lum; float invert_aspect; float vertical_scanlines; float xsize; float ysize;
};
// Exact MiOS SSOT profile values, defaults for unconfigured parameters.
const MiosCRTRegisters crtGeom_registers = MiosCRTRegisters(0u, 2.2, 2.2, 1.5, 3.2, 0.016, 1000.0,
    0.0, 0.0, 100.0, 100.0, 22.0, 0.25, 0.0, 3.0, 0.5, 1.0, 0.0, 0.06, 0.0, 1.0, 0.0, 0.0);
struct MiosCRTGlobal { vec4 OutputSize; vec4 crtGeom_SourceSize; };
MiosCRTGlobal crtGeom_global;
vec4 crtGeom_SourceSize;
vec2 crtGeom_aspect, crtGeom_overscan;
vec2 crtGeom_vTexCoord, crtGeom_sinangle, crtGeom_cosangle, crtGeom_ilfac, crtGeom_one, crtGeom_TextureSize;
vec3 crtGeom_stretch;
float crtGeom_mod_factor;
#ifdef MIOS_NATIVE_GLASS
vec2 miosRoomSourceSize() {
    return max(vec2(1.0), round(abs(uGlassUV.zw * uGlassSurface.zw) * vec2(textureSize(tex, 0))));
}
#endif
// HDR room snapshots are in the compositor's linear working space.
float miosCRTLimit() {
#ifdef MIOS_NATIVE_GLASS
    return max(1.0, uMiOSHeadroom);
#else
    return 1.0;
#endif
}
vec4 miosCRTNearest(vec2 uv) {
    ivec2 size = textureSize(tex, 0);
#ifdef MIOS_NATIVE_GLASS
    vec2 lo = uGlassUV.xy + vec2(uGlassSurface.x, 1.0 - uGlassSurface.y) * uGlassUV.zw;
    vec2 span = uGlassSurface.zw * vec2(uGlassUV.z, -uGlassUV.w);
    vec2 inset = 0.5 / miosRoomSourceSize();
    uv = lo + span * clamp(uv, inset, vec2(1.0) - inset);
#endif
#ifdef MIOS_NATIVE_FLAT
    // Map local drawn UV into the exact cropped client source, never its
    // neighbouring content. Keep sample centres inside the crop.
    vec2 cropLo = min(miosFlatCrop.xy, miosFlatCrop.xy + miosFlatCrop.zw);
    vec2 cropHi = max(miosFlatCrop.xy, miosFlatCrop.xy + miosFlatCrop.zw);
    vec2 inset = min(vec2(0.5) / max(abs(miosFlatCrop.zw) * vec2(size), vec2(1.0)), vec2(0.5));
    uv = miosFlatCrop.xy + miosFlatCrop.zw * clamp(uv, inset, vec2(1.0) - inset);
    ivec2 lower = clamp(ivec2(floor(cropLo * vec2(size))), ivec2(0), size - ivec2(1));
    ivec2 upper = clamp(ivec2(ceil(cropHi * vec2(size))) - ivec2(1), lower, size - ivec2(1));
    ivec2 pixel = clamp(ivec2(floor(uv * vec2(size))), lower, upper);
#else
    ivec2 pixel = clamp(ivec2(floor(uv * vec2(size))), ivec2(0), size - ivec2(1));
#endif
    vec4 c = texelFetch(tex, pixel, 0);
#ifdef MIOS_NATIVE_GLASS
    c.rgb = clamp(c.rgb / max(c.a, 0.0001), 0.0, miosCRTLimit());
#endif
    return c;
}
#define LINEAR_PROCESSING

// Enable 3x oversampling of the beam profile; improves moire effect caused by scanlines+curvature
#define OVERSAMPLE

// Use the older, purely gaussian beam profile; uncomment for speed
//#define USEGAUSSIAN

// Macros.
#define FIX(c) max(abs(c), 1e-5);
#define PI 3.141592653589

#ifdef LINEAR_PROCESSING
vec4 miosCRTLinearSample(vec2 uv) {
    vec4 sampleValue = miosCRTNearest(uv);
    if (miosCRTLimit() > 1.0) return sampleValue;
    return pow(sampleValue, vec4(crtGeom_registers.CRTgamma));
}
#       define TEX2D(c) miosCRTLinearSample((c))
#else
#       define TEX2D(c) miosCRTNearest((c))
#endif

#define u_quad_dims crtGeom_global.OutputSize.xy
#define u_tex_size1 vec2(crtGeom_global.OutputSize.xy * crtGeom_global.crtGeom_SourceSize.zw)

#define DOTMASK crtGeom_registers.DOTMASK
#define DOTMASK_brightboost crtGeom_registers.DOTMASK_brightboost

float miosVertexintersect(vec2 xy)
{
    float A = dot(xy,xy) + crtGeom_registers.d*crtGeom_registers.d;
    float B = 2.0*(crtGeom_registers.R*(dot(xy,crtGeom_sinangle)-crtGeom_registers.d*crtGeom_cosangle.x*crtGeom_cosangle.y)-crtGeom_registers.d*crtGeom_registers.d);
    float C = crtGeom_registers.d*crtGeom_registers.d + 2.0*crtGeom_registers.R*crtGeom_registers.d*crtGeom_cosangle.x*crtGeom_cosangle.y;

    return (-B-sqrt(B*B-4.0*A*C))/(2.0*A);
}

vec2 miosVertexbkwtrans(vec2 xy)
{
    float c     = miosVertexintersect(xy);
    vec2 point  = (vec2(c, c)*xy - vec2(-crtGeom_registers.R, -crtGeom_registers.R)*crtGeom_sinangle) / vec2(crtGeom_registers.R, crtGeom_registers.R);
    vec2 poc    = point/crtGeom_cosangle;

    vec2 tang   = crtGeom_sinangle/crtGeom_cosangle;
    float A     = dot(tang, tang) + 1.0;
    float B     = -2.0*dot(poc, tang);
    float C     = dot(poc, poc) - 1.0;

    float a     = (-B + sqrt(B*B - 4.0*A*C))/(2.0*A);
    vec2 uv     = (point - a*crtGeom_sinangle)/crtGeom_cosangle;
    float r     = FIX(crtGeom_registers.R*acos(a));

    return uv*r/sin(r/crtGeom_registers.R);
}

vec2 miosVertexfwtrans(vec2 uv)
{
    float r = FIX(sqrt(dot(uv,uv)));
    uv *= sin(r/crtGeom_registers.R)/r;
    float x = 1.0-cos(r/crtGeom_registers.R);
    float D = crtGeom_registers.d/crtGeom_registers.R + x*crtGeom_cosangle.x*crtGeom_cosangle.y+dot(uv,crtGeom_sinangle);

    return crtGeom_registers.d*(uv*crtGeom_cosangle-x*crtGeom_sinangle)/D;
}

vec3 miosVertexmaxscale()
{
    vec2 c  = miosVertexbkwtrans(-crtGeom_registers.R * crtGeom_sinangle / (1.0 + crtGeom_registers.R/crtGeom_registers.d*crtGeom_cosangle.x*crtGeom_cosangle.y));
    vec2 a  = vec2(0.5,0.5)*crtGeom_aspect;

    vec2 lo = vec2(miosVertexfwtrans(vec2(-a.x,  c.y)).x,
                   miosVertexfwtrans(vec2( c.x, -a.y)).y)/crtGeom_aspect;

    vec2 hi = vec2(miosVertexfwtrans(vec2(+a.x,  c.y)).x,
                   miosVertexfwtrans(vec2( c.x, +a.y)).y)/crtGeom_aspect;

    return vec3((hi+lo)*crtGeom_aspect*0.5,max(hi.x-lo.x,hi.y-lo.y));
}

float crtGeom_intersect(vec2 xy)
{
    float A = dot(xy,xy) + crtGeom_registers.d*crtGeom_registers.d;
    float B, C;

    if(crtGeom_registers.vertical_scanlines < 0.5)
    {
       B = 2.0*(crtGeom_registers.R*(dot(xy,crtGeom_sinangle) - crtGeom_registers.d*crtGeom_cosangle.x*crtGeom_cosangle.y) - crtGeom_registers.d*crtGeom_registers.d);
       C = crtGeom_registers.d*crtGeom_registers.d + 2.0*crtGeom_registers.R*crtGeom_registers.d*crtGeom_cosangle.x*crtGeom_cosangle.y;
    }else{
       B = 2.0*(crtGeom_registers.R*(dot(xy,crtGeom_sinangle) - crtGeom_registers.d*crtGeom_cosangle.y*crtGeom_cosangle.x) - crtGeom_registers.d*crtGeom_registers.d);
       C = crtGeom_registers.d*crtGeom_registers.d + 2.0*crtGeom_registers.R*crtGeom_registers.d*crtGeom_cosangle.y*crtGeom_cosangle.x;
    }

    return (-B-sqrt(B*B - 4.0*A*C))/(2.0*A);
}

vec2 crtGeom_bkwtrans(vec2 xy)
{
    float c     = crtGeom_intersect(xy);
    vec2 point  = (vec2(c, c)*xy - vec2(-crtGeom_registers.R, -crtGeom_registers.R)*crtGeom_sinangle) / vec2(crtGeom_registers.R, crtGeom_registers.R);
    vec2 poc    = point/crtGeom_cosangle;
    vec2 tang   = crtGeom_sinangle/crtGeom_cosangle;

    float A     = dot(tang, tang) + 1.0;
    float B     = -2.0*dot(poc, tang);
    float C     = dot(poc, poc) - 1.0;

    float a     = (-B + sqrt(B*B - 4.0*A*C)) / (2.0*A);
    vec2 uv     = (point - a*crtGeom_sinangle) / crtGeom_cosangle;
    float r     = FIX(crtGeom_registers.R*acos(a));

    return uv*r/sin(r/crtGeom_registers.R);
}

vec2 crtGeom_fwtrans(vec2 uv)
{
    float r = FIX(sqrt(dot(uv, uv)));
    uv *= sin(r/crtGeom_registers.R)/r;
    float x = 1.0 - cos(r/crtGeom_registers.R);
    float D;

    if(crtGeom_registers.vertical_scanlines < 0.5)
      D = crtGeom_registers.d/crtGeom_registers.R + x*crtGeom_cosangle.x*crtGeom_cosangle.y + dot(uv,crtGeom_sinangle);
    else
      D = crtGeom_registers.d/crtGeom_registers.R + x*crtGeom_cosangle.y*crtGeom_cosangle.x + dot(uv,crtGeom_sinangle);

    return crtGeom_registers.d*(uv*crtGeom_cosangle - x*crtGeom_sinangle)/D;
}

vec3 crtGeom_maxscale()
{
   if(crtGeom_registers.vertical_scanlines < 0.5)
   {
       vec2 c = crtGeom_bkwtrans(-crtGeom_registers.R * crtGeom_sinangle / (1.0 + crtGeom_registers.R/crtGeom_registers.d*crtGeom_cosangle.x*crtGeom_cosangle.y));
       vec2 a = vec2(0.5, 0.5)*crtGeom_aspect;

       vec2 lo = vec2(crtGeom_fwtrans(vec2(-a.x,  c.y)).x,
                      crtGeom_fwtrans(vec2( c.x, -a.y)).y)/crtGeom_aspect;
       vec2 hi = vec2(crtGeom_fwtrans(vec2(+a.x,  c.y)).x,
                      crtGeom_fwtrans(vec2( c.x, +a.y)).y)/crtGeom_aspect;

       return vec3((hi+lo)*crtGeom_aspect*0.5,max(hi.x-lo.x, hi.y-lo.y));
   }else{
       vec2 c = crtGeom_bkwtrans(-crtGeom_registers.R * crtGeom_sinangle / (1.0 + crtGeom_registers.R/crtGeom_registers.d*crtGeom_cosangle.y*crtGeom_cosangle.x));
       vec2 a = vec2(0.5, 0.5)*crtGeom_aspect;

       vec2 lo = vec2(crtGeom_fwtrans(vec2(-a.y,  c.x)).y,
                      crtGeom_fwtrans(vec2( c.y, -a.x)).x)/crtGeom_aspect;
       vec2 hi = vec2(crtGeom_fwtrans(vec2(+a.y,  c.x)).y,
                      crtGeom_fwtrans(vec2( c.y, +a.x)).x)/crtGeom_aspect;

       return vec3((hi+lo)*crtGeom_aspect*0.5,max(hi.y-lo.y, hi.x-lo.x));
   }
}

// Calculate the influence of a scanline on the current pixel.
//
// 'distance' is the distance in texture coordinates from the current
// pixel to the scanline in question.
// 'color' is the colour of the scanline at the horizontal location of
// the current pixel.
vec4 crtGeom_scanlineWeights(float distance, vec4 color)
{
    // Limit beam width, not the radiance multiplied by that beam.
    color = min(color, vec4(1.0));
    // "wid" controls the width of the scanline beam, for each RGB
    // channel The "weights" lines basically specify the formula
    // that gives you the profile of the beam, i.e. the intensity as
    // a function of distance from the vertical center of the
    // scanline. In this case, it is gaussian if width=2, and
    // becomes nongaussian for larger widths. Ideally this should
    // be normalized so that the integral across the beam is
    // independent of its width. That is, for a narrower beam
    // "weights" should have a higher peak at the center of the
    // scanline than for a wider beam.
    #ifdef USEGAUSSIAN
        vec4 wid = 0.3 + 0.1 * pow(color, vec4(3.0));
        vec4 weights = vec4(distance / wid);

        return (crtGeom_registers.lum + 0.4) * exp(-weights * weights) / wid;
    #else
        vec4 wid = 2.0 + 2.0 * pow(color, vec4(4.0));
        vec4 weights = vec4(distance / crtGeom_registers.scanline_weight);

        return (crtGeom_registers.lum + 1.4) * exp(-pow(weights * inversesqrt(0.5 * wid), wid)) / (0.6 + 0.2 * wid);
    #endif
}

vec2 crtGeom_transform(vec2 coord)
{
    coord = (coord - vec2(0.5, 0.5))*crtGeom_aspect*crtGeom_stretch.z + crtGeom_stretch.xy;

    return (crtGeom_bkwtrans(coord) /
        vec2(crtGeom_registers.overscan_x / 100.0, crtGeom_registers.overscan_y / 100.0)/crtGeom_aspect + vec2(0.5, 0.5));
}

float crtGeom_corner(vec2 coord)
{
    coord = (coord - vec2(0.5)) * vec2(crtGeom_registers.overscan_x / 100.0, crtGeom_registers.overscan_y / 100.0) + vec2(0.5, 0.5);
    coord = min(coord, vec2(1.0) - coord) * crtGeom_aspect;
    vec2 cdist = vec2(crtGeom_registers.cornersize);
    coord = (cdist - min(coord, cdist));
    float dist = sqrt(dot(coord, coord));

    if(crtGeom_registers.vertical_scanlines < 0.5)
      return clamp((cdist.x - dist)*crtGeom_registers.cornersmooth, 0.0, 1.0);
    else
      return clamp((cdist.y - dist)*crtGeom_registers.cornersmooth, 0.0, 1.0);
}

// Masks adapted from cgwg's crt-geom-deluxe LUTs.
/* MIOS_MASK_SVG
<svg xmlns="http://www.w3.org/2000/svg" width="16" height="156" viewBox="0 0 16 156">
<svg id="mask-0" width="1" height="1" y="0">
<rect x="0" y="0" width="1" height="1" fill="#fff"/>
</svg>
<svg id="mask-1" width="2" height="1" y="6">
<rect x="0" y="0" width="1" height="1" fill="#f0f"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
</svg>
<svg id="mask-2" width="2" height="2" y="12">
<rect x="0" y="0" width="1" height="1" fill="#f0f"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
<rect x="0" y="1" width="1" height="1" fill="#0f0"/>
<rect x="1" y="1" width="1" height="1" fill="#f0f"/>
</svg>
<svg id="mask-3" width="4" height="3" y="18">
<rect x="0" y="0" width="1" height="1" fill="#f0f"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
<rect x="2" y="0" width="1" height="1" fill="#000"/>
<rect x="3" y="0" width="1" height="1" fill="#000"/>
<rect x="0" y="1" width="1" height="1" fill="#f0f"/>
<rect x="1" y="1" width="1" height="1" fill="#0f0"/>
<rect x="2" y="1" width="1" height="1" fill="#f0f"/>
<rect x="3" y="1" width="1" height="1" fill="#0f0"/>
<rect x="0" y="2" width="1" height="1" fill="#000"/>
<rect x="1" y="2" width="1" height="1" fill="#000"/>
<rect x="2" y="2" width="1" height="1" fill="#f0f"/>
<rect x="3" y="2" width="1" height="1" fill="#0f0"/>
</svg>
<svg id="mask-4" width="2" height="1" y="24">
<rect x="0" y="0" width="1" height="1" fill="#ff0"/>
<rect x="1" y="0" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-5" width="2" height="2" y="30">
<rect x="0" y="0" width="1" height="1" fill="#ff0"/>
<rect x="1" y="0" width="1" height="1" fill="#00f"/>
<rect x="0" y="1" width="1" height="1" fill="#00f"/>
<rect x="1" y="1" width="1" height="1" fill="#ff0"/>
</svg>
<svg id="mask-6" width="4" height="1" y="36">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
<rect x="2" y="0" width="1" height="1" fill="#00f"/>
<rect x="3" y="0" width="1" height="1" fill="#000"/>
</svg>
<svg id="mask-7" width="5" height="1" y="42">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#f0f"/>
<rect x="2" y="0" width="1" height="1" fill="#00f"/>
<rect x="3" y="0" width="1" height="1" fill="#0f0"/>
<rect x="4" y="0" width="1" height="1" fill="#0f0"/>
</svg>
<svg id="mask-8" width="7" height="1" y="48">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#f00"/>
<rect x="2" y="0" width="1" height="1" fill="#ff0"/>
<rect x="3" y="0" width="1" height="1" fill="#0f0"/>
<rect x="4" y="0" width="1" height="1" fill="#0ff"/>
<rect x="5" y="0" width="1" height="1" fill="#00f"/>
<rect x="6" y="0" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-9" width="4" height="1" y="54">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#ff0"/>
<rect x="2" y="0" width="1" height="1" fill="#0ff"/>
<rect x="3" y="0" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-10" width="4" height="1" y="60">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#f0f"/>
<rect x="2" y="0" width="1" height="1" fill="#0ff"/>
<rect x="3" y="0" width="1" height="1" fill="#0f0"/>
</svg>
<svg id="mask-11" width="4" height="2" y="66">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
<rect x="2" y="0" width="1" height="1" fill="#00f"/>
<rect x="3" y="0" width="1" height="1" fill="#000"/>
<rect x="0" y="1" width="1" height="1" fill="#00f"/>
<rect x="1" y="1" width="1" height="1" fill="#000"/>
<rect x="2" y="1" width="1" height="1" fill="#f00"/>
<rect x="3" y="1" width="1" height="1" fill="#0f0"/>
</svg>
<svg id="mask-12" width="4" height="2" y="72">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#ff0"/>
<rect x="2" y="0" width="1" height="1" fill="#0ff"/>
<rect x="3" y="0" width="1" height="1" fill="#00f"/>
<rect x="0" y="1" width="1" height="1" fill="#0ff"/>
<rect x="1" y="1" width="1" height="1" fill="#00f"/>
<rect x="2" y="1" width="1" height="1" fill="#f00"/>
<rect x="3" y="1" width="1" height="1" fill="#ff0"/>
</svg>
<svg id="mask-13" width="4" height="4" y="78">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#ff0"/>
<rect x="2" y="0" width="1" height="1" fill="#0ff"/>
<rect x="3" y="0" width="1" height="1" fill="#00f"/>
<rect x="0" y="1" width="1" height="1" fill="#f00"/>
<rect x="1" y="1" width="1" height="1" fill="#ff0"/>
<rect x="2" y="1" width="1" height="1" fill="#0ff"/>
<rect x="3" y="1" width="1" height="1" fill="#00f"/>
<rect x="0" y="2" width="1" height="1" fill="#0ff"/>
<rect x="1" y="2" width="1" height="1" fill="#00f"/>
<rect x="2" y="2" width="1" height="1" fill="#f00"/>
<rect x="3" y="2" width="1" height="1" fill="#ff0"/>
<rect x="0" y="3" width="1" height="1" fill="#0ff"/>
<rect x="1" y="3" width="1" height="1" fill="#00f"/>
<rect x="2" y="3" width="1" height="1" fill="#f00"/>
<rect x="3" y="3" width="1" height="1" fill="#ff0"/>
</svg>
<svg id="mask-14" width="6" height="3" y="84">
<rect x="0" y="0" width="1" height="1" fill="#f0f"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
<rect x="2" y="0" width="1" height="1" fill="#000"/>
<rect x="3" y="0" width="1" height="1" fill="#000"/>
<rect x="4" y="0" width="1" height="1" fill="#000"/>
<rect x="5" y="0" width="1" height="1" fill="#000"/>
<rect x="0" y="1" width="1" height="1" fill="#f0f"/>
<rect x="1" y="1" width="1" height="1" fill="#0f0"/>
<rect x="2" y="1" width="1" height="1" fill="#000"/>
<rect x="3" y="1" width="1" height="1" fill="#f0f"/>
<rect x="4" y="1" width="1" height="1" fill="#0f0"/>
<rect x="5" y="1" width="1" height="1" fill="#000"/>
<rect x="0" y="2" width="1" height="1" fill="#000"/>
<rect x="1" y="2" width="1" height="1" fill="#000"/>
<rect x="2" y="2" width="1" height="1" fill="#000"/>
<rect x="3" y="2" width="1" height="1" fill="#f0f"/>
<rect x="4" y="2" width="1" height="1" fill="#0f0"/>
<rect x="5" y="2" width="1" height="1" fill="#000"/>
</svg>
<svg id="mask-15" width="8" height="4" y="90">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#ff0"/>
<rect x="2" y="0" width="1" height="1" fill="#0ff"/>
<rect x="3" y="0" width="1" height="1" fill="#00f"/>
<rect x="4" y="0" width="1" height="1" fill="#f00"/>
<rect x="5" y="0" width="1" height="1" fill="#ff0"/>
<rect x="6" y="0" width="1" height="1" fill="#0ff"/>
<rect x="7" y="0" width="1" height="1" fill="#00f"/>
<rect x="0" y="1" width="1" height="1" fill="#f00"/>
<rect x="1" y="1" width="1" height="1" fill="#ff0"/>
<rect x="2" y="1" width="1" height="1" fill="#0ff"/>
<rect x="3" y="1" width="1" height="1" fill="#00f"/>
<rect x="4" y="1" width="1" height="1" fill="#000"/>
<rect x="5" y="1" width="1" height="1" fill="#000"/>
<rect x="6" y="1" width="1" height="1" fill="#000"/>
<rect x="7" y="1" width="1" height="1" fill="#000"/>
<rect x="0" y="2" width="1" height="1" fill="#f00"/>
<rect x="1" y="2" width="1" height="1" fill="#ff0"/>
<rect x="2" y="2" width="1" height="1" fill="#0ff"/>
<rect x="3" y="2" width="1" height="1" fill="#00f"/>
<rect x="4" y="2" width="1" height="1" fill="#f00"/>
<rect x="5" y="2" width="1" height="1" fill="#ff0"/>
<rect x="6" y="2" width="1" height="1" fill="#0ff"/>
<rect x="7" y="2" width="1" height="1" fill="#00f"/>
<rect x="0" y="3" width="1" height="1" fill="#000"/>
<rect x="1" y="3" width="1" height="1" fill="#000"/>
<rect x="2" y="3" width="1" height="1" fill="#000"/>
<rect x="3" y="3" width="1" height="1" fill="#000"/>
<rect x="4" y="3" width="1" height="1" fill="#f00"/>
<rect x="5" y="3" width="1" height="1" fill="#ff0"/>
<rect x="6" y="3" width="1" height="1" fill="#0ff"/>
<rect x="7" y="3" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-16" width="4" height="3" y="96">
<rect x="0" y="0" width="1" height="1" fill="#ff0"/>
<rect x="1" y="0" width="1" height="1" fill="#00f"/>
<rect x="2" y="0" width="1" height="1" fill="#000"/>
<rect x="3" y="0" width="1" height="1" fill="#000"/>
<rect x="0" y="1" width="1" height="1" fill="#ff0"/>
<rect x="1" y="1" width="1" height="1" fill="#00f"/>
<rect x="2" y="1" width="1" height="1" fill="#ff0"/>
<rect x="3" y="1" width="1" height="1" fill="#00f"/>
<rect x="0" y="2" width="1" height="1" fill="#000"/>
<rect x="1" y="2" width="1" height="1" fill="#000"/>
<rect x="2" y="2" width="1" height="1" fill="#ff0"/>
<rect x="3" y="2" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-17" width="10" height="4" y="102">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#f0f"/>
<rect x="2" y="0" width="1" height="1" fill="#00f"/>
<rect x="3" y="0" width="1" height="1" fill="#0f0"/>
<rect x="4" y="0" width="1" height="1" fill="#0f0"/>
<rect x="5" y="0" width="1" height="1" fill="#f00"/>
<rect x="6" y="0" width="1" height="1" fill="#f0f"/>
<rect x="7" y="0" width="1" height="1" fill="#00f"/>
<rect x="8" y="0" width="1" height="1" fill="#0f0"/>
<rect x="9" y="0" width="1" height="1" fill="#0f0"/>
<rect x="0" y="1" width="1" height="1" fill="#000"/>
<rect x="1" y="1" width="1" height="1" fill="#00f"/>
<rect x="2" y="1" width="1" height="1" fill="#00f"/>
<rect x="3" y="1" width="1" height="1" fill="#0f0"/>
<rect x="4" y="1" width="1" height="1" fill="#0f0"/>
<rect x="5" y="1" width="1" height="1" fill="#f00"/>
<rect x="6" y="1" width="1" height="1" fill="#f00"/>
<rect x="7" y="1" width="1" height="1" fill="#000"/>
<rect x="8" y="1" width="1" height="1" fill="#000"/>
<rect x="9" y="1" width="1" height="1" fill="#000"/>
<rect x="0" y="2" width="1" height="1" fill="#f00"/>
<rect x="1" y="2" width="1" height="1" fill="#f0f"/>
<rect x="2" y="2" width="1" height="1" fill="#00f"/>
<rect x="3" y="2" width="1" height="1" fill="#0f0"/>
<rect x="4" y="2" width="1" height="1" fill="#0f0"/>
<rect x="5" y="2" width="1" height="1" fill="#f00"/>
<rect x="6" y="2" width="1" height="1" fill="#f0f"/>
<rect x="7" y="2" width="1" height="1" fill="#00f"/>
<rect x="8" y="2" width="1" height="1" fill="#0f0"/>
<rect x="9" y="2" width="1" height="1" fill="#0f0"/>
<rect x="0" y="3" width="1" height="1" fill="#f00"/>
<rect x="1" y="3" width="1" height="1" fill="#f00"/>
<rect x="2" y="3" width="1" height="1" fill="#000"/>
<rect x="3" y="3" width="1" height="1" fill="#000"/>
<rect x="4" y="3" width="1" height="1" fill="#000"/>
<rect x="5" y="3" width="1" height="1" fill="#000"/>
<rect x="6" y="3" width="1" height="1" fill="#00f"/>
<rect x="7" y="3" width="1" height="1" fill="#00f"/>
<rect x="8" y="3" width="1" height="1" fill="#0f0"/>
<rect x="9" y="3" width="1" height="1" fill="#0f0"/>
</svg>
<svg id="mask-18" width="10" height="4" y="108">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#ff0"/>
<rect x="2" y="0" width="1" height="1" fill="#0f0"/>
<rect x="3" y="0" width="1" height="1" fill="#00f"/>
<rect x="4" y="0" width="1" height="1" fill="#00f"/>
<rect x="5" y="0" width="1" height="1" fill="#f00"/>
<rect x="6" y="0" width="1" height="1" fill="#ff0"/>
<rect x="7" y="0" width="1" height="1" fill="#0f0"/>
<rect x="8" y="0" width="1" height="1" fill="#00f"/>
<rect x="9" y="0" width="1" height="1" fill="#00f"/>
<rect x="0" y="1" width="1" height="1" fill="#000"/>
<rect x="1" y="1" width="1" height="1" fill="#0f0"/>
<rect x="2" y="1" width="1" height="1" fill="#0f0"/>
<rect x="3" y="1" width="1" height="1" fill="#00f"/>
<rect x="4" y="1" width="1" height="1" fill="#00f"/>
<rect x="5" y="1" width="1" height="1" fill="#f00"/>
<rect x="6" y="1" width="1" height="1" fill="#f00"/>
<rect x="7" y="1" width="1" height="1" fill="#000"/>
<rect x="8" y="1" width="1" height="1" fill="#000"/>
<rect x="9" y="1" width="1" height="1" fill="#000"/>
<rect x="0" y="2" width="1" height="1" fill="#f00"/>
<rect x="1" y="2" width="1" height="1" fill="#ff0"/>
<rect x="2" y="2" width="1" height="1" fill="#0f0"/>
<rect x="3" y="2" width="1" height="1" fill="#00f"/>
<rect x="4" y="2" width="1" height="1" fill="#00f"/>
<rect x="5" y="2" width="1" height="1" fill="#f00"/>
<rect x="6" y="2" width="1" height="1" fill="#ff0"/>
<rect x="7" y="2" width="1" height="1" fill="#0f0"/>
<rect x="8" y="2" width="1" height="1" fill="#00f"/>
<rect x="9" y="2" width="1" height="1" fill="#00f"/>
<rect x="0" y="3" width="1" height="1" fill="#f00"/>
<rect x="1" y="3" width="1" height="1" fill="#f00"/>
<rect x="2" y="3" width="1" height="1" fill="#000"/>
<rect x="3" y="3" width="1" height="1" fill="#000"/>
<rect x="4" y="3" width="1" height="1" fill="#000"/>
<rect x="5" y="3" width="1" height="1" fill="#000"/>
<rect x="6" y="3" width="1" height="1" fill="#0f0"/>
<rect x="7" y="3" width="1" height="1" fill="#0f0"/>
<rect x="8" y="3" width="1" height="1" fill="#00f"/>
<rect x="9" y="3" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-19" width="14" height="6" y="114">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#f00"/>
<rect x="2" y="0" width="1" height="1" fill="#ff0"/>
<rect x="3" y="0" width="1" height="1" fill="#0f0"/>
<rect x="4" y="0" width="1" height="1" fill="#0ff"/>
<rect x="5" y="0" width="1" height="1" fill="#00f"/>
<rect x="6" y="0" width="1" height="1" fill="#00f"/>
<rect x="7" y="0" width="1" height="1" fill="#f00"/>
<rect x="8" y="0" width="1" height="1" fill="#f00"/>
<rect x="9" y="0" width="1" height="1" fill="#ff0"/>
<rect x="10" y="0" width="1" height="1" fill="#0f0"/>
<rect x="11" y="0" width="1" height="1" fill="#0ff"/>
<rect x="12" y="0" width="1" height="1" fill="#00f"/>
<rect x="13" y="0" width="1" height="1" fill="#00f"/>
<rect x="0" y="1" width="1" height="1" fill="#f00"/>
<rect x="1" y="1" width="1" height="1" fill="#f00"/>
<rect x="2" y="1" width="1" height="1" fill="#ff0"/>
<rect x="3" y="1" width="1" height="1" fill="#0f0"/>
<rect x="4" y="1" width="1" height="1" fill="#0ff"/>
<rect x="5" y="1" width="1" height="1" fill="#00f"/>
<rect x="6" y="1" width="1" height="1" fill="#00f"/>
<rect x="7" y="1" width="1" height="1" fill="#f00"/>
<rect x="8" y="1" width="1" height="1" fill="#f00"/>
<rect x="9" y="1" width="1" height="1" fill="#ff0"/>
<rect x="10" y="1" width="1" height="1" fill="#0f0"/>
<rect x="11" y="1" width="1" height="1" fill="#0ff"/>
<rect x="12" y="1" width="1" height="1" fill="#00f"/>
<rect x="13" y="1" width="1" height="1" fill="#00f"/>
<rect x="0" y="2" width="1" height="1" fill="#f00"/>
<rect x="1" y="2" width="1" height="1" fill="#f00"/>
<rect x="2" y="2" width="1" height="1" fill="#ff0"/>
<rect x="3" y="2" width="1" height="1" fill="#0f0"/>
<rect x="4" y="2" width="1" height="1" fill="#0ff"/>
<rect x="5" y="2" width="1" height="1" fill="#00f"/>
<rect x="6" y="2" width="1" height="1" fill="#00f"/>
<rect x="7" y="2" width="1" height="1" fill="#000"/>
<rect x="8" y="2" width="1" height="1" fill="#000"/>
<rect x="9" y="2" width="1" height="1" fill="#000"/>
<rect x="10" y="2" width="1" height="1" fill="#000"/>
<rect x="11" y="2" width="1" height="1" fill="#000"/>
<rect x="12" y="2" width="1" height="1" fill="#000"/>
<rect x="13" y="2" width="1" height="1" fill="#000"/>
<rect x="0" y="3" width="1" height="1" fill="#f00"/>
<rect x="1" y="3" width="1" height="1" fill="#f00"/>
<rect x="2" y="3" width="1" height="1" fill="#ff0"/>
<rect x="3" y="3" width="1" height="1" fill="#0f0"/>
<rect x="4" y="3" width="1" height="1" fill="#0ff"/>
<rect x="5" y="3" width="1" height="1" fill="#00f"/>
<rect x="6" y="3" width="1" height="1" fill="#00f"/>
<rect x="7" y="3" width="1" height="1" fill="#f00"/>
<rect x="8" y="3" width="1" height="1" fill="#f00"/>
<rect x="9" y="3" width="1" height="1" fill="#ff0"/>
<rect x="10" y="3" width="1" height="1" fill="#0f0"/>
<rect x="11" y="3" width="1" height="1" fill="#0ff"/>
<rect x="12" y="3" width="1" height="1" fill="#00f"/>
<rect x="13" y="3" width="1" height="1" fill="#00f"/>
<rect x="0" y="4" width="1" height="1" fill="#f00"/>
<rect x="1" y="4" width="1" height="1" fill="#f00"/>
<rect x="2" y="4" width="1" height="1" fill="#ff0"/>
<rect x="3" y="4" width="1" height="1" fill="#0f0"/>
<rect x="4" y="4" width="1" height="1" fill="#0ff"/>
<rect x="5" y="4" width="1" height="1" fill="#00f"/>
<rect x="6" y="4" width="1" height="1" fill="#00f"/>
<rect x="7" y="4" width="1" height="1" fill="#f00"/>
<rect x="8" y="4" width="1" height="1" fill="#f00"/>
<rect x="9" y="4" width="1" height="1" fill="#ff0"/>
<rect x="10" y="4" width="1" height="1" fill="#0f0"/>
<rect x="11" y="4" width="1" height="1" fill="#0ff"/>
<rect x="12" y="4" width="1" height="1" fill="#00f"/>
<rect x="13" y="4" width="1" height="1" fill="#00f"/>
<rect x="0" y="5" width="1" height="1" fill="#000"/>
<rect x="1" y="5" width="1" height="1" fill="#000"/>
<rect x="2" y="5" width="1" height="1" fill="#000"/>
<rect x="3" y="5" width="1" height="1" fill="#000"/>
<rect x="4" y="5" width="1" height="1" fill="#000"/>
<rect x="5" y="5" width="1" height="1" fill="#000"/>
<rect x="6" y="5" width="1" height="1" fill="#000"/>
<rect x="7" y="5" width="1" height="1" fill="#000"/>
<rect x="8" y="5" width="1" height="1" fill="#f00"/>
<rect x="9" y="5" width="1" height="1" fill="#f00"/>
<rect x="10" y="5" width="1" height="1" fill="#ff0"/>
<rect x="11" y="5" width="1" height="1" fill="#0f0"/>
<rect x="12" y="5" width="1" height="1" fill="#0ff"/>
<rect x="13" y="5" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-20" width="4" height="4" y="120">
<rect x="0" y="0" width="1" height="1" fill="#0f0"/>
<rect x="1" y="0" width="1" height="1" fill="#f0f"/>
<rect x="2" y="0" width="1" height="1" fill="#0f0"/>
<rect x="3" y="0" width="1" height="1" fill="#f0f"/>
<rect x="0" y="1" width="1" height="1" fill="#000"/>
<rect x="1" y="1" width="1" height="1" fill="#00f"/>
<rect x="2" y="1" width="1" height="1" fill="#0f0"/>
<rect x="3" y="1" width="1" height="1" fill="#f00"/>
<rect x="0" y="2" width="1" height="1" fill="#0f0"/>
<rect x="1" y="2" width="1" height="1" fill="#f0f"/>
<rect x="2" y="2" width="1" height="1" fill="#0f0"/>
<rect x="3" y="2" width="1" height="1" fill="#f0f"/>
<rect x="0" y="3" width="1" height="1" fill="#0f0"/>
<rect x="1" y="3" width="1" height="1" fill="#f00"/>
<rect x="2" y="3" width="1" height="1" fill="#000"/>
<rect x="3" y="3" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-21" width="8" height="4" y="126">
<rect x="0" y="0" width="1" height="1" fill="#f00"/>
<rect x="1" y="0" width="1" height="1" fill="#0f0"/>
<rect x="2" y="0" width="1" height="1" fill="#00f"/>
<rect x="3" y="0" width="1" height="1" fill="#000"/>
<rect x="4" y="0" width="1" height="1" fill="#f00"/>
<rect x="5" y="0" width="1" height="1" fill="#0f0"/>
<rect x="6" y="0" width="1" height="1" fill="#00f"/>
<rect x="7" y="0" width="1" height="1" fill="#000"/>
<rect x="0" y="1" width="1" height="1" fill="#f00"/>
<rect x="1" y="1" width="1" height="1" fill="#0f0"/>
<rect x="2" y="1" width="1" height="1" fill="#00f"/>
<rect x="3" y="1" width="1" height="1" fill="#000"/>
<rect x="4" y="1" width="1" height="1" fill="#000"/>
<rect x="5" y="1" width="1" height="1" fill="#000"/>
<rect x="6" y="1" width="1" height="1" fill="#000"/>
<rect x="7" y="1" width="1" height="1" fill="#000"/>
<rect x="0" y="2" width="1" height="1" fill="#f00"/>
<rect x="1" y="2" width="1" height="1" fill="#0f0"/>
<rect x="2" y="2" width="1" height="1" fill="#00f"/>
<rect x="3" y="2" width="1" height="1" fill="#000"/>
<rect x="4" y="2" width="1" height="1" fill="#f00"/>
<rect x="5" y="2" width="1" height="1" fill="#0f0"/>
<rect x="6" y="2" width="1" height="1" fill="#00f"/>
<rect x="7" y="2" width="1" height="1" fill="#000"/>
<rect x="0" y="3" width="1" height="1" fill="#000"/>
<rect x="1" y="3" width="1" height="1" fill="#000"/>
<rect x="2" y="3" width="1" height="1" fill="#000"/>
<rect x="3" y="3" width="1" height="1" fill="#000"/>
<rect x="4" y="3" width="1" height="1" fill="#f00"/>
<rect x="5" y="3" width="1" height="1" fill="#0f0"/>
<rect x="6" y="3" width="1" height="1" fill="#00f"/>
<rect x="7" y="3" width="1" height="1" fill="#000"/>
</svg>
<svg id="mask-22" width="3" height="1" y="132">
<rect x="0" y="0" width="1" height="1" fill="#000"/>
<rect x="1" y="0" width="1" height="1" fill="#fff"/>
<rect x="2" y="0" width="1" height="1" fill="#fff"/>
</svg>
<svg id="mask-23" width="4" height="1" y="138">
<rect x="0" y="0" width="1" height="1" fill="#000"/>
<rect x="1" y="0" width="1" height="1" fill="#000"/>
<rect x="2" y="0" width="1" height="1" fill="#fff"/>
<rect x="3" y="0" width="1" height="1" fill="#fff"/>
</svg>
<svg id="mask-24" width="10" height="6" y="144">
<rect x="0" y="0" width="1" height="1" fill="#0f0"/>
<rect x="1" y="0" width="1" height="1" fill="#0ff"/>
<rect x="2" y="0" width="1" height="1" fill="#00f"/>
<rect x="3" y="0" width="1" height="1" fill="#00f"/>
<rect x="4" y="0" width="1" height="1" fill="#00f"/>
<rect x="5" y="0" width="1" height="1" fill="#f00"/>
<rect x="6" y="0" width="1" height="1" fill="#f00"/>
<rect x="7" y="0" width="1" height="1" fill="#f00"/>
<rect x="8" y="0" width="1" height="1" fill="#ff0"/>
<rect x="9" y="0" width="1" height="1" fill="#0f0"/>
<rect x="0" y="1" width="1" height="1" fill="#0f0"/>
<rect x="1" y="1" width="1" height="1" fill="#0ff"/>
<rect x="2" y="1" width="1" height="1" fill="#00f"/>
<rect x="3" y="1" width="1" height="1" fill="#00f"/>
<rect x="4" y="1" width="1" height="1" fill="#00f"/>
<rect x="5" y="1" width="1" height="1" fill="#f00"/>
<rect x="6" y="1" width="1" height="1" fill="#f00"/>
<rect x="7" y="1" width="1" height="1" fill="#f00"/>
<rect x="8" y="1" width="1" height="1" fill="#ff0"/>
<rect x="9" y="1" width="1" height="1" fill="#0f0"/>
<rect x="0" y="2" width="1" height="1" fill="#0f0"/>
<rect x="1" y="2" width="1" height="1" fill="#0ff"/>
<rect x="2" y="2" width="1" height="1" fill="#00f"/>
<rect x="3" y="2" width="1" height="1" fill="#00f"/>
<rect x="4" y="2" width="1" height="1" fill="#00f"/>
<rect x="5" y="2" width="1" height="1" fill="#f00"/>
<rect x="6" y="2" width="1" height="1" fill="#f00"/>
<rect x="7" y="2" width="1" height="1" fill="#f00"/>
<rect x="8" y="2" width="1" height="1" fill="#ff0"/>
<rect x="9" y="2" width="1" height="1" fill="#0f0"/>
<rect x="0" y="3" width="1" height="1" fill="#f00"/>
<rect x="1" y="3" width="1" height="1" fill="#f00"/>
<rect x="2" y="3" width="1" height="1" fill="#f00"/>
<rect x="3" y="3" width="1" height="1" fill="#ff0"/>
<rect x="4" y="3" width="1" height="1" fill="#0f0"/>
<rect x="5" y="3" width="1" height="1" fill="#0f0"/>
<rect x="6" y="3" width="1" height="1" fill="#0ff"/>
<rect x="7" y="3" width="1" height="1" fill="#00f"/>
<rect x="8" y="3" width="1" height="1" fill="#00f"/>
<rect x="9" y="3" width="1" height="1" fill="#00f"/>
<rect x="0" y="4" width="1" height="1" fill="#f00"/>
<rect x="1" y="4" width="1" height="1" fill="#f00"/>
<rect x="2" y="4" width="1" height="1" fill="#f00"/>
<rect x="3" y="4" width="1" height="1" fill="#ff0"/>
<rect x="4" y="4" width="1" height="1" fill="#0f0"/>
<rect x="5" y="4" width="1" height="1" fill="#0f0"/>
<rect x="6" y="4" width="1" height="1" fill="#0ff"/>
<rect x="7" y="4" width="1" height="1" fill="#00f"/>
<rect x="8" y="4" width="1" height="1" fill="#00f"/>
<rect x="9" y="4" width="1" height="1" fill="#00f"/>
<rect x="0" y="5" width="1" height="1" fill="#f00"/>
<rect x="1" y="5" width="1" height="1" fill="#f00"/>
<rect x="2" y="5" width="1" height="1" fill="#f00"/>
<rect x="3" y="5" width="1" height="1" fill="#ff0"/>
<rect x="4" y="5" width="1" height="1" fill="#0f0"/>
<rect x="5" y="5" width="1" height="1" fill="#0f0"/>
<rect x="6" y="5" width="1" height="1" fill="#0ff"/>
<rect x="7" y="5" width="1" height="1" fill="#00f"/>
<rect x="8" y="5" width="1" height="1" fill="#00f"/>
<rect x="9" y="5" width="1" height="1" fill="#00f"/>
</svg>
<svg id="mask-25" width="2" height="1" y="150">
<rect x="0" y="0" width="1" height="1" fill="#000"/>
<rect x="1" y="0" width="1" height="1" fill="#fff"/>
</svg>
</svg>
*/
// Integral of a repeating unit interval, including fractional and negative edges.
float miosSVGArea(float coord, float widthPx, float period, float startPx) {
    float w = max(widthPx, 0.001);
    vec2 edge = mod(coord - startPx, period) + vec2(-0.5, 0.5) * w;
    vec2 integral = floor(edge / period) + min(mod(edge, period), vec2(1.0));
    return clamp((integral.y - integral.x) / w, 0.0, 1.0);
}
vec3 miosSVGMask(vec2 cell, vec2 footprint, int layoutId, out float bright) {
    // MIOS_MASK_BEGIN
    if (layoutId == 0) {
        bright = 3.0 / 3.0;
        float x0 = 1.0;
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(1.0, 1.0, 1.0) * (x0*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 1) {
        bright = 3.0 / 6.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 2.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 2.0, 1.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y0);
        mask += vec3(1.0, 0.0, 1.0) * (x0*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 2) {
        bright = 6.0 / 12.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 2.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 2.0, 1.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 2.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 2.0, 1.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 1.0, 0.0) * (x0*y1 + x1*y0);
        mask += vec3(1.0, 0.0, 1.0) * (x0*y0 + x1*y1);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 3) {
        bright = 12.0 / 36.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 3.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 3.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 3.0, 2.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y0 + x1*y1 + x3*y1 + x3*y2);
        mask += vec3(1.0, 0.0, 1.0) * (x0*y0 + x0*y1 + x2*y1 + x2*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 4) {
        bright = 3.0 / 6.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 2.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 2.0, 1.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x1*y0);
        mask += vec3(1.0, 1.0, 0.0) * (x0*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 5) {
        bright = 6.0 / 12.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 2.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 2.0, 1.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 2.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 2.0, 1.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x0*y1 + x1*y0);
        mask += vec3(1.0, 1.0, 0.0) * (x0*y0 + x1*y1);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 6) {
        bright = 3.0 / 12.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x2*y0);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y0);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 7) {
        bright = 6.0 / 15.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 5.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 5.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 5.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 5.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 5.0, 4.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x2*y0);
        mask += vec3(0.0, 1.0, 0.0) * (x3*y0 + x4*y0);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0);
        mask += vec3(1.0, 0.0, 1.0) * (x1*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 8) {
        bright = 9.0 / 21.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 7.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 7.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 7.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 7.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 7.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 7.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 7.0, 6.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x5*y0 + x6*y0);
        mask += vec3(0.0, 1.0, 0.0) * (x3*y0);
        mask += vec3(0.0, 1.0, 1.0) * (x4*y0);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x1*y0);
        mask += vec3(1.0, 1.0, 0.0) * (x2*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 9) {
        bright = 6.0 / 12.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x3*y0);
        mask += vec3(0.0, 1.0, 1.0) * (x2*y0);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0);
        mask += vec3(1.0, 1.0, 0.0) * (x1*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 10) {
        bright = 6.0 / 12.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 1.0, 0.0) * (x3*y0);
        mask += vec3(0.0, 1.0, 1.0) * (x2*y0);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0);
        mask += vec3(1.0, 0.0, 1.0) * (x1*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 11) {
        bright = 6.0 / 24.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 2.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 2.0, 1.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x0*y1 + x2*y0);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y0 + x3*y1);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x2*y1);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 12) {
        bright = 12.0 / 24.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 2.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 2.0, 1.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x1*y1 + x3*y0);
        mask += vec3(0.0, 1.0, 1.0) * (x0*y1 + x2*y0);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x2*y1);
        mask += vec3(1.0, 1.0, 0.0) * (x1*y0 + x3*y1);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 13) {
        bright = 24.0 / 48.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 4.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 4.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 4.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 4.0, 3.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x1*y2 + x1*y3 + x3*y0 + x3*y1);
        mask += vec3(0.0, 1.0, 1.0) * (x0*y2 + x0*y3 + x2*y0 + x2*y1);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x0*y1 + x2*y2 + x2*y3);
        mask += vec3(1.0, 1.0, 0.0) * (x1*y0 + x1*y1 + x3*y2 + x3*y3);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 14) {
        bright = 12.0 / 54.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 6.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 6.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 6.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 6.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 6.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 6.0, 5.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 3.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 3.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 3.0, 2.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y0 + x1*y1 + x4*y1 + x4*y2);
        mask += vec3(1.0, 0.0, 1.0) * (x0*y0 + x0*y1 + x3*y1 + x3*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 15) {
        bright = 36.0 / 96.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 8.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 8.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 8.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 8.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 8.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 8.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 8.0, 6.0);
        float x7 = miosSVGArea(cell.x, footprint.x, 8.0, 7.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 4.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 4.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 4.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 4.0, 3.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x3*y0 + x3*y1 + x3*y2 + x7*y0 + x7*y2 + x7*y3);
        mask += vec3(0.0, 1.0, 1.0) * (x2*y0 + x2*y1 + x2*y2 + x6*y0 + x6*y2 + x6*y3);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x0*y1 + x0*y2 + x4*y0 + x4*y2 + x4*y3);
        mask += vec3(1.0, 1.0, 0.0) * (x1*y0 + x1*y1 + x1*y2 + x5*y0 + x5*y2 + x5*y3);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 16) {
        bright = 12.0 / 36.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 3.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 3.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 3.0, 2.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x1*y0 + x1*y1 + x3*y1 + x3*y2);
        mask += vec3(1.0, 1.0, 0.0) * (x0*y0 + x0*y1 + x2*y1 + x2*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 17) {
        bright = 36.0 / 120.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 10.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 10.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 10.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 10.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 10.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 10.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 10.0, 6.0);
        float x7 = miosSVGArea(cell.x, footprint.x, 10.0, 7.0);
        float x8 = miosSVGArea(cell.x, footprint.x, 10.0, 8.0);
        float x9 = miosSVGArea(cell.x, footprint.x, 10.0, 9.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 4.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 4.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 4.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 4.0, 3.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x1*y1 + x2*y0 + x2*y1 + x2*y2 + x6*y3 + x7*y0 + x7*y2 + x7*y3);
        mask += vec3(0.0, 1.0, 0.0) * (x3*y0 + x3*y1 + x3*y2 + x4*y0 + x4*y1 + x4*y2 + x8*y0 + x8*y2 + x8*y3 + x9*y0 + x9*y2 + x9*y3);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x0*y2 + x0*y3 + x1*y3 + x5*y0 + x5*y1 + x5*y2 + x6*y1);
        mask += vec3(1.0, 0.0, 1.0) * (x1*y0 + x1*y2 + x6*y0 + x6*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 18) {
        bright = 36.0 / 120.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 10.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 10.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 10.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 10.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 10.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 10.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 10.0, 6.0);
        float x7 = miosSVGArea(cell.x, footprint.x, 10.0, 7.0);
        float x8 = miosSVGArea(cell.x, footprint.x, 10.0, 8.0);
        float x9 = miosSVGArea(cell.x, footprint.x, 10.0, 9.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 4.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 4.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 4.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 4.0, 3.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x3*y0 + x3*y1 + x3*y2 + x4*y0 + x4*y1 + x4*y2 + x8*y0 + x8*y2 + x8*y3 + x9*y0 + x9*y2 + x9*y3);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y1 + x2*y0 + x2*y1 + x2*y2 + x6*y3 + x7*y0 + x7*y2 + x7*y3);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x0*y2 + x0*y3 + x1*y3 + x5*y0 + x5*y1 + x5*y2 + x6*y1);
        mask += vec3(1.0, 1.0, 0.0) * (x1*y0 + x1*y2 + x6*y0 + x6*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 19) {
        bright = 89.0 / 252.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 14.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 14.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 14.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 14.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 14.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 14.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 14.0, 6.0);
        float x7 = miosSVGArea(cell.x, footprint.x, 14.0, 7.0);
        float x8 = miosSVGArea(cell.x, footprint.x, 14.0, 8.0);
        float x9 = miosSVGArea(cell.x, footprint.x, 14.0, 9.0);
        float x10 = miosSVGArea(cell.x, footprint.x, 14.0, 10.0);
        float x11 = miosSVGArea(cell.x, footprint.x, 14.0, 11.0);
        float x12 = miosSVGArea(cell.x, footprint.x, 14.0, 12.0);
        float x13 = miosSVGArea(cell.x, footprint.x, 14.0, 13.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 6.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 6.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 6.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 6.0, 3.0);
        float y4 = miosSVGArea(cell.y, footprint.y, 6.0, 4.0);
        float y5 = miosSVGArea(cell.y, footprint.y, 6.0, 5.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x5*y0 + x5*y1 + x5*y2 + x5*y3 + x5*y4 + x6*y0 + x6*y1 + x6*y2 + x6*y3 + x6*y4 + x12*y0 + x12*y1 + x12*y3 + x12*y4 + x13*y0 + x13*y1 + x13*y3 + x13*y4 + x13*y5);
        mask += vec3(0.0, 1.0, 0.0) * (x3*y0 + x3*y1 + x3*y2 + x3*y3 + x3*y4 + x10*y0 + x10*y1 + x10*y3 + x10*y4 + x11*y5);
        mask += vec3(0.0, 1.0, 1.0) * (x4*y0 + x4*y1 + x4*y2 + x4*y3 + x4*y4 + x11*y0 + x11*y1 + x11*y3 + x11*y4 + x12*y5);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x0*y1 + x0*y2 + x0*y3 + x0*y4 + x1*y0 + x1*y1 + x1*y2 + x1*y3 + x1*y4 + x7*y0 + x7*y1 + x7*y3 + x7*y4 + x8*y0 + x8*y1 + x8*y3 + x8*y4 + x8*y5 + x9*y5);
        mask += vec3(1.0, 1.0, 0.0) * (x2*y0 + x2*y1 + x2*y2 + x2*y3 + x2*y4 + x9*y0 + x9*y1 + x9*y3 + x9*y4 + x10*y5);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 20) {
        bright = 18.0 / 48.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 4.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 4.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 4.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 4.0, 3.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x1*y1 + x3*y3);
        mask += vec3(0.0, 1.0, 0.0) * (x0*y0 + x0*y2 + x0*y3 + x2*y0 + x2*y1 + x2*y2);
        mask += vec3(1.0, 0.0, 0.0) * (x1*y3 + x3*y1);
        mask += vec3(1.0, 0.0, 1.0) * (x1*y0 + x1*y2 + x3*y0 + x3*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 21) {
        bright = 18.0 / 96.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 8.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 8.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 8.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 8.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 8.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 8.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 8.0, 6.0);
        float x7 = miosSVGArea(cell.x, footprint.x, 8.0, 7.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 4.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 4.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 4.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 4.0, 3.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x2*y0 + x2*y1 + x2*y2 + x6*y0 + x6*y2 + x6*y3);
        mask += vec3(0.0, 1.0, 0.0) * (x1*y0 + x1*y1 + x1*y2 + x5*y0 + x5*y2 + x5*y3);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y0 + x0*y1 + x0*y2 + x4*y0 + x4*y2 + x4*y3);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 22) {
        bright = 6.0 / 9.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 3.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 3.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 3.0, 2.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(1.0, 1.0, 1.0) * (x1*y0 + x2*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 23) {
        bright = 6.0 / 12.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 4.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 4.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 4.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 4.0, 3.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(1.0, 1.0, 1.0) * (x2*y0 + x3*y0);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 24) {
        bright = 72.0 / 180.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 10.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 10.0, 1.0);
        float x2 = miosSVGArea(cell.x, footprint.x, 10.0, 2.0);
        float x3 = miosSVGArea(cell.x, footprint.x, 10.0, 3.0);
        float x4 = miosSVGArea(cell.x, footprint.x, 10.0, 4.0);
        float x5 = miosSVGArea(cell.x, footprint.x, 10.0, 5.0);
        float x6 = miosSVGArea(cell.x, footprint.x, 10.0, 6.0);
        float x7 = miosSVGArea(cell.x, footprint.x, 10.0, 7.0);
        float x8 = miosSVGArea(cell.x, footprint.x, 10.0, 8.0);
        float x9 = miosSVGArea(cell.x, footprint.x, 10.0, 9.0);
        float y0 = miosSVGArea(cell.y, footprint.y, 6.0, 0.0);
        float y1 = miosSVGArea(cell.y, footprint.y, 6.0, 1.0);
        float y2 = miosSVGArea(cell.y, footprint.y, 6.0, 2.0);
        float y3 = miosSVGArea(cell.y, footprint.y, 6.0, 3.0);
        float y4 = miosSVGArea(cell.y, footprint.y, 6.0, 4.0);
        float y5 = miosSVGArea(cell.y, footprint.y, 6.0, 5.0);
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 0.0, 1.0) * (x2*y0 + x2*y1 + x2*y2 + x3*y0 + x3*y1 + x3*y2 + x4*y0 + x4*y1 + x4*y2 + x7*y3 + x7*y4 + x7*y5 + x8*y3 + x8*y4 + x8*y5 + x9*y3 + x9*y4 + x9*y5);
        mask += vec3(0.0, 1.0, 0.0) * (x0*y0 + x0*y1 + x0*y2 + x4*y3 + x4*y4 + x4*y5 + x5*y3 + x5*y4 + x5*y5 + x9*y0 + x9*y1 + x9*y2);
        mask += vec3(0.0, 1.0, 1.0) * (x1*y0 + x1*y1 + x1*y2 + x6*y3 + x6*y4 + x6*y5);
        mask += vec3(1.0, 0.0, 0.0) * (x0*y3 + x0*y4 + x0*y5 + x1*y3 + x1*y4 + x1*y5 + x2*y3 + x2*y4 + x2*y5 + x5*y0 + x5*y1 + x5*y2 + x6*y0 + x6*y1 + x6*y2 + x7*y0 + x7*y1 + x7*y2);
        mask += vec3(1.0, 1.0, 0.0) * (x3*y3 + x3*y4 + x3*y5 + x8*y0 + x8*y1 + x8*y2);
        return clamp(mask, 0.0, 1.0);
    }
    if (layoutId == 25) {
        bright = 3.0 / 6.0;
        float x0 = miosSVGArea(cell.x, footprint.x, 2.0, 0.0);
        float x1 = miosSVGArea(cell.x, footprint.x, 2.0, 1.0);
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(1.0, 1.0, 1.0) * (x1*y0);
        return clamp(mask, 0.0, 1.0);
    }
    // MIOS_MASK_END
    bright = 1.0;
    return vec3(1.0);
}

vec4 miosCRTGeomFragment()
{
    // Here's a helpful diagram to keep in mind while trying to
    // understand the code:
    //
    //  |      |      |      |      |
    // -------------------------------
    //  |      |      |      |      |
    //  |  01  |  11  |  21  |  31  | <-- current scanline
    //  |      | @    |      |      |
    // -------------------------------
    //  |      |      |      |      |
    //  |  02  |  12  |  22  |  32  | <-- next scanline
    //  |      |      |      |      |
    // -------------------------------
    //  |      |      |      |      |
    //
    // Each character-cell represents a pixel on the output
    // surface, "@" represents the current pixel (always somewhere
    // in the bottom half of the current scan-line, or the top-half
    // of the next scanline). The grid of lines represents the
    // edges of the texels of the underlying texture.

    // Texture coordinates of the texel containing the active pixel.
	vec2 xy;
	if (crtGeom_registers.CURVATURE > 0.5)
      xy = crtGeom_transform(crtGeom_vTexCoord);
	else
      xy = crtGeom_vTexCoord;

    float cval = crtGeom_corner(xy);
    // Anchor to curved client pixels before the reconstruction pass snaps xy.
    vec2 grid = xy * crtGeom_global.OutputSize.xy;
    float row = crtGeom_registers.vertical_scanlines < 0.5 ? grid.y : grid.x;
    float stripe = miosSVGScan(row, length(vec2(dFdx(row), dFdy(row))));

    // Of all the pixels that are mapped onto the texel we are
    // currently rendering, which pixel are we currently rendering?
   vec2 ilvec;
   if(crtGeom_registers.vertical_scanlines < 0.5)
      ilvec = vec2(0.0, crtGeom_ilfac.y * crtGeom_registers.interlace_detect > 1.5 ? mod(float(crtGeom_registers.FrameCount), 2.0) : 0.0);
   else
      ilvec = vec2(crtGeom_ilfac.x * crtGeom_registers.interlace_detect > 1.5 ? mod(float(crtGeom_registers.FrameCount), 2.0) : 0.0, 0.0);

    vec2 ratio_scale = (xy * crtGeom_TextureSize - vec2(0.5, 0.5) + ilvec) / crtGeom_ilfac;
    vec2 uv_ratio = fract(ratio_scale);

    // Snap to the center of the underlying texel.
    xy = (floor(ratio_scale)*crtGeom_ilfac + vec2(0.5, 0.5) - ilvec) / crtGeom_TextureSize;

    // Calculate Lanczos scaling coefficients describing the effect
    // of various neighbour texels in a scanline on the current
    // pixel.
    vec4 coeffs;
    if(crtGeom_registers.vertical_scanlines < 0.5)
      coeffs = PI * vec4(1.0 + uv_ratio.x, uv_ratio.x, 1.0 - uv_ratio.x, 2.0 - uv_ratio.x);
    else
      coeffs = PI * vec4(1.0 + uv_ratio.y, uv_ratio.y, 1.0 - uv_ratio.y, 2.0 - uv_ratio.y);

    // Prevent division by zero.
    coeffs = FIX(coeffs);

    // Lanczos2 kernel.
    coeffs = 2.0 * sin(coeffs) * sin(coeffs / 2.0) / (coeffs * coeffs);

    // Normalize.
    coeffs /= dot(coeffs, vec4(1.0));

    // Calculate the effective colour of the current and next
    // scanlines at the horizontal location of the current pixel,
    // using the Lanczos coefficients above.
    vec4 col, col2;
    if(crtGeom_registers.vertical_scanlines < 0.5)
    {
       col = clamp(
           mat4(
               TEX2D(xy + vec2(-crtGeom_one.x, 0.0)),
               TEX2D(xy),
               TEX2D(xy + vec2(crtGeom_one.x, 0.0)),
               TEX2D(xy + vec2(2.0 * crtGeom_one.x, 0.0))
           ) * coeffs,
           0.0, miosCRTLimit()
       );
       col2 = clamp(
           mat4(
               TEX2D(xy + vec2(-crtGeom_one.x, crtGeom_one.y)),
               TEX2D(xy + vec2(0.0, crtGeom_one.y)),
               TEX2D(xy + crtGeom_one),
               TEX2D(xy + vec2(2.0 * crtGeom_one.x, crtGeom_one.y))
           ) * coeffs,
           0.0, miosCRTLimit()
       );
    }else{
       col = clamp(
           mat4(
               TEX2D(xy + vec2(0.0, -crtGeom_one.y)),
               TEX2D(xy),
               TEX2D(xy + vec2(0.0, crtGeom_one.y)),
               TEX2D(xy + vec2(0.0, 2.0 * crtGeom_one.y))
           ) * coeffs,
           0.0, miosCRTLimit()
       );
       col2 = clamp(
           mat4(
               TEX2D(xy + vec2(crtGeom_one.x, -crtGeom_one.y)),
               TEX2D(xy + vec2(crtGeom_one.x, 0.0)),
               TEX2D(xy + crtGeom_one),
               TEX2D(xy + vec2(crtGeom_one.x, 2.0 * crtGeom_one.y))
           ) * coeffs,
           0.0, miosCRTLimit()
       );
    }

#ifndef LINEAR_PROCESSING
    col  = pow(col , vec4(crtGeom_registers.CRTgamma));
    col2 = pow(col2, vec4(crtGeom_registers.CRTgamma));
#endif

    // Calculate the influence of the current and next scanlines on
    // the current pixel.
    vec4 weights, weights2;
    if(crtGeom_registers.vertical_scanlines < 0.5)
    {
       weights  = crtGeom_scanlineWeights(uv_ratio.y, col);
       weights2 = crtGeom_scanlineWeights(1.0 - uv_ratio.y, col2);

   #ifdef OVERSAMPLE
       float filter_ = fwidth(ratio_scale.y);
       uv_ratio.y    = uv_ratio.y + 1.0/3.0*filter_;
       weights       = (weights  + crtGeom_scanlineWeights(uv_ratio.y, col))/3.0;
       weights2      = (weights2 + crtGeom_scanlineWeights(abs(1.0 - uv_ratio.y), col2))/3.0;
       uv_ratio.y    = uv_ratio.y - 2.0/3.0*filter_;
       weights       = weights  + crtGeom_scanlineWeights(abs(uv_ratio.y), col)/3.0;
       weights2      = weights2 + crtGeom_scanlineWeights(abs(1.0 - uv_ratio.y), col2)/3.0;
   #endif
    }else{
       weights  = crtGeom_scanlineWeights(uv_ratio.x, col);
       weights2 = crtGeom_scanlineWeights(1.0 - uv_ratio.x, col2);

   #ifdef OVERSAMPLE
       float filter_ = fwidth(ratio_scale.x);
       uv_ratio.x    = uv_ratio.x + 1.0/3.0*filter_;
       weights       = (weights  + crtGeom_scanlineWeights(uv_ratio.x, col))/3.0;
       weights2      = (weights2 + crtGeom_scanlineWeights(abs(1.0 - uv_ratio.x), col2))/3.0;
       uv_ratio.x    = uv_ratio.x - 2.0/3.0*filter_;
       weights       = weights  + crtGeom_scanlineWeights(abs(uv_ratio.x), col)/3.0;
       weights2      = weights2 + crtGeom_scanlineWeights(abs(1.0 - uv_ratio.x), col2)/3.0;
   #endif
    }

    vec3 mul_res  = (col * weights + col2 * weights2).rgb * vec3(cval);

    // Generated aperture layouts report the bright fraction directly, not
    // a byte-encoded count. Keep the response in linear light until output.
    vec2 cell = crtGeom_registers.vertical_scanlines < 0.5 ? grid : grid.yx;
    float bright;
    int layoutId = int(crtGeom_registers.mask_type);
    vec3 mask = miosSVGMask(cell, fwidth(cell), layoutId, bright);
    bright = clamp(bright, 1e-5, 1.0);
    float depth = clamp(DOTMASK, 0.0, 1.0);
    float boost = clamp(DOTMASK_brightboost, 0.0, 1.0);
    vec3 low = mul_res * (1.0 - depth + depth * boost * min(mul_res, vec3(1.0)));
    float meanGain = 1.0 - depth * (1.0 - boost) * (1.0 - bright);
    vec3 high = low + (meanGain * mul_res - low) / bright;
    vec3 light = mix(low, high, mask);
    // SVG coverage is a linear transmittance, never a second gamma-space mask.
    light *= 1.0 - stripe * clamp(crtGeom_registers.scanline_weight, 0.0, 1.0);
    mul_res = max(light, vec3(0.0));
    if (miosCRTLimit() <= 1.0)
        mul_res = pow(mul_res, vec3(1.0 / crtGeom_registers.monitorgamma));
    return vec4(mul_res, 1.0);
}

// One preset geometry setup for client pixels, glass silhouette and halo.
void miosCRTGeometry(vec2 miosInputUV) {
    crtGeom_aspect = crtGeom_registers.invert_aspect > 0.5 ? vec2(0.75, 1.0) : vec2(1.0, 0.75);
    crtGeom_overscan = vec2(1.01);

    crtGeom_vTexCoord = miosInputUV * vec2(1.00001);

    // Precalculate a bunch of useful values we'll need in the fragment
    // shader.
    crtGeom_sinangle    = sin(vec2(crtGeom_registers.x_tilt, crtGeom_registers.y_tilt));
    crtGeom_cosangle    = cos(vec2(crtGeom_registers.x_tilt, crtGeom_registers.y_tilt));
    crtGeom_stretch     = miosVertexmaxscale();

}
#ifdef MIOS_NATIVE_GLASS
bool miosNativeContour=false;
float miosCRTCoverageSDF(vec2 coord) {
    coord=(coord-vec2(.5))*vec2(crtGeom_registers.overscan_x/100.,crtGeom_registers.overscan_y/100.)+vec2(.5);
    coord=min(coord,vec2(1.)-coord)*crtGeom_aspect;
    float corner=crtGeom_registers.cornersize;
    float dist=length(vec2(corner)-min(coord,vec2(corner)));
    // The 50%-alpha boundary is the physical side-wall contour.
    return dist-corner+0.5/max(crtGeom_registers.cornersmooth,0.0001);
}
#endif
vec4 miosCRTGeom(vec2 miosInputUV, vec2 miosViewport) {
#ifdef MIOS_NATIVE_GLASS
    vec2 source = miosRoomSourceSize();
#else
    // Surface: Hyprland passes the final drawn box, including fractional scale.
    // Canvas: the caller passes its framebuffer. Fetches still use the actual texel bounds.
    miosViewport = max(vec2(1.0), round(miosViewport));
    vec2 source = miosViewport;
#endif
    crtGeom_global.crtGeom_SourceSize = vec4(source, 1.0 / source);
    crtGeom_global.OutputSize = vec4(miosViewport, 1.0 / miosViewport);
    vec2 height = (crtGeom_registers.ysize > 0.001) ? vec2(crtGeom_registers.ysize, 1./crtGeom_registers.ysize) : crtGeom_global.crtGeom_SourceSize.yw;
    vec2 width = (crtGeom_registers.xsize > 0.001) ? vec2(crtGeom_registers.xsize, 1./crtGeom_registers.xsize) : crtGeom_global.crtGeom_SourceSize.xz;
    crtGeom_SourceSize = vec4(width.x, height.x, width.y, height.y);
    miosCRTGeometry(miosInputUV);

    if(crtGeom_registers.vertical_scanlines < 0.5)
    {
       crtGeom_TextureSize = vec2(crtGeom_registers.SHARPER * crtGeom_SourceSize.x, crtGeom_SourceSize.y);

       crtGeom_ilfac = vec2(1.0, clamp(floor(crtGeom_SourceSize.y/(crtGeom_registers.interlace_detect > 0.5 ? 200.0 : 1000.0)),  1.0, 2.0));

       // The size of crtGeom_one texel, in texture-coordinates.
       crtGeom_one = crtGeom_ilfac / crtGeom_TextureSize;

       // Resulting X pixel-coordinate of the pixel we're drawing.
       crtGeom_mod_factor = crtGeom_vTexCoord.x * crtGeom_SourceSize.x * crtGeom_global.OutputSize.x / crtGeom_SourceSize.x;
    }else{
       crtGeom_TextureSize = vec2(crtGeom_SourceSize.x, crtGeom_registers.SHARPER * crtGeom_SourceSize.y);

       crtGeom_ilfac = vec2(clamp(floor(crtGeom_SourceSize.x/(crtGeom_registers.interlace_detect > 0.5 ? 200.0 : 1000.0)),  1.0, 2.0), 1.0);

       // The size of crtGeom_one texel, in texture-coordinates.
       crtGeom_one = crtGeom_ilfac / crtGeom_TextureSize;

       // Resulting X pixel-coordinate of the pixel we're drawing.
       crtGeom_mod_factor = crtGeom_vTexCoord.y * crtGeom_SourceSize.y * crtGeom_global.OutputSize.y / crtGeom_SourceSize.y;
    }

    return clamp(miosCRTGeomFragment(), 0.0, miosCRTLimit());
}
#undef LINEAR_PROCESSING
#undef OVERSAMPLE
#undef FIX
#undef PI
#undef TEX2D
#undef u_quad_dims
#undef u_tex_size1
#undef DOTMASK
#undef DOTMASK_brightboost
// MIOS_BODY_END
void main(){fragColor=miosCRTGeom(v_texcoord,vec2(textureSize(tex,0)));}
