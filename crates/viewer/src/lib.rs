//! Platform surfaces for the shared engine renderer.
mod frame_delta;
#[cfg(not(target_arch = "wasm32"))]
pub mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::run_window_with_slots;
#[cfg(not(target_arch = "wasm32"))]
mod native_ui;
#[cfg(target_os = "macos")]
mod native_audio;
#[cfg(not(target_arch = "wasm32"))]
mod native_input;
#[cfg(target_arch = "wasm32")]
mod web {
    use engine_render::{Frame, Renderer};
    use wasm_bindgen::prelude::*;
    use web_sys::HtmlCanvasElement;
    #[wasm_bindgen]
    pub struct Viewer {
        render: Renderer,
        surface: wgpu::Surface<'static>,
        presentation: crate::frame_delta::Presentation,
        inspection_camera: Option<engine_render::Camera>,
        scenery: Vec<engine_render::Entity>,
    }
    #[wasm_bindgen]
    impl Viewer {
        #[wasm_bindgen(js_name=create)]
        pub async fn create(
            canvas: HtmlCanvasElement,
            force_webgl: bool,
        ) -> Result<Viewer, JsValue> {
            Self::create_sampled(canvas,force_webgl,1).await
        }
        #[wasm_bindgen(js_name=createSampled)]
        pub async fn create_sampled(
            canvas: HtmlCanvasElement,
            force_webgl: bool,
            samples: u32,
        ) -> Result<Viewer, JsValue> {
            Self::create_profiled(canvas, force_webgl, samples, false).await
        }
        pub fn tag_gpu_frame(&mut self, frame: u32, tick: f64, district: Option<String>) {
            self.render.tag_gpu_frame(frame, tick, district)
        }
        pub fn gpu_report(&mut self) -> String {
            self.render.gpu_report().unwrap_or_default().to_string()
        }
        pub async fn create_profiled(
            canvas: HtmlCanvasElement,
            force_webgl: bool,
            samples: u32,
            trace: bool,
        ) -> Result<Viewer, JsValue> {
            console_error_panic_hook::set_once();
            let (w, h) = (canvas.width(), canvas.height());
            let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: if force_webgl {
                    wgpu::Backends::GL
                } else {
                    wgpu::Backends::BROWSER_WEBGPU
                },
                ..Default::default()
            });
            let surface = instance
                .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
                .map_err(|e| JsValue::from_str(&e.to_string()))?;
            let render = Renderer::profiled(&instance, Some(&surface), w, h, samples, trace)
                .await
                .map_err(|e| JsValue::from_str(&e))?;
            render.configure(&surface);
            Ok(Self { render, surface, presentation: Default::default(), inspection_camera: None, scenery: Vec::new() })
        }
        pub fn set_reflections(&mut self,enabled:bool){self.render.set_reflections(enabled);}
        pub fn set_highlight_knee(&mut self, threshold: f32) {
            self.render.set_highlight_knee(threshold);
        }
        /// One-time upload of ReflectionProbe[] instead of serializing maps every frame.
        pub fn set_reflection_probes(&mut self, json: &str, roughness_limit: f32) -> Result<(), JsValue> {
            if json.len() > 1_600_000 {
                return Err(JsValue::from_str("Reflection payload exceeds two 128px cubes"));
            }
            let probes = serde_json::from_str(json).map_err(|e| JsValue::from_str(&e.to_string()))?;
            self.render.set_reflection_probes(probes, roughness_limit).map_err(|e| JsValue::from_str(&e))
        }
        /// World units. Zero radius restores one tile, zero extent uses full scene depth.
        pub fn set_shadow_focus(&mut self, radius: f32, extent: f32) {
            self.render.set_shadow_focus(Some(radius), Some(extent));
        }
        pub fn set_lightmap_enabled(&mut self,enabled:bool){self.render.set_lightmap_enabled(enabled);}
        /// Flat oriented boxes, eight floats each. An empty slice clears foliage cutouts.
        pub fn set_contact_cutouts(&mut self, boxes: &[f32]) -> Result<(), JsValue> {
            self.render.set_contact_cutouts(boxes).map_err(|e| JsValue::from_str(&e))
        }
        pub fn resize(&mut self, w: u32, h: u32) {
            self.render.resize(w, h);
            self.render.configure(&self.surface);
        }
        pub fn install_glb(&mut self, key: &str, data: &[u8]) -> Result<(), JsValue> {
            self.render
                .install_glb(key, data)
                .map_err(|e| JsValue::from_str(&e))
        }
        /// Install validated indices in compacted primitive order, sharing the vertex buffers.
        pub fn install_index_lod(&mut self, key: &str, level: u32, packed: &[u32]) -> Result<(), JsValue> {
            self.render.install_index_lod(key, level, packed).map_err(|e| JsValue::from_str(&e))
        }
        pub fn select_index_lod(&mut self, key: &str, level: u32) -> Result<(), JsValue> {
            self.render.select_index_lod(key, level).map_err(|e| JsValue::from_str(&e))
        }
        pub fn install_virtual_scene(&mut self, key: &str, bytes: &[u8], width: u32, height: u32,
                                     side: u32, materials: &[u32]) -> Result<(), JsValue> {
            self.render.install_virtual_scene(key,bytes,width,height,side,materials)
                .map_err(|e| JsValue::from_str(&e))
        }
        pub fn install_geometry_page(&mut self, key:&str, first:u32, count:u32, bytes:&[u8]) -> Result<(), JsValue> {
            self.render.install_geometry_page(key, first, count, bytes).map_err(|e| JsValue::from_str(&e))
        }
        pub fn remove_geometry_page(&mut self, key:&str, first:u32) {
            self.render.remove_geometry_page(key, first);
        }
        pub fn write_texture_page(&mut self, key:&str, page:u32, slot:u32, rgba:&[u8]) -> Result<(), JsValue> {
            self.render.write_texture_page(key, page, slot, rgba).map_err(|e| JsValue::from_str(&e))
        }
        pub fn remove_texture_page(&mut self, key:&str, page:u32, slot:u32) {
            self.render.remove_texture_page(key, page, slot);
        }
        pub fn unload_glb(&mut self, key: &str) {
            self.render.unload_glb(key);
        }
        /// Render a separate frame JSON into a reused offscreen view bound to an installed
        /// single-material opaque unlit GLB mesh's base-color texture (authored UVs, no readback).
        /// Call before normal rendering; drawing `key` into itself is rejected.
        pub fn render_to_asset(
            &mut self,
            key: &str,
            width: u32,
            height: u32,
            json: &str,
            time: f32,
        ) -> Result<(), JsValue> {
            let frame: Frame =
                serde_json::from_str(json).map_err(|e| JsValue::from_str(&e.to_string()))?;
            self.render
                .render_to_asset(key, width, height, &frame, time)
                .map_err(|e| JsValue::from_str(&e))
        }
        pub fn render(&mut self, json: &str, time: f32) -> Result<(), JsValue> {
            let frame: Frame =
                serde_json::from_str(json).map_err(|e| JsValue::from_str(&e.to_string()))?;
            self.render
                .render_surface(&self.surface, &frame, time)
                .map_err(|e| JsValue::from_str(&e))
        }
        /// The player resolves asset URLs and LOD after simulation. An empty replacement hides
        /// the instance while its mesh is loading.
        pub fn render_binary(&mut self, bytes: &[u8], indices: &[u32], assets: Vec<String>, time: f32) -> Result<(), JsValue> {
            let mut frame: Frame = rmp_serde::from_slice(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?;
            if indices.len() != assets.len() { return Err(JsValue::from_str("Mismatched asset overrides")); }
            for (&index, asset) in indices.iter().zip(assets) {
                let entity = frame.entities.get_mut(index as usize).ok_or_else(|| JsValue::from_str("Invalid entity index"))?;
                if asset.is_empty() { entity.visible = false; } else { entity.asset = Some(asset); }
            }
            self.render.render_surface(&self.surface, &frame, time).map_err(|e| JsValue::from_str(&e))
        }
        pub fn apply_delta(&mut self, bytes: &[u8]) -> Result<(), JsValue> {
            self.presentation.apply(bytes).map_err(|e| JsValue::from_str(&e))
        }
        /// A diagnostic viewpoint never changes game state or saved cameras.
        pub fn inspection_camera(&mut self, json: Option<String>) -> Result<(), JsValue> {
            self.inspection_camera = json.map(|s| serde_json::from_str(&s))
                .transpose().map_err(|e| JsValue::from_str(&e.to_string()))?;
            self.render.reset_exposure();
            Ok(())
        }
        /// Independent of live delta indices. Replace only when resident scenery changes.
        pub fn set_static_draws(&mut self, json: &str) -> Result<(), JsValue> {
            self.scenery = serde_json::from_str(json).map_err(|e| JsValue::from_str(&e.to_string()))?;
            Ok(())
        }
        pub fn render_current(&mut self, indices: &[u32], assets: Vec<String>, time: f32) -> Result<(), JsValue> {
            let frame = &mut self.presentation.frame;
            if indices.len() != assets.len() || indices.iter().any(|&i| i as usize >= frame.entities.len()) {
                return Err(JsValue::from_str("Invalid asset overrides"));
            }
            for (&i, asset) in indices.iter().zip(assets) {
                let e = &mut frame.entities[i as usize];
                e.visible = !asset.is_empty();
                e.asset = Some(asset);
            }
            if let Some(camera) = &mut self.inspection_camera {
                std::mem::swap(&mut frame.camera, camera);
            }
            let live = frame.entities.len();
            frame.entities.append(&mut self.scenery);
            let result = self.render.render_surface(&self.surface, frame, time);
            self.scenery.extend(frame.entities.drain(live..));
            if let Some(camera) = &mut self.inspection_camera {
                std::mem::swap(&mut frame.camera, camera);
            }
            result.map_err(|e| JsValue::from_str(&e))
        }
        /// Supply the current physics snapshot, or an empty slice to hide the overlay.
        pub fn set_physics_debug(&mut self, bytes: &[u8]) -> Result<(), JsValue> {
            let snapshot = if bytes.is_empty() { None } else {
                Some(rmp_serde::from_slice(bytes).map_err(|e| JsValue::from_str(&e.to_string()))?)
            };
            self.render.set_physics_debug(snapshot.as_ref()).map_err(|e| JsValue::from_str(&e))
        }
        pub fn set_crowd(&mut self, actors_json:&str, near:f32, far:f32, hysteresis:f32,
            middle_hz:f32, far_hz:f32, far_shadows:bool) -> Result<(),JsValue> {
            #[derive(serde::Deserialize)]
            #[serde(untagged)]
            enum Actor { Single(bool), Part{group:String,important:bool} }
            use std::collections::HashMap;
            let input:HashMap<String,Actor>=serde_json::from_str(actors_json).map_err(|e|JsValue::from_str(&e.to_string()))?;
            let mut actors=HashMap::new();
            let mut groups=HashMap::new();
            for (id,actor) in input {
                let important=match actor {
                    Actor::Single(value)=>value,
                    Actor::Part{group,important}=>{groups.insert(id.clone(),group);important}
                };
                actors.insert(id,important);
            }
            self.render.set_crowd_groups(actors,groups,engine_render::PoseProfile {
                near,far,hysteresis,middle_hz,far_hz,far_shadows,
            }).map_err(|e|JsValue::from_str(&e))
        }
        pub fn set_reaches(&mut self,json:&str)->Result<(),JsValue>{
            let chains=serde_json::from_str(json).map_err(|e|JsValue::from_str(&e.to_string()))?;
            self.render.set_reaches(chains).map_err(|e|JsValue::from_str(&e))
        }
        pub fn set_pose_points(&mut self,json:&str)->Result<(),JsValue>{
            let points=serde_json::from_str(json).map_err(|e|JsValue::from_str(&e.to_string()))?;
            self.render.set_pose_points(points).map_err(|e|JsValue::from_str(&e))
        }
        pub fn pose_points(&self)->String{serde_json::to_string(&self.render.pose_points()).unwrap()}
        pub fn set_pose_contacts(&mut self,windows_json:&str)->Result<(),JsValue>{
            let windows=serde_json::from_str(windows_json).map_err(|e|JsValue::from_str(&e.to_string()))?;
            self.render.set_pose_contacts(windows).map_err(|e|JsValue::from_str(&e))
        }
        pub fn set_pose_contact_lead(&mut self,seconds:f32)->Result<(),JsValue>{
            self.render.set_pose_contact_lead(seconds).map_err(|e|JsValue::from_str(&e))
        }
        pub fn set_pose_smoothing(&mut self,enabled:bool){self.render.set_pose_smoothing(enabled);}
        pub fn set_incremental_uploads(&mut self, enabled: bool) {
            self.render.set_incremental_uploads(enabled);
        }
        pub fn resource_stats(&self) -> String {
            self.render.resource_stats().to_string()
        }
        pub fn stats(&self) -> String {
            self.render.stats().to_string()
        }
        pub fn backend(&self) -> String {
            self.render.backend.clone()
        }
    }
}
