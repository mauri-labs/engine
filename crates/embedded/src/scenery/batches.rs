//! Each encoded pass owns its streams until submission. Queue writes happen
//! before the entire command buffer, including both independent reflections.
use super::*;
use wgpu::{Buffer, BufferUsages as Usage};

#[derive(Default)]
struct Stream<T> {
    gpu: Option<Buffer>,
    previous: Vec<T>,
}
impl<T: bytemuck::Pod> Stream<T> {
    fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        next: &mut Vec<T>,
        usage: Usage,
        compute: bool,
    ) -> &Buffer {
        let usage = usage
            | Usage::COPY_DST
            | if compute {
                Usage::STORAGE
            } else {
                Usage::empty()
            };
        let data = bytemuck::cast_slice::<T, u8>(next);
        let len = data.len().max(4) as u64;
        if self.gpu.as_ref().is_none_or(|b| {
            b.size() < len || b.usage() != usage || b.size() > len.saturating_mul(4).max(256 * 1024)
        }) {
            self.gpu = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Visible scenery"),
                size: len.next_multiple_of(65536),
                usage,
                mapped_at_creation: false,
            }));
            self.previous.clear();
        }
        let gpu = self.gpu.as_ref().unwrap();
        for range in changed_pages(bytemuck::cast_slice(&self.previous), data).iter().map(|(first, end)| {
            first * PAGE..(end * PAGE).min(data.len())
        }) {
            queue.write_buffer(gpu, range.start as u64, &data[range]);
        }
        // The newly assembled list already is an exact CPU mirror. Retain it
        // for the next diff and recycle the old allocation across scene passes.
        std::mem::swap(&mut self.previous, next);
        next.clear();
        if self.previous.capacity()
            > self
                .previous
                .len()
                .saturating_mul(4)
                .max(262144 / std::mem::size_of::<T>())
        {
            self.previous.shrink_to_fit();
        }
        gpu
    }
}

const PAGE: usize = 4096;
const PAGE_GAP: usize = 1;
const PAGE_WRITES: usize = 4;

// Page slots for DirtySpans. Skip the scan when nothing changed or the
// previous mirror is empty after a grow, truncate-to-empty, or buffer rebuild.
fn changed_pages(old: &[u8], new: &[u8]) -> crate::gpu::DirtySpans<PAGE_WRITES> {
    let mut dirty = crate::gpu::DirtySpans::new(PAGE_GAP);
    if new.is_empty() || old == new {
        return dirty;
    }
    let pages = new.len().div_ceil(PAGE);
    if old.is_empty() {
        dirty.cover(0, pages);
        return dirty;
    }
    for (i, page) in new.chunks(PAGE).enumerate() {
        let start = i * PAGE;
        if old.get(start..start + page.len()) != Some(page) {
            dirty.mark(i);
        }
    }
    dirty
}

#[derive(Default)]
pub(super) struct Streams {
    idle: u8,
    pub(super) plan: Option<(Mat4, Vec3, f32)>,
    pub(super) stats: [u32; 14],
    pub(super) work: crate::frame::StaticWork,
    pub(super) clusters: ClusterStats,
    commands: Vec<Command>,
    indices: Stream<u32>,
    instances: Stream<u8>,
}
impl Streams {
    pub(super) fn invalidate(&mut self) {
        self.plan = None;
        self.commands.clear();
    }
    pub(super) fn recent(&mut self) -> bool {
        self.idle += 1;
        self.idle <= 120
    }
    pub(super) fn cpu_bytes(&self) -> u64 {
        (4 * self.indices.previous.capacity()
            + self.instances.previous.capacity()
            + self.commands.capacity() * std::mem::size_of::<Command>()
            + self
                .commands
                .iter()
                .map(|c| c.spans.capacity() * std::mem::size_of::<Span>())
                .sum::<usize>()) as u64
    }
    pub(super) fn gpu_bytes(&self) -> u64 {
        [&self.indices.gpu, &self.instances.gpu]
            .into_iter()
            .map(|s| s.as_ref().map_or(0, Buffer::size))
            .sum()
    }
}

struct Command {
    local: bool,
    counts: [u32; 2],
    vertex: (Buffer, Range<u64>),
    instance: (Buffer, Range<u64>),
    index: (Buffer, Range<u64>, wgpu::IndexFormat),
    spans: Vec<Span>,
}
struct Span {
    animated: bool,
    bounds: Option<(Vec3, Vec3)>,
    count: u32,
}
struct ModelDraw<'a> {
    geometry: &'a Geometry,
    parts: Vec<(Span, &'a [u8])>,
}
enum Source<'a> {
    Local(&'a Buffer, Range<u64>),
    Shared(&'a Geometry, Range<u64>),
}
#[derive(Default)]
pub(super) struct Scratch {
    indices: Vec<u32>,
    placements: Vec<u8>,
}

impl Scratch {
    pub(super) fn bytes(&self) -> u64 {
        (4 * self.indices.capacity() + self.placements.capacity()) as u64
    }
}

#[derive(Default)]
pub(super) struct List<'a> {
    indices: Vec<u32>,
    local: Vec<(Source<'a>, Vec<Span>)>,
    models: Vec<ModelDraw<'a>>,
    lookup: HashMap<*const Buffers, usize>,
}
impl<'a> List<'a> {
    pub(super) fn new(scratch: &mut Scratch) -> Self {
        Self {
            indices: std::mem::take(&mut scratch.indices),
            ..Self::default()
        }
    }

    pub(super) fn mesh(
        &mut self,
        vertex: &'a Buffer,
        bounds: Option<(Vec3, Vec3)>,
        animated: bool,
        append: impl FnOnce(&mut Vec<u32>),
    ) -> u32 {
        let start = self.indices.len();
        append(&mut self.indices);
        let count = (self.indices.len() - start) as u32;
        if count == 0 {
            return 0;
        }
        if !matches!(self.local.last(), Some((Source::Local(v, _), _)) if *v == vertex) {
            self.local
                .push((Source::Local(vertex, start as u64 * 4..0), vec![]));
        }
        let (Source::Local(_, range), spans) = self.local.last_mut().unwrap() else {
            unreachable!()
        };
        range.end = self.indices.len() as u64 * 4;
        spans.push(Span {
            bounds,
            count,
            animated,
        });
        count
    }
    pub(super) fn model(
        &mut self,
        map: &'a Map,
        d: &'a Draw,
        bounds: Option<(Vec3, Vec3)>,
        animated: bool,
    ) {
        let geometry = &d.geometry;
        let id = Arc::as_ptr(geometry.shared.as_ref().unwrap());
        let i = *self.lookup.entry(id).or_insert_with(|| {
            self.models.push(ModelDraw {
                geometry,
                parts: vec![],
            });
            self.models.len() - 1
        });
        self.models[i].parts.push((
            Span {
                animated,
                bounds,
                count: d.count,
            },
            &map.instances[d.instances.start as usize..d.instances.end as usize],
        ));
    }
    pub(super) fn prepare(
        mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        streams: &mut Streams,
        scratch: &mut Scratch,
        compute: bool,
    ) -> u32 {
        streams.commands.clear();
        streams.work = Default::default();
        let placements = &mut scratch.placements;
        placements.extend_from_slice(bytemuck::bytes_of(&pack_instance(UNIT)));
        let unit = 0..placements.len() as u64;
        for model in self.models {
            let start = placements.len() as u64;
            let spans = model
                .parts
                .into_iter()
                .map(|(span, data)| {
                    placements.extend_from_slice(data);
                    span
                })
                .collect();
            self.local.push((
                Source::Shared(model.geometry, start..placements.len() as u64),
                spans,
            ));
        }
        let indices =
            streams
                .indices
                .upload(device, queue, &mut self.indices, Usage::INDEX, compute);
        scratch.indices = self.indices;
        let instances = streams
            .instances
            .upload(device, queue, placements, Usage::VERTEX, compute);
        let calls = self.local.len() as u32;
        for (source, spans) in self.local {
            let (local, vertex, index, instance, counts) = match source {
                Source::Local(v, r) => {
                    let n = ((r.end - r.start) / 4) as u32;
                    (
                        true,
                        (v, 0..v.size()),
                        (indices, r, wgpu::IndexFormat::Uint32),
                        (instances, unit.clone()),
                        [n, 1],
                    )
                }
                Source::Shared(g, r) => {
                    let b = g.shared.as_ref().unwrap();
                    let n = ((r.end - r.start) / unit.end) as u32;
                    (
                        false,
                        (&b.vertices, g.vertices.clone()),
                        (&b.indices, g.indices.clone(), g.format),
                        (instances, r),
                        [g.count, n],
                    )
                }
            };
            // A local span counts indices, a shared span counts instances.
            // Mixed commands remain on a cache hit even if part is static.
            let mut mixed_or_animated = false;
            for span in &spans {
                let triangles = if local {
                    span.count / 3
                } else {
                    (counts[0] / 3).saturating_mul(span.count)
                };
                let total = if span.animated {
                    mixed_or_animated = true;
                    &mut streams.work.dynamic_triangles
                } else {
                    &mut streams.work.static_triangles
                };
                *total = total.saturating_add(triangles);
            }
            if mixed_or_animated {
                streams.work.dynamic_draws += 1;
            } else {
                streams.work.static_draws += 1;
            }
            streams.commands.push(Command {
                local,
                counts,
                vertex: (vertex.0.clone(), vertex.1),
                instance: (instance.0.clone(), instance.1),
                index: (index.0.clone(), index.1, index.2),
                spans: if compute { spans } else { Vec::new() },
            });
        }
        calls
    }
}

impl Streams {
    pub(super) fn replay(
        &mut self,
        mut pass: Option<&mut wgpu::RenderPass<'_>>,
        mut hiz: Option<&mut crate::hiz::HiZ>,
    ) {
        self.idle = 0;
        for c in &self.commands {
            let counts = c.counts;
            let vertex = (&c.vertex.0, c.vertex.1.clone());
            let instance = (&c.instance.0, c.instance.1.clone());
            let index = (&c.index.0, c.index.1.clone(), c.index.2);
            if let Some(h) = hiz.as_deref_mut() {
                h.push_batch(
                    c.local,
                    counts,
                    vertex,
                    instance,
                    index,
                    c.spans.iter().map(|s| (s.bounds, s.count)),
                );
            } else if let Some(p) = pass.as_deref_mut() {
                p.set_vertex_buffer(0, vertex.0.slice(vertex.1));
                p.set_vertex_buffer(1, instance.0.slice(instance.1));
                p.set_index_buffer(index.0.slice(index.1), index.2);
                p.draw_indexed(0..counts[0], 0, 0..counts[1]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn byte_ranges(old: &[u8], new: &[u8]) -> Vec<Range<usize>> {
        changed_pages(old, new)
            .iter()
            .map(|(first, end)| first * PAGE..(end * PAGE).min(new.len()))
            .collect()
    }

    #[test]
    fn updates_only_changed_pages_and_truncates_without_upload() {
        let old = vec![0; 16384];
        assert_eq!(byte_ranges(&old, &old[..1024]), Vec::<Range<usize>>::new());
        let mut new = old.clone();
        new[5000] = 1;
        assert_eq!(byte_ranges(&old, &new), vec![4096..8192]);
        new[12288] = 2;
        assert_eq!(byte_ranges(&old, &new[..12292]), vec![4096..8192, 12288..12292]);
        assert_eq!(byte_ranges(&old[..8192], &old), vec![8192..16384]);
        assert_eq!(byte_ranges(&old, &old), Vec::<Range<usize>>::new());
        assert_eq!(byte_ranges(&[], &old), vec![0..16384]);
        new[16383] = 3;
        assert_eq!(
            byte_ranges(&old, &new),
            vec![4096..8192, 12288..16384]
        );
    }

    #[test]
    fn sparse_page_writes_saturate_at_four_spans() {
        let old = vec![0u8; PAGE * 12];
        let mut new = old.clone();
        for page in [0usize, 2, 4, 6, 8, 10] {
            new[page * PAGE] = 1;
        }
        let ranges = byte_ranges(&old, &new);
        assert_eq!(ranges.len(), 4);
        for page in [0usize, 2, 4, 6, 8, 10] {
            let at = page * PAGE;
            assert!(ranges.iter().any(|range| range.contains(&at)));
        }
        assert_eq!(ranges[3], 6 * PAGE..11 * PAGE);
    }
}
