//! Synthetic Alembic files, written here to the published Ogawa layout, read back.

use super::*;
use crate::shot_camera::camera_axes;

/// A minimal Ogawa writer.
struct W {
    b: Vec<u8>,
}

#[derive(Clone, Copy)]
enum C {
    G(u64),
    D(u64),
}

impl W {
    fn new() -> Self {
        let mut b = b"Ogawa".to_vec();
        b.extend([0xff, 0, 1]);
        b.extend(0u64.to_le_bytes());
        Self { b }
    }

    fn data(&mut self, bytes: &[u8]) -> C {
        let off = self.b.len() as u64;
        self.b.extend((bytes.len() as u64).to_le_bytes());
        self.b.extend(bytes);
        C::D(off)
    }

    fn group(&mut self, kids: &[C]) -> C {
        let off = self.b.len() as u64;
        self.b.extend((kids.len() as u64).to_le_bytes());
        for k in kids {
            let v = match k {
                C::G(g) => *g,
                C::D(d) => *d | DATA_BIT,
            };
            self.b.extend(v.to_le_bytes());
        }
        C::G(off)
    }

    fn finish(mut self, root: C) -> Vec<u8> {
        let C::G(r) = root else { panic!("root must be a group") };
        self.b[8..16].copy_from_slice(&r.to_le_bytes());
        self.b
    }
}

/// A property header with four-byte sizes and no metadata.
fn prop_header(out: &mut Vec<u8>, kind: u32, pod: u32, extent: u32, samples: u32, ts: Option<u32>, name: &str) {
    prop_header_flags(out, kind, pod, extent, samples, ts, name, 0);
}

/// [`prop_header`] with extra info bits, such as 0x800: every sample is the first (Nuke writes
/// a constant `.ops` so, counting a sample per frame but storing one).
#[allow(clippy::too_many_arguments)]
fn prop_header_flags(out: &mut Vec<u8>, kind: u32, pod: u32, extent: u32, samples: u32, ts: Option<u32>, name: &str, flags: u32) {
    let mut info = kind | (2 << 2) | flags;
    if kind != COMPOUND {
        info |= pod << 4 | extent << 12;
        if ts.is_some() {
            info |= 0x100;
        }
    }
    out.extend(info.to_le_bytes());
    if kind != COMPOUND {
        out.extend(samples.to_le_bytes());
        if let Some(t) = ts {
            out.extend(t.to_le_bytes());
        }
    }
    out.extend((name.len() as u32).to_le_bytes());
    out.extend(name.as_bytes());
}

/// A scalar f64 property's group: one sample per row.
fn f64_samples(w: &mut W, rows: &[Vec<f64>]) -> C {
    let kids: Vec<C> = rows
        .iter()
        .map(|r| {
            let mut b = vec![0u8; 16];
            for v in r {
                b.extend(v.to_le_bytes());
            }
            w.data(&b)
        })
        .collect();
    w.group(&kids)
}

fn u8_samples(w: &mut W, row: &[u8]) -> C {
    let mut b = vec![0u8; 16];
    b.extend(row);
    let d = w.data(&b);
    w.group(&[d])
}

/// The indexed metadata table the archives here write (Nuke writes its schemas this way): index
/// 0 is the empty metadata.
const INDEXED: [&str; 2] = [CAM, XFORM];

/// Child object headers: name, metadata (by index in [`INDEXED`] when it is there, as Nuke writes
/// it, else inline), then 32 bytes of hashes.
fn object_headers(w: &mut W, kids: &[(&str, &str)]) -> C {
    let mut b = Vec::new();
    for (name, meta) in kids {
        b.extend((name.len() as u32).to_le_bytes());
        b.extend(name.as_bytes());
        match INDEXED.iter().position(|m| m == meta) {
            Some(i) => b.push(i as u8 + 1),
            None => {
                b.push(0xff);
                b.extend((meta.len() as u32).to_le_bytes());
                b.extend(meta.as_bytes());
            }
        }
    }
    b.extend([0u8; 32]);
    w.data(&b)
}

/// An Xform object's `.xform` property compound for `ops` and per-sample `vals` (time sampling 1).
fn xform_props(w: &mut W, ops: &[u8], vals: &[Vec<f64>]) -> C {
    let ops_g = u8_samples(w, ops);
    let vals_g = f64_samples(w, vals);
    let mut h = Vec::new();
    // As Nuke writes it: a sample counted per frame, one stored, on the default time sampling.
    prop_header_flags(&mut h, SCALAR, 1, ops.len() as u32, vals.len() as u32, None, ".ops", 0x800);
    prop_header(&mut h, SCALAR, 11, vals[0].len() as u32, vals.len() as u32, Some(1), ".vals");
    let hd = w.data(&h);
    let xform = w.group(&[ops_g, vals_g, hd]);
    let mut top = Vec::new();
    prop_header(&mut top, COMPOUND, 0, 0, 0, None, ".xform");
    let td = w.data(&top);
    w.group(&[xform, td])
}

/// A Camera object's properties: `.geom/.core` with one sample.
fn camera_props(w: &mut W, core: &[f64; 16]) -> C {
    let core_g = f64_samples(w, &[core.to_vec()]);
    let mut h = Vec::new();
    prop_header(&mut h, SCALAR, 11, 16, 1, None, ".core");
    let hd = w.data(&h);
    let geom = w.group(&[core_g, hd]);
    let mut top = Vec::new();
    prop_header(&mut top, COMPOUND, 0, 0, 0, None, ".geom");
    let td = w.data(&top);
    w.group(&[geom, td])
}

const CAM: &str = "schema=AbcGeom_Camera_v1;schemaObjTitle=AbcGeom_Camera_v1:.geom";
const XFORM: &str = "schema=AbcGeom_Xform_v3;schemaObjTitle=AbcGeom_Xform_v3:.xform";

/// 35 mm lens, 36 × 24 mm film back (stored in centimetres).
fn core() -> [f64; 16] {
    let mut c = [0.0; 16];
    (c[0], c[1], c[3], c[5]) = (35.0, 3.6, 2.4, 1.0);
    c
}

/// One transform of [`archive`]: its name, op codes and each sample's values.
type XformSpec<'a> = (&'a str, Vec<u8>, Vec<Vec<f64>>);

/// An archive: top object → `xforms` nested (outermost first) → `camShape`.
fn archive(xforms: &[XformSpec<'_>]) -> Vec<u8> {
    let mut w = W::new();
    let cam_props = camera_props(&mut w, &core());
    let mut inner = w.group(&[cam_props]);
    let mut inner_name = ("camShape", CAM);
    for (name, ops, vals) in xforms.iter().rev() {
        let props = xform_props(&mut w, ops, vals);
        let hd = object_headers(&mut w, &[inner_name]);
        inner = w.group(&[props, inner, hd]);
        inner_name = (name, XFORM);
    }
    let empty_props = C::G(0);
    let hd = object_headers(&mut w, &[inner_name]);
    let top = w.group(&[empty_props, inner, hd]);
    // Time sampling 0: the identity; 1: every 1/24 s from frame 1001.
    let mut ts = Vec::new();
    for (tpc, start) in [(1.0f64, 0.0f64), (1.0 / 24.0, 1001.0 / 24.0)] {
        ts.extend(1u32.to_le_bytes());
        ts.extend(tpc.to_le_bytes());
        ts.extend(1u32.to_le_bytes());
        ts.extend(start.to_le_bytes());
    }
    let v1 = w.data(&1i32.to_le_bytes());
    let v2 = w.data(&10709i32.to_le_bytes());
    let meta = w.data(b"_ai_Application=test");
    let tsd = w.data(&ts);
    let mut table = Vec::new();
    for m in INDEXED {
        table.push(m.len() as u8);
        table.extend(m.as_bytes());
    }
    let idx = w.data(&table);
    let root = w.group(&[v1, v2, top, meta, tsd, idx]);
    w.finish(root)
}

fn close3(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() < 1e-9)
}

#[test]
fn reads_an_animated_camera_through_its_transform() {
    // translate (1, 2, 3), then Y turning 10° a frame, then X tilted 5°: X first, then Y.
    let ops = vec![0x10, 0x50, 0x40];
    let vals: Vec<Vec<f64>> = (0..4).map(|k| vec![1.0, 2.0, 3.0, 10.0 * k as f64, 5.0]).collect();
    let cams = read_cameras(&archive(&[("cam", ops, vals)]), 24.0).unwrap();
    assert_eq!(cams.len(), 1);
    let c = &cams[0];
    assert_eq!(c.path, "/cam/camShape");
    // Only the frames something changes on: not a frame per sample of the constant `.ops`.
    assert_eq!(c.frames.iter().map(|f| f.frame).collect::<Vec<_>>(), vec![1001.0, 1002.0, 1003.0, 1004.0]);
    for (k, f) in c.frames.iter().enumerate() {
        assert!(close3(f.translate, [1.0, 2.0, 3.0]));
        let want = camera_axes([5.0, 10.0 * k as f64, 0.0], [0, 1, 2]);
        let got = f.axes.unwrap();
        for a in 0..3 {
            assert!(close3(got[a], want[a]), "frame {k} axis {a}: {:?} vs {:?}", got[a], want[a]);
        }
        assert!((f.hfov.unwrap() - 2.0 * (36.0f64 / 70.0).atan().to_degrees()).abs() < 1e-9);
        assert!((f.vfov.unwrap() - 2.0 * (24.0f64 / 70.0).atan().to_degrees()).abs() < 1e-9);
    }
    // At 25 fps the same times are other frame numbers.
    let at25 = read_cameras(&archive(&[("cam", vec![0x10], vec![vec![0.0; 3], vec![0.0; 3]])]), 25.0).unwrap();
    assert_eq!(at25[0].frames[0].frame, (1001.0 / 24.0 * 25.0 * 1000.0f64).round() / 1000.0);
}

#[test]
fn a_matrix_op_and_a_parent_transform_combine() {
    // The camera's own xform: a matrix turning 30° about Y and moving (4, 5, 6), stored row by
    // row for row vectors (Alembic's M44d).
    let r = rotation([0.0, 1.0, 0.0], 30.0);
    // Row-vector matrix = transpose; translation in the last row.
    let m: Vec<f64> = (0..16)
        .map(|k| {
            let (i, j) = (k / 4, k % 4);
            match (i, j) {
                (3, 3) => 1.0,
                (3, j) if j < 3 => [4.0, 5.0, 6.0][j],
                (i, j) if i < 3 && j < 3 => r[j][i],
                _ => 0.0,
            }
        })
        .collect();
    // Its parent: moved 10 along X.
    let cams = read_cameras(&archive(&[("rig", vec![0x10], vec![vec![10.0, 0.0, 0.0]]), ("cam", vec![0x30], vec![m])]), 24.0).unwrap();
    let f = &cams[0].frames[0];
    assert_eq!(cams[0].path, "/rig/cam/camShape");
    assert!(close3(f.translate, [14.0, 5.0, 6.0]), "{:?}", f.translate);
    let want = camera_axes([0.0, 30.0, 0.0], [2, 0, 1]);
    for (got, want) in f.axes.unwrap().iter().zip(&want) {
        assert!(close3(*got, *want));
    }
}

#[test]
fn hostile_files_are_errors_not_crashes() {
    assert!(read_cameras(b"", 24.0).is_err());
    assert!(read_cameras(b"\x89HDF\r\n\x1a\n........", 24.0).unwrap_err().contains("HDF5"));
    let good = archive(&[("cam", vec![0x10], vec![vec![0.0; 3]])]);
    // Truncated anywhere: an error or fewer cameras, never a panic.
    for cut in (16..good.len()).step_by(7) {
        let _ = read_cameras(&good[..cut], 24.0);
    }
    // Scrambled bytes after the header.
    let mut x = 0x2545_f491_4f6c_dd1du64;
    for _ in 0..200 {
        let mut b = good.clone();
        for _ in 0..8 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let i = 16 + (x as usize) % (b.len() - 16);
            b[i] = (x >> 32) as u8;
        }
        let _ = read_cameras(&b, 24.0);
    }
    // A group claiming more children than the file holds.
    let mut w = W::new();
    w.b.extend(u64::MAX.to_le_bytes());
    let mut b = w.b;
    b[8..16].copy_from_slice(&16u64.to_le_bytes());
    assert!(read_cameras(&b, 24.0).is_err());
}

#[test]
fn coverage_takes_an_alembic_camera() {
    let cams = read_cameras(&archive(&[("cam", vec![0x50], vec![vec![0.0], vec![-30.0], vec![-60.0]])]), 24.0).unwrap();
    let mut s = crate::Session::new();
    s.execute("file.new", serde_json::json!({"width": 720, "height": 360, "background": "white"})).unwrap();
    let r = s.execute("spherical.cameraCoverage", serde_json::json!({"camera": frames_json(&cams[0].frames), "aspect": 1.5, "margin": 0})).unwrap();
    assert_eq!(r["frames"], 3);
    // Nuke and Alembic share conventions: −Y turns right, so the shot sweeps right of the middle.
    let id = photocraft_doc::LayerId(r["layer"].as_u64().unwrap());
    let m = |x: i32| s.active().unwrap().doc.layer(id).unwrap().mask.as_ref().unwrap().surface.sample_channel(x, 180, 0);
    assert!(m(360 + 120) > 0.99, "60° right");
    assert!(m(360 - 100) < 0.01, "50° left is never seen");
}
