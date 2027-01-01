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
vec4 miosCRTNearest(vec2 uv) {
    ivec2 size = textureSize(tex, 0);
#ifdef MIOS_NATIVE_GLASS
    vec2 lo = uGlassUV.xy + vec2(uGlassSurface.x, 1.0 - uGlassSurface.y) * uGlassUV.zw;
    vec2 span = uGlassSurface.zw * vec2(uGlassUV.z, -uGlassUV.w);
    vec2 inset = 0.5 / miosRoomSourceSize();
    uv = lo + span * clamp(uv, inset, vec2(1.0) - inset);
#endif
    ivec2 pixel = clamp(ivec2(floor(uv * vec2(size))), ivec2(0), size - ivec2(1));
    vec4 c = texelFetch(tex, pixel, 0);
#ifdef MIOS_NATIVE_GLASS
    c.rgb = clamp(c.rgb / max(c.a, 0.0001), 0.0, 1.0);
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
#       define TEX2D(c) pow(miosCRTNearest((c)), vec4(crtGeom_registers.CRTgamma))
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
vec3 crtGeom_mask_weights_alpha(vec2 coord, float mask_intensity, int phosphor_layout, out float alpha){
   vec3 weights = vec3(1.,1.,1.);
   float on = 1.;
   float off = 1.-mask_intensity;
   vec3 red     = vec3(on,  off, off);// 1
   vec3 green   = vec3(off, on,  off);// 1
   vec3 blue    = vec3(off, off, on );// 1
   vec3 magenta = vec3(on,  off, on );// 2
   vec3 yellow  = vec3(on,  on,  off);// 2
   vec3 cyan    = vec3(off, on,  on );// 2
   vec3 black   = vec3(off, off, off);// 0
   vec3 white   = vec3(on,  on,  on );// 3
   int w, z = 0;
   alpha = 1.;

   // This pattern is used by a few layouts, so we'll define it here
   vec3 aperture_weights = mix(magenta, green, floor(mod(coord.x, 2.0)));

   if(phosphor_layout == 0) return weights;

   else if(phosphor_layout == 1){
      // classic aperture for RGB panels; good for 1080p, too small for 4K+
      // aka aperture_1_2_bgr
      weights.rgb  = aperture_weights;
	  alpha = 3./6.;
      return weights;
   }

   else if(phosphor_layout == 2){
      // 2x2 shadow mask for RGB panels; good for 1080p, too small for 4K+
      // aka delta_1_2x1_bgr
      vec3 inverse_aperture = mix(green, magenta, floor(mod(coord.x, 2.0)));
      weights               = mix(aperture_weights, inverse_aperture, floor(mod(coord.y, 2.0)));
      alpha = 6./12.;
      return weights;
   }

   else if(phosphor_layout == 3){
      // slot mask for RGB panels; looks okay at 1080p, looks better at 4K
      vec3 slotmask[12] = vec3[12](magenta, green, black,   black,
         magenta, green, magenta, green,
         black,   black, magenta, green);

      // find the vertical index
      w = int(floor(mod(coord.y, 3.0)));

      // find the horizontal index
      z = int(floor(mod(coord.x, 4.0)));

      // use the indexes to find which color to apply to the current pixel
      weights = slotmask[(w) * 4 + (z)];
      alpha = 12./36.;
      return weights;
   }

   else if(phosphor_layout == 4){
      // classic aperture for RBG panels; good for 1080p, too small for 4K+
      weights  = mix(yellow, blue, floor(mod(coord.x, 2.0)));
      alpha = 3./6.;
      return weights;
   }

   else if(phosphor_layout == 5){
      // 2x2 shadow mask for RBG panels; good for 1080p, too small for 4K+
      vec3 inverse_aperture = mix(blue, yellow, floor(mod(coord.x, 2.0)));
      weights               = mix(mix(yellow, blue, floor(mod(coord.x, 2.0))), inverse_aperture, floor(mod(coord.y, 2.0)));
      alpha = 6./12.;
      return weights;
   }

   else if(phosphor_layout == 6){
      // aperture_1_4_rgb; good for simulating lower
      vec3 ap4[4] = vec3[](red, green, blue, black);

      z = int(floor(mod(coord.x, 4.0)));

      weights = ap4[z];
      alpha = 3./12.;
      return weights;
   }

   else if(phosphor_layout == 7){
      // aperture_2_5_bgr
      vec3 ap3[5] = vec3[](red, magenta, blue, green, green);

      z = int(floor(mod(coord.x, 5.0)));

      weights = ap3[z];
      alpha = 6./15.;
      return weights;
   }

   else if(phosphor_layout == 8){
      // aperture_3_6_rgb

      vec3 big_ap[7] = vec3[](red, red, yellow, green, cyan, blue, blue);

      w = int(floor(mod(coord.x, 7.)));

      weights = big_ap[w];
      alpha = 8./18.;
      return weights;
   }

   else if(phosphor_layout == 9){
      // reduced TVL aperture for RGB panels
      // aperture_2_4_rgb

      vec3 big_ap_rgb[4] = vec3[](red, yellow, cyan, blue);

      w = int(floor(mod(coord.x, 4.)));

      weights = big_ap_rgb[w];
      alpha = 6./12.;
      return weights;
   }

   else if(phosphor_layout == 10){
      // reduced TVL aperture for RBG panels

      vec3 big_ap_rbg[4] = vec3[](red, magenta, cyan, green);

      w = int(floor(mod(coord.x, 4.)));

      weights = big_ap_rbg[w];
      alpha = 6./12.;
      return weights;
   }

   else if(phosphor_layout == 11){
      // delta_1_4x1_rgb; dunno why this is called 4x1 when it's obviously 4x2 /shrug
      vec3 delta1[8] = vec3[8](red,  green, blue, black,
         blue, black, red,  green);

      w = int(floor(mod(coord.y, 2.0)));
      z = int(floor(mod(coord.x, 4.0)));

      weights = delta1[(w) * 4 + (z)];
      alpha = 6./24.;
      return weights;
   }

   else if(phosphor_layout == 12){
      // delta_2_4x1_rgb
      vec3 delta[8] = vec3[8](red, yellow, cyan, blue,
         cyan, blue, red, yellow);

      w = int(floor(mod(coord.y, 2.0)));
      z = int(floor(mod(coord.x, 4.0)));

      weights = delta[(w) * 4 + (z)];
      alpha = 12./24.;
      return weights;
   }

   else if(phosphor_layout == 13){
      // delta_2_4x2_rgb
      vec3 delta[16] = vec3[16](red,  yellow, cyan, blue,
         red,  yellow, cyan, blue,
         cyan, blue,   red,  yellow,
         cyan, blue,   red,  yellow);

      w = int(floor(mod(coord.y, 4.0)));
      z = int(floor(mod(coord.x, 4.0)));

      weights = delta[(w) * 4 + (z)];
      alpha = 24./48.;
      return weights;
   }

   else if(phosphor_layout == 14){
      // slot mask for RGB panels; too low-pitch for 1080p, looks okay at 4K, but wants 8K+
      vec3 slotmask[18] = vec3[18](magenta, green, black, black,   black, black,
         magenta, green, black, magenta, green, black,
         black,   black, black, magenta, green, black);

      w = int(floor(mod(coord.y, 3.0)));

      z = int(floor(mod(coord.x, 6.0)));

      weights = slotmask[(w) * 6 + (z)];
      alpha = 12./54.;
      return weights;
   }

   else if(phosphor_layout == 15){
      // slot_2_4x4_rgb
      vec3 slot2[32] = vec3[32](red,   yellow, cyan,  blue,  red,   yellow, cyan,  blue ,
         red,   yellow, cyan,  blue,  black, black,  black, black,
         red,   yellow, cyan,  blue,  red,   yellow, cyan,  blue ,
         black, black,  black, black, red,   yellow, cyan,  blue);

      w = int(floor(mod(coord.y, 4.0)));
      z = int(floor(mod(coord.x, 8.0)));

      weights = slot2[(w) * 8 + (z)];
      alpha = 36./96.;
      return weights;
   }

   else if(phosphor_layout == 16){
      // slot mask for RBG panels; too low-pitch for 1080p, looks okay at 4K, but wants 8K+
      vec3 slotmask[12] = vec3[12](yellow, blue,  black,  black,
         yellow, blue,  yellow, blue,
         black,  black, yellow, blue);

      w = int(floor(mod(coord.y, 3.0)));

      z = int(floor(mod(coord.x, 4.0)));

      weights = slotmask[(w) * 4 + (z)];
      alpha = 14./36.;
      return weights;
   }

   else if(phosphor_layout == 17){
      // slot_2_5x4_bgr
      vec3 slot2[40] = vec3[40](red,   magenta, blue,  green, green, red,   magenta, blue,  green, green,
         black, blue,    blue,  green, green, red,   red,     black, black, black,
         red,   magenta, blue,  green, green, red,   magenta, blue,  green, green,
         red,   red,     black, black, black, black, blue,    blue,  green, green);

      w = int(floor(mod(coord.y, 4.0)));
      z = int(floor(mod(coord.x, 10.0)));

      weights = slot2[(w) * 10 + (z)];
      alpha = 36./120.;
      return weights;
   }

   else if(phosphor_layout == 18){
      // same as above but for RBG panels
      vec3 slot2[40] = vec3[40](red,   yellow, green, blue,  blue,  red,   yellow, green, blue,  blue ,
         black, green,  green, blue,  blue,  red,   red,    black, black, black,
         red,   yellow, green, blue,  blue,  red,   yellow, green, blue,  blue ,
         red,   red,    black, black, black, black, green,  green, blue,  blue);

      w = int(floor(mod(coord.y, 4.0)));
      z = int(floor(mod(coord.x, 10.0)));

      weights = slot2[(w) * 10 + (z)];
      alpha = 36./120.;
      return weights;
   }

   else if(phosphor_layout == 19){
      // slot_3_7x6_rgb
      vec3 slot[84] = vec3[84](red,   red,   yellow, green, cyan,  blue,  blue,  red,   red,   yellow, green,  cyan,  blue,  blue,
         red,   red,   yellow, green, cyan,  blue,  blue,  red,   red,   yellow, green,  cyan,  blue,  blue,
         red,   red,   yellow, green, cyan,  blue,  blue,  black, black, black,  black,  black, black, black,
         red,   red,   yellow, green, cyan,  blue,  blue,  red,   red,   yellow, green,  cyan,  blue,  blue,
         red,   red,   yellow, green, cyan,  blue,  blue,  red,   red,   yellow, green,  cyan,  blue,  blue,
         black, black, black,  black, black, black, black, black, red,   red,    yellow, green, cyan,  blue);

      w = int(floor(mod(coord.y, 6.0)));
      z = int(floor(mod(coord.x, 14.0)));

      weights = slot[(w) * 14 + (z)];
      alpha = 89./252.; // 49+(2*20)
      return weights;
   }

   else if(phosphor_layout == 20){
      // TATE slot mask for RGB layouts; this is not realistic obviously, but it looks nice and avoids chromatic aberration
      vec3 tatemask[16] = vec3[16](green, magenta, green, magenta,
         black, blue,    green, red,
         green, magenta, green, magenta,
         green, red,     black, blue);

      w = int(floor(mod(coord.y, 4.0)));

      z = int(floor(mod(coord.x, 4.0)));

      weights = tatemask[(w) * 4 + (z)];
      alpha = 18./48.;
      return weights;
   }

   else if(phosphor_layout == 21){
      // based on MajorPainInTheCactus' HDR slot mask
      vec3 slot[32] = vec3[32](red,   green, blue,  black, red,   green, blue,  black,
         red,   green, blue,  black, black, black, black, black,
         red,   green, blue,  black, red,   green, blue,  black,
         black, black, black, black, red,   green, blue,  black);

      w = int(floor(mod(coord.y, 4.0)));
      z = int(floor(mod(coord.x, 8.0)));

      weights = slot[(w) * 8 + (z)];
      alpha = 21./96.;
      return weights;
   }

   else if(phosphor_layout == 22){
      // black and white aperture; good for weird subpixel layouts and low brightness; good for 1080p and lower
      vec3 bw3[3] = vec3[](black, white, white);

      z = int(floor(mod(coord.x, 3.0)));

      weights = bw3[z];
      alpha = 2./3.;
      return weights;
   }

   else if(phosphor_layout == 23){
      // black and white aperture; good for weird subpixel layouts and low brightness; good for 4k
      vec3 bw4[4] = vec3[](black, black, white, white);

      z = int(floor(mod(coord.x, 4.0)));

      weights = bw4[z];
      alpha = 0.5;
      return weights;
   }

   else if(phosphor_layout == 24){
      // shadowmask courtesy of Louis. Suitable for lower TVL on high-res 4K+ screens
      vec3 shadow[60] = vec3[60](green, cyan, blue, blue, blue, red, red, red, yellow, green,
         green, cyan, blue, blue, blue, red, red, red, yellow, green,
         green, cyan, blue, blue, blue, red, red, red, yellow, green,
         red, red, red, yellow, green, green, cyan, blue, blue, blue,
         red, red, red, yellow, green, green, cyan, blue, blue, blue,
         red, red, red, yellow, green, green, cyan, blue, blue, blue);

      w = int(floor(mod(coord.y, 6.0)));
      z = int(floor(mod(coord.x, 10.0)));

      weights = shadow[(w) * 10 + (z)];
      alpha = 72./180.;
      return weights;
   }

   else return weights;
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
           0.0, 1.0
       );
       col2 = clamp(
           mat4(
               TEX2D(xy + vec2(-crtGeom_one.x, crtGeom_one.y)),
               TEX2D(xy + vec2(0.0, crtGeom_one.y)),
               TEX2D(xy + crtGeom_one),
               TEX2D(xy + vec2(2.0 * crtGeom_one.x, crtGeom_one.y))
           ) * coeffs,
           0.0, 1.0
       );
    }else{
       col = clamp(
           mat4(
               TEX2D(xy + vec2(0.0, -crtGeom_one.y)),
               TEX2D(xy),
               TEX2D(xy + vec2(0.0, crtGeom_one.y)),
               TEX2D(xy + vec2(0.0, 2.0 * crtGeom_one.y))
           ) * coeffs,
           0.0, 1.0
       );
       col2 = clamp(
           mat4(
               TEX2D(xy + vec2(crtGeom_one.x, -crtGeom_one.y)),
               TEX2D(xy + vec2(crtGeom_one.x, 0.0)),
               TEX2D(xy + crtGeom_one),
               TEX2D(xy + vec2(crtGeom_one.x, 2.0 * crtGeom_one.y))
           ) * coeffs,
           0.0, 1.0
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

    // Shadow mask
    // original code; just makes a giant phosphor here
    xy = fract(crtGeom_vTexCoord.xy * u_quad_dims.xy / u_tex_size1.xy);

    // use subpixel mask code instead of LUTs
    vec4 mask = vec4(1.0);
    float alpha;
    if(crtGeom_registers.vertical_scanlines < 0.5)
      mask = vec4(crtGeom_mask_weights_alpha(crtGeom_vTexCoord.xy * crtGeom_global.OutputSize.xy, 1., int(crtGeom_registers.mask_type), alpha), 1.0);
    else
      mask = vec4(crtGeom_mask_weights_alpha(crtGeom_vTexCoord.yx * crtGeom_global.OutputSize.yx, 1., int(crtGeom_registers.mask_type), alpha), 1.0);
    mask.a = alpha;

    // count of total bright pixels is encoded in the mask's alpha channel
    float nbright = 255.0 - 255.0*mask.a;
    // fraction of bright pixels in the mask
    float fbright = nbright / ( u_tex_size1.x * u_tex_size1.y );
    // average darkening factor of the mask
    float aperture_average = mix(1.0-DOTMASK*(1.0-DOTMASK_brightboost), 1.0, fbright);
    // colour of dark mask pixels
    vec3 clow = vec3(1.0-DOTMASK) * mul_res + vec3(DOTMASK*(DOTMASK_brightboost)) * mul_res * mul_res;
    float ifbright = 1.0 / fbright;
    // colour of bright mask pixels
    vec3 chi = vec3(ifbright*aperture_average) * mul_res - vec3(ifbright - 1.0) * clow;
    vec3 cout = mix(clow,chi,mask.rgb); // mask texture selects dark vs bright

    // Convert the image gamma for display on our output device.
    mul_res = pow(cout, vec3(1.0 / crtGeom_registers.monitorgamma));

    mul_res *= 1.0 - stripe * clamp(crtGeom_registers.scanline_weight, 0.0, 1.0);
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

    // ShaderGlass draws into UNORM output; clamp the SDR result before normal CM.
    return clamp(miosCRTGeomFragment(), 0.0, 1.0);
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
