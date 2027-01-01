#version 440
layout(location=0) in vec2 qt_TexCoord0;
layout(location=0) out vec4 fragColor;
layout(std140,binding=0) uniform buf {
  mat4 qt_Matrix;
  float qt_Opacity;
  float u_reference;
  float u_peak;
};
float pq(float nits) {
 const float m1=2610.0/16384.0,m2=2523.0/32.0,c1=3424.0/4096.0,c2=2413.0/128.0,c3=2392.0/128.0;
 float p=pow(clamp(nits/10000.0,0.0,1.0),m1);
 return pow((c1+c2*p)/(1.0+c3*p),m2);
}
void main(){
 // Left: SDR reference white. Right: half actual available HDR headroom.
 // Mixed BT.2020 RGB color proves nonblack and >SDR encoded samples without
 // assuming absolute physical luminance measured by a colorimeter.
 float nits=mix(u_reference,(u_reference+u_peak)*0.5,step(0.5,qt_TexCoord0.x));
 fragColor=vec4(pq(nits),pq(nits*0.75),pq(nits*0.5),1.0);
}
