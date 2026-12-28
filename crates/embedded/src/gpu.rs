//! Device selection shared by the standard renderer and custom passes on embedded surfaces.
#[cfg(target_os = "android")]
mod android;
mod dirty;
pub use dirty::DirtySpans;
use wgpu::*;

pub struct GraphicsDevice {
    pub adapter: Adapter,
    pub device: Device,
    pub queue: Queue,
    pub format: TextureFormat,
}

impl GraphicsDevice {
    pub async fn open(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        power: PowerPreference,
    ) -> Result<Self, String> {
        Self::open_inner(instance, surface, power, false, false, false).await
    }
    /// Request compute limits only on adapters that support the Hi-Z path.
    /// The same call retains downlevel limits on WebGL2.
    pub async fn open_with_hiz(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        power: PowerPreference,
    ) -> Result<Self, String> {
        Self::open_inner(instance, surface, power, true, false, false).await
    }
    /// Optional timestamps for diagnostics. Unsupported adapters still render.
    pub async fn open_profiled(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        power: PowerPreference,
        trace: bool,
    ) -> Result<Self, String> {
        Self::open_inner(instance, surface, power, false, trace, false).await
    }
    /// Enable block-compressed texture features supported by the adapter (BC, ETC2, ASTC).
    pub async fn open_with_texture_compression(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        power: PowerPreference,
    ) -> Result<Self, String> {
        Self::open_inner(instance, surface, power, false, false, true).await
    }
    async fn open_inner(
        instance: &Instance,
        surface: Option<&Surface<'_>>,
        power: PowerPreference,
        hiz: bool,
        trace: bool,
        texture_compression: bool,
    ) -> Result<Self, String> {
        #[cfg(target_os = "android")]
        let reusable = surface.filter(|_| {
            !hiz && !trace && !texture_compression && android::INSTANCE.get() == Some(instance)
        });
        #[cfg(target_os = "android")]
        if let Some((adapter, device, queue)) = reusable.and_then(|s| android::reuse(s, power)) {
            return Self::for_surface(adapter, device, queue, surface);
        }
        let adapter = instance
            .request_adapter(&RequestAdapterOptions {
                power_preference: power,
                compatible_surface: surface,
                force_fallback_adapter: false,
            })
            .await
            .map_err(|e| e.to_string())?;
        let compression = texture_compression_features(&adapter);
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor {
                label: Some("Game renderer"),
                required_features: {
                    let mut required = if trace {
                        adapter.features() & Features::TIMESTAMP_QUERY
                    } else {
                        Features::empty()
                    };
                    if texture_compression {
                        required |= compression;
                    }
                    required
                },
                required_limits: if hiz {
                    crate::hiz::limits(&adapter)
                } else {
                    Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits())
                },
                ..Default::default()
            })
            .await
            .map_err(|e| e.to_string())?;
        let gpu = Self::for_surface(adapter, device, queue, surface)?;
        #[cfg(target_os = "android")]
        if reusable.is_some() {
            android::retain(&gpu.adapter, &gpu.device, &gpu.queue, power);
        }
        Ok(gpu)
    }

    fn for_surface(
        adapter: Adapter,
        device: Device,
        queue: Queue,
        surface: Option<&Surface<'_>>,
    ) -> Result<Self, String> {
        let format = match surface {
            Some(s) => {
                let caps = s.get_capabilities(&adapter);
                caps.formats
                    .iter()
                    .copied()
                    .find(TextureFormat::is_srgb)
                    .or_else(|| caps.formats.first().copied())
                    .ok_or("No renderable surface format")?
            }
            None => TextureFormat::Rgba8UnormSrgb,
        };
        Ok(Self {
            adapter,
            device,
            queue,
            format,
        })
    }
}

/// Block-compressed texture features present on `adapter`.
pub fn texture_compression_features(adapter: &Adapter) -> Features {
    adapter.features()
        & (Features::TEXTURE_COMPRESSION_BC
            | Features::TEXTURE_COMPRESSION_ETC2
            | Features::TEXTURE_COMPRESSION_ASTC)
}

/// Acquire a frame, restoring the surface on resize or swapchain loss.
/// A transient timeout skips this presentation; permanent device errors propagate.
pub fn acquire(
    surface: &Surface<'_>,
    configure: impl FnOnce(),
) -> Result<Option<SurfaceTexture>, String> {
    acquire_result(|| surface.get_current_texture(), configure)
}

/// Retry `acquire` once after reconfiguring a lost or outdated surface.
fn acquire_result<T>(
    mut acquire: impl FnMut() -> Result<T, SurfaceError>,
    configure: impl FnOnce(),
) -> Result<Option<T>, String> {
    let result = match acquire() {
        Err(SurfaceError::Lost | SurfaceError::Outdated) => {
            configure();
            acquire()
        }
        other => other,
    };
    match result {
        Ok(frame) => Ok(Some(frame)),
        Err(SurfaceError::Timeout | SurfaceError::Lost | SurfaceError::Outdated) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

/// Clamp a surface extent into `[1, cap.max(1)]` on each axis.
pub fn surface_extent(width: u32, height: u32, cap: u32) -> (u32, u32) {
    let cap = cap.max(1);
    (width.clamp(1, cap), height.clamp(1, cap))
}

/// Presentable attachment sized from [`surface_extent`].
pub fn surface_config(
    format: TextureFormat,
    width: u32,
    height: u32,
    cap: u32,
    alpha_mode: CompositeAlphaMode,
) -> SurfaceConfiguration {
    let (width, height) = surface_extent(width, height, cap);
    SurfaceConfiguration {
        usage: TextureUsages::RENDER_ATTACHMENT,
        format,
        width,
        height,
        present_mode: PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: vec![],
    }
}

#[cfg(test)]
mod acquire_tests {
    use super::*;

    fn sequence<T: Clone>(
        results: &'static [Result<T, SurfaceError>],
    ) -> impl FnMut() -> Result<T, SurfaceError> {
        let mut i = 0;
        move || {
            let result = results[i].clone();
            i += 1;
            result
        }
    }

    #[test]
    fn lost_then_success() {
        let mut configured = 0;
        let got = acquire_result(
            sequence(&[Err(SurfaceError::Lost), Ok(7u8)]),
            || configured += 1,
        );
        assert_eq!(got, Ok(Some(7)));
        assert_eq!(configured, 1);
    }

    #[test]
    fn outdated_then_repeated_loss() {
        let mut configured = 0;
        let got = acquire_result(
            sequence::<u8>(&[Err(SurfaceError::Outdated), Err(SurfaceError::Lost)]),
            || configured += 1,
        );
        assert_eq!(got, Ok(None));
        assert_eq!(configured, 1);
    }

    #[test]
    fn timeout_skips_and_oom_propagates() {
        let mut configured = 0;
        assert_eq!(
            acquire_result(sequence::<u8>(&[Err(SurfaceError::Timeout)]), || configured += 1),
            Ok(None)
        );
        assert_eq!(
            acquire_result(
                sequence::<u8>(&[Err(SurfaceError::OutOfMemory)]),
                || configured += 1
            )
            .map(|_| ()),
            Err(SurfaceError::OutOfMemory.to_string())
        );
        assert_eq!(configured, 0);
    }

    #[test]
    fn configure_at_most_once() {
        let mut configured = 0;
        assert_eq!(
            acquire_result(sequence(&[Ok(1u8)]), || configured += 1),
            Ok(Some(1))
        );
        assert_eq!(configured, 0);
        assert_eq!(
            acquire_result(
                sequence::<u8>(&[Err(SurfaceError::Lost), Err(SurfaceError::Outdated)]),
                || configured += 1
            ),
            Ok(None)
        );
        assert_eq!(configured, 1);
    }

    #[test]
    fn surface_extent_limits() {
        assert_eq!(surface_extent(0, 0, 8), (1, 1));
        assert_eq!(surface_extent(9, 10, 8), (8, 8));
        assert_eq!(surface_extent(3, 4, 8), (3, 4));
        assert_eq!(surface_extent(0, 100, 0), (1, 1));
        assert_eq!(surface_extent(5, 5, 1), (1, 1));
    }

    #[test]
    fn surface_config_defaults() {
        let config = surface_config(
            TextureFormat::Bgra8UnormSrgb,
            0,
            4000,
            2048,
            CompositeAlphaMode::Opaque,
        );
        assert_eq!(config.usage, TextureUsages::RENDER_ATTACHMENT);
        assert_eq!(config.format, TextureFormat::Bgra8UnormSrgb);
        assert_eq!((config.width, config.height), (1, 2048));
        assert_eq!(config.present_mode, PresentMode::Fifo);
        assert_eq!(config.desired_maximum_frame_latency, 2);
        assert_eq!(config.alpha_mode, CompositeAlphaMode::Opaque);
        assert!(config.view_formats.is_empty());
    }
}

/// Add the SDK's depth comparison filter to a custom material shader.
pub fn shadow_shader(source: &str) -> wgpu::ShaderModuleDescriptor<'_> {
    wgpu::ShaderModuleDescriptor {
        label: Some("Surface with filtered shadows"),
        source: wgpu::ShaderSource::Wgsl(
            format!("{}\n{source}", include_str!("shadow.wgsl")).into(),
        ),
    }
}

/// Reuse a vertex allocation for a changing triangle list. Empty updates hide it.
#[derive(Default)]
pub struct DynamicTriangles {
    buffer: Option<Buffer>,
    count: u32,
}
impl DynamicTriangles {
    /// Supply tightly packed vertices matching the active pipeline.
    pub fn upload<V: bytemuck::Pod>(&mut self, device: &Device, queue: &Queue, vertices: &[V]) {
        self.count = u32::try_from(vertices.len()).expect("vertex count");
        if vertices.is_empty() {
            return;
        }
        let bytes = bytemuck::cast_slice(vertices);
        assert_eq!(bytes.len() % 4, 0);
        let size = bytes.len() as u64;
        if self.buffer.as_ref().map_or(true, |b| b.size() < size) {
            self.buffer = Some(
                device.create_buffer(&BufferDescriptor {
                    label: Some("Dynamic triangles"),
                    size: size
                        .next_power_of_two()
                        .min(device.limits().max_buffer_size),
                    usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            );
        }
        queue.write_buffer(self.buffer.as_ref().unwrap(), 0, bytes);
    }
    pub fn draw<'a>(&'a self, pass: &mut RenderPass<'a>) {
        if self.count > 0 {
            pass.set_vertex_buffer(0, self.buffer.as_ref().unwrap().slice(..));
            pass.draw(0..self.count, 0..1);
        }
    }
}

/// Draw one static triangle mesh at many world offsets. The caller binds the
/// mesh in slot zero and a pipeline that adds location 8 to the local position.
/// Only changed translations are uploaded (12 bytes per finite XYZ triple).
#[derive(Default)]
pub struct TranslationInstances {
    positions: Vec<[f32; 3]>,
    stream: DynamicTriangles,
}

impl TranslationInstances {
    pub fn layout() -> VertexBufferLayout<'static> {
        const ATTRIBUTES: [VertexAttribute; 1] = vertex_attr_array![8 => Float32x3];
        VertexBufferLayout {
            array_stride: 12,
            step_mode: VertexStepMode::Instance,
            attributes: &ATTRIBUTES,
        }
    }

    fn replace(&mut self, xyz: &[f32]) -> bool {
        let positions = xyz.chunks_exact(3).filter_map(|p| {
            p.iter()
                .all(|v| v.is_finite())
                .then_some([p[0], p[1], p[2]])
        });
        if self.positions.iter().copied().eq(positions.clone()) {
            return false;
        }
        self.positions.clear();
        self.positions.extend(positions);
        true
    }

    /// Ignore incomplete or non-finite triples. Empty input hides every copy.
    pub fn upload(&mut self, device: &Device, queue: &Queue, xyz: &[f32]) {
        if self.replace(xyz) {
            self.stream.upload(device, queue, &self.positions);
        }
    }

    pub fn draw<'a>(&'a self, pass: &mut RenderPass<'a>, vertices: u32) {
        if self.stream.count != 0 && vertices != 0 {
            pass.set_vertex_buffer(1, self.stream.buffer.as_ref().unwrap().slice(..));
            pass.draw(0..vertices, 0..self.stream.count);
        }
    }
}

#[test]
fn translations_filter_reuse_move_and_clear() {
    let mut batch = TranslationInstances::default();
    let layout = TranslationInstances::layout();
    assert_eq!(layout.array_stride, 12);
    assert_eq!(layout.step_mode, VertexStepMode::Instance);
    assert_eq!(layout.attributes[0].shader_location, 8);
    assert!(batch.replace(&[1., 2., 3., f32::NAN, 0., 0., -1., 0., 2., 4.]));
    assert_eq!(batch.positions, [[1., 2., 3.], [-1., 0., 2.]]);
    assert!(!batch.replace(&[1., 2., 3., -1., 0., 2.]));
    assert!(batch.replace(&[1., 2., 4., -1., 0., 2.]));
    assert!(batch.replace(&[]));
    assert!(!batch.replace(&[f32::INFINITY, 0., 0.]));
    assert!(batch.replace(&vec![0.; 968 * 3]));
    assert_eq!(bytemuck::cast_slice::<_, u8>(&batch.positions).len(), 11616);
}

/// Attach an externally owned native view, without owning its event loop.
///
/// # Safety
/// On Apple platforms pass a CAMetalLayer. On Android pass an acquired
/// ANativeWindow. On Windows pass an HWND on its owner thread. The window
/// must stay live on the render thread until the surface drops.
#[cfg(any(target_vendor = "apple", target_os = "android", windows))]
pub unsafe fn native_surface(
    window: *mut std::ffi::c_void,
) -> Result<(Instance, Surface<'static>), String> {
    let window = std::ptr::NonNull::new(window).ok_or("missing native window")?;
    #[cfg(target_vendor = "apple")]
    let (backends, target) = (
        Backends::METAL,
        SurfaceTargetUnsafe::CoreAnimationLayer(window.as_ptr()),
    );
    #[cfg(target_os = "android")]
    let (backends, target) = (
        Backends::VULKAN | Backends::GL,
        SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: rwh::AndroidDisplayHandle::new().into(),
            raw_window_handle: rwh::AndroidNdkWindowHandle::new(window).into(),
        },
    );
    #[cfg(windows)]
    let (backends, target) = (
        Backends::DX12 | Backends::VULKAN,
        SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: rwh::WindowsDisplayHandle::new().into(),
            raw_window_handle: rwh::Win32WindowHandle::new(
                std::num::NonZeroIsize::new(window.as_ptr() as isize).ok_or("missing HWND")?
            ).into(),
        },
    );
    #[cfg(target_os = "android")]
    let instance = {
        // Reinitializing EGL alongside Vulkan for each Android view can leave
        // a driver descriptor open per surface, even when Vulkan is selected.
        android::INSTANCE
            .get_or_init(|| Instance::new(&InstanceDescriptor { backends, ..Default::default() }))
            .clone()
    };
    #[cfg(not(target_os = "android"))]
    let instance = Instance::new(&InstanceDescriptor { backends, ..Default::default() });
    let surface = unsafe { instance.create_surface_unsafe(target) }.map_err(|e| e.to_string())?;
    Ok((instance, surface))
}
