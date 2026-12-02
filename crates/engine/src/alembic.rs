//! Cameras from an Alembic (`.abc`) file, as Nuke's WriteGeo, Maya and trackers write them:
//! Window › Spherical › Camera Coverage Map imports them.
//!
//! Only what a camera needs is read, from the published Alembic and Ogawa layouts:
//!
//! * **Ogawa**, the container: `Ogawa`, a frozen flag, a version, then the offset of the root
//!   group. A group is a count and that many 64-bit child offsets; an offset with its top bit set
//!   is data (a 64-bit size, then the bytes), otherwise another group. Offset 0 is empty.
//! * **The archive**: the root group's children are the archive version, the library version,
//!   the top object, the archive metadata, the time samplings (each with its largest sample
//!   index) and the indexed metadata, the table of metadata objects and properties refer to by
//!   number (checked against a camera written by Nuke 16's WriteGeo).
//! * **Objects**: an object group holds its properties (first), its child objects, and last the
//!   child objects' headers (name and metadata, then 32 bytes of hashes).
//! * **Properties**: a compound property group holds one group per property and last their
//!   headers (a packed info word, sample counts, the time sampling, the name, the metadata). A
//!   scalar property's group holds its samples, each 16 bytes of hash and then the values.
//! * **Xform** (`.xform`: `.ops` op codes, `.vals` their channels, `.inherits`) and **Camera**
//!   (`.geom/.core`: focal length in millimetres, then horizontal aperture, film offset, vertical
//!   aperture… in centimetres).
//!
//! The file is untrusted: every offset, size and count is checked against it, recursion is
//! bounded, and anything malformed is an error, never a panic.

use crate::shot_camera::CameraFrame;

const MAX_DEPTH: usize = 64;
const MAX_TIMES: usize = crate::shot_camera::MAX_FRAMES;
const DATA_BIT: u64 = 1 << 63;

type R<T> = Result<T, String>;

fn err<T>(m: impl Into<String>) -> R<T> {
    Err(m.into())
}

/// An Ogawa file.
struct Ogawa<'a> {
    b: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Child {
    Group(u64),
    Data(u64),
}

impl<'a> Ogawa<'a> {
    fn new(b: &'a [u8]) -> R<Self> {
        if b.len() < 16 || b.get(0..5) != Some(b"Ogawa".as_slice()) {
            return err("not an Alembic (Ogawa) file: HDF5 Alembic files are not supported, re-export as Ogawa");
        }
        Ok(Self { b })
    }

    fn u64_at(&self, off: u64) -> R<u64> {
        let o = usize::try_from(off).map_err(|_| "offset out of range".to_string())?;
        let s = self.b.get(o..o.checked_add(8).ok_or("offset out of range")?).ok_or("offset past the end of the file")?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(u64::from_le_bytes(a))
    }

    fn root(&self) -> R<u64> {
        self.u64_at(8)
    }

    fn group(&self, off: u64) -> R<Vec<Child>> {
        if off == 0 {
            return Ok(Vec::new());
        }
        let n = self.u64_at(off)?;
        // Every child takes 8 bytes after the count.
        let room = (self.b.len() as u64).saturating_sub(off.saturating_add(8)) / 8;
        if n > room {
            return err("a group has more children than the file can hold");
        }
        (0..n)
            .map(|i| {
                let v = self.u64_at(off + 8 + 8 * i)?;
                Ok(if v & DATA_BIT != 0 { Child::Data(v & !DATA_BIT) } else { Child::Group(v) })
            })
            .collect()
    }

    fn data(&self, off: u64) -> R<&'a [u8]> {
        if off == 0 {
            return Ok(&[]);
        }
        let n = self.u64_at(off)?;
        let start = usize::try_from(off.checked_add(8).ok_or("offset out of range")?).map_err(|_| "offset out of range".to_string())?;
        let len = usize::try_from(n).map_err(|_| "data too large".to_string())?;
        self.b.get(start..start.checked_add(len).ok_or("data too large")?).ok_or_else(|| "data past the end of the file".to_string())
    }
}

/// A cursor over a byte slice, little-endian.
struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }

    fn done(&self) -> bool {
        self.p >= self.b.len()
    }

    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let s = self.b.get(self.p..self.p.checked_add(n).ok_or("size out of range")?).ok_or("truncated header")?;
        self.p += n;
        Ok(s)
    }

    fn u8(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> R<u16> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    fn u32(&mut self) -> R<u32> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn f64(&mut self) -> R<f64> {
        let s = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(f64::from_le_bytes(a))
    }

    /// A count in the size a property header's hint gives: 0 a byte, 1 two bytes, 2 four.
    fn sized(&mut self, hint: u32) -> R<u32> {
        match hint {
            0 => Ok(u32::from(self.u8()?)),
            1 => Ok(u32::from(self.u16()?)),
            _ => self.u32(),
        }
    }

    fn string(&mut self, n: usize) -> R<String> {
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

/// How a property's sample indices map to times (seconds).
#[derive(Clone, Debug, PartialEq)]
struct TimeSampling {
    per_cycle: f64,
    times: Vec<f64>,
}

impl TimeSampling {
    fn time(&self, i: usize) -> f64 {
        let n = self.times.len();
        if n == 0 {
            return i as f64;
        }
        // Acyclic sampling stores every time; its "time per cycle" is a huge sentinel.
        if !self.per_cycle.is_finite() || self.per_cycle > 1e30 {
            return self.times.get(i.min(n - 1)).copied().unwrap_or(0.0);
        }
        self.times.get(i % n).copied().unwrap_or(0.0) + (i / n) as f64 * self.per_cycle
    }
}

fn time_samplings(b: &[u8]) -> R<Vec<TimeSampling>> {
    let mut c = Cur::new(b);
    let mut out = Vec::new();
    while !c.done() {
        let _max_sample = c.u32()?;
        let per_cycle = c.f64()?;
        let n = c.u32()? as usize;
        if n > MAX_TIMES || n.saturating_mul(8) > b.len() {
            return err("a time sampling has too many times");
        }
        let times = (0..n).map(|_| c.f64()).collect::<R<Vec<f64>>>()?;
        out.push(TimeSampling { per_cycle, times });
        if out.len() > 4096 {
            return err("too many time samplings");
        }
    }
    Ok(out)
}

fn indexed_metadata(b: &[u8]) -> R<Vec<String>> {
    // Index 0 is always the empty metadata.
    let mut out = vec![String::new()];
    let mut c = Cur::new(b);
    while !c.done() {
        let n = c.u8()? as usize;
        out.push(c.string(n)?);
    }
    Ok(out)
}

/// A value of `key` in Alembic metadata (`key=value;key=value`).
fn meta_get<'m>(meta: &'m str, key: &str) -> Option<&'m str> {
    meta.split(';').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
}

/// An object's child, from its parent's headers.
struct ObjectRef {
    name: String,
    meta: String,
    group: u64,
}

/// What an object group holds.
struct Object {
    props: Option<u64>,
    children: Vec<ObjectRef>,
}

fn object(og: &Ogawa<'_>, group: u64, indexed: &[String]) -> R<Object> {
    let kids = og.group(group)?;
    let props = match kids.first() {
        Some(Child::Group(g)) => Some(*g),
        _ => None,
    };
    let mut children = Vec::new();
    if let Some(Child::Data(d)) = kids.last()
        && kids.len() >= 2
    {
        let b = og.data(*d)?;
        // The last 32 bytes are hashes.
        let b = b.get(..b.len().saturating_sub(32)).unwrap_or(&[]);
        let mut c = Cur::new(b);
        let mut i = 1;
        while !c.done() {
            let n = c.u32()? as usize;
            let name = c.string(n)?;
            let idx = c.u8()?;
            let meta = if idx == 0xff {
                let n = c.u32()? as usize;
                c.string(n)?
            } else {
                indexed.get(usize::from(idx)).cloned().unwrap_or_default()
            };
            let Some(Child::Group(g)) = kids.get(i) else { return err(format!("object {name}: its group is missing")) };
            children.push(ObjectRef { name, meta, group: *g });
            i += 1;
        }
    }
    Ok(Object { props, children })
}

/// Plain data types, as Alembic numbers them.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pod {
    Bool,
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F16,
    F32,
    F64,
    Other,
}

impl Pod {
    fn from_code(c: u32) -> Self {
        match c {
            0 => Pod::Bool,
            1 => Pod::U8,
            2 => Pod::I8,
            3 => Pod::U16,
            4 => Pod::I16,
            5 => Pod::U32,
            6 => Pod::I32,
            7 => Pod::U64,
            8 => Pod::I64,
            9 => Pod::F16,
            10 => Pod::F32,
            11 => Pod::F64,
            _ => Pod::Other,
        }
    }

    fn size(self) -> usize {
        match self {
            Pod::Bool | Pod::U8 | Pod::I8 | Pod::Other => 1,
            Pod::U16 | Pod::I16 | Pod::F16 => 2,
            Pod::U32 | Pod::I32 | Pod::F32 => 4,
            Pod::U64 | Pod::I64 | Pod::F64 => 8,
        }
    }

    fn read(self, s: &[u8]) -> f64 {
        let a = |n: usize| -> [u8; 8] {
            let mut a = [0u8; 8];
            if let Some(src) = s.get(..n) {
                a[..n].copy_from_slice(src);
            }
            a
        };
        match self {
            Pod::Bool | Pod::U8 | Pod::Other => f64::from(s.first().copied().unwrap_or(0)),
            Pod::I8 => f64::from(s.first().copied().unwrap_or(0) as i8),
            Pod::U16 => f64::from(u16::from_le_bytes([a(2)[0], a(2)[1]])),
            Pod::I16 => f64::from(i16::from_le_bytes([a(2)[0], a(2)[1]])),
            Pod::F16 => f16_to_f64(u16::from_le_bytes([a(2)[0], a(2)[1]])),
            Pod::U32 => f64::from(u32::from_le_bytes([a(4)[0], a(4)[1], a(4)[2], a(4)[3]])),
            Pod::I32 => f64::from(i32::from_le_bytes([a(4)[0], a(4)[1], a(4)[2], a(4)[3]])),
            Pod::F32 => f64::from(f32::from_le_bytes([a(4)[0], a(4)[1], a(4)[2], a(4)[3]])),
            Pod::U64 => u64::from_le_bytes(a(8)) as f64,
            Pod::I64 => i64::from_le_bytes(a(8)) as f64,
            Pod::F64 => f64::from_le_bytes(a(8)),
        }
    }
}

fn f16_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = i32::from((h >> 10) & 0x1f);
    let m = f64::from(h & 0x3ff);
    sign * match e {
        0 => m * 2f64.powi(-24),
        31 => f64::INFINITY,
        _ => (1.0 + m / 1024.0) * 2f64.powi(e - 15),
    }
}

/// A property, from its compound's headers.
#[derive(Clone, Debug)]
struct Prop {
    name: String,
    kind: u32,
    pod: Pod,
    extent: usize,
    samples: usize,
    last_changed: usize,
    time_sampling: usize,
    group: u64,
}

const COMPOUND: u32 = 0;
const SCALAR: u32 = 1;

fn compound(og: &Ogawa<'_>, group: u64, indexed: &[String]) -> R<Vec<Prop>> {
    let kids = og.group(group)?;
    let Some(Child::Data(d)) = kids.last() else { return Ok(Vec::new()) };
    let mut c = Cur::new(og.data(*d)?);
    let mut out = Vec::new();
    while !c.done() {
        let info = c.u32()?;
        let kind = info & 0x3;
        let hint = (info & 0xc) >> 2;
        let pod = Pod::from_code((info & 0xf0) >> 4);
        let has_ts = info & 0x100 != 0;
        let first_last = info & 0x200 != 0;
        let zero_first_last = info & 0x800 != 0;
        let extent = ((info & 0xff000) >> 12) as usize;
        let meta_idx = (info & 0xff0_0000) >> 20;
        let (mut samples, mut last_changed, mut time_sampling) = (0usize, 0usize, 0usize);
        if kind != COMPOUND {
            samples = c.sized(hint)? as usize;
            last_changed = samples.saturating_sub(1);
            if first_last {
                let _first = c.sized(hint)?;
                last_changed = c.sized(hint)? as usize;
            } else if zero_first_last {
                last_changed = 0;
            }
            if has_ts {
                time_sampling = c.sized(hint)? as usize;
            }
        }
        let n = c.sized(hint)? as usize;
        let name = c.string(n)?;
        if meta_idx == 0xff {
            let n = c.sized(hint)? as usize;
            c.take(n)?;
        } else {
            let _ = indexed.get(meta_idx as usize);
        }
        let Some(child) = kids.get(out.len()) else { return err(format!("property {name}: its group is missing")) };
        let group = match child {
            Child::Group(g) => *g,
            Child::Data(_) => 0,
        };
        out.push(Prop { name, kind, pod, extent: extent.max(1), samples, last_changed, time_sampling, group });
        if out.len() > 100_000 {
            return err("too many properties");
        }
    }
    Ok(out)
}

fn find<'p>(props: &'p [Prop], name: &str) -> Option<&'p Prop> {
    props.iter().find(|p| p.name == name)
}

/// A scalar property's values at sample `i`.
fn scalar(og: &Ogawa<'_>, p: &Prop, i: usize) -> R<Vec<f64>> {
    if p.kind != SCALAR {
        return err(format!("{} is not a scalar property", p.name));
    }
    let kids = og.group(p.group)?;
    if kids.is_empty() || p.samples == 0 {
        return err(format!("{} has no samples", p.name));
    }
    let k = i.min(p.last_changed).min(kids.len() - 1);
    let Some(Child::Data(d)) = kids.get(k) else { return err(format!("{}: sample {k} is not data", p.name)) };
    let b = og.data(*d)?;
    // 16 bytes of hash, then the values.
    let v = b.get(16..).unwrap_or(&[]);
    let size = p.pod.size();
    if v.len() < size * p.extent {
        return err(format!("{}: sample {k} is short", p.name));
    }
    Ok((0..p.extent).map(|j| p.pod.read(&v[j * size..])).collect())
}

/// The sample of `p` in force at time `t`: the last one at or before it.
fn sample_at(p: &Prop, ts: &[TimeSampling], t: f64) -> usize {
    let Some(s) = ts.get(p.time_sampling) else { return 0 };
    let n = p.samples.max(1);
    // Times rise with the index: a binary search.
    let (mut lo, mut hi) = (0usize, n - 1);
    if s.time(0) >= t {
        return 0;
    }
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if s.time(mid) <= t + 1e-9 { lo = mid } else { hi = mid - 1 }
    }
    lo
}

fn sample_times(p: &Prop, ts: &[TimeSampling]) -> Vec<f64> {
    let Some(s) = ts.get(p.time_sampling) else { return Vec::new() };
    (0..p.samples.min(MAX_TIMES)).map(|i| s.time(i)).collect()
}

type M4 = [[f64; 4]; 4];

const IDENTITY: M4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

fn mul4(a: &M4, b: &M4) -> M4 {
    let mut m = [[0.0; 4]; 4];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

/// A rotation of `deg` degrees about `axis` (column vectors, right-handed).
fn rotation(axis: [f64; 3], deg: f64) -> M4 {
    let n = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2]).sqrt();
    if n.is_nan() || n <= 1e-12 || !deg.is_finite() {
        return IDENTITY;
    }
    let [x, y, z] = axis.map(|v| v / n);
    let (s, c) = deg.to_radians().sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y, 0.0],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x, 0.0],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// An Xform's local matrix from its op codes and channel values. Ops are listed outermost
/// first (Alembic's translate, rotate…, scale), so the matrix is their product in that order.
fn xform_matrix(ops: &[f64], vals: &[f64]) -> M4 {
    let mut m = IDENTITY;
    let mut k = 0usize;
    let v = |i: usize| vals.get(i).copied().filter(|x| x.is_finite()).unwrap_or(0.0);
    for op in ops {
        let code = (*op as u32) >> 4;
        let o = match code {
            0 => {
                let (sx, sy, sz) = (v(k), v(k + 1), v(k + 2));
                k += 3;
                [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, sz, 0.0], [0.0, 0.0, 0.0, 1.0]]
            }
            1 => {
                let (tx, ty, tz) = (v(k), v(k + 1), v(k + 2));
                k += 3;
                [[1.0, 0.0, 0.0, tx], [0.0, 1.0, 0.0, ty], [0.0, 0.0, 1.0, tz], [0.0, 0.0, 0.0, 1.0]]
            }
            2 => {
                let r = rotation([v(k), v(k + 1), v(k + 2)], v(k + 3));
                k += 4;
                r
            }
            3 => {
                // Stored row by row for row vectors: the transpose for column vectors.
                let mut r = IDENTITY;
                for (i, row) in r.iter_mut().enumerate() {
                    for (j, e) in row.iter_mut().enumerate() {
                        *e = v(k + j * 4 + i);
                    }
                }
                k += 16;
                r
            }
            4..=6 => {
                let mut axis = [0.0; 3];
                axis[(code - 4) as usize] = 1.0;
                let r = rotation(axis, v(k));
                k += 1;
                r
            }
            _ => IDENTITY,
        };
        m = mul4(&m, &o);
    }
    m
}

/// An Xform object's local transform over time, and whether it inherits its parent's.
#[derive(Clone)]
struct XformTrack {
    ops: Option<Prop>,
    vals: Option<Prop>,
    inherits: Option<Prop>,
}

impl XformTrack {
    fn read(og: &Ogawa<'_>, props: &[Prop], indexed: &[String]) -> R<Option<Self>> {
        let Some(x) = find(props, ".xform").filter(|p| p.kind == COMPOUND) else { return Ok(None) };
        let inner = compound(og, x.group, indexed)?;
        Ok(Some(Self { ops: find(&inner, ".ops").cloned(), vals: find(&inner, ".vals").cloned(), inherits: find(&inner, ".inherits").cloned() }))
    }

    fn times(&self, ts: &[TimeSampling]) -> Vec<f64> {
        let mut t = Vec::new();
        // Only what changes: a constant property may still count every sample (Nuke writes
        // `.ops` with one stored sample and a count of 100).
        for p in [&self.ops, &self.vals].into_iter().flatten() {
            if p.samples > 1 && p.last_changed > 0 {
                t.extend(sample_times(p, ts));
            }
        }
        t
    }

    fn at(&self, og: &Ogawa<'_>, ts: &[TimeSampling], t: f64) -> R<(M4, bool)> {
        let get = |p: &Option<Prop>| -> R<Vec<f64>> {
            match p {
                Some(p) if p.kind == SCALAR && p.samples > 0 => scalar(og, p, sample_at(p, ts, t)),
                _ => Ok(Vec::new()),
            }
        };
        let inherits = get(&self.inherits)?.first().is_none_or(|v| *v != 0.0);
        Ok((xform_matrix(&get(&self.ops)?, &get(&self.vals)?), inherits))
    }
}

/// A camera found in an Alembic file: its path and frames.
#[derive(Clone, Debug, PartialEq)]
pub struct AbcCamera {
    /// Its object path, such as `/Camera1/Camera1Shape`.
    pub path: String,
    /// Time of each frame in seconds, and the frame (`frame` is filled by [`read_cameras`] from
    /// the frame rate).
    pub times: Vec<f64>,
    pub frames: Vec<CameraFrame>,
}

/// Every camera in Alembic file `bytes`, sampled at the times its transforms and lens change,
/// with frame numbers at `fps`.
pub fn read_cameras(bytes: &[u8], fps: f64) -> R<Vec<AbcCamera>> {
    let og = Ogawa::new(bytes)?;
    let root = og.group(og.root()?)?;
    let top = match root.get(2) {
        Some(Child::Group(g)) => *g,
        _ => return err("the archive has no top object"),
    };
    let ts = match root.get(4) {
        Some(Child::Data(d)) => time_samplings(og.data(*d)?)?,
        _ => Vec::new(),
    };
    let indexed = match root.get(5) {
        Some(Child::Data(d)) => indexed_metadata(og.data(*d)?)?,
        _ => vec![String::new()],
    };
    let fps = if fps.is_finite() && fps > 0.0 { fps } else { 24.0 };
    let mut out = Vec::new();
    walk(&og, top, "", &[], &ts, &indexed, fps, 0, &mut out)?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk(
    og: &Ogawa<'_>,
    group: u64,
    path: &str,
    chain: &[XformTrack],
    ts: &[TimeSampling],
    indexed: &[String],
    fps: f64,
    depth: usize,
    out: &mut Vec<AbcCamera>,
) -> R<()> {
    if depth > MAX_DEPTH {
        return err("objects nested too deep");
    }
    let obj = object(og, group, indexed)?;
    for child in obj.children {
        let child_path = format!("{path}/{}", child.name);
        let o = object(og, child.group, indexed)?;
        let props = match o.props {
            Some(g) => compound(og, g, indexed)?,
            None => Vec::new(),
        };
        let schema = meta_get(&child.meta, "schema").unwrap_or("");
        if schema.starts_with("AbcGeom_Camera") {
            if let Some(cam) = camera(og, &props, &child_path, chain, ts, indexed, fps)? {
                out.push(cam);
            }
            continue;
        }
        // The transforms above this object's children: the chain so far and its own.
        let mut below = chain.to_vec();
        if let Some(x) = XformTrack::read(og, &props, indexed)? {
            below.push(x);
        }
        walk(og, child.group, &child_path, &below, ts, indexed, fps, depth + 1, out)?;
        if out.len() > 256 {
            return err("too many cameras");
        }
    }
    Ok(())
}

fn camera(og: &Ogawa<'_>, props: &[Prop], path: &str, chain: &[XformTrack], ts: &[TimeSampling], indexed: &[String], fps: f64) -> R<Option<AbcCamera>> {
    let Some(geom) = find(props, ".geom").filter(|p| p.kind == COMPOUND) else { return Ok(None) };
    let geom = compound(og, geom.group, indexed)?;
    let Some(core) = find(&geom, ".core").filter(|p| p.kind == SCALAR && p.samples > 0) else { return Ok(None) };
    // The times anything changes: the lens and every transform above the camera.
    let mut times: Vec<f64> = if core.samples > 1 && core.last_changed > 0 { sample_times(core, ts) } else { Vec::new() };
    for x in chain {
        times.extend(x.times(ts));
    }
    times.retain(|t| t.is_finite());
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    if times.is_empty() {
        times.push(sample_times(core, ts).first().copied().unwrap_or(0.0));
    }
    if times.len() > MAX_TIMES {
        return err("the camera has too many samples");
    }
    let mut frames = Vec::with_capacity(times.len());
    for &t in &times {
        let mut m = IDENTITY;
        for x in chain {
            let (local, inherits) = x.at(og, ts, t)?;
            m = if inherits { mul4(&m, &local) } else { local };
        }
        let c = scalar(og, core, sample_at(core, ts, t))?;
        let g = |i: usize| c.get(i).copied().unwrap_or(0.0);
        let (focal, h_ap_cm, v_ap_cm) = (g(0), g(1), g(3));
        let fov = |ap_cm: f64| (focal > 0.0 && ap_cm > 0.0).then(|| (2.0 * (ap_cm * 10.0 / (2.0 * focal)).atan()).to_degrees());
        let col = |j: usize| [m[0][j], m[1][j], m[2][j]];
        let unit = |d: [f64; 3]| {
            let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if n > 1e-12 { d.map(|v| v / n) } else { d }
        };
        let back = unit(col(2));
        frames.push(CameraFrame {
            frame: (t * fps * 1000.0).round() / 1000.0,
            translate: col(3),
            rotate: [0.0; 3],
            vfov: fov(v_ap_cm),
            hfov: fov(h_ap_cm),
            axes: Some([unit(col(0)), unit(col(1)), back.map(|v| -v)]),
        });
    }
    Ok(Some(AbcCamera { path: path.to_string(), times, frames }))
}

/// `spherical.cameraCoverage`'s `camera` param for `frames`.
pub fn frames_json(frames: &[CameraFrame]) -> serde_json::Value {
    serde_json::Value::Array(
        frames
            .iter()
            .map(|f| {
                let mut o = serde_json::json!({"frame": f.frame, "translate": f.translate, "axes": f.axes.unwrap_or_else(|| crate::shot_camera::camera_axes(f.rotate, [2, 0, 1]))});
                if let Some(h) = f.hfov {
                    o["hfov"] = h.into();
                }
                if let Some(v) = f.vfov {
                    o["vfov"] = v.into();
                }
                o
            })
            .collect(),
    )
}

#[cfg(test)]
#[path = "alembic_tests.rs"]
mod tests;
