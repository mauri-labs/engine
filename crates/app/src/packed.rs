//! Progressive gzip GLB pages: preview batching and two- or three-page refine.
use flate2::read::GzDecoder;
use serde_json::{json, Map, Value};
use std::io::Read;

const MAX_PAGE: usize = 64 * 1024 * 1024;
const GLB_MAGIC: u32 = 0x4654_6c67;
const JSON_CHUNK: u32 = 0x4e4f_534a;
const BIN_CHUNK: u32 = 0x004e_4942;
const ARRAY_BUFFER: u64 = 34962;
const ELEMENT_BUFFER: u64 = 34963;

fn fail(msg: &str) -> String {
    msg.to_string()
}

fn align(n: usize) -> usize {
    n.saturating_add(3) & !3
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, String> {
    let end = at
        .checked_add(4)
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    if end > bytes.len() {
        return Err(fail("Invalid rigid mesh page"));
    }
    Ok(u32::from_le_bytes(bytes[at..end].try_into().unwrap()))
}

fn as_u64(v: &Value) -> Result<u64, String> {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn as_usize(v: &Value) -> Result<usize, String> {
    usize::try_from(as_u64(v)?).map_err(|_| fail("Invalid rigid mesh page"))
}

fn obj(v: &Value) -> Result<&Map<String, Value>, String> {
    v.as_object().ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn obj_mut(v: &mut Value) -> Result<&mut Map<String, Value>, String> {
    v.as_object_mut()
        .ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn arr(v: &Value) -> Result<&Vec<Value>, String> {
    v.as_array().ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn arr_mut(v: &mut Value) -> Result<&mut Vec<Value>, String> {
    v.as_array_mut()
        .ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    obj(v)?
        .get(key)
        .ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn opt_field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()
        .and_then(|m| m.get(key))
        .filter(|x| !x.is_null())
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn gunzip(page: &[u8], expected: usize) -> Result<Vec<u8>, String> {
    if expected == 0 || expected > MAX_PAGE {
        return Err(fail("Invalid geometry page size"));
    }
    let mut decoder = GzDecoder::new(page);
    let mut out = vec![0u8; expected];
    let mut at = 0usize;
    loop {
        if at == expected {
            let mut extra = [0u8; 1];
            match decoder.read(&mut extra) {
                Ok(0) => break,
                Ok(_) => return Err(fail("Oversized geometry page")),
                Err(_) => return Err(fail("Invalid geometry page")),
            }
        }
        match decoder.read(&mut out[at..]) {
            Ok(0) => break,
            Ok(n) => at += n,
            Err(_) => return Err(fail("Invalid geometry page")),
        }
    }
    if at != expected {
        return Err(fail("Truncated geometry page"));
    }
    if !decoder.into_inner().is_empty() {
        return Err(fail("Invalid geometry page"));
    }
    Ok(out)
}

fn pages_needed(stage: usize, n: usize) -> Result<usize, String> {
    if stage > 2 || n < 1 || n > 3 {
        return Err(fail("Invalid geometry request"));
    }
    if stage >= 1 && n < 2 {
        return Err(fail("Invalid geometry request"));
    }
    let need = match stage {
        0 => 1,
        1 => 2,
        _ => n,
    };
    if n < need {
        return Err(fail("Invalid geometry request"));
    }
    Ok(need)
}

/// Decode concatenated gzip pages. `sizes` are compressed lengths, `raw` decoded lengths.
/// Stage 0 runs preview batching on the first page. Stages 1 and 2 refine the first two
/// or three pages.
pub fn decode(
    packed: &[u8],
    sizes: &[usize],
    raw: &[usize],
    stage: usize,
) -> Result<Vec<u8>, String> {
    if sizes.len() != raw.len() {
        return Err(fail("Invalid geometry request"));
    }
    let need = pages_needed(stage, sizes.len())?;
    let mut used = 0usize;
    for i in 0..need {
        if sizes[i] == 0 {
            return Err(fail("Invalid geometry request"));
        }
        used = used
            .checked_add(sizes[i])
            .ok_or_else(|| fail("Invalid geometry request"))?;
    }
    if packed.len() < used {
        return Err(fail("Invalid geometry request"));
    }
    if packed.len() != used {
        let mut total = used;
        for i in need..sizes.len() {
            if sizes[i] == 0 {
                return Err(fail("Invalid geometry request"));
            }
            total = total
                .checked_add(sizes[i])
                .ok_or_else(|| fail("Invalid geometry request"))?;
        }
        if packed.len() != total {
            return Err(fail("Invalid geometry request"));
        }
    }
    let mut offset = 0usize;
    let mut decoded = Vec::with_capacity(need);
    for i in 0..need {
        let end = offset + sizes[i];
        decoded.push(gunzip(&packed[offset..end], raw[i])?);
        offset = end;
    }
    if decoded.len() == 1 {
        batch_preview(&decoded[0])
    } else {
        refine(&decoded[0], &decoded[1], decoded.get(2).map(Vec::as_slice))
    }
}

struct Glb {
    doc: Value,
    bin: Vec<u8>,
}

fn parse_glb(bytes: &[u8]) -> Result<Glb, String> {
    if bytes.len() < 28 {
        return Err(fail("Invalid rigid mesh page"));
    }
    let json_len = u32_at(bytes, 12)? as usize;
    let offset = 28usize
        .checked_add(json_len)
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    if offset > bytes.len() || offset < 28 {
        return Err(fail("Invalid rigid mesh page"));
    }
    if u32_at(bytes, 0)? != GLB_MAGIC
        || u32_at(bytes, 4)? != 2
        || u32_at(bytes, 8)? as usize != bytes.len()
        || u32_at(bytes, 16)? != JSON_CHUNK
        || u32_at(bytes, offset - 4)? != BIN_CHUNK
        || u32_at(bytes, offset - 8)? as usize != bytes.len() - offset
    {
        return Err(fail("Invalid rigid mesh page"));
    }
    let json_end = offset - 8;
    if json_end < 20 {
        return Err(fail("Invalid rigid mesh page"));
    }
    let doc: Value = serde_json::from_slice(&bytes[20..json_end])
        .map_err(|_| fail("Invalid rigid mesh page"))?;
    let buffers = arr(field(&doc, "buffers")?)?;
    if buffers.len() != 1 {
        return Err(fail("Invalid rigid mesh page"));
    }
    if let Some(uri) = opt_field(&buffers[0], "uri") {
        if uri.as_str().map(|s| !s.is_empty()).unwrap_or(true) {
            return Err(fail("Invalid rigid mesh page"));
        }
    }
    for key in ["skins", "animations"] {
        if let Some(list) = opt_field(&doc, key) {
            if !arr(list)?.is_empty() {
                return Err(fail("Invalid rigid mesh page"));
            }
        }
    }
    Ok(Glb {
        doc,
        bin: bytes[offset..].to_vec(),
    })
}

struct Writer {
    doc: Value,
    parts: Vec<Vec<u8>>,
    n: usize,
}

impl Writer {
    fn new(mut doc: Value) -> Result<Self, String> {
        obj_mut(&mut doc)?.insert("bufferViews".into(), json!([]));
        Ok(Self {
            doc,
            parts: Vec::new(),
            n: 0,
        })
    }

    fn add(&mut self, bytes: Vec<u8>, target: Option<u64>) -> Result<u64, String> {
        if bytes.is_empty() || bytes.len() > MAX_PAGE {
            return Err(fail("Invalid rigid mesh page"));
        }
        let mut view = Map::new();
        view.insert("buffer".into(), json!(0));
        view.insert("byteOffset".into(), json!(self.n));
        view.insert("byteLength".into(), json!(bytes.len()));
        if let Some(t) = target {
            view.insert("target".into(), json!(t));
        }
        let views = arr_mut(
            obj_mut(&mut self.doc)?
                .get_mut("bufferViews")
                .ok_or_else(|| fail("Invalid rigid mesh page"))?,
        )?;
        let index = views.len() as u64;
        views.push(Value::Object(view));
        self.n = align(
            self.n
                .checked_add(bytes.len())
                .ok_or_else(|| fail("Invalid rigid mesh page"))?,
        );
        if self.n > MAX_PAGE {
            return Err(fail("Invalid rigid mesh page"));
        }
        self.parts.push(bytes);
        Ok(index)
    }

    fn adopt(&mut self, mut doc: Value) -> Result<(), String> {
        let views = obj(&self.doc)?
            .get("bufferViews")
            .cloned()
            .unwrap_or_else(|| json!([]));
        obj_mut(&mut doc)?.insert("bufferViews".into(), views);
        self.doc = doc;
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>, String> {
        obj_mut(&mut self.doc)?.insert("buffers".into(), json!([{ "byteLength": self.n }]));
        let json = serde_json::to_vec(&self.doc).map_err(|_| fail("Invalid rigid mesh page"))?;
        let start = 28usize
            .checked_add(align(json.len()))
            .ok_or_else(|| fail("Invalid rigid mesh page"))?;
        let total = start
            .checked_add(self.n)
            .ok_or_else(|| fail("Invalid rigid mesh page"))?;
        if total > MAX_PAGE.saturating_mul(2) {
            return Err(fail("Invalid rigid mesh page"));
        }
        let mut result = vec![0u8; total];
        for (i, a) in [GLB_MAGIC, 2, total as u32, (start - 28) as u32, JSON_CHUNK]
            .into_iter()
            .enumerate()
        {
            result[i * 4..i * 4 + 4].copy_from_slice(&a.to_le_bytes());
        }
        result[20..start - 8].fill(32);
        result[20..20 + json.len()].copy_from_slice(&json);
        result[start - 8..start - 4].copy_from_slice(&(self.n as u32).to_le_bytes());
        result[start - 4..start].copy_from_slice(&BIN_CHUNK.to_le_bytes());
        let views = arr(field(&self.doc, "bufferViews")?)?.clone();
        for (i, bytes) in self.parts.iter().enumerate() {
            let off = as_usize(field(&views[i], "byteOffset")?)?;
            let dest = start
                .checked_add(off)
                .ok_or_else(|| fail("Invalid rigid mesh page"))?;
            result[dest..dest + bytes.len()].copy_from_slice(bytes);
        }
        Ok(result)
    }
}

fn view_bytes<'a>(src: &'a Glb, i: usize) -> Result<&'a [u8], String> {
    let views = arr(field(&src.doc, "bufferViews")?)?;
    let view = views
        .get(i)
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    let buffer = match opt_field(view, "buffer") {
        Some(v) => as_u64(v)?,
        None => return Err(fail("Invalid rigid mesh page")),
    };
    let start = match opt_field(view, "byteOffset") {
        Some(v) => as_usize(v)?,
        None => 0,
    };
    let len = as_usize(field(view, "byteLength")?)?;
    if buffer != 0 || len == 0 {
        return Err(fail("Invalid rigid mesh page"));
    }
    let end = start
        .checked_add(len)
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    if end > src.bin.len() {
        return Err(fail("Invalid rigid mesh page"));
    }
    Ok(&src.bin[start..end])
}

fn type_count(ty: &str) -> Option<usize> {
    Some(match ty {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        _ => return None,
    })
}

fn component_size(ct: u64) -> Option<usize> {
    Some(match ct {
        5121 => 1,
        5123 => 2,
        5125 | 5126 => 4,
        _ => return None,
    })
}

fn accessor(doc: &Value, i: usize) -> Result<&Value, String> {
    arr(field(doc, "accessors")?)?
        .get(i)
        .ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn stride(a: &Value) -> Result<usize, String> {
    let ty = field(a, "type")?
        .as_str()
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    let ct = as_u64(field(a, "componentType")?)?;
    let n = type_count(ty)
        .and_then(|c| component_size(ct).map(|s| c * s))
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    let count = as_usize(field(a, "count")?)?;
    if n == 0 || count == 0 || truthy(opt_field(a, "sparse")) {
        return Err(fail("Invalid rigid mesh page"));
    }
    Ok(n)
}

fn rows(src: &Glb, i: usize) -> Result<Vec<u8>, String> {
    let a = accessor(&src.doc, i)?;
    let view_i = as_usize(field(a, "bufferView")?)?;
    let views = arr(field(&src.doc, "bufferViews")?)?;
    let view = views
        .get(view_i)
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    let raw = view_bytes(src, view_i)?;
    let size = stride(a)?;
    let step = match opt_field(view, "byteStride") {
        Some(v) => as_usize(v)?,
        None => size,
    };
    let offset = match opt_field(a, "byteOffset") {
        Some(v) => as_usize(v)?,
        None => 0,
    };
    let count = as_usize(field(a, "count")?)?;
    let last = count
        .checked_sub(1)
        .and_then(|c| c.checked_mul(step))
        .and_then(|c| c.checked_add(offset))
        .and_then(|c| c.checked_add(size))
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    if step < size || last > raw.len() {
        return Err(fail("Invalid rigid mesh page"));
    }
    let total = count
        .checked_mul(size)
        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    if total > MAX_PAGE {
        return Err(fail("Invalid rigid mesh page"));
    }
    if step == size {
        return Ok(raw[offset..offset + total].to_vec());
    }
    let mut out = vec![0u8; total];
    for k in 0..count {
        let s = offset + k * step;
        out[k * size..(k + 1) * size].copy_from_slice(&raw[s..s + size]);
    }
    Ok(out)
}

fn primitives(doc: &Value) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for mesh in arr(field(doc, "meshes")?)? {
        for p in arr(field(mesh, "primitives")?)? {
            out.push(p.clone());
        }
    }
    Ok(out)
}

fn read_triangles(src: &Glb, p: &Value) -> Result<Vec<u32>, String> {
    let mode = match opt_field(p, "mode") {
        Some(v) => as_u64(v)?,
        None => 4,
    };
    if mode != 4 || truthy(opt_field(p, "targets")) {
        return Err(fail("Invalid rigid mesh page"));
    }
    let indices = as_usize(field(p, "indices")?)?;
    let attrs = field(p, "attributes")?;
    if opt_field(attrs, "POSITION").is_none() {
        return Err(fail("Invalid rigid mesh page"));
    }
    let ct = as_u64(field(accessor(&src.doc, indices)?, "componentType")?)?;
    let width = match ct {
        5121 => 1,
        5123 => 2,
        5125 => 4,
        _ => return Err(fail("Invalid rigid mesh page")),
    };
    let b = rows(src, indices)?;
    if b.len() % (width * 3) != 0 {
        return Err(fail("Invalid rigid mesh page"));
    }
    let mut out = Vec::with_capacity(b.len() / width);
    for chunk in b.chunks_exact(width) {
        let v = match width {
            1 => chunk[0] as u32,
            2 => u16::from_le_bytes(chunk.try_into().unwrap()) as u32,
            _ => u32::from_le_bytes(chunk.try_into().unwrap()),
        };
        out.push(v);
    }
    Ok(out)
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
    meta: Value,
    json: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, String> {
        if bytes.len() < 4 {
            return Err(fail("Invalid rigid mesh page"));
        }
        let size = u32_at(bytes, 0)? as usize;
        let mut r = Self {
            bytes,
            pos: 4,
            meta: Value::Null,
            json: &[],
        };
        let json = r.take(size)?;
        r.meta = serde_json::from_slice(json).map_err(|_| fail("Invalid rigid mesh page"))?;
        r.json = json;
        Ok(r)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| fail("Invalid rigid mesh page"))?;
        if end > self.bytes.len() {
            return Err(fail("Invalid rigid mesh page"));
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn done(&self) -> Result<(), String> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err(fail("Invalid rigid mesh page"))
        }
    }
}

struct Scan<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Scan<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Result<u8, String> {
        self.skip_ws();
        self.b
            .get(self.i)
            .copied()
            .ok_or_else(|| fail("Invalid rigid mesh page"))
    }

    fn eat(&mut self, c: u8) -> Result<(), String> {
        if self.peek()? != c {
            return Err(fail("Invalid rigid mesh page"));
        }
        self.i += 1;
        Ok(())
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let mut out = Vec::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'"' => {
                    return String::from_utf8(out).map_err(|_| fail("Invalid rigid mesh page"));
                }
                b'\\' => {
                    let e = *self
                        .b
                        .get(self.i)
                        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
                    self.i += 1;
                    match e {
                        b'"' | b'\\' | b'/' => out.push(e),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            if self.i + 4 > self.b.len() {
                                return Err(fail("Invalid rigid mesh page"));
                            }
                            let hex = std::str::from_utf8(&self.b[self.i..self.i + 4])
                                .map_err(|_| fail("Invalid rigid mesh page"))?;
                            let cp = u32::from_str_radix(hex, 16)
                                .map_err(|_| fail("Invalid rigid mesh page"))?;
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| fail("Invalid rigid mesh page"))?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                            self.i += 4;
                        }
                        _ => return Err(fail("Invalid rigid mesh page")),
                    }
                }
                _ => out.push(c),
            }
        }
        Err(fail("Invalid rigid mesh page"))
    }

    fn skip_value(&mut self) -> Result<(), String> {
        match self.peek()? {
            b'"' => {
                self.parse_string()?;
                Ok(())
            }
            b'{' => self.skip_object(),
            b'[' => self.skip_array(),
            b't' => self.eat_lit(b"true"),
            b'f' => self.eat_lit(b"false"),
            b'n' => self.eat_lit(b"null"),
            b'-' | b'0'..=b'9' => {
                self.skip_ws();
                if self.b.get(self.i) == Some(&b'-') {
                    self.i += 1;
                }
                let start = self.i;
                while self.i < self.b.len()
                    && matches!(
                        self.b[self.i],
                        b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
                    )
                {
                    self.i += 1;
                }
                if self.i == start {
                    Err(fail("Invalid rigid mesh page"))
                } else {
                    Ok(())
                }
            }
            _ => Err(fail("Invalid rigid mesh page")),
        }
    }

    fn eat_lit(&mut self, lit: &[u8]) -> Result<(), String> {
        self.skip_ws();
        if self.b.get(self.i..self.i + lit.len()) != Some(lit) {
            return Err(fail("Invalid rigid mesh page"));
        }
        self.i += lit.len();
        Ok(())
    }

    fn skip_object(&mut self) -> Result<(), String> {
        self.eat(b'{')?;
        if self.peek()? == b'}' {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.parse_string()?;
            self.eat(b':')?;
            self.skip_value()?;
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Ok(());
                }
                _ => return Err(fail("Invalid rigid mesh page")),
            }
        }
    }

    fn skip_array(&mut self) -> Result<(), String> {
        self.eat(b'[')?;
        if self.peek()? == b']' {
            self.i += 1;
            return Ok(());
        }
        loop {
            self.skip_value()?;
            match self.peek()? {
                b',' => self.i += 1,
                b']' => {
                    self.i += 1;
                    return Ok(());
                }
                _ => return Err(fail("Invalid rigid mesh page")),
            }
        }
    }

    fn object_keys(&mut self) -> Result<Vec<String>, String> {
        self.eat(b'{')?;
        let mut keys = Vec::new();
        if self.peek()? == b'}' {
            self.i += 1;
            return Ok(keys);
        }
        loop {
            keys.push(self.parse_string()?);
            self.eat(b':')?;
            self.skip_value()?;
            match self.peek()? {
                b',' => self.i += 1,
                b'}' => {
                    self.i += 1;
                    return Ok(keys);
                }
                _ => return Err(fail("Invalid rigid mesh page")),
            }
        }
    }
}

fn primitive_attribute_orders(json: &[u8]) -> Result<Vec<Vec<String>>, String> {
    let mut s = Scan::new(json);
    s.eat(b'{')?;
    let mut orders = Vec::new();
    if s.peek()? == b'}' {
        return Err(fail("Invalid rigid mesh page"));
    }
    loop {
        let key = s.parse_string()?;
        s.eat(b':')?;
        if key == "meshes" {
            s.eat(b'[')?;
            if s.peek()? != b']' {
                loop {
                    collect_mesh_attributes(&mut s, &mut orders)?;
                    match s.peek()? {
                        b',' => s.i += 1,
                        b']' => {
                            s.i += 1;
                            break;
                        }
                        _ => return Err(fail("Invalid rigid mesh page")),
                    }
                }
            } else {
                s.i += 1;
            }
        } else {
            s.skip_value()?;
        }
        match s.peek()? {
            b',' => s.i += 1,
            b'}' => break,
            _ => return Err(fail("Invalid rigid mesh page")),
        }
    }
    Ok(orders)
}

fn collect_mesh_attributes(s: &mut Scan<'_>, orders: &mut Vec<Vec<String>>) -> Result<(), String> {
    s.eat(b'{')?;
    if s.peek()? == b'}' {
        return Err(fail("Invalid rigid mesh page"));
    }
    let mut found = false;
    loop {
        let key = s.parse_string()?;
        s.eat(b':')?;
        if key == "primitives" {
            found = true;
            s.eat(b'[')?;
            if s.peek()? != b']' {
                loop {
                    orders.push(primitive_attributes(s)?);
                    match s.peek()? {
                        b',' => s.i += 1,
                        b']' => {
                            s.i += 1;
                            break;
                        }
                        _ => return Err(fail("Invalid rigid mesh page")),
                    }
                }
            } else {
                s.i += 1;
            }
        } else {
            s.skip_value()?;
        }
        match s.peek()? {
            b',' => s.i += 1,
            b'}' => {
                s.i += 1;
                break;
            }
            _ => return Err(fail("Invalid rigid mesh page")),
        }
    }
    if found {
        Ok(())
    } else {
        Err(fail("Invalid rigid mesh page"))
    }
}

fn primitive_attributes(s: &mut Scan<'_>) -> Result<Vec<String>, String> {
    s.eat(b'{')?;
    if s.peek()? == b'}' {
        return Err(fail("Invalid rigid mesh page"));
    }
    let mut names = None;
    loop {
        let key = s.parse_string()?;
        s.eat(b':')?;
        if key == "attributes" {
            names = Some(s.object_keys()?);
        } else {
            s.skip_value()?;
        }
        match s.peek()? {
            b',' => s.i += 1,
            b'}' => {
                s.i += 1;
                break;
            }
            _ => return Err(fail("Invalid rigid mesh page")),
        }
    }
    names.ok_or_else(|| fail("Invalid rigid mesh page"))
}

fn concat(parts: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut n = 0usize;
    for p in parts {
        n = n
            .checked_add(p.len())
            .ok_or_else(|| fail("Invalid rigid mesh page"))?;
    }
    if n > MAX_PAGE {
        return Err(fail("Invalid rigid mesh page"));
    }
    let mut out = Vec::with_capacity(n);
    for p in parts {
        out.extend_from_slice(p);
    }
    Ok(out)
}

fn refine(base: &[u8], geometry: &[u8], textures: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let src = parse_glb(base)?;
    let mut g = Reader::new(geometry)?;
    let mut t = match textures {
        Some(bytes) => Some(Reader::new(bytes)?),
        None => None,
    };
    let mut doc = g.meta.clone();
    let prims = primitives(&doc)?;
    let orders = primitive_attribute_orders(g.json)?;
    if orders.len() != prims.len() {
        return Err(fail("Invalid rigid mesh page"));
    }
    let mut writer = Writer::new(doc.clone())?;
    for (p, names) in prims.iter().zip(orders.iter()) {
        let attrs = field(p, "attributes")?;
        let pos = as_usize(field(attrs, "POSITION")?)?;
        let n = as_usize(field(accessor(&doc, pos)?, "count")?)?;
        let mask_len = n
            .checked_add(7)
            .map(|v| v / 8)
            .ok_or_else(|| fail("Invalid rigid mesh page"))?;
        let mask = g.take(mask_len)?.to_vec();
        if obj(attrs)?.len() != names.len() {
            return Err(fail("Invalid rigid mesh page"));
        }
        for name in names {
            let idx = as_usize(field(attrs, name)?)?;
            let a = accessor(&doc, idx)?.clone();
            let w = stride(&a)?;
            let lo = rows(&src, idx)?;
            if as_usize(field(&a, "count")?)? != n || lo.len() % w != 0 {
                return Err(fail("Invalid rigid mesh page"));
            }
            let need = n
                .checked_mul(w)
                .ok_or_else(|| fail("Invalid rigid mesh page"))?;
            if need > MAX_PAGE || lo.len() > need {
                return Err(fail("Invalid rigid mesh page"));
            }
            let more = g.take(need - lo.len())?.to_vec();
            let mut out = vec![0u8; need];
            let mut j = 0usize;
            let mut k = 0usize;
            for r in 0..n {
                let used = mask[r >> 3] & (1 << (r & 7)) != 0;
                if used {
                    if j + w > lo.len() {
                        return Err(fail("Invalid rigid mesh page"));
                    }
                    out[r * w..(r + 1) * w].copy_from_slice(&lo[j..j + w]);
                    j += w;
                } else {
                    if k + w > more.len() {
                        return Err(fail("Invalid rigid mesh page"));
                    }
                    out[r * w..(r + 1) * w].copy_from_slice(&more[k..k + w]);
                    k += w;
                }
            }
            if j != lo.len() || k != more.len() {
                return Err(fail("Invalid rigid mesh page"));
            }
            let view = writer.add(out, Some(ARRAY_BUFFER))?;
            let accessors = arr_mut(
                obj_mut(&mut doc)?
                    .get_mut("accessors")
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?,
            )?;
            let acc = obj_mut(
                accessors
                    .get_mut(idx)
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?,
            )?;
            acc.insert("bufferView".into(), json!(view));
            acc.remove("byteOffset");
        }
        let indices = as_usize(field(p, "indices")?)?;
        let a = accessor(&doc, indices)?.clone();
        let count = as_usize(field(&a, "count")?)?;
        let w = stride(&a)?;
        let nbytes = count
            .checked_mul(w)
            .ok_or_else(|| fail("Invalid rigid mesh page"))?;
        let data = g.take(nbytes)?.to_vec();
        let view = writer.add(data, Some(ELEMENT_BUFFER))?;
        let accessors = arr_mut(
            obj_mut(&mut doc)?
                .get_mut("accessors")
                .ok_or_else(|| fail("Invalid rigid mesh page"))?,
        )?;
        let acc = obj_mut(
            accessors
                .get_mut(indices)
                .ok_or_else(|| fail("Invalid rigid mesh page"))?,
        )?;
        acc.insert("bufferView".into(), json!(view));
        acc.remove("byteOffset");
    }
    if let Some(images) = opt_field(&doc, "images") {
        let image_list = arr(images)?.clone();
        for i in 0..image_list.len() {
            let small_images = arr(field(&src.doc, "images")?)?;
            let small = small_images
                .get(i)
                .ok_or_else(|| fail("Invalid rigid mesh page"))?;
            let full = t.as_ref().and_then(|tr| tr.meta.get(i)).cloned();
            let full_len = match &full {
                Some(v) if truthy(Some(v)) => Some(as_usize(v)?),
                _ => None,
            };
            let bytes = if let Some(len) = full_len {
                t.as_mut()
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?
                    .take(len)?
                    .to_vec()
            } else {
                let bv = as_usize(field(small, "bufferView")?)?;
                view_bytes(&src, bv)?.to_vec()
            };
            let view = writer.add(bytes, None)?;
            let images_mut = arr_mut(
                obj_mut(&mut doc)?
                    .get_mut("images")
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?,
            )?;
            let img = obj_mut(
                images_mut
                    .get_mut(i)
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?,
            )?;
            if full_len.is_none() {
                if let Some(mime) = opt_field(small, "mimeType") {
                    img.insert("mimeType".into(), mime.clone());
                }
            }
            img.insert("bufferView".into(), json!(view));
        }
    }
    g.done()?;
    if let Some(tr) = &t {
        tr.done()?;
    }
    writer.adopt(doc)?;
    writer.finish()
}

fn attr_names(p: &Value) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = obj(field(p, "attributes")?)?.keys().cloned().collect();
    names.sort();
    Ok(names)
}

fn batch_preview(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let src = parse_glb(bytes)?;
    let mut doc = src.doc.clone();
    let meshes = arr(field(&src.doc, "meshes")?)?.clone();
    let mut batches: Vec<Vec<Vec<Value>>> = Vec::new();
    for mesh in &meshes {
        let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
        for (pi, p) in arr(field(mesh, "primitives")?)?.iter().enumerate() {
            let material = opt_field(p, "material");
            let blend = if let (Some(mats), Some(mi)) = (opt_field(&src.doc, "materials"), material)
            {
                let list = arr(mats)?;
                let idx = as_usize(mi)?;
                list.get(idx)
                    .and_then(|m| opt_field(m, "alphaMode"))
                    .and_then(|v| v.as_str())
                    == Some("BLEND")
            } else {
                false
            };
            let key =
                if truthy(opt_field(p, "extensions")) || truthy(opt_field(p, "extras")) || blend {
                    format!("#{pi}")
                } else {
                    let mat = match material {
                        Some(v) => v.clone(),
                        None => Value::Null,
                    };
                    serde_json::to_string(&json!([mat, attr_names(p)?]))
                        .map_err(|_| fail("Invalid rigid mesh page"))?
                };
            if let Some((_, group)) = groups.iter_mut().find(|(k, _)| k == &key) {
                group.push(p.clone());
            } else {
                groups.push((key, vec![p.clone()]));
            }
        }
        batches.push(groups.into_iter().map(|(_, g)| g).collect());
    }
    if !batches.iter().any(|list| list.iter().any(|g| g.len() > 1)) {
        return Ok(bytes.to_vec());
    }
    let mut writer = Writer::new(doc.clone())?;
    obj_mut(&mut doc)?.insert("accessors".into(), json!([]));
    for (i, list) in batches.iter().enumerate() {
        let mut new_prims = Vec::new();
        for group in list {
            let head = &group[0];
            let mut attributes = Map::new();
            let mut count = 0usize;
            let mut indices = Vec::new();
            for p in group {
                let idx = read_triangles(&src, p)?;
                for k in idx {
                    let v = count
                        .checked_add(k as usize)
                        .ok_or_else(|| fail("Invalid rigid mesh page"))?;
                    indices.push(v as u32);
                }
                let pos = as_usize(field(field(p, "attributes")?, "POSITION")?)?;
                count = count
                    .checked_add(as_usize(field(accessor(&src.doc, pos)?, "count")?)?)
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?;
            }
            let names: Vec<String> = obj(field(head, "attributes")?)?.keys().cloned().collect();
            for name in names {
                let head_i = as_usize(field(field(head, "attributes")?, &name)?)?;
                let mut a = accessor(&src.doc, head_i)?.clone();
                obj_mut(&mut a)?.insert("count".into(), json!(count));
                let mut parts = Vec::new();
                for p in group {
                    let ai = as_usize(field(field(p, "attributes")?, &name)?)?;
                    parts.push(rows(&src, ai)?);
                }
                let data = concat(&parts)?;
                let view = writer.add(data, Some(ARRAY_BUFFER))?;
                obj_mut(&mut a)?.insert("bufferView".into(), json!(view));
                obj_mut(&mut a)?.remove("byteOffset");
                if name == "POSITION" {
                    for bound in ["min", "max"] {
                        let mut acc = Vec::new();
                        let first = arr(field(&a, bound)?)?;
                        for k in 0..first.len() {
                            let mut best = first[k]
                                .as_f64()
                                .ok_or_else(|| fail("Invalid rigid mesh page"))?;
                            for p in group {
                                let ai = as_usize(field(field(p, "attributes")?, &name)?)?;
                                let vals = arr(field(accessor(&src.doc, ai)?, bound)?)?;
                                let v = vals
                                    .get(k)
                                    .and_then(|x| x.as_f64())
                                    .ok_or_else(|| fail("Invalid rigid mesh page"))?;
                                best = if bound == "min" {
                                    best.min(v)
                                } else {
                                    best.max(v)
                                };
                            }
                            acc.push(json!(best));
                        }
                        obj_mut(&mut a)?.insert(bound.into(), Value::Array(acc));
                    }
                } else {
                    obj_mut(&mut a)?.remove("min");
                    obj_mut(&mut a)?.remove("max");
                }
                let accessors = arr_mut(
                    obj_mut(&mut doc)?
                        .get_mut("accessors")
                        .ok_or_else(|| fail("Invalid rigid mesh page"))?,
                )?;
                let index = accessors.len();
                accessors.push(a);
                attributes.insert(name, json!(index));
            }
            let wide = count > 65535;
            let mut idx_bytes = Vec::with_capacity(indices.len() * if wide { 4 } else { 2 });
            if wide {
                for v in &indices {
                    idx_bytes.extend_from_slice(&v.to_le_bytes());
                }
            } else {
                for v in &indices {
                    let u = u16::try_from(*v).map_err(|_| fail("Invalid rigid mesh page"))?;
                    idx_bytes.extend_from_slice(&u.to_le_bytes());
                }
            }
            let view = writer.add(idx_bytes, Some(ELEMENT_BUFFER))?;
            let accessors = arr_mut(
                obj_mut(&mut doc)?
                    .get_mut("accessors")
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?,
            )?;
            let index = accessors.len();
            accessors.push(json!({
                "type": "SCALAR",
                "componentType": if wide { 5125 } else { 5123 },
                "count": indices.len(),
                "bufferView": view
            }));
            let mut prim = head.clone();
            obj_mut(&mut prim)?.insert("attributes".into(), Value::Object(attributes));
            obj_mut(&mut prim)?.insert("indices".into(), json!(index));
            new_prims.push(prim);
        }
        let meshes_mut = arr_mut(
            obj_mut(&mut doc)?
                .get_mut("meshes")
                .ok_or_else(|| fail("Invalid rigid mesh page"))?,
        )?;
        obj_mut(
            meshes_mut
                .get_mut(i)
                .ok_or_else(|| fail("Invalid rigid mesh page"))?,
        )?
        .insert("primitives".into(), Value::Array(new_prims));
    }
    if let Some(images) = opt_field(&doc, "images") {
        let n = arr(images)?.len();
        for i in 0..n {
            let bv = {
                let images = arr(field(&doc, "images")?)?;
                as_usize(field(&images[i], "bufferView")?)?
            };
            let data = view_bytes(&src, bv)?.to_vec();
            let view = writer.add(data, None)?;
            let images_mut = arr_mut(
                obj_mut(&mut doc)?
                    .get_mut("images")
                    .ok_or_else(|| fail("Invalid rigid mesh page"))?,
            )?;
            obj_mut(&mut images_mut[i])?.insert("bufferView".into(), json!(view));
        }
    }
    writer.adopt(doc)?;
    writer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::fast());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn write_glb(doc: Value, parts: &[(&[u8], Option<u64>)]) -> Vec<u8> {
        let mut w = Writer::new(doc).unwrap();
        for (bytes, target) in parts {
            w.add(bytes.to_vec(), *target).unwrap();
        }
        w.finish().unwrap()
    }

    fn f32s(vals: &[f32]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn u16s(vals: &[u16]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn pack_fixture(pages: &[&[u8]]) -> (Vec<u8>, Vec<usize>, Vec<usize>) {
        let gz: Vec<Vec<u8>> = pages.iter().map(|p| gzip(p)).collect();
        let sizes = gz.iter().map(|g| g.len()).collect();
        let raw = pages.iter().map(|p| p.len()).collect();
        let mut packed = Vec::new();
        for g in gz {
            packed.extend_from_slice(&g);
        }
        (packed, sizes, raw)
    }

    fn triangle_glb() -> Vec<u8> {
        let pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let idx = u16s(&[0, 1, 2]);
        write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                     "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
                    {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[(&pos, Some(ARRAY_BUFFER)), (&idx, Some(ELEMENT_BUFFER))],
        )
    }

    #[test]
    fn stage0_passthrough_single_primitive() {
        let glb = triangle_glb();
        let (packed, sizes, raw) = pack_fixture(&[&glb, b"unused"]);
        // two-page descriptor, stage 0 uses the first gzip page only
        let prefix = packed[..sizes[0]].to_vec();
        let out = decode(&prefix, &sizes, &raw, 0).unwrap();
        assert_eq!(out, glb);
    }

    #[test]
    fn stage0_accepts_full_concatenation() {
        let glb = triangle_glb();
        let dummy = b"page-one-bytes";
        let (packed, sizes, raw) = pack_fixture(&[&glb, dummy]);
        let out = decode(&packed, &sizes, &raw, 0).unwrap();
        assert_eq!(out, glb);
    }

    #[test]
    fn batch_preview_merges_compatible_primitives() {
        let a_pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let b_pos = f32s(&[2., 0., 0., 3., 0., 0., 2., 1., 0.]);
        let idx = u16s(&[0, 1, 2]);
        let glb = write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [
                    {"attributes": {"POSITION": 0}, "indices": 1, "material": 0},
                    {"attributes": {"POSITION": 2}, "indices": 3, "material": 0}
                ]}],
                "materials": [{"name": "solid"}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                     "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
                    {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
                    {"bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3",
                     "min": [2.0, 0.0, 0.0], "max": [3.0, 1.0, 0.0]},
                    {"bufferView": 3, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[
                (&a_pos, Some(ARRAY_BUFFER)),
                (&idx, Some(ELEMENT_BUFFER)),
                (&b_pos, Some(ARRAY_BUFFER)),
                (&idx, Some(ELEMENT_BUFFER)),
            ],
        );
        let (packed, sizes, raw) = pack_fixture(&[&glb, b"xx"]);
        let out = decode(&packed[..sizes[0]], &sizes, &raw, 0).unwrap();
        let parsed = parse_glb(&out).unwrap();
        let prims = primitives(&parsed.doc).unwrap();
        assert_eq!(prims.len(), 1);
        let pos =
            as_usize(field(field(&prims[0], "attributes").unwrap(), "POSITION").unwrap()).unwrap();
        assert_eq!(
            as_usize(field(accessor(&parsed.doc, pos).unwrap(), "count").unwrap()).unwrap(),
            6
        );
        let indices = as_usize(field(&prims[0], "indices").unwrap()).unwrap();
        assert_eq!(
            read_triangles(&parsed, &prims[0]).unwrap(),
            vec![0, 1, 2, 3, 4, 5]
        );
        let min = arr(field(accessor(&parsed.doc, pos).unwrap(), "min").unwrap()).unwrap();
        let max = arr(field(accessor(&parsed.doc, pos).unwrap(), "max").unwrap()).unwrap();
        assert_eq!(min[0].as_f64().unwrap(), 0.0);
        assert_eq!(max[0].as_f64().unwrap(), 3.0);
        let _ = indices;
    }

    #[test]
    fn blend_primitives_stay_split() {
        let pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let idx = u16s(&[0, 1, 2]);
        let glb = write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [
                    {"attributes": {"POSITION": 0}, "indices": 1, "material": 0},
                    {"attributes": {"POSITION": 0}, "indices": 1, "material": 1}
                ]}],
                "materials": [{"alphaMode": "BLEND"}, {"alphaMode": "BLEND"}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                     "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
                    {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[(&pos, Some(ARRAY_BUFFER)), (&idx, Some(ELEMENT_BUFFER))],
        );
        let out = batch_preview(&glb).unwrap();
        assert_eq!(out, glb);
    }

    fn ordered_attr_meta() -> &'static [u8] {
        br#"{"meshes":[{"primitives":[{"attributes":{"POSITION":0,"NORMAL":1},"indices":2}]}],"accessors":[{"type":"VEC3","componentType":5126,"count":4},{"type":"VEC3","componentType":5126,"count":4},{"type":"SCALAR","componentType":5123,"count":6}]}"#
    }

    fn page_bytes(meta: &Value, parts: &[&[u8]]) -> Vec<u8> {
        let json = serde_json::to_vec(meta).unwrap();
        let mut out = (json.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(&json);
        for p in parts {
            out.extend_from_slice(p);
        }
        out
    }

    #[test]
    fn refine_restores_missing_vertex_and_indices() {
        let preview_pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let preview_idx = u16s(&[0, 1, 2]);
        let preview = write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                     "min": [0.0, 0.0, 0.0], "max": [1.0, 1.0, 0.0]},
                    {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[
                (&preview_pos, Some(ARRAY_BUFFER)),
                (&preview_idx, Some(ELEMENT_BUFFER)),
            ],
        );
        let full_doc = json!({
            "asset": {"version": "2.0"},
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "accessors": [
                {"componentType": 5126, "count": 4, "type": "VEC3"},
                {"componentType": 5123, "count": 6, "type": "SCALAR"}
            ]
        });
        // mask: vertices 0,1,2 kept, 3 missing
        let mask = [0b0000_0111u8];
        let extra = f32s(&[1., 1., 0.]);
        let full_idx = u16s(&[0, 1, 2, 1, 3, 2]);
        let geometry = page_bytes(&full_doc, &[&mask, &extra, &full_idx]);
        let (packed, sizes, raw) = pack_fixture(&[&preview, &geometry]);
        let out = decode(&packed, &sizes, &raw, 1).unwrap();
        let parsed = parse_glb(&out).unwrap();
        let prims = primitives(&parsed.doc).unwrap();
        let pos =
            as_usize(field(field(&prims[0], "attributes").unwrap(), "POSITION").unwrap()).unwrap();
        let rows = rows(&parsed, pos).unwrap();
        assert_eq!(
            rows,
            f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0., 1., 1., 0.])
        );
        assert_eq!(
            read_triangles(&parsed, &prims[0]).unwrap(),
            vec![0, 1, 2, 1, 3, 2]
        );
    }

    #[test]
    fn refine_texture_page_replaces_image() {
        let preview_pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let preview_idx = u16s(&[0, 1, 2]);
        let small = b"PNGSMALL";
        let preview = write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
                "images": [{"bufferView": 2, "mimeType": "image/png"}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                    {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[
                (&preview_pos, Some(ARRAY_BUFFER)),
                (&preview_idx, Some(ELEMENT_BUFFER)),
                (small.as_slice(), None),
            ],
        );
        let full_doc = json!({
            "asset": {"version": "2.0"},
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "images": [{"mimeType": "image/jpeg"}],
            "accessors": [
                {"componentType": 5126, "count": 3, "type": "VEC3"},
                {"componentType": 5123, "count": 3, "type": "SCALAR"}
            ]
        });
        let mask = [0b0000_0111u8];
        let geometry = page_bytes(&full_doc, &[&mask, &preview_idx]);
        let original = b"JPEGFULLIMAGE";
        let textures = page_bytes(&json!([original.len()]), &[original.as_slice()]);
        let (packed, sizes, raw) = pack_fixture(&[&preview, &geometry, &textures]);
        let out = decode(&packed, &sizes, &raw, 2).unwrap();
        let parsed = parse_glb(&out).unwrap();
        let images = arr(field(&parsed.doc, "images").unwrap()).unwrap();
        let bv = as_usize(field(&images[0], "bufferView").unwrap()).unwrap();
        assert_eq!(view_bytes(&parsed, bv).unwrap(), original);
        assert_eq!(
            field(&images[0], "mimeType").unwrap().as_str().unwrap(),
            "image/jpeg"
        );
    }

    #[test]
    fn stage2_without_texture_page() {
        let preview_pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let preview_idx = u16s(&[0, 1, 2]);
        let preview = write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                    {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[
                (&preview_pos, Some(ARRAY_BUFFER)),
                (&preview_idx, Some(ELEMENT_BUFFER)),
            ],
        );
        let full_doc = json!({
            "asset": {"version": "2.0"},
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "accessors": [
                {"componentType": 5126, "count": 3, "type": "VEC3"},
                {"componentType": 5123, "count": 3, "type": "SCALAR"}
            ]
        });
        let geometry = page_bytes(&full_doc, &[&[0b0000_0111], &preview_idx]);
        let (packed, sizes, raw) = pack_fixture(&[&preview, &geometry]);
        let out = decode(&packed, &sizes, &raw, 2).unwrap();
        let parsed = parse_glb(&out).unwrap();
        assert_eq!(
            read_triangles(&parsed, &primitives(&parsed.doc).unwrap()[0]).unwrap(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn rejects_invalid_stage_and_lengths() {
        let glb = triangle_glb();
        let (packed, sizes, raw) = pack_fixture(&[&glb, b"yy"]);
        assert!(decode(&packed, &sizes, &raw, 3).is_err());
        assert!(decode(&packed, &sizes, &raw[..1], 0).is_err());
        assert!(decode(&packed[..3], &sizes, &raw, 1).is_err());
        assert!(decode(&packed, &sizes, &[0, raw[1]], 0).is_err());
        assert!(decode(&packed, &sizes, &[MAX_PAGE + 1, raw[1]], 0).is_err());
    }

    #[test]
    fn rejects_truncated_and_oversized_gzip() {
        let glb = triangle_glb();
        let (packed, sizes, raw) = pack_fixture(&[&glb, b"zz"]);
        let mut bad = packed.clone();
        bad.truncate(sizes[0] - 1);
        let mut sizes_short = sizes.clone();
        sizes_short[0] -= 1;
        // remaining packed may not match descriptor
        assert!(decode(&bad, &sizes_short, &raw, 0).is_err());
        let mut wrong_raw = raw.clone();
        wrong_raw[0] = glb.len() + 8;
        assert!(decode(&packed, &sizes, &wrong_raw, 0).is_err());
        let mut short_raw = raw.clone();
        short_raw[0] = glb.len() - 1;
        assert!(decode(&packed, &sizes, &short_raw, 0).is_err());
    }

    #[test]
    fn rejects_corrupt_glb_and_page() {
        assert!(decode(&[1, 2, 3], &[3, 1], &[3, 1], 0).is_err());
        let mut glb = triangle_glb();
        glb[0] ^= 0xff;
        let (packed, sizes, raw) = pack_fixture(&[&glb, b"aa"]);
        assert!(decode(&packed, &sizes, &raw, 0).is_err());
        let preview = triangle_glb();
        let geometry = b"\x01\x00\x00\x00{";
        let (packed, sizes, raw) = pack_fixture(&[&preview, geometry]);
        assert!(decode(&packed, &sizes, &raw, 1).is_err());
    }

    #[test]
    fn refine_follows_attribute_key_order() {
        let pos = f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]);
        let nrm = f32s(&[0., 0., 1., 0., 0., 1., 0., 0., 1.]);
        let idx = u16s(&[0, 1, 2]);
        let preview = write_glb(
            json!({
                "asset": {"version": "2.0"},
                "meshes": [{"primitives": [{
                    "attributes": {"POSITION": 0, "NORMAL": 1},
                    "indices": 2
                }]}],
                "accessors": [
                    {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                    {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
                    {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
                ]
            }),
            &[
                (&pos, Some(ARRAY_BUFFER)),
                (&nrm, Some(ARRAY_BUFFER)),
                (&idx, Some(ELEMENT_BUFFER)),
            ],
        );
        let meta = ordered_attr_meta();
        let extra_pos = f32s(&[1., 1., 0.]);
        let extra_nrm = f32s(&[0., 1., 0.]);
        let full_idx = u16s(&[0, 1, 2, 1, 3, 2]);
        let mut geometry = (meta.len() as u32).to_le_bytes().to_vec();
        geometry.extend_from_slice(meta);
        geometry.extend_from_slice(&[0b0000_0111]);
        geometry.extend_from_slice(&extra_pos);
        geometry.extend_from_slice(&extra_nrm);
        geometry.extend_from_slice(&full_idx);
        let (packed, sizes, raw) = pack_fixture(&[&preview, &geometry]);
        let out = decode(&packed, &sizes, &raw, 1).unwrap();
        let parsed = parse_glb(&out).unwrap();
        let prims = primitives(&parsed.doc).unwrap();
        let p_i =
            as_usize(field(field(&prims[0], "attributes").unwrap(), "POSITION").unwrap()).unwrap();
        let n_i =
            as_usize(field(field(&prims[0], "attributes").unwrap(), "NORMAL").unwrap()).unwrap();
        assert_eq!(
            rows(&parsed, p_i).unwrap(),
            f32s(&[0., 0., 0., 1., 0., 0., 0., 1., 0., 1., 1., 0.])
        );
        assert_eq!(
            rows(&parsed, n_i).unwrap(),
            f32s(&[0., 0., 1., 0., 0., 1., 0., 0., 1., 0., 1., 0.])
        );
    }

    #[test]
    fn leftover_page_bytes_fail_refine() {
        let preview = triangle_glb();
        let full_doc = json!({
            "asset": {"version": "2.0"},
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
            "accessors": [
                {"componentType": 5126, "count": 3, "type": "VEC3"},
                {"componentType": 5123, "count": 3, "type": "SCALAR"}
            ]
        });
        let idx = u16s(&[0, 1, 2]);
        let mut geometry = page_bytes(&full_doc, &[&[0b0000_0111], &idx]);
        geometry.push(9);
        let (packed, sizes, raw) = pack_fixture(&[&preview, &geometry]);
        assert!(decode(&packed, &sizes, &raw, 1).is_err());
    }

    #[test]
    fn rejects_skins_and_external_buffers() {
        let glb = triangle_glb();
        let parsed = parse_glb(&glb).unwrap();
        let mut doc = parsed.doc.clone();
        obj_mut(&mut doc)
            .unwrap()
            .insert("skins".into(), json!([{"joints": [0]}]));
        let mut w = Writer::new(doc).unwrap();
        let views = arr(field(&parsed.doc, "bufferViews").unwrap()).unwrap();
        for (i, view) in views.iter().enumerate() {
            let bytes = view_bytes(&parsed, i).unwrap();
            let target = opt_field(view, "target").and_then(|v| v.as_u64());
            w.add(bytes.to_vec(), target).unwrap();
        }
        let skinned = w.finish().unwrap();
        assert!(parse_glb(&skinned).is_err());
    }
}
