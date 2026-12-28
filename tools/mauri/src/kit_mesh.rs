//! Exact-weld static mesh topology and conservative boundary hole fill.
//!
//! Positions that match exactly (including signed zero) share a welded vertex,
//! so UV / attribute seams do not split connectivity. Hole fill emits only new
//! triangles for simple, small, near-planar convex boundary cycles.

use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const MAX_FACES: usize = 2_000_000;
const MAX_VERTS: usize = 2_000_000;
const MAX_LOOP_SUMMARIES: usize = 32;
const MAX_LOOP_SUMMARY_VERTS: usize = 24;
const PLANAR_REL: f64 = 1.0e-4;
const CONVEX_EPS: f64 = 1.0e-10;
const AREA_EPS: f64 = 1.0e-20;

/// Group faces by welded-vertex connectivity and report bounded topology stats.
pub fn analyze(p: &[[f32; 3]], f: &[[u32; 3]]) -> Result<(Vec<Vec<usize>>, Value)> {
    let mesh = Mesh::build(p, f)?;
    let groups = mesh.face_groups();
    let loops = mesh.boundary_walks();
    let summaries: Vec<Value> = loops
        .iter()
        .take(MAX_LOOP_SUMMARIES)
        .map(|w| w.summary(p, &mesh))
        .collect();
    let stats = json!({
        "boundaryEdges": mesh.boundary_edges,
        "nonManifoldEdges": mesh.nonmanifold_edges,
        "degenerateFaces": mesh.degenerate_faces,
        "components": groups.len(),
        "loops": summaries,
        "loopCount": loops.len(),
        "loopsTruncated": loops.len() > MAX_LOOP_SUMMARIES,
    });
    Ok((groups, stats))
}

/// Return only new triangles that close simple convex holes.
pub fn fill(
    p: &[[f32; 3]],
    f: &[[u32; 3]],
    max_edges: usize,
    max_span: f32,
) -> Result<Vec<[u32; 3]>> {
    ensure!(max_span.is_finite() && max_span >= 0.0, "Invalid hole span");
    if max_edges < 3 || f.is_empty() {
        return Ok(Vec::new());
    }
    let mesh = Mesh::build(p, f)?;
    let mut existing = mesh.face_keys.clone();
    let mut out = Vec::new();

    for walk in mesh.boundary_walks() {
        if !walk.closed || !walk.simple {
            continue;
        }
        let n = walk.welded.len();
        if n < 3 || n > max_edges || walk.touches_nonmanifold(&mesh) {
            continue;
        }
        let Some(orig) = walk.original_cycle(&mesh) else {
            continue;
        };
        let pts: Vec<[f64; 3]> = orig.iter().map(|&i| pos64(p[i as usize])).collect();
        let span = axis_span(&pts);
        if span <= 0.0 || span > max_span as f64 {
            continue;
        }
        // Avoid closing an isolated planar patch by adding its back face on a different diagonal.
        let center = centroid(&pts);
        let Some(normal) = near_planar_convex(&pts, span) else {
            continue;
        };
        let sides = walk
            .welded
            .iter()
            .copied()
            .zip(walk.welded.iter().copied().cycle().skip(1));
        if !sides.into_iter().any(|(a, b)| {
            let face = mesh.faces[mesh.edges[&undirected(a, b)][0]];
            face.iter()
                .any(|&v| dot(sub(pos64(p[v as usize]), center), normal).abs() > 1e-5 * span)
        }) {
            continue;
        }
        let Some(cycle) = orient_fill_cycle(&orig, &walk, &mesh) else {
            continue;
        };
        let tris = fan_tris(&cycle);
        if tris.is_empty() || !fill_ok(&tris, p, &mesh, &existing) {
            continue;
        }
        for t in tris {
            existing.insert(mesh.welded_key(t));
            out.push(t);
        }
    }
    Ok(out)
}

struct Mesh {
    faces: Vec<[u32; 3]>,
    weld: Vec<u32>,
    welded_count: usize,
    edges: HashMap<(u32, u32), Vec<usize>>,
    representatives: Vec<u32>,
    directed_weld: HashMap<(u32, u32), (u32, u32)>,
    face_keys: HashSet<[u32; 3]>,
    degenerate_faces: usize,
    boundary_edges: usize,
    nonmanifold_edges: usize,
    nonmanifold_verts: HashSet<u32>,
}

struct Walk {
    welded: Vec<u32>,
    closed: bool,
    simple: bool,
}

impl Mesh {
    fn build(p: &[[f32; 3]], f: &[[u32; 3]]) -> Result<Self> {
        ensure!(p.len() <= MAX_VERTS, "Too many vertices");
        ensure!(f.len() <= MAX_FACES, "Too many faces");
        for v in p {
            ensure!(
                v[0].is_finite() && v[1].is_finite() && v[2].is_finite(),
                "Non-finite vertex"
            );
        }
        let (weld, welded_count) = weld_positions(p);
        let mut edges: HashMap<(u32, u32), Vec<usize>> = HashMap::with_capacity(f.len() * 2);
        let mut face_keys = HashSet::with_capacity(f.len());
        let mut degenerate_faces = 0usize;
        let mut all_directed = Vec::with_capacity(f.len() * 3);

        for (fi, tri) in f.iter().enumerate() {
            for &idx in tri {
                ensure!((idx as usize) < p.len(), "Face index out of range");
            }
            let w = [
                weld[tri[0] as usize],
                weld[tri[1] as usize],
                weld[tri[2] as usize],
            ];
            let deg = tri[0] == tri[1]
                || tri[1] == tri[2]
                || tri[2] == tri[0]
                || w[0] == w[1]
                || w[1] == w[2]
                || w[2] == w[0]
                || triangle_area2(p, *tri) <= AREA_EPS;
            if deg {
                degenerate_faces += 1;
                continue;
            }
            face_keys.insert(sorted3(w));
            for k in 0..3 {
                let a = tri[k];
                let b = tri[(k + 1) % 3];
                edges
                    .entry(undirected(w[k], w[(k + 1) % 3]))
                    .or_default()
                    .push(fi);
                all_directed.push((a, b));
            }
        }

        let mut boundary_edges = 0usize;
        let mut nonmanifold_edges = 0usize;
        let mut nonmanifold_verts = HashSet::new();
        for (e, faces) in &edges {
            match faces.len() {
                1 => boundary_edges += 1,
                2 => {}
                _ => {
                    nonmanifold_edges += 1;
                    nonmanifold_verts.insert(e.0);
                    nonmanifold_verts.insert(e.1);
                }
            }
        }
        let directed: Vec<(u32, u32)> = all_directed
            .into_iter()
            .filter(|&(a, b)| {
                let e = undirected(weld[a as usize], weld[b as usize]);
                edges.get(&e).map(|v| v.len()) == Some(1)
            })
            .collect();
        let mut representatives = vec![u32::MAX; welded_count];
        for &(a, b) in &directed {
            for v in [a, b] {
                let rep = &mut representatives[weld[v as usize] as usize];
                *rep = (*rep).min(v);
            }
        }
        let mut directed_weld = HashMap::with_capacity(directed.len());
        for &(a, b) in &directed {
            let wa = weld[a as usize];
            let wb = weld[b as usize];
            directed_weld.insert(undirected(wa, wb), (wa, wb));
        }

        Ok(Self {
            faces: f.to_vec(),
            weld,
            welded_count,
            edges,
            representatives,
            directed_weld,
            face_keys,
            degenerate_faces,
            boundary_edges,
            nonmanifold_edges,
            nonmanifold_verts,
        })
    }

    fn face_groups(&self) -> Vec<Vec<usize>> {
        let n = self.faces.len();
        if n == 0 {
            return Vec::new();
        }
        let mut uf = Uf::new(n);
        let mut owner = vec![usize::MAX; self.welded_count];
        for (fi, tri) in self.faces.iter().enumerate() {
            for &idx in tri {
                let w = self.weld[idx as usize] as usize;
                if owner[w] == usize::MAX {
                    owner[w] = fi;
                } else {
                    uf.union(owner[w], fi);
                }
            }
        }
        let mut buckets: HashMap<usize, Vec<usize>> = HashMap::new();
        for fi in 0..n {
            buckets.entry(uf.find(fi)).or_default().push(fi);
        }
        let mut groups: Vec<Vec<usize>> = buckets.into_values().collect();
        for g in &mut groups {
            g.sort_unstable();
        }
        groups.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));
        groups
    }

    fn boundary_walks(&self) -> Vec<Walk> {
        let mut adj: Vec<Vec<u32>> = vec![Vec::new(); self.welded_count];
        for &(a, b) in self.edges.keys() {
            if self.edges[&(a, b)].len() == 1 {
                adj[a as usize].push(b);
                adj[b as usize].push(a);
            }
        }
        for nbrs in &mut adj {
            nbrs.sort_unstable();
            nbrs.dedup();
        }

        let mut used: HashSet<(u32, u32)> = HashSet::new();
        let mut walks = Vec::new();
        let mut order: Vec<u32> = (0..self.welded_count as u32)
            .filter(|&w| !adj[w as usize].is_empty())
            .collect();
        order.sort_by_key(|&w| (adj[w as usize].len() != 1, w));

        for start in order {
            let nbrs = adj[start as usize].clone();
            for nb in nbrs {
                if used.contains(&undirected(start, nb)) {
                    continue;
                }
                walks.push(walk_boundary(start, nb, &adj, &mut used));
            }
        }
        walks
    }

    fn welded_key(&self, tri: [u32; 3]) -> [u32; 3] {
        sorted3([
            self.weld[tri[0] as usize],
            self.weld[tri[1] as usize],
            self.weld[tri[2] as usize],
        ])
    }
}

fn walk_boundary(start: u32, first: u32, adj: &[Vec<u32>], used: &mut HashSet<(u32, u32)>) -> Walk {
    used.insert(undirected(start, first));
    let mut welded = vec![start, first];
    let mut simple = adj[start as usize].len() == 2 && adj[first as usize].len() == 2;
    if adj[start as usize].len() == 1 {
        simple = false;
    }
    let mut prev = start;
    let mut cur = first;
    let mut closed = false;
    let limit = adj.len() + 1;
    while welded.len() <= limit {
        if adj[cur as usize].len() != 2 {
            simple = false;
        }
        if cur == start {
            welded.pop();
            closed = true;
            break;
        }
        let nbrs = &adj[cur as usize];
        let next = match nbrs.len() {
            0 => None,
            1 => None,
            2 => Some(if nbrs[0] == prev { nbrs[1] } else { nbrs[0] }),
            _ => nbrs
                .iter()
                .copied()
                .find(|&n| n != prev && !used.contains(&undirected(cur, n))),
        };
        let Some(nxt) = next else {
            break;
        };
        let ek = undirected(cur, nxt);
        if used.contains(&ek) {
            if nxt == start {
                closed = true;
            }
            break;
        }
        used.insert(ek);
        welded.push(nxt);
        prev = cur;
        cur = nxt;
    }
    Walk {
        welded,
        closed,
        simple: simple && closed,
    }
}

impl Walk {
    fn touches_nonmanifold(&self, mesh: &Mesh) -> bool {
        self.welded
            .iter()
            .any(|w| mesh.nonmanifold_verts.contains(w))
    }

    fn original_cycle(&self, mesh: &Mesh) -> Option<Vec<u32>> {
        if self.welded.len() < 3 {
            return None;
        }
        self.welded
            .iter()
            .map(|&w| {
                mesh.representatives
                    .get(w as usize)
                    .copied()
                    .filter(|&i| i != u32::MAX)
            })
            .collect()
    }

    fn summary(&self, p: &[[f32; 3]], mesh: &Mesh) -> Value {
        let verts = self.original_cycle(mesh).unwrap_or_default();
        let shown: Vec<u32> = verts.iter().copied().take(MAX_LOOP_SUMMARY_VERTS).collect();
        let pts: Vec<[f64; 3]> = verts
            .iter()
            .filter(|&&i| (i as usize) < p.len())
            .map(|&i| pos64(p[i as usize]))
            .collect();
        let span = if pts.is_empty() { 0.0 } else { axis_span(&pts) };
        json!({
            "edges": if self.closed {
                self.welded.len()
            } else {
                self.welded.len().saturating_sub(1)
            },
            "closed": self.closed,
            "simple": self.simple,
            "span": span,
            "vertices": shown,
            "verticesTruncated": verts.len() > MAX_LOOP_SUMMARY_VERTS,
        })
    }
}

fn weld_positions(p: &[[f32; 3]]) -> (Vec<u32>, usize) {
    let mut map: HashMap<[u32; 3], u32> = HashMap::with_capacity(p.len());
    let mut weld = vec![0u32; p.len()];
    let mut next = 0u32;
    for (i, v) in p.iter().enumerate() {
        let key = [canon_bits(v[0]), canon_bits(v[1]), canon_bits(v[2])];
        let id = *map.entry(key).or_insert_with(|| {
            let id = next;
            next += 1;
            id
        });
        weld[i] = id;
    }
    (weld, next as usize)
}

fn canon_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else {
        x.to_bits()
    }
}

fn undirected(a: u32, b: u32) -> (u32, u32) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

fn sorted3(mut w: [u32; 3]) -> [u32; 3] {
    w.sort_unstable();
    w
}

fn pos64(v: [f32; 3]) -> [f64; 3] {
    [v[0] as f64, v[1] as f64, v[2] as f64]
}

fn triangle_area2(p: &[[f32; 3]], t: [u32; 3]) -> f64 {
    let a = pos64(p[t[0] as usize]);
    let b = pos64(p[t[1] as usize]);
    let c = pos64(p[t[2] as usize]);
    let n = cross(sub(b, a), sub(c, a));
    dot(n, n)
}

fn axis_span(pts: &[[f64; 3]]) -> f64 {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in pts {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (hi[0] - lo[0]).max(hi[1] - lo[1]).max(hi[2] - lo[2])
}

fn near_planar_convex(pts: &[[f64; 3]], span: f64) -> Option<[f64; 3]> {
    let nrm = newell(pts);
    let nn = dot(nrm, nrm).sqrt();
    if nn <= AREA_EPS {
        return None;
    }
    let n = [nrm[0] / nn, nrm[1] / nn, nrm[2] / nn];
    let c = centroid(pts);
    let mut max_dev = 0.0_f64;
    for p in pts {
        max_dev = max_dev.max(dot(sub(*p, c), n).abs());
    }
    if max_dev > PLANAR_REL * span.max(1.0e-12) {
        return None;
    }
    let (u, v) = plane_basis(n);
    let pts2: Vec<[f64; 2]> = pts
        .iter()
        .map(|p| {
            let d = sub(*p, c);
            [dot(d, u), dot(d, v)]
        })
        .collect();
    if strictly_convex(&pts2) {
        Some(n)
    } else {
        None
    }
}

fn strictly_convex(pts: &[[f64; 2]]) -> bool {
    let n = pts.len();
    if n < 3 {
        return false;
    }
    let mut sign = 0.0;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let c = pts[(i + 2) % n];
        let ab = [b[0] - a[0], b[1] - a[1]];
        let bc = [c[0] - b[0], c[1] - b[1]];
        if ab[0] * ab[0] + ab[1] * ab[1] <= AREA_EPS {
            return false;
        }
        let z = ab[0] * bc[1] - ab[1] * bc[0];
        if z.abs() <= CONVEX_EPS {
            return false;
        }
        if sign == 0.0 {
            sign = z;
        } else if sign * z < 0.0 {
            return false;
        }
    }
    true
}

fn newell(pts: &[[f64; 3]]) -> [f64; 3] {
    let mut n = [0.0; 3];
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

fn centroid(pts: &[[f64; 3]]) -> [f64; 3] {
    let mut c = [0.0; 3];
    for p in pts {
        c[0] += p[0];
        c[1] += p[1];
        c[2] += p[2];
    }
    let n = pts.len() as f64;
    [c[0] / n, c[1] / n, c[2] / n]
}

fn plane_basis(n: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let ax = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let mut u = cross(n, ax);
    let un = dot(u, u).sqrt().max(1.0e-30);
    u = [u[0] / un, u[1] / un, u[2] / un];
    (u, cross(n, u))
}

fn orient_fill_cycle(orig: &[u32], walk: &Walk, mesh: &Mesh) -> Option<Vec<u32>> {
    let n = walk.welded.len();
    let mut votes = 0i32;
    for i in 0..n {
        let wa = walk.welded[i];
        let wb = walk.welded[(i + 1) % n];
        let &(da, db) = mesh.directed_weld.get(&undirected(wa, wb))?;
        if da == wa && db == wb {
            votes -= 1;
        } else if da == wb && db == wa {
            votes += 1;
        }
    }
    let mut cycle = orig.to_vec();
    if votes < 0 {
        cycle.reverse();
    } else if votes == 0 {
        return None;
    }
    Some(cycle)
}

fn fan_tris(cycle: &[u32]) -> Vec<[u32; 3]> {
    let n = cycle.len();
    if n < 3 {
        return Vec::new();
    }
    (1..n - 1)
        .map(|i| [cycle[0], cycle[i], cycle[i + 1]])
        .collect()
}

fn fill_ok(tris: &[[u32; 3]], p: &[[f32; 3]], mesh: &Mesh, existing: &HashSet<[u32; 3]>) -> bool {
    let mut seen = HashSet::new();
    for &t in tris {
        if t[0] == t[1] || t[1] == t[2] || t[2] == t[0] {
            return false;
        }
        if (t[0] as usize) >= p.len() || (t[1] as usize) >= p.len() || (t[2] as usize) >= p.len() {
            return false;
        }
        let key = mesh.welded_key(t);
        if key[0] == key[1] || key[1] == key[2] || key[2] == key[0] {
            return false;
        }
        if existing.contains(&key) || !seen.insert(key) {
            return false;
        }
        if triangle_area2(p, t) <= AREA_EPS {
            return false;
        }
        if !winding_matches_neighbors(t, mesh) {
            return false;
        }
    }
    true
}

fn winding_matches_neighbors(t: [u32; 3], mesh: &Mesh) -> bool {
    let tw = [
        mesh.weld[t[0] as usize],
        mesh.weld[t[1] as usize],
        mesh.weld[t[2] as usize],
    ];
    let mut checked = 0usize;
    for k in 0..3 {
        let a = tw[k];
        let b = tw[(k + 1) % 3];
        let e = undirected(a, b);
        let Some(faces) = mesh.edges.get(&e) else {
            continue;
        };
        if faces.len() != 1 {
            return false;
        }
        let Some(&(wa, wb)) = mesh.directed_weld.get(&e) else {
            return false;
        };
        if !(a == wb && b == wa) {
            return false;
        }
        checked += 1;
    }
    checked > 0
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

struct Uf {
    p: Vec<usize>,
    r: Vec<u8>,
}

impl Uf {
    fn new(n: usize) -> Self {
        Self {
            p: (0..n).collect(),
            r: vec![0; n],
        }
    }
    fn find(&mut self, mut x: usize) -> usize {
        while self.p[x] != x {
            self.p[x] = self.p[self.p[x]];
            x = self.p[x];
        }
        x
    }
    fn union(&mut self, a: usize, b: usize) {
        let mut ra = self.find(a);
        let mut rb = self.find(b);
        if ra == rb {
            return;
        }
        if self.r[ra] < self.r[rb] {
            std::mem::swap(&mut ra, &mut rb);
        }
        self.p[rb] = ra;
        if self.r[ra] == self.r[rb] {
            self.r[ra] += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad_strip() -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let p = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ];
        let f = vec![[0, 1, 2], [0, 2, 3]];
        (p, f)
    }

    fn cube_missing_top() -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
        let p = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [0.0, 1.0, 1.0],
        ];
        let f = vec![
            [0, 3, 2],
            [0, 2, 1],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        (p, f)
    }

    #[test]
    fn analyze_quad_is_one_component_with_boundary() {
        let (p, f) = quad_strip();
        let (groups, stats) = analyze(&p, &f).unwrap();
        assert_eq!(groups, vec![vec![0, 1]]);
        assert_eq!(stats["components"], 1);
        assert_eq!(stats["boundaryEdges"], 4);
        assert_eq!(stats["nonManifoldEdges"], 0);
        assert_eq!(stats["degenerateFaces"], 0);
        assert!(!stats["loops"].as_array().unwrap().is_empty());
    }

    #[test]
    fn uv_seam_does_not_split_component() {
        let p = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ];
        let f = vec![[0, 1, 2], [3, 4, 5]];
        let (groups, stats) = analyze(&p, &f).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(stats["components"], 1);
        assert_eq!(stats["boundaryEdges"], 4);
    }

    #[test]
    fn disconnected_faces_sort_largest_first() {
        let p = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [3.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [4.0, 1.0, 0.0],
            [3.0, 1.0, 0.0],
        ];
        let f = vec![[0, 1, 2], [3, 4, 5], [3, 5, 6]];
        let (groups, stats) = analyze(&p, &f).unwrap();
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[1].len(), 1);
        assert_eq!(stats["components"], 2);
    }

    #[test]
    fn degenerate_and_nonmanifold_are_counted() {
        let p = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.5, -1.0, 0.0],
            [0.5, 0.0, 1.0],
        ];
        let f = vec![[0, 1, 2], [1, 0, 3], [0, 1, 4], [0, 0, 1]];
        let (_, stats) = analyze(&p, &f).unwrap();
        assert_eq!(stats["degenerateFaces"], 1);
        assert_eq!(stats["nonManifoldEdges"], 1);
    }

    #[test]
    fn fill_closes_cube_top() {
        let (p, f) = cube_missing_top();
        let (_, stats) = analyze(&p, &f).unwrap();
        assert_eq!(stats["boundaryEdges"], 4);
        let added = fill(&p, &f, 8, 2.0).unwrap();
        assert_eq!(added.len(), 2);
        let mut all = f.clone();
        all.extend_from_slice(&added);
        let (_, closed) = analyze(&p, &all).unwrap();
        assert_eq!(closed["boundaryEdges"], 0);
        assert_eq!(closed["nonManifoldEdges"], 0);
    }

    #[test]
    fn fill_handles_uv_seams_on_hole() {
        let (mut p, mut f) = cube_missing_top();
        p.push(p[4]);
        let dup = (p.len() - 1) as u32;
        for tri in &mut f {
            if *tri == [0, 5, 4] {
                *tri = [0, 5, dup];
            }
            if *tri == [3, 0, 4] {
                *tri = [3, 0, dup];
            }
        }
        let added = fill(&p, &f, 8, 2.0).unwrap();
        assert_eq!(added.len(), 2);
        let mut all = f.clone();
        all.extend_from_slice(&added);
        let (_, closed) = analyze(&p, &all).unwrap();
        assert_eq!(closed["boundaryEdges"], 0);
    }

    #[test]
    fn fill_skips_duplicate_and_limits() {
        let (p, f) = cube_missing_top();
        assert!(fill(&p, &f, 3, 2.0).unwrap().is_empty());
        assert!(fill(&p, &f, 8, 0.5).unwrap().is_empty());
        let (qp, qf) = quad_strip();
        assert!(fill(&qp, &qf, 8, 2.0).unwrap().is_empty());
    }

    #[test]
    fn fill_skips_nonmanifold() {
        let p = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.5, 1.0, 0.0],
            [0.5, -1.0, 0.0],
            [0.5, 0.0, 1.0],
        ];
        let f = vec![[0, 1, 2], [1, 0, 3], [0, 1, 4]];
        assert!(fill(&p, &f, 8, 4.0).unwrap().is_empty());
    }

    #[test]
    fn rejects_bad_indices() {
        let p = vec![[0.0, 0.0, 0.0]];
        let f = vec![[0, 1, 2]];
        assert!(analyze(&p, &f).is_err());
        assert!(fill(&p, &f, 4, 1.0).is_err());
    }
}
