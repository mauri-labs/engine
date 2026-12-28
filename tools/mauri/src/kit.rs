//! Agent-facing GLB processing. A recipe stages its outputs in memory before one commit.
use crate::{
    common::{sha, source_path},
    kit_attach, kit_mesh, kit_rig, kit_skin, kit_split,
    project::Project,
    transaction::{self, Change},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

const MAX: usize = 32 * 1024 * 1024;
fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("expected {k}"))
}
fn list<'a>(v: &'a Value, k: &str, limit: usize) -> Result<&'a Vec<Value>> {
    v[k].as_array()
        .filter(|a| (1..=limit).contains(&a.len()))
        .with_context(|| format!("{k} must contain 1..={limit} entries"))
}
fn positive(v: &Value, key: &str) -> Result<f32> {
    v[key]
        .as_f64()
        .map(|n| n as f32)
        .filter(|n| n.is_finite() && *n > 0.)
        .with_context(|| format!("expected positive {key}"))
}
fn path(s: &str) -> Result<()> {
    source_path(s)?;
    ensure!(s.ends_with(".glb"), "Expected .glb");
    Ok(())
}

struct Batch<'a> {
    project: &'a Project,
    outputs: Vec<Change>,
    loaded: usize,
    size: usize,
}
fn placed(bytes: Vec<u8>, step: &Value) -> Result<Vec<u8>> {
    if step.get("translation").is_none()
        && step.get("scale").is_none()
        && step.get("rotation").is_none()
    {
        return Ok(bytes);
    }
    let (mut doc, bin) = parse_glb(&bytes)?;
    let mut node = json!({});
    for (key, n) in [("translation", 3), ("scale", 3), ("rotation", 4)] {
        if let Some(a) = step.get(key) {
            let t: Vec<f32> = serde_json::from_value(a.clone())?;
            ensure!(
                t.len() == n && t.iter().all(|v| v.is_finite()),
                "invalid {key}"
            );
            if key == "scale" {
                ensure!(t.iter().all(|v| *v > 0.), "positive scale required")
            }
            if key == "rotation" {
                ensure!(
                    (t.iter().map(|x| x * x).sum::<f32>() - 1.).abs() < 1e-4,
                    "expected unit quaternion"
                )
            }
            node[key] = a.clone();
        }
    }
    ensure!(
        doc["scenes"].as_array().is_some_and(|s| s.len() == 1),
        "expected single garment scene"
    );
    node["children"] = doc["scenes"][0]["nodes"].clone();
    let nodes = doc["nodes"].as_array_mut().context("missing nodes")?;
    let id = nodes.len();
    nodes.push(node);
    doc["scenes"][0]["nodes"] = json!([id]);
    write_glb(&doc, &bin)
}

impl Batch<'_> {
    fn read(&mut self, s: &str) -> Result<Vec<u8>> {
        path(s)?;
        let bytes = if let Some(c) = self.outputs.iter().find(|c| c.path == s) {
            c.after.clone().context("missing staged GLB")?
        } else {
            self.project.read(s)?
        };
        self.loaded += bytes.len();
        ensure!(self.loaded <= 4 * MAX, "input budget exceeded");
        check(&bytes)?;
        Ok(bytes)
    }
    fn put(&mut self, s: &str, data: Vec<u8>) -> Result<Value> {
        path(s)?;
        ensure!(
            !self.project.resolve(s)?.try_exists()?
                && !self.outputs.iter().any(|x| x.path.eq_ignore_ascii_case(s)),
            "Output already exists: {s}"
        );
        self.size += data.len();
        ensure!(
            self.size <= 2 * MAX && data.len() <= MAX && self.outputs.len() < 128,
            "output budget exceeded"
        );
        check(&data)?;
        let meta = json!({"path":s,"bytes":data.len(),"sha256":sha(&data)});
        self.outputs.push(Change {
            path: s.to_string(),
            before: None,
            after: Some(data),
        });
        Ok(meta)
    }
}

pub(crate) fn parse_glb(bytes: &[u8]) -> Result<(Value, Vec<u8>)> {
    ensure!(
        bytes.len() >= 20 && u32::from_le_bytes(bytes[8..12].try_into()?) as usize == bytes.len(),
        "bad GLB length"
    );
    let raw = gltf::binary::Glb::from_slice(bytes)?;
    let mut bin = raw.bin.unwrap_or_default().into_owned();
    let doc: Value = serde_json::from_slice(&raw.json)?;
    if let Some(n) = doc.pointer("/buffers/0/byteLength").and_then(Value::as_u64) {
        ensure!(
            n <= bin.len() as u64 && bin.len() as u64 - n <= 3,
            "invalid BIN length"
        );
        bin.truncate(n as usize);
    }
    Ok((doc, bin))
}
pub(crate) use crate::import::write_glb;
pub(crate) fn check(bytes: &[u8]) -> Result<()> {
    // gltf-json validates POSITION bounds by indexing directly into the accessor table.
    let (doc, _) = parse_glb(bytes)?;
    let count = doc["accessors"].as_array().map_or(0, Vec::len);
    for mesh in doc["meshes"].as_array().into_iter().flatten() {
        for pr in mesh["primitives"].as_array().into_iter().flatten() {
            ensure!(
                pr["attributes"]["POSITION"]
                    .as_u64()
                    .is_some_and(|i| i < count as u64),
                "invalid POSITION"
            );
        }
    }
    drop(doc);
    let doc = gltf::Gltf::from_slice(bytes)?;
    let bin = doc.blob.as_ref().context("embedded GLB required")?;
    ensure!(
        doc.buffers().len() == 1
            && doc
                .buffers()
                .all(|b| matches!(b.source(), gltf::buffer::Source::Bin) && b.length() <= bin.len())
            && doc
                .images()
                .all(|i| matches!(i.source(), gltf::image::Source::View { .. })),
        "No external resources"
    );
    ensure!(
        doc.nodes().len() <= 4096 && doc.accessors().len() <= 16384,
        "too many nodes/accessors"
    );
    for v in doc.views() {
        ensure!(
            v.offset()
                .checked_add(v.length())
                .is_some_and(|n| n <= bin.len()),
            "invalid bufferView"
        )
    }
    for a in doc.accessors() {
        let v = a.view().context("missing view")?;
        let stride = v.stride().unwrap_or(a.size());
        ensure!(
            a.sparse().is_none()
                && a.count() > 0
                && a.count() <= 2_000_000
                && stride >= a.size()
                && a.offset()
                    .checked_add(stride * (a.count() - 1) + a.size())
                    .is_some_and(|n| n <= v.length()),
            "unsupported accessor"
        );
    }
    // Refuse cyclic, multiply parented or excessively deep graphs before walking any hierarchy.
    let mut parent = vec![None; doc.nodes().len()];
    for n in doc.nodes() {
        for child in n.children() {
            ensure!(
                parent[child.index()].replace(n.index()).is_none(),
                "multiple parents"
            )
        }
    }
    for i in 0..parent.len() {
        let mut it = Some(i);
        for _ in 0..128 {
            it = it.and_then(|j| parent[j]);
            if it.is_none() {
                break;
            }
        }
        ensure!(it.is_none(), "cycle or hierarchy too deep")
    }
    Ok(())
}

struct Surface {
    p: Vec<[f32; 3]>,
    f: Vec<[u32; 3]>,
}
fn surface(bytes: &[u8]) -> Result<Surface> {
    let glb = gltf::Gltf::from_slice(bytes)?;
    ensure!(
        glb.meshes().len() == 1
            && glb.nodes().len() == 1
            && glb.skins().len() == 0
            && glb.animations().len() == 0,
        "expected single static sheet"
    );
    let n = glb.nodes().next().context("missing sheet node")?;
    ensure!(
        n.transform().matrix()
            == [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [0., 0., 0., 1.]
            ],
        "bake node transform first"
    );
    let mesh = n.mesh().context("missing mesh")?;
    ensure!(mesh.primitives().len() == 1, "expected one primitive");
    let pr = mesh.primitives().next().context("missing primitive")?;
    ensure!(
        pr.mode() == gltf::mesh::Mode::Triangles && pr.morph_targets().len() == 0,
        "expected plain triangles"
    );
    let r = pr.reader(|_| glb.blob.as_deref());
    let p: Vec<_> = r.read_positions().context("expected POSITION")?.collect();
    let idx: Vec<_> = r
        .read_indices()
        .context("expected indices")?
        .into_u32()
        .collect();
    ensure!(
        p.len() <= 600000
            && p.iter().flatten().all(|x| x.is_finite())
            && !idx.is_empty()
            && idx.len() <= 900000
            && idx.len() % 3 == 0
            && idx.iter().all(|&i| (i as usize) < p.len()),
        "invalid or excessive geometry"
    );
    Ok(Surface {
        p,
        f: idx.as_chunks::<3>().0.to_vec(),
    })
}
impl Surface {
    fn bounds(&self, faces: &[usize]) -> [[f32; 3]; 2] {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for &i in faces {
            for v in self.f[i] {
                for (j, &x) in self.p[v as usize].iter().enumerate() {
                    lo[j] = lo[j].min(x);
                    hi[j] = hi[j].max(x)
                }
            }
        }
        [lo, hi]
    }
}
fn repaired(bytes: &[u8], f: &[[u32; 3]], extra: &[[u32; 3]]) -> Result<Vec<u8>> {
    let (mut j, mut bin) = parse_glb(bytes)?;
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let off = bin.len();
    for i in f.iter().chain(extra).flatten() {
        bin.extend_from_slice(&i.to_le_bytes())
    }
    let views = j["bufferViews"].as_array_mut().context("expected views")?;
    let vi = views.len();
    views.push(json!({"buffer":0,"byteOffset":off,"byteLength":bin.len()-off,"target":34963}));
    let ai = j["meshes"][0]["primitives"][0]["indices"]
        .as_u64()
        .context("expected index accessor")? as usize;
    j["accessors"][ai] = json!({"bufferView":vi,"type":"SCALAR","count":3*(f.len()+extra.len()),"componentType":5125});
    j["buffers"][0]["byteLength"] = json!(bin.len());
    write_glb(&j, &bin)
}

type Groups = Vec<(String, Vec<usize>)>;
struct Grid {
    cols: usize,
    rows: usize,
    lead: f32,
    first: usize,
    bins: Groups,
}
fn grid(v: &Value) -> Result<Grid> {
    let cols = v["columns"]
        .as_u64()
        .filter(|n| (1..=64).contains(n))
        .context("columns 1..64")? as usize;
    let ids = list(v, "ids", 128)?;
    let lead = v
        .get("leadWidth")
        .map(|x| {
            x.as_f64()
                .filter(|w| *w > 0. && *w < 1.)
                .context("invalid leadWidth")
        })
        .transpose()?
        .unwrap_or(0.) as f32;
    let first = usize::from(lead > 0.);
    ensure!(
        ids.len() > first && (ids.len() - first) % cols == 0,
        "ids must cover full rows plus optional leading character"
    );
    let rows = (ids.len() - first) / cols;
    let mut seen = HashSet::new();
    let mut bins = Vec::new();
    for id in ids {
        let id = id.as_str().context("expected string id")?;
        ensure!(
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
                && seen.insert(id.to_ascii_lowercase()),
            "Invalid or duplicate id: {id}"
        );
        bins.push((id.to_string(), Vec::<usize>::new()));
    }
    Ok(Grid {
        cols,
        rows,
        lead,
        first,
        bins,
    })
}

fn plan(v: &Value) -> Result<Value> {
    let Grid {
        cols,
        rows,
        lead,
        first,
        bins,
    } = grid(v)?;
    let budget = v["triangleBudget"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("expected triangleBudget")?;
    let mut prompt=String::from("Orthographic game asset reference on white. No shadows, text or frames. Leave clear gaps between every silhouette. ");
    if first == 1 {
        prompt.push_str(&format!(
            "One full-height {} at the left occupying {:.1}% of the width. To its right, ",
            bins[0].0,
            lead * 100.
        ));
    }
    prompt.push_str(&format!(
        "draw exactly {rows} rows of {cols} isolated objects, one per equal cell. "
    ));
    for (i, row) in bins[first..].chunks(cols).enumerate() {
        prompt.push_str(&format!(
            "Row {} contains {}. ",
            i + 1,
            row.iter()
                .map(|b| b.0.replace(['-', '_'], " "))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut audit = json!({"op":"audit","path":v["path"],"columns":cols,"ids":v["ids"]});
    if first == 1 {
        audit["leadWidth"] = v["leadWidth"].clone();
    }
    Ok(
        json!({"op":"plan","prompt":prompt,"rows":rows,"columns":cols,"meanTriangles":budget/bins.len() as u64,"audit":audit}),
    )
}

// All cell coordinates are relative to the sheet's XY extent, with Y down.
fn layout(v: &Value, s: &Surface, parts: &[Vec<usize>]) -> Result<(Groups, Value)> {
    let Grid {
        cols,
        rows,
        lead,
        first,
        mut bins,
    } = grid(v)?;

    let [min, max] = s.bounds(&(0..s.f.len()).collect::<Vec<_>>());
    let (w, h) = (max[0] - min[0], max[1] - min[1]);
    ensure!(
        w.is_finite() && h.is_finite() && w > 0. && h > 0.,
        "invalid XY bounds"
    );
    let mut counts = vec![0; bins.len()];
    let mut warnings = Vec::new();
    for (i, faces) in parts.iter().enumerate() {
        let [a, b] = s.bounds(faces);
        let x = ((a[0] - min[0]) + (b[0] - a[0]) / 2.) / w;
        let y = ((max[1] - b[1]) + (b[1] - a[1]) / 2.) / h;
        let (j, cw, ch) = if x < lead {
            (0, lead, 1.)
        } else {
            let c = (((x - lead) / (1. - lead) * cols as f32) as usize).min(cols - 1);
            let r = ((y * rows as f32) as usize).min(rows - 1);
            (
                first + r * cols + c,
                (1. - lead) / cols as f32,
                1. / rows as f32,
            )
        };
        if ((b[0] - a[0]) / w > cw * 1.20 || (b[1] - a[1]) / h > ch * 1.20) && warnings.len() < 128
        {
            warnings.push(i)
        }
        bins[j].1.extend(faces.iter().copied());
        counts[j] += 1;
    }
    let mut cells = Vec::new();
    for (i, (id, f)) in bins.iter().enumerate() {
        let mut cell = json!({"id":id,"triangles":f.len(),"components":counts[i],"bounds":(!f.is_empty()).then(||s.bounds(f))});
        if !f.is_empty() {
            let mut local = Vec::with_capacity(f.len() * 3);
            let mut triangles = Vec::with_capacity(f.len());
            for &face in f {
                let j = local.len() as u32;
                local.extend(s.f[face].map(|i| s.p[i as usize]));
                triangles.push([j, j + 1, j + 2]);
            }
            let (_, stats) = kit_mesh::analyze(&local, &triangles)?;
            for key in ["boundaryEdges", "nonManifoldEdges", "degenerateFaces"] {
                cell[key] = stats[key].clone();
            }
        }
        cells.push(cell);
    }
    let ok = warnings.is_empty()
        && bins.iter().all(|(_, g)| !g.is_empty())
        && bins.iter().map(|(_, f)| f.len()).sum::<usize>() == s.f.len();
    Ok((
        bins,
        json!({"cells":cells,"oversized":warnings,"complete":ok}),
    ))
}

impl Batch<'_> {
    fn step(&mut self, v: &Value) -> Result<Value> {
        let op = string(v, "op")?;
        let input = string(v, "path")?;
        path(input)?;
        let allowed=match op{
          "plan"=>"columns ids leadWidth triangleBudget",
          "audit"=>"sha256 columns ids leadWidth",
          "split"=>"sha256 columns ids leadWidth select normalize output directory",
          "repair"=>"sha256 maxEdges maxSpan output",
          "lod"=>"sha256 output ratio",
          "inspect"=>"sha256",
          "animate"=>"sha256 clips output",
          "attach"=>"sha256 items output",
          "bind"=>"sha256 output garment translation rotation scale keepBody bones maxDistance depthProfile",
          _=>bail!("unknown operation {op}"),
        };
        for k in v.as_object().context("expected step object")?.keys() {
            ensure!(
                matches!(k.as_str(), "op" | "path") || allowed.split_whitespace().any(|a| a == k),
                "unsupported parameter {k} for {op}"
            );
        }
        if op == "plan" {
            return plan(v);
        }
        if op == "audit" && v.get("ids").is_none() {
            ensure!(
                v.get("columns").is_none() && v.get("leadWidth").is_none(),
                "missing ids"
            );
        }
        if op == "repair" {
            path(string(v, "output")?)?;
        }
        let data = self.read(input)?;
        let mut r = json!({"op":op,"path":input,"sourceSha256":sha(&data)});
        if let Some(hash) = v.get("sha256") {
            ensure!(hash == &r["sourceSha256"], "source revision changed")
        }
        let output = || string(v, "output");
        let out = match op {
            "audit" | "split" | "repair" => {
                let s = surface(&data)?;
                let (parts, report) = kit_mesh::analyze(&s.p, &s.f)?;
                r["triangles"] = json!(s.f.len());
                r["topology"] = report;
                if op == "repair" {
                    let n = v["maxEdges"]
                        .as_u64()
                        .filter(|x| (3..=64).contains(x))
                        .context("maxEdges 3..64")?;
                    let extra = kit_mesh::fill(&s.p, &s.f, n as usize, positive(v, "maxSpan")?)?;
                    r["addedTriangles"] = json!(extra.len());
                    if extra.is_empty() {
                        r["review"] = json!("No safe patch found. No file created.");
                        return Ok(r);
                    }
                    let o = repaired(&data, &s.f, &extra)?;
                    let patched = surface(&o)?;
                    r["after"] = kit_mesh::analyze(&patched.p, &patched.f)?.1;
                    ensure!(
                        r["after"]["boundaryEdges"].as_u64()
                            < r["topology"]["boundaryEdges"].as_u64()
                            && r["after"]["nonManifoldEdges"] == r["topology"]["nonManifoldEdges"],
                        "unsafe repair"
                    );
                    o
                } else {
                    if v.get("ids").is_none() && op == "audit" {
                        r["parts"] = json!(parts
                            .iter()
                            .take(128)
                            .map(|g| json!({"triangles":g.len(),"bounds":s.bounds(g)}))
                            .collect::<Vec<_>>());
                        return Ok(r);
                    }
                    let (mut bins, grid) = layout(v, &s, &parts)?;
                    r["layout"] = grid;
                    if op == "audit" {
                        return Ok(r);
                    }
                    ensure!(
                        r["layout"]["complete"] == true,
                        "ambiguous sheet or missing cells, use audit"
                    );
                    if v.get("select").is_some() {
                        let keep = list(v, "select", 128)?;
                        bins.retain(|(name, _)| keep.iter().any(|id| id.as_str() == Some(name)));
                        ensure!(keep.len() == bins.len(), "unknown or duplicate selection");
                    }
                    let normalize = v
                        .get("normalize")
                        .map(|x| x.as_bool().context("expected boolean normalize"))
                        .transpose()?
                        .unwrap_or(false);
                    if let Some(dir) = v.get("directory") {
                        ensure!(v.get("output").is_none(), "choose directory or output");
                        let dir = dir.as_str().context("expected directory")?;
                        let mut files = Vec::new();
                        for bin in bins {
                            let p = format!("{dir}/{}.glb", bin.0);
                            files.push(self.put(&p, kit_split::split(&data, &[bin], normalize)?)?)
                        }
                        r["files"] = json!(files);
                        return Ok(r);
                    }
                    kit_split::split(&data, &bins, normalize)?
                }
            }
            "lod" => {
                let ratio = v["ratio"].as_f64().context("expected ratio")?;
                let result = crate::lod::simplify(&data, ratio)?;
                r["changed"] = json!(result != data);
                result
            }
            "inspect" => {
                r["rig"] = kit_rig::inspect(&data)?;
                return Ok(r);
            }
            "animate" => {
                let mut clips = Vec::new();
                for c in list(v, "clips", 32)? {
                    ensure!(
                        c.as_object().is_some_and(|t| t.len() == 2),
                        "expected only clip path and name"
                    );
                    clips.push((
                        string(c, "name")?.to_owned(),
                        self.read(string(c, "path")?)?,
                    ))
                }
                kit_rig::combine(&data, &clips)?
            }
            "attach" => {
                let mut items = Vec::new();
                for it in list(v, "items", 32)? {
                    ensure!(
                        it.as_object().is_some_and(|t| t.keys().all(|k| matches!(
                            k.as_str(),
                            "path" | "bone" | "id" | "translation" | "rotation" | "scale"
                        ))),
                        "unexpected attachment argument"
                    );
                    let bytes = self.read(string(it, "path")?)?;
                    let mut socket = it.clone();
                    socket
                        .as_object_mut()
                        .context("expected item")?
                        .remove("path");
                    items.push((socket, bytes))
                }
                kit_attach::attach(&data, &items)?
            }
            "bind" => {
                let (out, stats) = kit_skin::bind_with(
                    &data,
                    &placed(self.read(string(v, "garment")?)?, v)?,
                    positive(v, "maxDistance")?,
                    v,
                )?;
                let out = if v
                    .get("keepBody")
                    .map(|x| x.as_bool().context("expected boolean keepBody"))
                    .transpose()?
                    .unwrap_or(false)
                {
                    let (mut doc, bin) = parse_glb(&out)?;
                    let (source, _) = parse_glb(&data)?;
                    ensure!(
                        source["meshes"].as_array().is_some_and(|m| m.len() == 1),
                        "bind before attaching accessories"
                    );
                    let mut primitives = source["meshes"][0]["primitives"]
                        .as_array()
                        .context("body primitives")?
                        .clone();
                    primitives.append(
                        doc["meshes"][0]["primitives"]
                            .as_array_mut()
                            .context("garment primitives")?,
                    );
                    doc["meshes"][0]["primitives"] = json!(primitives);
                    write_glb(&doc, &bin)?
                } else {
                    out
                };
                r["transfer"] = stats;
                out
            }
            _ => bail!("unknown operation {op}"),
        };
        r["file"] = self.put(output()?, out)?;
        Ok(r)
    }
}

pub fn run(p: &Project, args: &Value) -> Result<Value> {
    let dry = args
        .get("dryRun")
        .map(|x| x.as_bool().context("expected dryRun"))
        .transpose()?
        .unwrap_or(false);
    let mut b = Batch {
        project: p,
        outputs: Vec::new(),
        loaded: 0,
        size: 0,
    };
    let mut results = Vec::new();
    for (i, v) in list(args, "steps", 32)?.iter().enumerate() {
        results.push(
            b.step(v)
                .with_context(|| format!("asset_kit step {}", i + 1))?,
        );
    }
    let commit = !dry && !b.outputs.is_empty();
    if commit {
        transaction::commit(p, &b.outputs)?;
    }
    Ok(
        json!({"steps":results,"dryRun":dry,"written":if commit{b.outputs.len()}else{0},"bytes":b.size}),
    )
}
