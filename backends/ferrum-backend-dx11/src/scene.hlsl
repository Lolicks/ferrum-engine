// Ferrum SM4: depth-only sun pass, compact G-buffer, lighting and display.
cbuffer Frame : register(b0) {
    float4x4 camera;
    float4x4 inverseCamera;
    float4x4 sunCamera;
    float4 eye;
    float4 sun;
    float4 size; // inverse width, inverse height, inverse shadow width, pass
    float4 lamp; // xyz + intensity
};
cbuffer Object : register(b1) {
    float4x4 model;
    float4x4 normalMatrix;
    float4 material; // metal, roughness, unlit, normal detail
};
struct Vertex {float3 p:POSITION; float3 n:NORMAL; float4 c:COLOR;};
struct Surface {float4 p:SV_Position; float3 n:NORMAL; float4 c:COLOR; float3 local:TEXCOORD;};
float4 DepthVS(Vertex v):SV_Position {return mul(sunCamera,mul(model,float4(v.p,1)));}
Surface MeshVS(Vertex v) {
    Surface o;
    o.p=mul(camera,mul(model,float4(v.p,1)));
    o.n=mul((float3x3)normalMatrix,v.n);
    o.c=v.c;o.local=v.p;
    return o;
}
struct G {float4 color:SV_Target0; float4 normal:SV_Target1;};
G MeshPS(Surface i) {
    G o;
    float3 n=i.n*rsqrt(max(1e-8,dot(i.n,i.n)));
    if(material.w>0) {
        float3 k=frac(i.local*float3(17,23,19))-0.5;
        float3 bump=k*(1-4*k*k);
        n=normalize(n+material.w*(bump-n*dot(bump,n)));
    }
    o.color=float4(i.c.rgb,material.z>0 ? 1 : material.x*0.8);
    o.normal=float4(n*0.5+0.5,material.y);
    return o;
}
struct Quad {float4 p:SV_Position;float2 uv:TEXCOORD;};
Quad ScreenVS(uint id:SV_VertexID){
    Quad o;
    o.uv=float2(id==1?2:0,id==2?2:0);
    o.p=float4(o.uv*float2(2,-2)+float2(-1,1),0,1);
    return o;
}
Texture2D baseTex:register(t0);
Texture2D normalTex:register(t1);
Texture2D<float> depthTex:register(t2);
Texture2D<float> sunTex:register(t3);
SamplerState bilinear:register(s0);
SamplerComparisonState compareDepth:register(s1);
float visibility(float3 p,float nl){
    float4 h=mul(sunCamera,float4(p,1));
    float3 s=h.xyz/h.w;
    float2 uv=s.xy*float2(0.5,-0.5)+0.5;
    if(any(abs(s.xy)>1)||s.z<0||s.z>1)return 1;
    float z=s.z-size.z*(0.45+1.15*(1-nl));
    float2 d=float2(0.53,0.53)*size.z;
    return 0.25*(sunTex.SampleCmpLevelZero(compareDepth,uv+d,z)
                +sunTex.SampleCmpLevelZero(compareDepth,uv-d,z)
                +sunTex.SampleCmpLevelZero(compareDepth,uv+float2(-d.x,d.y),z)
                +sunTex.SampleCmpLevelZero(compareDepth,uv+float2(d.x,-d.y),z));
}
float4 LightPS(Quad q):SV_Target {
    int3 tex=int3(q.p.xy,0);
    float4 base=baseTex.Load(tex);
    if(base.a>0.95 || size.w<1.5) return float4(base.rgb,1);
    float4 data=normalTex.Load(tex);
    float3 n=normalize(data.rgb*2-1);
    float4 hp=mul(inverseCamera,float4(q.uv*float2(2,-2)+float2(-1,1),depthTex.Load(tex),1));
    float3 p=hp.xyz/hp.w;
    float3 v=normalize(eye.xyz-p);
    float nl=saturate(dot(n,sun.xyz));
    float shade=1;
    if(size.w>=2.5 && nl>0) shade=visibility(p,nl);
    float metal=base.a*1.25;
    float3 sky=lerp(float3(0.21,0.15,0.18),float3(0.38,0.54,0.75),n.y*0.5+0.5);
    float3 key=float3(1.15,0.91,0.62)*shade;
    float nh=saturate(dot(n,normalize(v+sun.xyz)));
    float spec=pow(nh,lerp(110,9,data.a));
    float3 env=reflect(-v,n);
    float band=pow(saturate(1-abs(env.y-0.21)),9);
    float3 refl=lerp(float3(0.1,0.14,0.23),float3(0.52,0.74,0.9),saturate(env.y))+band*float3(0.88,0.55,0.28);
    float3 f0=lerp(float3(0.045,0.045,0.045),base.rgb,metal);
    float3 rgb=base.rgb*(sky+key*nl)*(1-0.34*metal)+f0*(spec*key*2.4+refl*0.76);
    float3 delta=lamp.xyz-p;
    float d2=max(dot(delta,delta),0.01);
    rgb+=base.rgb*float3(1,0.53,0.22)*saturate(dot(n,delta*rsqrt(d2)))*lamp.w/(1+d2);
    return float4(rgb,1);
}
float3 tap(float2 uv){return baseTex.SampleLevel(bilinear,uv,0).rgb;}
float lum(float3 c){return dot(c,float3(0.299,0.587,0.114));}
float4 DisplayPS(Quad q):SV_Target {
    float2 uv=q.uv;float2 px=size.xy;
    float3 c=tap(uv);
    if(size.w<3.5)return float4(c,1);
    float3 a=tap(uv-px),b=tap(uv+float2(px.x,-px.y)),d=tap(uv+float2(-px.x,px.y)),e=tap(uv+px);
    float4 l=float4(lum(a),lum(b),lum(d),lum(e));
    float lo=min(lum(c),min(min(l.x,l.y),min(l.z,l.w)));
    float hi=max(lum(c),max(max(l.x,l.y),max(l.z,l.w)));
    if(hi-lo>max(0.045,hi*0.13)){
        float2 dir=float2(l.z+l.w-l.x-l.y,l.x+l.z-l.y-l.w);
        dir=clamp(dir/(min(abs(dir.x),abs(dir.y))+max(0.0078,dot(l,float4(.03125,.03125,.03125,.03125)))),-6,6)*px;
        float3 aa=(tap(uv-dir/6)+tap(uv+dir/6))*0.5;
        float3 bb=aa*0.5+(tap(uv-dir*0.5)+tap(uv+dir*0.5))*0.25;
        c=(lum(bb)<lo||lum(bb)>hi)?aa:bb;
    }
    float2 r=px*3.5;
    float3 glow=max(0,tap(uv+r)-0.75)+max(0,tap(uv-r)-0.75)
        +max(0,tap(uv+float2(r.x,-r.y))-0.75)+max(0,tap(uv+float2(-r.x,r.y))-0.75);
    c+=0.11*glow;
    c=c*(1+0.24*c)/(1+0.38*c);
    return float4(c*(1.1-0.56*dot(uv-0.5,uv-0.5)),1);
}
