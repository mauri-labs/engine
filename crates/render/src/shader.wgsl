struct PointLamp {pos:vec4<f32>, power:vec4<f32>};
struct Projection { origin_count:vec4<f32>, extent_axis:vec4<f32>, start:vec4<f32> };
struct PlanarMap { counts:vec4<f32>, planes:array<Projection,8>, pixels:array<vec4<f32>,768> };
struct Scene { clip:mat4x4<f32>, eye:vec4<f32>, light:vec4<f32>, render_settings:vec4<f32>, shadow_view:mat4x4<f32>, near_shadow_view:mat4x4<f32>, shadow_cascade:vec4<f32>, shadow_anchor:vec4<f32>, points:array<PointLamp,4>,environment:EnvironmentLight, contact_cutout_count:vec4<f32>, contact_cutouts:array<vec4<f32>,16> };
struct Model { model:mat4x4<f32>, normal:mat4x4<f32>, tint:vec4<f32> };
struct Mat { color:vec4<f32>, params:vec4<f32>, flags:vec4<f32>, emissive:vec4<f32>, clearcoat:vec4<f32>, page_info:vec4<f32> };
struct Bones { m:array<mat4x4<f32>,64> };
@group(0) @binding(0) var<uniform> scene:Scene;
@group(1) @binding(0) var<uniform> mat:Mat;
@group(1) @binding(1) var tex:texture_2d<f32>;
@group(1) @binding(2) var mr:texture_2d<f32>;
@group(1) @binding(3) var normaltex:texture_2d<f32>;
@group(1) @binding(4) var samp:sampler;
@group(1) @binding(5) var mr_sampler:sampler;
@group(1) @binding(6) var normal_sampler:sampler;
struct PageTable { entries:array<vec4<f32>,64> };
@group(1) @binding(7) var page_atlas:texture_2d<f32>;
@group(1) @binding(8) var<uniform> page_table:PageTable;

// A permanently resident mip tail covers misses and the minified view.
// Each physical page includes two pixels from the adjacent virtual tiles.
fn sample_base(uv:vec2<f32>)->vec4<f32>{
    // Derivatives are taken in uniform flow so the tail can be read lazily.
    let gx=dpdx(uv);
    let gy=dpdy(uv);
    let size=mat.page_info.xy;
    let side=mat.page_info.z;
    if(side<1.){return textureSample(tex,samp,uv);}
    let dx=gx*size;
    let dy=gy*size;
    let footprint=max(length(dx),length(dy));
    if(footprint>=3.5){return textureSampleGrad(tex,samp,uv,gx,gy);}
    let pixel=clamp(uv*size,vec2<f32>(0.),size-0.001);
    let cell=floor(pixel/256.);
    let page=u32(cell.y*mat.page_info.w+cell.x);
    let slot=page_table.entries[page/4u][page%4u]-1.;
    if(slot<0.){return textureSampleGrad(tex,samp,uv,gx,gy);}
    let row=floor(slot/side);
    let tile=vec2<f32>(slot-row*side,row);
    let coords=(tile*260.+2.+pixel-cell*256.)/(side*260.);
    let detail=textureSampleLevel(page_atlas,samp,coords,0.);
    // The blend weight is zero here, so the tail contributes nothing.
    if(footprint<=1.){return detail;}
    let tail=textureSampleGrad(tex,samp,uv,gx,gy);
    return mix(detail,tail,smoothstep(1.,3.5,footprint));
}
@group(2) @binding(0) var<uniform> bones:Bones;
struct Out { @builtin(position) clip:vec4<f32>, @location(0) world:vec3<f32>, @location(1) normal:vec3<f32>, @location(2) uv:vec2<f32>, @location(3) color:vec4<f32>, @location(4) atlas:vec4<f32> };
struct ReflectionBox { low_fade:vec4<f32>, high_scale:vec4<f32>, center_lod:vec4<f32> };
@group(3) @binding(3) var<uniform> probe:ReflectionBox;
@group(3) @binding(4) var reflected_cube:texture_cube<f32>;
@group(3) @binding(5) var reflected_sampler:sampler;
@group(3) @binding(6) var<uniform> other_probe:ReflectionBox;
@group(3) @binding(7) var other_cube:texture_cube<f32>;
fn probe_weight(box_info:ReflectionBox,p:vec3<f32>)->f32{
    if(box_info.high_scale.w<=0.){return 0.;}
    let edge=min(p-box_info.low_fade.xyz,box_info.high_scale.xyz-p);
    return smoothstep(0.,box_info.low_fade.w,min(edge.x,min(edge.y,edge.z)));
}
fn probe_ray(box_info:ReflectionBox,p:vec3<f32>,ray:vec3<f32>)->vec3<f32>{
    let travel=select(p-box_info.low_fade.xyz,box_info.high_scale.xyz-p,ray>=vec3<f32>(0.))/max(abs(ray),vec3<f32>(0.000001));
    return p+ray*min(travel.x,min(travel.y,travel.z))-box_info.center_lod.xyz;
}
fn probe_weights(p:vec3<f32>)->vec2<f32>{
    return vec2<f32>(probe_weight(probe,p),probe_weight(other_probe,p));
}
fn local_reflection(p:vec3<f32>,ray:vec3<f32>,rough:f32,fallback:vec3<f32>,weights:vec2<f32>)->vec3<f32>{
    // Matte surfaces can use the broad environment instead of two cube reads.
    if(rough>scene.eye.w){return fallback;}
    let a=weights.x;
    let b=weights.y;
    var light=fallback*max(0.,1.-(a+b));
    if(a>0.){
        let c=textureSampleLevel(reflected_cube,reflected_sampler,probe_ray(probe,p,ray),rough*probe.center_lod.w).rgb;
        light+=c*c*(probe.high_scale.w*a);
    }
    if(b>0.){
        let c=textureSampleLevel(other_cube,reflected_sampler,probe_ray(other_probe,p,ray),rough*other_probe.center_lod.w).rgb;
        light+=c*c*(other_probe.high_scale.w*b);
    }
    return light/max(1.,a+b);
}
@group(3) @binding(2) var<uniform> baked:PlanarMap;
@group(3) @binding(0) var shadowmap:texture_depth_2d;
@group(3) @binding(1) var shadow_sampler:sampler_comparison;
@vertex fn vs(@location(0) pos:vec3<f32>,@location(1) n:vec3<f32>,@location(2) uv:vec2<f32>,@location(3) color:vec4<f32>,@location(4) j:vec4<u32>,@location(5) w:vec4<f32>,@location(6) m0:vec4<f32>,@location(7) m1:vec4<f32>,@location(8) m2:vec4<f32>,@location(9) m3:vec4<f32>,@location(10) n0:vec4<f32>,@location(11) n1:vec4<f32>,@location(12) n2:vec4<f32>,@location(13) tint:vec4<f32>,@location(14) uv1:vec2<f32>)->Out{
    var p=vec4<f32>(pos,1.);var norm=n;
    if(dot(w,vec4<f32>(1.))>0.001){
        let s=bones.m[min(j.x,63u)]*w.x+bones.m[min(j.y,63u)]*w.y+bones.m[min(j.z,63u)]*w.z+bones.m[min(j.w,63u)]*w.w;
        p=s*p;norm=(s*vec4<f32>(norm,0.)).xyz;
    }
    var o:Out;let wp=mat4x4<f32>(m0,m1,m2,m3)*p;o.clip=scene.clip*wp;o.world=wp.xyz;o.normal=mat3x3<f32>(n0.xyz,n1.xyz,n2.xyz)*norm;o.uv=uv;o.atlas=vec4<f32>(uv1,n0.w,n1.w);o.color=color*tint;return o;
}
@vertex fn vs_depth(@location(0) pos:vec3<f32>,@location(6) m0:vec4<f32>,@location(7) m1:vec4<f32>,@location(8) m2:vec4<f32>,@location(9) m3:vec4<f32>)->@builtin(position) vec4<f32>{
    return scene.clip*(mat4x4<f32>(m0,m1,m2,m3)*vec4<f32>(pos,1.));
}
fn tex_uv(i:Out,set_index:f32)->vec2<f32>{
    return select(i.uv,i.atlas.xy,set_index>0.5);
}
// Flagged foliage only. Empty lists and unflagged materials skip the box loop.
// right=(rightX,0,rightZ); forward=up×right=(rightZ,0,-rightX).
fn contact_cutout_discards(world:vec3<f32>)->bool{
    if(mat.clearcoat.w<0.5 || scene.contact_cutout_count.x<0.5){return false;}
    let count=u32(round(scene.contact_cutout_count.x));
    for(var k=0u;k<8u;k+=1u){
        if(k>=count){break;}
        let a=scene.contact_cutouts[k*2u];
        let b=scene.contact_cutouts[k*2u+1u];
        let d=world-a.xyz;
        let right=vec2<f32>(b.x,b.y);
        let fwd=vec2<f32>(b.y,-b.x);
        if(abs(d.y)<=a.w && abs(dot(d.xz,right))<=b.z && abs(dot(d.xz,fwd))<=b.w){return true;}
    }
    return false;
}
fn directional_shadow_tile_sy()->f32{
    return select(1.,0.5,scene.shadow_anchor.w>0.5);
}
fn sample_shadow_tile(tile_x:f32,tile_y:f32,tile_sx:f32,tile_sy:f32,uv:vec2<f32>,depth:f32)->f32{
    if(any(uv<vec2<f32>(0.)) || any(uv>vec2<f32>(1.)) || depth<0. || depth>1.){return 1.;}
    let border=2.0/f32(textureDimensions(shadowmap,0).x);
    let ax=clamp(tile_x+uv.x*tile_sx,tile_x+border,tile_x+tile_sx-border);
    let ay=clamp(tile_y+uv.y*tile_sy,tile_y+border,tile_y+tile_sy-border);
    return filtered_shadow(shadowmap,shadow_sampler,vec2<f32>(ax,ay),depth-0.0006);
}
fn cascade_shadow(view:mat4x4<f32>,tile_x:f32,tile_scale:f32,world:vec3<f32>)->f32{
    let shadowpos=view*vec4<f32>(world,1.);
    let uv=shadowpos.xy*vec2<f32>(0.5,-0.5)+0.5;
    let sy=directional_shadow_tile_sy();
    return sample_shadow_tile(tile_x,0.,tile_scale,sy,uv,shadowpos.z);
}
fn point_omni_shadow(world:vec3<f32>,lamp_idx:u32)->f32{
    let omni=u32(round(scene.shadow_anchor.w));
    if(omni==0u || lamp_idx+1u!=omni || scene.render_settings.z<=0.5){return 1.;}
    let lamp=scene.points[lamp_idx];
    let range=lamp.pos.w;
    if(range<=0.00001){return 1.;}
    let d=world-lamp.pos.xyz;
    let ad=abs(d);
    var face:u32;
    var forward:vec3<f32>;
    var up:vec3<f32>;
    if(ad.x>=ad.y && ad.x>=ad.z){
        if(d.x>=0.){
            face=0u;forward=vec3<f32>(1.,0.,0.);up=vec3<f32>(0.,1.,0.);
        }else{
            face=1u;forward=vec3<f32>(-1.,0.,0.);up=vec3<f32>(0.,1.,0.);
        }
    }else if(ad.y>=ad.z){
        if(d.y>=0.){
            face=2u;forward=vec3<f32>(0.,1.,0.);up=vec3<f32>(0.,0.,-1.);
        }else{
            face=3u;forward=vec3<f32>(0.,-1.,0.);up=vec3<f32>(0.,0.,1.);
        }
    }else if(d.z>=0.){
        face=4u;forward=vec3<f32>(0.,0.,1.);up=vec3<f32>(0.,1.,0.);
    }else{
        face=5u;forward=vec3<f32>(0.,0.,-1.);up=vec3<f32>(0.,1.,0.);
    }
    let depth_along=dot(d,forward);
    if(depth_along<=0.){return 1.;}
    let near=range*0.01;
    if(depth_along<near){return 1.;}
    let right=cross(forward,up);
    let u=dot(d,right)/depth_along;
    let v=-dot(d,up)/depth_along;
    let local_uv=vec2<f32>(u*0.5+0.5,v*0.5+0.5);
    let col=face%4u;
    let row=face/4u;
    let ref_depth=(1.-near/depth_along)/0.99;
    return sample_shadow_tile(f32(col)*0.25,0.5+f32(row)*0.25,0.25,0.25,local_uv,ref_depth);
}
@fragment fn fs_shadow(i:Out){
    if(contact_cutout_discards(i.world)){discard;}
    let alpha=textureSample(tex,samp,tex_uv(i,mat.flags.y)).a*i.color.a*mat.color.a;
    if (alpha<mat.params.w){discard;}
}
@fragment fn fs_depth(){}
// Replace only the diffuse environment term. Direct lamps, sun, specular
// response and contacts remain dynamic. UV axes follow world XYZ order.
fn project_diffuse(plane:Projection,p:vec3<f32>,n:vec3<f32>,fallback:vec3<f32>)->vec3<f32>{
    let count=u32(plane.origin_count.w);
    if(count<2u){return fallback;}
    let delta=p-plane.origin_count.xyz;
    let extent=plane.extent_axis;
    if(extent.w==0.){return fallback;}
    let axis=u32(abs(extent.w))-1u;
    var uv=delta.xy;
    if(axis==0u){uv=delta.yz;}
    if(axis==1u){uv=delta.xz;}
    uv=uv/extent.xy;
    let weight=max(0.,n[axis]*sign(extent.w))*(1.-smoothstep(0.,extent.z,abs(delta[axis])));
    if(weight<=0. || any(uv<vec2<f32>(0.)) || any(uv>vec2<f32>(1.))){return fallback;}
    return mix(fallback,lookup_diffuse(plane,uv*f32(count-1u)),weight);
}
fn lookup_diffuse(plane:Projection,grid:vec2<f32>)->vec3<f32>{
    let count=u32(plane.origin_count.w);
    let cell=min(vec2<u32>(grid),vec2<u32>(count-2u));
    let t=grid-vec2<f32>(cell);
    let a=u32(plane.start.x)+cell.y*count+cell.x;
    let b=a+count;
    let row0=mix(baked.pixels[a].xyz,baked.pixels[a+1u].xyz,t.x);
    let row1=mix(baked.pixels[b].xyz,baked.pixels[b+1u].xyz,t.x);
    return mix(row0,row1,t.y);
}
fn mapped_diffuse(atlas:vec4<f32>,p:vec3<f32>,n:vec3<f32>,fallback:vec3<f32>)->vec3<f32>{
    let slot=u32(round(atlas.z));
    if(slot>0u && slot<=u32(baked.counts.x) && all(atlas.xy>=vec2<f32>(0.))){
        let plane=baked.planes[slot-1u];
        let size=plane.origin_count.w;
        return lookup_diffuse(plane,clamp(atlas.xy*size-0.5,vec2<f32>(0.),vec2<f32>(size-1.)));
    }
    var result=fallback;
    for(var k=0u;k<8u;k+=1u){
        if(k>=u32(baked.counts.x)){break;}
        result=project_diffuse(baked.planes[k],p,n,result);
    }
    return result;
}
struct SurfaceNormal { geo:vec3<f32>, n:vec3<f32> };
// Must be called from uniform control flow.
fn surface_normal(i:Out,front:bool)->SurfaceNormal{
    var n=normalize(i.normal)*select(-1.,1.,front);
    let geo=n;
    if(mat.flags.x>0.5){
        let normal_uv=tex_uv(i,mat.flags.w);
        let raw_nm=textureSample(normaltex,normal_sampler,normal_uv).xyz*2.-1.;
        let scaled_nm=vec3<f32>(raw_nm.xy*mat.emissive.w,raw_nm.z);
        let nm_len2=dot(scaled_nm,scaled_nm);
        let nm=select(vec3<f32>(0.,0.,1.),scaled_nm*inverseSqrt(nm_len2),nm_len2>0.000001);
        let px=dpdx(i.world);let py=dpdy(i.world);let tx=dpdx(normal_uv);let ty=dpdy(normal_uv);
        let dx=cross(py,n);let dy=cross(n,px);let tangent=dx*tx.x+dy*ty.x;let bitangent=dx*tx.y+dy*ty.y;
        // The cotangent frame shrinks quadratically with the pixel footprint.
        // A fixed 1e-6 floor suppresses close-up relief even for valid UVs.
        let frame2=max(dot(tangent,tangent),dot(bitangent,bitangent));
        let floor2=select(1e-6,1e-18,mat.clearcoat.z>0.5);
        let f=inverseSqrt(max(floor2,frame2));
        let mapped=mat3x3<f32>(tangent*f,bitangent*f,n)*nm;
        if(dot(mapped,mapped)>1e-10){n=normalize(mapped);}
    }
    return SurfaceNormal(geo,n);
}
fn shade_lit(i:Out,base:vec4<f32>,orm:vec4<f32>,surf:SurfaceNormal)->vec3<f32>{
        let n=surf.n;let geo=surf.geo;
        let l=normalize(scene.light.xyz);let v=normalize(scene.eye.xyz-i.world);let h=normalize(l+v);
        let nv=max(dot(n,v),0.001);let nl=max(dot(n,l),0.);let nh=max(dot(n,h),0.);let vh=max(dot(v,h),0.);
        let metal=orm.b*mat.params.y;let rough=clamp(orm.g*mat.params.x,0.08,1.);
        let a2=rough*rough*rough*rough;let d=nh*nh*(a2-1.)+1.;
        let dist=a2/(3.14159265*d*d+0.000001);
        let vis=0.5/max(0.0001,nl*sqrt(nv*nv*(1.-a2)+a2)+nv*sqrt(nl*nl*(1.-a2)+a2));
        let schlick=pow(1.-vh,5.);
        let f0=mix(vec3<f32>(0.04),base.rgb,metal);let fres=f0+(1.-f0)*schlick;
        let diffuse=base.rgb*(1.-metal)*(1.-fres)/3.14159265;
        let recv=u32(round(i.atlas.w));
        var shade=1.;
        if(scene.render_settings.z>0.5 && (recv&16u)!=0u){
            if(scene.shadow_cascade.x>0.5){
                let tile_scale=scene.shadow_cascade.z;
                let dist=length(i.world-scene.shadow_anchor.xyz);
                let blend=smoothstep(scene.shadow_cascade.y*scene.shadow_cascade.w,scene.shadow_cascade.y,dist);
                if(blend==0.){
                    shade=cascade_shadow(scene.near_shadow_view,0.,tile_scale,i.world);
                }else if(blend==1.){
                    shade=cascade_shadow(scene.shadow_view,tile_scale,tile_scale,i.world);
                }else{
                    let near_sh=cascade_shadow(scene.near_shadow_view,0.,tile_scale,i.world);
                    let far_sh=cascade_shadow(scene.shadow_view,tile_scale,tile_scale,i.world);
                    shade=mix(near_sh,far_sh,blend);
                }
            }else{
                shade=cascade_shadow(scene.shadow_view,0.,1.,i.world);
            }
        }
        var indirect=base.rgb*scene.render_settings.y;
        var sun=1.;
        let coat=clamp(mat.clearcoat.x,0.,1.);
        let coat_rough=clamp(mat.clearcoat.y,0.08,1.);
        let coat_f0=vec3<f32>(0.04);
        var coat_nv=0.001;
        if(coat>0.){coat_nv=max(dot(geo,v),0.001);}
        let count=scene.environment.ground_count.w;
        if(count>=0.){
            var incoming=IncidentLight(scene.environment.sky_exposure.xyz,scene.environment.ground_count.xyz,scene.environment.sun.x);
            let directional=scene.environment.sun.z>0.5;
            var diffuse_env=vec3<f32>(0.);
            if(directional){diffuse_env=diffuse_axes(scene.environment.sides[0],incoming.sky,incoming.ground,n);}
            for(var k=0u;k<8u;k+=1u){
                if(f32(k)>=count){break;}
                let zone=scene.environment.zones[k];
                let weight=zone_weight(zone,i.world);
                if(weight>0.){
                    if(directional){
                        diffuse_env=mix(diffuse_env,diffuse_axes(scene.environment.sides[k+1u],zone.sky.xyz,zone.ground.xyz,n),weight);
                    }
                    incoming=blend_zone(incoming,zone,weight);
                }
            }
            if(!directional){diffuse_env=hemisphere(incoming,n);}
            sun=incoming.sun;
            let reflected=reflect(-v,n);
            let environment_fresnel=f0+(max(vec3<f32>(1.-rough),f0)-f0)*pow(1.-nv,5.);
            let env_avg=(incoming.sky+incoming.ground)*0.5;
            // Probe weights depend only on position and serve both layers.
            var weights=vec2<f32>(0.);
            if(!(rough>scene.eye.w) || (coat>0. && !(coat_rough>scene.eye.w))){
                weights=probe_weights(i.world);
            }
            let reflected_light=local_reflection(i.world,reflected,rough,mix(hemisphere(incoming,reflected),env_avg,rough*rough),weights);
            indirect=base.rgb*(1.-metal)*(1.-environment_fresnel)*mapped_diffuse(i.atlas,i.world,n,diffuse_env)
                +environment_fresnel*reflected_light*(1.-0.5*rough);
            if(coat>0.){
                let coat_env_fresnel=coat_f0+(max(vec3<f32>(1.-coat_rough),coat_f0)-coat_f0)*pow(1.-coat_nv,5.);
                let coat_reflected=reflect(-v,geo);
                // Identical ray and roughness give identical fallback and cube reads.
                var coat_light=reflected_light;
                if(coat_rough!=rough || any(coat_reflected!=reflected)){
                    coat_light=local_reflection(i.world,coat_reflected,coat_rough,mix(hemisphere(incoming,coat_reflected),env_avg,coat_rough*coat_rough),weights);
                }
                indirect=indirect*(1.-coat*coat_env_fresnel)+coat_env_fresnel*coat_light*(1.-0.5*coat_rough)*coat;
            }
        }
        var sun_term=sun;
        if((recv&16u)==0u){sun_term=0.;}
        var coat_direct=vec3<f32>(0.);
        var coat_atten=vec3<f32>(1.);
        if(coat>0.){
            let coat_nl=max(dot(geo,l),0.);
            let coat_nh=max(dot(geo,h),0.);
            let coat_a2=coat_rough*coat_rough*coat_rough*coat_rough;
            let coat_d=coat_nh*coat_nh*(coat_a2-1.)+1.;
            let coat_dist=coat_a2/(3.14159265*coat_d*coat_d+0.000001);
            let coat_vis=0.5/max(0.0001,coat_nl*sqrt(coat_nv*coat_nv*(1.-coat_a2)+coat_a2)+coat_nv*sqrt(coat_nl*coat_nl*(1.-coat_a2)+coat_a2));
            let coat_fres=coat_f0+(1.-coat_f0)*schlick;
            coat_direct=coat_dist*coat_vis*coat_fres*coat*coat_nl;
            coat_atten=1.-coat*coat_fres;
        }
        var rgb=indirect+((diffuse+dist*vis*fres)*nl*coat_atten+coat_direct)*scene.light.w*sun_term*shade;
        for(var j=0u;j<4u;j+=1u){
            if(f32(j)>=scene.render_settings.w){break;}
            if((recv&(1u<<j))==0u){continue;}
            let lamp=scene.points[j];let delta=lamp.pos.xyz-i.world;let dist2=max(dot(delta,delta),0.0001);
            let extent=max(0.,1.-dist2/max(lamp.pos.w*lamp.pos.w,0.00001));
            let lamp_shade=point_omni_shadow(i.world,j);
            rgb+=base.rgb*lamp.power.rgb*lamp.power.w*extent*extent*max(dot(n,delta*inverseSqrt(dist2)),0.)*lamp_shade/(1.+dist2);
        }
        var visibility=1.;
        for(var k=0u;k<8u;k+=1u){
            if(f32(k)>=scene.environment.sun.y){break;}
            visibility=min(visibility,contact_visibility(scene.environment.contacts[k],i.world,n));
        }
        rgb*=visibility;
        rgb+=mat.emissive.rgb;
        return rgb;
}
fn finish_color(color:vec3<f32>,alpha:f32,lit:bool)->vec4<f32>{
    var rgb=color;
    rgb*=scene.environment.sky_exposure.w;
    let knee=scene.environment.sun.w;
    if(knee>0. && lit){
        // Smooth roll-off on lit surfaces only. Keep unlit UI/sky and midtones intact.
        let over=max(rgb-vec3<f32>(knee),vec3<f32>(0.));
        rgb=min(rgb,vec3<f32>(knee))+over*(1.-knee)/(over+vec3<f32>(1.-knee));
    }
    if(scene.render_settings.x>0.5){rgb=select(1.055*pow(max(rgb,vec3<f32>(0.)),vec3<f32>(1./2.4))-0.055,12.92*rgb,rgb<=vec3<f32>(0.0031308));}
    return vec4<f32>(rgb,alpha);
}
@fragment fn fs(i:Out,@builtin(front_facing) front:bool)->@location(0) vec4<f32>{
    if(contact_cutout_discards(i.world)){discard;}
    let base_uv=tex_uv(i,mat.flags.y);
    let mr_uv=tex_uv(i,mat.flags.z);
    let base=sample_base(base_uv)*i.color*mat.color;
    let orm=textureSample(mr,mr_sampler,mr_uv);
    let surf=surface_normal(i,front);
    if(base.a<mat.params.w){discard;}
    var rgb=base.rgb;
    if(mat.params.z<0.5){
        rgb=shade_lit(i,base,orm,surf);
    }
    return finish_color(rgb,base.a,mat.params.z<0.5);
}
@fragment fn fs_unlit(i:Out,@builtin(front_facing) front:bool)->@location(0) vec4<f32>{
    if(contact_cutout_discards(i.world)){discard;}
    let base_uv=tex_uv(i,mat.flags.y);
    let base=sample_base(base_uv)*i.color*mat.color;
    if(base.a<mat.params.w){discard;}
    return finish_color(base.rgb,base.a,false);
}
// Lit materials without cutouts, virtual texturing or alpha cutoff.
@fragment fn fs_opaque(i:Out,@builtin(front_facing) front:bool)->@location(0) vec4<f32>{
    let base_uv=tex_uv(i,mat.flags.y);
    let mr_uv=tex_uv(i,mat.flags.z);
    let base=textureSample(tex,samp,base_uv)*i.color*mat.color;
    let orm=textureSample(mr,mr_sampler,mr_uv);
    let surf=surface_normal(i,front);
    if(base.a<mat.params.w){discard;}
    return finish_color(shade_lit(i,base,orm,surf),base.a,true);
}
// Non-paged lit contact-cutout materials. Direct base sample; keep cutout, alpha and normals.
@fragment fn fs_contact_lit(i:Out,@builtin(front_facing) front:bool)->@location(0) vec4<f32>{
    if(contact_cutout_discards(i.world)){discard;}
    let base_uv=tex_uv(i,mat.flags.y);
    let mr_uv=tex_uv(i,mat.flags.z);
    let base=textureSample(tex,samp,base_uv)*i.color*mat.color;
    let orm=textureSample(mr,mr_sampler,mr_uv);
    let surf=surface_normal(i,front);
    if(base.a<mat.params.w){discard;}
    return finish_color(shade_lit(i,base,orm,surf),base.a,true);
}
// Paged lit materials without contact cutouts. Virtual sample; skip contact tests.
@fragment fn fs_paged_lit(i:Out,@builtin(front_facing) front:bool)->@location(0) vec4<f32>{
    let base_uv=tex_uv(i,mat.flags.y);
    let mr_uv=tex_uv(i,mat.flags.z);
    let base=sample_base(base_uv)*i.color*mat.color;
    let orm=textureSample(mr,mr_sampler,mr_uv);
    let surf=surface_normal(i,front);
    if(base.a<mat.params.w){discard;}
    return finish_color(shade_lit(i,base,orm,surf),base.a,true);
}
// Same-pass opaque depth prefill. Keep the fs_opaque base sample and discard, including negative cutoff.
@fragment fn fs_opaque_depth(i:Out)->@location(0) vec4<f32>{
    let base_uv=tex_uv(i,mat.flags.y);
    let base=textureSample(tex,samp,base_uv)*i.color*mat.color;
    if(base.a<mat.params.w){discard;}
    return vec4<f32>(0.);
}
