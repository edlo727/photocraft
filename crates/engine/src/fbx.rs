//! Cameras from a binary FBX file (Nuke's WriteGeo, Maya, Blender, 3ds Max, Unreal): Window ›
//! Spherical › Camera Coverage Map imports them as it does Alembic ones.
//!
//! Only what a camera needs is read, from the FBX binary layout (as documented publicly by
//! Blender's importer and the FBX SDK's property names):
//!
//! * **The file**: `Kaydara FBX Binary  \0`, two bytes, a version (7500 on: 64-bit node
//!   headers), then nodes. A node is its end offset, property count, property bytes, a name and
//!   its properties, then child nodes up to the end offset; an all-zero header ends a list.
//! * **Properties**: a type letter, then a value: `Y C I F D L` numbers, `S R` sized strings and
//!   bytes, `f d l i b` arrays (count, encoding: 0 raw, 1 zlib, byte length).
//! * **Objects** (id, `name\0\x01Class`, subtype): `Model` (subtype `Camera` for a camera; its
//!   `Properties70` hold `Lcl Translation`, `Lcl Rotation`, `RotationOrder`, `PreRotation`,
//!   `PostRotation`, `RotationActive`), `NodeAttribute` (subtype `Camera`: `FocalLength` in
//!   millimetres, `FilmWidth` in inches), `AnimationCurveNode` (`T`, `R`, `FocalLength`…) and
//!   `AnimationCurve` (`KeyTime` in 1/46186158000 s, `KeyValueFloat`).
//! * **Connections**: `C "OO" child parent` and `C "OP" child parent property`: a camera's
//!   attribute, a model's parent, a curve node driving a property, a curve driving a channel.
//! * **GlobalSettings**: `UpAxis` (2: Z up) and `TimeMode` (the frame rate).
//!
//! An FBX camera looks along its local +X with +Y up; exporters add a `PostRotation` that turns
//! that to the application's (Nuke's and Maya's −Z). A node's rotation is `PreRotation · R ·
//! PostRotation⁻¹` (when `RotationActive`), pre and post rotations in XYZ order. Pivots,
//! offsets and scale are not read (cameras rarely have them). Curves are sampled once per
//! frame, linearly between keys.
//!
//! The file is untrusted: every offset, size and count is checked against it, recursion and
//! decompression are bounded, and anything malformed is an error, never a panic.

use std::collections::HashMap;
use std::io::Read;

use crate::alembic::AbcCamera;
use crate::shot_camera::{CameraFrame, MAX_FRAMES};

type R<T> = Result<T, String>;
type M3 = [[f64; 3]; 3];

const MAGIC: &[u8] = b"Kaydara FBX Binary  \0";
const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 1 << 21;
/// The most elements one array may hold (a camera's curves hold a key per frame).
const MAX_ARRAY: usize = 1 << 24;
/// FBX time units per second.
const KTIME: f64 = 46_186_158_000.0;

/// One property of a node.
#[derive(Clone, Debug)]
enum Prop {
    Num(f64),
    /// An `L` (64-bit) number exactly: object ids.
    Id(i64),
    Str(String),
    Nums(Vec<f64>),
    Ids(Vec<i64>),
    Other,
}

impl Prop {
    fn num(&self) -> Option<f64> {
        match self {
            Prop::Num(v) => Some(*v),
            Prop::Id(v) => Some(*v as f64),
            _ => None,
        }
    }
    fn id(&self) -> Option<i64> {
        match self {
            Prop::Id(v) => Some(*v),
            Prop::Num(v) if v.fract() == 0.0 && v.abs() < 9.0e15 => Some(*v as i64),
            _ => None,
        }
    }
    fn str(&self) -> Option<&str> {
        match self {
            Prop::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct Node {
    name: String,
    props: Vec<Prop>,
    kids: Vec<Node>,
}

impl Node {
    fn kid(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.name == name)
    }
    /// A `Properties70` entry's values (after its name, type, label and flags).
    fn p70(&self, name: &str) -> Option<&[Prop]> {
        let p = self.kid("Properties70")?;
        p.kids.iter().find(|k| k.name == "P" && k.props.first().and_then(Prop::str) == Some(name)).and_then(|k| k.props.get(4..))
    }
    fn p70_num(&self, name: &str) -> Option<f64> {
        self.p70(name)?.first()?.num().filter(|v| v.is_finite())
    }
    fn p70_vec(&self, name: &str) -> Option<[f64; 3]> {
        let v = self.p70(name)?;
        let f = |i: usize| v.get(i).and_then(Prop::num).filter(|x| x.is_finite());
        Some([f(0)?, f(1)?, f(2)?])
    }
}

struct Reader<'a> {
    b: &'a [u8],
    big: bool,
    nodes: usize,
}

impl Reader<'_> {
    fn bytes(&self, o: usize, n: usize) -> R<&[u8]> {
        o.checked_add(n).and_then(|e| self.b.get(o..e)).ok_or_else(|| "the FBX file is cut short".into())
    }
    fn u32(&self, o: usize) -> R<u32> {
        let s = self.bytes(o, 4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&self, o: usize) -> R<u64> {
        let s = self.bytes(o, 8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(u64::from_le_bytes(a))
    }
    fn usize_at(&self, o: usize) -> R<(usize, usize)> {
        if self.big { Ok((usize::try_from(self.u64(o)?).map_err(|_| "an FBX offset is too large")?, o + 8)) } else { Ok((self.u32(o)? as usize, o + 4)) }
    }

    /// The node at `o`: `None` for the empty one ending a list, and where the next one starts.
    fn node(&mut self, o: usize, depth: usize) -> R<(Option<Node>, usize)> {
        if depth > MAX_DEPTH {
            return Err("the FBX file nests too deep".into());
        }
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            return Err("the FBX file has too many nodes".into());
        }
        let (end, o) = self.usize_at(o)?;
        let (count, o) = self.usize_at(o)?;
        let (_len, o) = self.usize_at(o)?;
        let name_len = *self.bytes(o, 1)?.first().unwrap_or(&0) as usize;
        let o = o + 1;
        if end == 0 {
            return Ok((None, o + name_len));
        }
        if end > self.b.len() || end <= o {
            return Err("an FBX node runs past the end of the file".into());
        }
        let name = String::from_utf8_lossy(self.bytes(o, name_len)?).into_owned();
        let mut o = o + name_len;
        let mut props = Vec::with_capacity(count.min(64));
        for _ in 0..count {
            if o >= end {
                return Err("an FBX node's properties run past it".into());
            }
            let (p, next) = self.prop(o)?;
            props.push(p);
            o = next;
        }
        let mut kids = Vec::new();
        while o < end {
            let (kid, next) = self.node(o, depth + 1)?;
            if next <= o {
                return Err("an FBX node doesn't move on".into());
            }
            o = next;
            match kid {
                Some(k) => kids.push(k),
                None => break,
            }
        }
        Ok((Some(Node { name, props, kids }), end))
    }

    fn prop(&self, o: usize) -> R<(Prop, usize)> {
        let t = *self.bytes(o, 1)?.first().unwrap_or(&0);
        let o = o + 1;
        let num = |n: usize, f: &dyn Fn(&[u8]) -> f64| -> R<(Prop, usize)> { Ok((Prop::Num(f(self.bytes(o, n)?)), o + n)) };
        match t {
            b'Y' => num(2, &|s| f64::from(i16::from_le_bytes([s[0], s[1]]))),
            b'C' => num(1, &|s| f64::from(s[0])),
            b'I' => num(4, &|s| f64::from(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))),
            b'F' => num(4, &|s| f64::from(f32::from_le_bytes([s[0], s[1], s[2], s[3]]))),
            b'D' => num(8, &|s| f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])),
            b'L' => {
                let v = self.u64(o)? as i64;
                Ok((Prop::Id(v), o + 8))
            }
            b'S' | b'R' => {
                let n = self.u32(o)? as usize;
                let s = self.bytes(o + 4, n)?;
                let p = if t == b'S' { Prop::Str(String::from_utf8_lossy(s).into_owned()) } else { Prop::Other };
                Ok((p, o + 4 + n))
            }
            b'f' | b'd' | b'l' | b'i' | b'b' => {
                let (n, enc, len) = (self.u32(o)? as usize, self.u32(o + 4)?, self.u32(o + 8)? as usize);
                let raw = self.bytes(o + 12, len)?;
                let next = o + 12 + len;
                if n > MAX_ARRAY {
                    return Err("an FBX array is too large".into());
                }
                let size = match t {
                    b'f' | b'i' => 4,
                    b'd' | b'l' => 8,
                    _ => 1,
                };
                let want = n * size;
                let data: std::borrow::Cow<'_, [u8]> = match enc {
                    0 => std::borrow::Cow::Borrowed(raw),
                    1 => {
                        let mut out = Vec::with_capacity(want);
                        let mut z = flate2::read::ZlibDecoder::new(raw).take(want as u64 + 1);
                        z.read_to_end(&mut out).map_err(|e| format!("an FBX array doesn't decompress: {e}"))?;
                        std::borrow::Cow::Owned(out)
                    }
                    _ => return Err("an FBX array has an unknown encoding".into()),
                };
                if data.len() != want {
                    return Err("an FBX array is the wrong length".into());
                }
                let p = match t {
                    b'f' => Prop::Nums(data.chunks_exact(4).map(|c| f64::from(f32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect()),
                    b'd' => Prop::Nums(data.chunks_exact(8).map(|c| f64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])).collect()),
                    b'l' => Prop::Ids(data.chunks_exact(8).map(|c| i64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]])).collect()),
                    b'i' => Prop::Ids(data.chunks_exact(4).map(|c| i64::from(i32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect()),
                    _ => Prop::Other,
                };
                Ok((p, next))
            }
            _ => Err(format!("an FBX property has an unknown type {:?}", char::from(t))),
        }
    }
}

/// The top-level nodes of FBX file `b`.
fn parse(b: &[u8]) -> R<Vec<Node>> {
    if !b.starts_with(MAGIC) {
        if b.starts_with(b"; FBX") || b.windows(10).take(4096).any(|w| w == b"FBXHeader\0" || w == b"FBXVersion") {
            return Err("this is a text (ASCII) FBX file: save it as binary FBX".into());
        }
        return Err("not an FBX file".into());
    }
    let mut r = Reader { b, big: false, nodes: 0 };
    let version = r.u32(23)?;
    r.big = version >= 7500;
    let mut o = 27;
    let mut top = Vec::new();
    while o < b.len() {
        let (n, next) = r.node(o, 0)?;
        match n {
            Some(n) => top.push(n),
            None => break,
        }
        if next <= o {
            break;
        }
        o = next;
    }
    Ok(top)
}

/// An object's id, class (`Model`, `NodeAttribute`, …) and subtype (`Camera`, …).
fn object_id(n: &Node) -> Option<i64> {
    n.props.first()?.id()
}

fn object_name(n: &Node) -> String {
    let full = n.props.get(1).and_then(Prop::str).unwrap_or_default();
    full.split("\u{0}\u{1}").next().unwrap_or_default().to_string()
}

fn subtype(n: &Node) -> &str {
    n.props.get(2).and_then(Prop::str).unwrap_or_default()
}

/// An animation curve: key times (seconds) and values.
#[derive(Clone, Debug, Default)]
struct Curve {
    t: Vec<f64>,
    v: Vec<f64>,
}

impl Curve {
    /// The value at `t` seconds: held before the first key and after the last, linear between.
    fn at(&self, t: f64) -> Option<f64> {
        let (first, last) = (self.t.first()?, self.t.last()?);
        if t <= *first {
            return self.v.first().copied();
        }
        if t >= *last {
            return self.v.get(self.t.len() - 1).copied();
        }
        let i = self.t.partition_point(|k| *k <= t).max(1);
        let (t0, t1) = (self.t.get(i - 1)?, self.t.get(i)?);
        let (v0, v1) = (self.v.get(i - 1)?, self.v.get(i)?);
        let a = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
        Some(v0 + (v1 - v0) * a)
    }
}

/// What a property of a model or camera does over time: its three channels' curves, if any.
#[derive(Clone, Debug, Default)]
struct Channels {
    xyz: [Option<Curve>; 3],
}

/// One model: its rest transform and the curves driving it.
#[derive(Clone, Debug)]
struct Model {
    translate: [f64; 3],
    rotate: [f64; 3],
    order: [usize; 3],
    pre: [f64; 3],
    post: [f64; 3],
    active: bool,
    t_anim: Channels,
    r_anim: Channels,
    parent: Option<i64>,
}

fn axis_rotation(axis: usize, deg: f64) -> M3 {
    let (s, c) = deg.to_radians().sin_cos();
    match axis {
        0 => [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]],
        1 => [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]],
        _ => [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
    }
}

fn mul(a: &M3, b: &M3) -> M3 {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    m
}

fn apply(m: &M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|i| m[i][0] * v[0] + m[i][1] * v[1] + m[i][2] * v[2])
}

fn transpose(m: &M3) -> M3 {
    [[m[0][0], m[1][0], m[2][0]], [m[0][1], m[1][1], m[2][1]], [m[0][2], m[1][2], m[2][2]]]
}

/// Euler rotation `rot` (degrees about X, Y, Z), `order[0]` applied first.
fn euler(rot: [f64; 3], order: [usize; 3]) -> M3 {
    mul(&axis_rotation(order[2], rot[order[2]]), &mul(&axis_rotation(order[1], rot[order[1]]), &axis_rotation(order[0], rot[order[0]])))
}

/// FBX's `RotationOrder` enum: eEulerXYZ … eEulerZYX (spheric XYZ read as XYZ).
fn rotation_order(e: f64) -> [usize; 3] {
    match e as i64 {
        1 => [0, 2, 1],
        2 => [1, 2, 0],
        3 => [1, 0, 2],
        4 => [2, 0, 1],
        5 => [2, 1, 0],
        _ => [0, 1, 2],
    }
}

/// FBX's `TimeMode` enum as frames per second.
fn time_mode_fps(mode: i64, custom: Option<f64>) -> Option<f64> {
    Some(match mode {
        1 => 120.0,
        2 => 100.0,
        3 => 60.0,
        4 => 50.0,
        5 => 48.0,
        6 | 7 => 30.0,
        8 | 9 => 30000.0 / 1001.0,
        10 => 25.0,
        11 => 24.0,
        12 => 1000.0,
        13 => 24000.0 / 1001.0,
        14 => return custom.filter(|f| *f > 0.0 && f.is_finite()),
        15 => 96.0,
        16 => 72.0,
        17 => 60000.0 / 1001.0,
        18 => 120000.0 / 1001.0,
        _ => return None,
    })
}

/// What an FBX file says about its scene: its cameras (as [`AbcCamera`]s, so the panel treats
/// them alike), its frame rate and whether Z is up.
#[derive(Clone, Debug)]
pub struct FbxScene {
    pub cameras: Vec<AbcCamera>,
    pub fps: Option<f64>,
    pub z_up: bool,
}

/// The frame rate and up axis an FBX file was written with (for the Import Camera dialog's
/// defaults): `(fps, z_up)`.
pub fn settings(bytes: &[u8]) -> R<(Option<f64>, bool)> {
    let top = parse(bytes)?;
    Ok(global_settings(&top))
}

fn global_settings(top: &[Node]) -> (Option<f64>, bool) {
    let Some(g) = top.iter().find(|n| n.name == "GlobalSettings") else { return (None, false) };
    let mode = g.p70_num("TimeMode").map_or(0, |m| m as i64);
    (time_mode_fps(mode, g.p70_num("CustomFrameRate")), g.p70_num("UpAxis").is_some_and(|a| a as i64 == 2))
}

/// Every camera in binary FBX file `bytes`, sampled once per frame at `fps` (the file's own
/// rate when `None`, else 24) over its animation, with its look direction, position and
/// horizontal field of view.
pub fn read_cameras(bytes: &[u8], fps: Option<f64>) -> R<FbxScene> {
    let top = parse(bytes)?;
    let (file_fps, z_up) = global_settings(&top);
    let fps = fps.or(file_fps).filter(|f| *f > 0.0 && f.is_finite()).unwrap_or(24.0);
    let objects = top.iter().find(|n| n.name == "Objects").map_or(&[][..], |n| n.kids.as_slice());
    let by_id: HashMap<i64, &Node> = objects.iter().filter_map(|n| Some((object_id(n)?, n))).collect();
    // Connections: child → parents (OO), and (parent, property) ← child (OP).
    let mut parents: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut drives: HashMap<(i64, String), Vec<i64>> = HashMap::new();
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for c in top.iter().find(|n| n.name == "Connections").map_or(&[][..], |n| n.kids.as_slice()) {
        let (Some(kind), Some(child), Some(parent)) =
            (c.props.first().and_then(Prop::str), c.props.get(1).and_then(Prop::id), c.props.get(2).and_then(Prop::id))
        else {
            continue;
        };
        match kind {
            "OO" => {
                parents.entry(child).or_default().push(parent);
                children.entry(parent).or_default().push(child);
            }
            "OP" => {
                if let Some(p) = c.props.get(3).and_then(Prop::str) {
                    drives.entry((parent, p.to_string())).or_default().push(child);
                }
            }
            _ => {}
        }
    }
    let curve = |id: i64| -> Option<Curve> {
        let n = by_id.get(&id)?;
        let t: Vec<f64> = match &n.kid("KeyTime")?.props.first()? {
            Prop::Ids(v) => v.iter().map(|k| *k as f64 / KTIME).collect(),
            Prop::Nums(v) => v.iter().map(|k| k / KTIME).collect(),
            _ => return None,
        };
        let v = match n.kid("KeyValueFloat").or_else(|| n.kid("KeyValueDouble"))?.props.first()? {
            Prop::Nums(v) => v.clone(),
            Prop::Ids(v) => v.iter().map(|k| *k as f64).collect(),
            _ => return None,
        };
        (t.len() == v.len() && !t.is_empty() && t.windows(2).all(|w| w[0] <= w[1]) && v.iter().all(|x| x.is_finite())).then_some(Curve { t, v })
    };
    // The curves driving `prop` of object `id`, channel by channel.
    let channels = |id: i64, prop: &str, names: [&str; 3]| -> Channels {
        let mut ch = Channels::default();
        for node in drives.get(&(id, prop.to_string())).into_iter().flatten() {
            for (i, name) in names.iter().enumerate() {
                if let Some(c) = drives.get(&(*node, (*name).to_string())).and_then(|cs| cs.iter().find_map(|c| curve(*c)))
                    && let Some(slot) = ch.xyz.get_mut(i)
                {
                    *slot = Some(c);
                }
            }
        }
        ch
    };
    let model = |id: i64| -> Option<Model> {
        let n = by_id.get(&id)?;
        if n.name != "Model" {
            return None;
        }
        let parent = parents.get(&id).and_then(|ps| ps.iter().copied().find(|p| by_id.get(p).is_some_and(|n| n.name == "Model")));
        Some(Model {
            translate: n.p70_vec("Lcl Translation").unwrap_or([0.0; 3]),
            rotate: n.p70_vec("Lcl Rotation").unwrap_or([0.0; 3]),
            order: rotation_order(n.p70_num("RotationOrder").unwrap_or(0.0)),
            pre: n.p70_vec("PreRotation").unwrap_or([0.0; 3]),
            post: n.p70_vec("PostRotation").unwrap_or([0.0; 3]),
            active: n.p70_num("RotationActive").is_some_and(|a| a != 0.0),
            t_anim: channels(id, "Lcl Translation", ["d|X", "d|Y", "d|Z"]),
            r_anim: channels(id, "Lcl Rotation", ["d|X", "d|Y", "d|Z"]),
            parent,
        })
    };
    let mut cameras = Vec::new();
    for n in objects.iter().filter(|n| n.name == "Model" && subtype(n) == "Camera") {
        let Some(id) = object_id(n) else { continue };
        // The model and its parents, the camera first.
        let mut chain = Vec::new();
        let mut at = Some(id);
        while let Some(i) = at {
            if chain.len() > MAX_DEPTH {
                return Err("an FBX camera's parents loop".into());
            }
            let Some(m) = model(i) else { break };
            at = m.parent;
            chain.push(m);
        }
        // The camera's lens: its attribute's focal length (maybe animated) and film width.
        let attr = children
            .get(&id)
            .into_iter()
            .flatten()
            .filter_map(|c| by_id.get(c).map(|n| (*c, n)))
            .find(|(_, n)| n.name == "NodeAttribute" && subtype(n) == "Camera");
        let film = attr.and_then(|(_, a)| a.p70_num("FilmWidth")).filter(|w| *w > 0.0).map(|w| w * 25.4);
        let focal = attr.and_then(|(_, a)| a.p70_num("FocalLength")).filter(|f| *f > 0.0);
        let focal_anim = attr.and_then(|(aid, _)| channels(aid, "FocalLength", ["d|FocalLength", "d|FocalLength", "d|FocalLength"]).xyz[0].take());
        let fov_x = attr.and_then(|(_, a)| a.p70_num("FieldOfViewX").or_else(|| a.p70_num("FieldOfView"))).filter(|f| *f > 0.0 && *f < 180.0);
        // The frames: every frame from the first key to the last, of any curve that moves it.
        let (t0, t1) = chain
            .iter()
            .flat_map(|m| m.t_anim.xyz.iter().chain(&m.r_anim.xyz))
            .flatten()
            .chain(focal_anim.as_ref())
            .flat_map(|c| [c.t.first().copied(), c.t.last().copied()])
            .flatten()
            .fold((f64::MAX, f64::MIN), |(a, b), t| (a.min(t), b.max(t)));
        let (f0, f1) = if t0 <= t1 { ((t0 * fps).round(), (t1 * fps).round()) } else { (0.0, 0.0) };
        let count = ((f1 - f0).max(0.0) as usize).saturating_add(1);
        if count > MAX_FRAMES {
            return Err("the FBX camera's animation is too long".into());
        }
        let mut times = Vec::with_capacity(count);
        let mut frames = Vec::with_capacity(count);
        for k in 0..count {
            let frame = f0 + k as f64;
            let t = frame / fps;
            // World rotation and position: parents first.
            let mut rot: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
            let mut pos = [0.0; 3];
            for m in chain.iter().rev() {
                let ev = |ch: &Channels, rest: [f64; 3]| [0, 1, 2].map(|i| ch.xyz.get(i).and_then(Option::as_ref).and_then(|c| c.at(t)).unwrap_or(rest[i]));
                let (tr, r) = (ev(&m.t_anim, m.translate), ev(&m.r_anim, m.rotate));
                let mut local = euler(r, m.order);
                if m.active {
                    local = mul(&euler(m.pre, [0, 1, 2]), &mul(&local, &transpose(&euler(m.post, [0, 1, 2]))));
                }
                let moved = apply(&rot, tr);
                pos = [pos[0] + moved[0], pos[1] + moved[1], pos[2] + moved[2]];
                rot = mul(&rot, &local);
            }
            // An FBX camera looks along +X, +Y up.
            let look = apply(&rot, [1.0, 0.0, 0.0]);
            let up = apply(&rot, [0.0, 1.0, 0.0]);
            let right = [look[1] * up[2] - look[2] * up[1], look[2] * up[0] - look[0] * up[2], look[0] * up[1] - look[1] * up[0]];
            let f = focal_anim.as_ref().and_then(|c| c.at(t)).or(focal).filter(|f| *f > 0.0);
            let hfov = match (f, film) {
                (Some(f), Some(w)) => Some((2.0 * (w / 2.0 / f).atan()).to_degrees()),
                _ => fov_x,
            };
            times.push(t);
            frames.push(CameraFrame { frame, translate: pos, rotate: [0.0; 3], vfov: None, hfov, axes: Some([right, up, look]) });
        }
        cameras.push(AbcCamera { path: format!("/{}", object_name(n)), times, frames });
    }
    Ok(FbxScene { cameras, fps: Some(fps), z_up })
}

#[cfg(test)]
#[path = "fbx_tests.rs"]
mod tests;
