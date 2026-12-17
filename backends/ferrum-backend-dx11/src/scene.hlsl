// Ferrum SM4: depth-only sun pass, compact G-buffer, lighting and display.
cbuffer Frame : register(b0) {
    float4x4 camera;
    float4x4 inverseCamera;
    float4x4 sunCamera;
    float4 eye;
    float4 sun;
    float4 size; // inverse width, inverse height, inverse shadow width, pass
    float4 lamp;
    float4x4 closeSun;
    float4 environment; // seconds, indirect strength, PBR enable, haze
    float4 quality; // AO radius, strength, cascade distance, fade width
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
    o.color=float4(i.c.rgb,material.z<0 ? 0.9 : (material.z>0 ? 1 : saturate(material.x)*0.8));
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
float RestoreDepthPS(Quad q):SV_Depth {
    return baseTex.Load(int3(int2(q.p.xy),0)).r;
}
Texture2D normalTex:register(t1);
Texture2D<float> depthTex:register(t2);
Texture2D<float> sunTex:register(t3);
Texture2D<float> closeTex:register(t4);
Texture2D<float4> aoTex:register(t5);
SamplerState bilinear:register(s0);
SamplerComparisonState compareDepth:register(s1);
float filterSun(Texture2D<float> sm,float3 s,float nl,float biasScale){
    float2 uv=s.xy*float2(0.5,-0.5)+0.5;
    if(any(abs(s.xy)>1)||s.z<0||s.z>1)return 1;
    float z=s.z-size.z*biasScale*(0.45+1.15*(1-nl));
    float2 d=float2(0.53,0.53)*size.z;
    return 0.25*(sm.SampleCmpLevelZero(compareDepth,uv+d,z)
                +sm.SampleCmpLevelZero(compareDepth,uv-d,z)
                +sm.SampleCmpLevelZero(compareDepth,uv+float2(-d.x,d.y),z)
                +sm.SampleCmpLevelZero(compareDepth,uv+float2(d.x,-d.y),z));
}
float visibility(float3 p,float nl){
    float weight=0;
    float nearLight=1;
    if(quality.z>0){
        float4 h=mul(closeSun,float4(p,1));
        float3 q=h.xyz/h.w;
        float edge=1-max(abs(q.x),abs(q.y));
        weight=smoothstep(0.005,0.105,edge)*(1-smoothstep(quality.z-quality.w,quality.z,length(eye.xyz-p)));
        if(q.z<0 || q.z>1)weight=0;
        [branch] if(weight>0)nearLight=filterSun(closeTex,q,nl,0.55);
        [branch] if(weight>=1)return nearLight;
    }
    float4 h=mul(sunCamera,float4(p,1));
    return lerp(filterSun(sunTex,h.xyz/h.w,nl,1),nearLight,weight);
}
float3 worldAt(int2 coord){
    float2 uv=(float2(coord)+0.5)*size.xy;
    float4 h=mul(inverseCamera,float4(uv*float2(2,-2)+float2(-1,1),depthTex.Load(int3(coord,0)),1));
    return h.xyz/h.w;
}
// One local diffuse bounce from visible surfaces. Use the broad cascade
// for a single comparison per contributing tap, independent of receiver.
float3 gatherBounce(int2 coord,float3 source,float3 toReceiver){
    float4 albedo=baseTex.Load(int3(coord,0));
    if(albedo.a>0.95)return 0;
    float3 normal=normalTex.Load(int3(coord,0)).xyz*2-1;
    float facing=saturate(dot(normal,toReceiver));
    float nl=saturate(dot(normal,sun.xyz));
    float direct=nl;
    if(size.w>=2.5 && nl>0 && facing>0){
        float4 h=mul(sunCamera,float4(source,1));
        float3 s=h.xyz/h.w;
        if(all(abs(s.xy)<1)&&s.z>0&&s.z<1){
            float2 uv=s.xy*float2(0.5,-0.5)+0.5;
            direct*=sunTex.SampleCmpLevelZero(compareDepth,uv,s.z-size.z*(1.6-1.15*nl));
        }
    }
    float3 ray=lamp.xyz-source;
    float d2=max(dot(ray,ray),0.01);
    float pointLight=lamp.w*saturate(dot(normal,ray)*rsqrt(d2))/(1+d2);
    float3 irradiance=float3(1.15,0.91,0.62)*direct+float3(1,0.53,0.22)*pointLight;
    return irradiance*albedo.rgb*facing*saturate(1-albedo.a*1.25);
}
// RGB777 in two exact half-float integers. Decode before spatial filtering.
float2 packBounce(float3 rgb){
    uint3 v=(uint3)round(saturate(rgb*4)*127);
    return float2(v.x+((v.y&15u)<<7),v.z+((v.y>>4)<<7));
}
float3 unpackBounce(float2 packedRGB){
    uint2 v=(uint2)packedRGB;
    return float3(v.x&127u,(v.x>>7)+((v.y>>7)<<4),v.y&127u)/508.0;
}
// RGBA16F = contact visibility, view distance, packed indirect RGB.
float4 ContactPS(Quad q):SV_Target{
    uint w,h;
    depthTex.GetDimensions(w,h);
    int2 last=int2(w,h)-1;
    int2 c=min(int2(q.p.xy)*2,last);
    if(depthTex.Load(int3(c,0))>=1 || baseTex.Load(int3(c,0)).a>0.95)return float4(1,0,0,0);
    float3 p=worldAt(c);
    float3 n=normalize(normalTex.Load(int3(c,0)).xyz*2-1);
    float dist=length(eye.xyz-p);
    float radius=clamp(quality.x/(max(dist,0.1)*size.y),3,34);
    const float2 taps[8]={float2(0.19,0.04),float2(-0.04,0.19),float2(-0.19,-0.04),float2(0.04,-0.19),
        float2(0.58,0.45),float2(-0.45,0.58),float2(-0.58,-0.45),float2(0.45,-0.58)};
    float occ=0;
    float3 bounce=0;
    [unroll]for(int i=0;i<8;i++){
        int2 coord=clamp(c+int2(round(taps[i]*radius)),int2(0,0),last);
        float3 source=worldAt(coord);
        float3 v=source-p;
        float d2=max(dot(v,v),0.00001);
        float horizon=saturate(dot(n,v)*rsqrt(d2)-0.075);
        float weight=horizon*saturate(1-d2/(quality.x*quality.x));
        occ+=weight;
        // Reuse four of the eight AO samples, two from each radius.
        [branch] if(environment.y>0 && (i==0 || i==2 || i==5 || i==7) && weight>0.001){
            bounce+=weight*gatherBounce(coord,source,-v*rsqrt(d2));
        }
    }
    return float4(max(0.32,1-occ*(quality.y/8)),min(dist,65000),packBounce(bounce*0.18));
}
float ambientVisibility(float2 screen,float dist,out float3 bounce){
    bounce=0;
    if(quality.x<=0)return 1;
    uint w,h;
    aoTex.GetDimensions(w,h);
    float2 pos=(screen-0.5)*0.5;
    int2 origin=int2(floor(pos));
    float2 f=frac(pos);
    float sum=0,weights=0;
    [unroll]for(int i=0;i<4;i++){
        int2 k=int2(i&1,i>>1);
        float4 a=aoTex.Load(int3(min(origin+k,int2(w,h)-1),0));
        float2 bil=lerp(1-f,f,float2(k));
        float weight=bil.x*bil.y*saturate(1-abs(a.y-dist)/max(0.08,0.04*dist));
        sum+=a.x*weight;
        if(environment.y>0)bounce+=unpackBounce(a.zw)*weight;
        weights+=weight;
    }
    bounce=weights>0.0001?bounce/weights:0;
    return weights>0.0001?sum/weights:1;
}
// ENVIRONMENT_MODULES
float4 LightPS(Quad q):SV_Target {
    int3 tex=int3(q.p.xy,0);
    float4 base=baseTex.Load(tex);
    [branch] if(base.a>0.95 || size.w<1.5) return float4(base.rgb,1);
    float4 data=normalTex.Load(tex);
    float3 n=normalize(data.rgb*2-1);
    float4 hp=mul(inverseCamera,float4(q.uv*float2(2,-2)+float2(-1,1),depthTex.Load(tex),1));
    float3 p=hp.xyz/hp.w;
    float3 v=normalize(eye.xyz-p);
    float nl=saturate(dot(n,sun.xyz));
    float shade=1;
    if(size.w>=2.5 && nl>0) shade=visibility(p,nl);
    float3 rgb;
    [branch] if(base.a>0.85){
        rgb=waterShade(p,v,sun.xyz,environment.x)*(0.55+0.45*shade);
    } else {
        float metal=base.a*1.25;
        float3 sky=lerp(float3(0.21,0.15,0.18),float3(0.38,0.54,0.75),n.y*0.5+0.5);
        float3 key=float3(1.15,0.91,0.62)*shade;
        float nh=saturate(dot(n,normalize(v+sun.xyz)));
        float spec=pow(nh,lerp(110,9,data.a));
        float3 env=reflect(-v,n);
        float band=pow(saturate(1-abs(env.y-0.21)),9);
        float3 refl=lerp(float3(0.1,0.14,0.23),float3(0.52,0.74,0.9),saturate(env.y))+band*float3(0.88,0.55,0.28);
        float3 f0=lerp(float3(0.045,0.045,0.045),base.rgb,metal);
        float3 bounce;
        float contact=ambientVisibility(q.p.xy,length(eye.xyz-p),bounce);
        sky=sky*contact+bounce*environment.y;
        refl*=contact;
        [branch] if(environment.z>0)rgb=pbrShade(base.rgb,metal,data.a,n,v,sun.xyz,key,sky,refl);
        else rgb=base.rgb*(sky+key*nl)*(1-0.34*metal)+f0*(spec*key*2.4+refl*0.76);
        float3 delta=lamp.xyz-p;
        float d2=max(dot(delta,delta),0.01);
        rgb+=base.rgb*float3(1,0.53,0.22)*saturate(dot(n,delta*rsqrt(d2)))*lamp.w/(1+d2);
    }
    if(environment.w>0)rgb=airShade(rgb,p,eye.xyz,sun.xyz,environment.w);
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
    [branch] if(hi-lo>max(0.045,hi*0.13)){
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
