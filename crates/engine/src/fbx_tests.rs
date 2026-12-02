use std::io::Write;

use super::*;

/// A property as the writer puts it.
enum W {
    I(i32),
    L(i64),
    D(f64),
    S(&'static str),
    Str(String),
    /// `l` (64-bit) and `f` (32-bit float) arrays, zlib-compressed when the flag is set.
    Longs(Vec<i64>, bool),
    Floats(Vec<f32>, bool),
}

/// A node to write: name, properties, children.
struct N(&'static str, Vec<W>, Vec<N>);

fn put_array(out: &mut Vec<u8>, t: u8, n: usize, raw: Vec<u8>, zip: bool) {
    out.push(t);
    let data = if zip {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&raw).unwrap();
        z.finish().unwrap()
    } else {
        raw
    };
    out.extend((n as u32).to_le_bytes());
    out.extend(u32::from(zip).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
}

fn put_node(out: &mut Vec<u8>, n: &N) {
    let start = out.len();
    out.extend([0u8; 24]);
    out.push(n.0.len() as u8);
    out.extend(n.0.as_bytes());
    let props = out.len();
    for p in &n.1 {
        match p {
            W::I(v) => {
                out.push(b'I');
                out.extend(v.to_le_bytes());
            }
            W::L(v) => {
                out.push(b'L');
                out.extend(v.to_le_bytes());
            }
            W::D(v) => {
                out.push(b'D');
                out.extend(v.to_le_bytes());
            }
            W::S(s) => {
                out.push(b'S');
                out.extend((s.len() as u32).to_le_bytes());
                out.extend(s.as_bytes());
            }
            W::Str(s) => {
                out.push(b'S');
                out.extend((s.len() as u32).to_le_bytes());
                out.extend(s.as_bytes());
            }
            W::Longs(v, z) => put_array(out, b'l', v.len(), v.iter().flat_map(|x| x.to_le_bytes()).collect(), *z),
            W::Floats(v, z) => put_array(out, b'f', v.len(), v.iter().flat_map(|x| x.to_le_bytes()).collect(), *z),
        }
    }
    let props_len = out.len() - props;
    for k in &n.2 {
        put_node(out, k);
    }
    if !n.2.is_empty() {
        out.extend([0u8; 25]);
    }
    let end = out.len() as u64;
    out[start..start + 8].copy_from_slice(&end.to_le_bytes());
    out[start + 8..start + 16].copy_from_slice(&(n.1.len() as u64).to_le_bytes());
    out[start + 16..start + 24].copy_from_slice(&(props_len as u64).to_le_bytes());
}

fn file(nodes: &[N]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend([0x1a, 0x00]);
    out.extend(7500u32.to_le_bytes());
    for n in nodes {
        put_node(&mut out, n);
    }
    out.extend([0u8; 25]);
    out
}

/// A `Properties70` `P` entry with numbers.
fn p(name: &'static str, vals: &[f64]) -> N {
    let mut props = vec![W::S(name), W::S("Number"), W::S(""), W::S("A")];
    props.extend(vals.iter().map(|v| W::D(*v)));
    N("P", props, vec![])
}

fn obj(class: &'static str, id: i64, name: &str, sub: &'static str, kids: Vec<N>) -> N {
    N(class, vec![W::L(id), W::Str(format!("{name}\u{0}\u{1}{class}")), W::S(sub)], kids)
}

fn curve(id: i64, frames: &[f64], vals: &[f32], zip: bool) -> N {
    let t: Vec<i64> = frames.iter().map(|f| (f / 24.0 * KTIME).round() as i64).collect();
    obj("AnimationCurve", id, "", "", vec![N("KeyTime", vec![W::Longs(t, zip)], vec![]), N("KeyValueFloat", vec![W::Floats(vals.to_vec(), zip)], vec![])])
}

fn oo(child: i64, parent: i64) -> N {
    N("C", vec![W::S("OO"), W::L(child), W::L(parent)], vec![])
}

fn op(child: i64, parent: i64, prop: &'static str) -> N {
    N("C", vec![W::S("OP"), W::L(child), W::L(parent), W::S(prop)], vec![])
}

/// A Nuke-style camera (post-rotated −90° about Y, rotation order ZXY) under a moved group,
/// turning from 0° to 90° about Y over frames 1–3 (sparse keys: frame 2 is between), 50 mm on
/// a 24.576 mm film back, at 25 fps; and a second, static camera.
fn scene(zip: bool) -> Vec<u8> {
    let props = |kids: Vec<N>| N("Properties70", vec![], kids);
    file(&[
        N("GlobalSettings", vec![], vec![props(vec![p("UpAxis", &[1.0]), p("TimeMode", &[10.0])])]),
        N(
            "Objects",
            vec![],
            vec![
                obj("Model", 10, "Group", "Null", vec![props(vec![p("Lcl Translation", &[1.0, 2.0, 3.0])])]),
                obj(
                    "Model",
                    20,
                    "cam01",
                    "Camera",
                    vec![props(vec![
                        p("RotationOrder", &[4.0]),
                        p("PostRotation", &[0.0, -90.0, 0.0]),
                        p("RotationActive", &[1.0]),
                        p("Lcl Translation", &[0.0, 0.0, 5.0]),
                    ])],
                ),
                obj("NodeAttribute", 21, "cam01", "Camera", vec![props(vec![p("FocalLength", &[50.0]), p("FilmWidth", &[24.576 / 25.4])])]),
                obj("AnimationCurveNode", 30, "R", "", vec![]),
                curve(31, &[1.0, 3.0], &[0.0, 90.0], zip),
                obj("Model", 40, "still", "Camera", vec![props(vec![p("Lcl Rotation", &[0.0, 0.0, 0.0])])]),
            ],
        ),
        N("Connections", vec![], vec![oo(10, 0), oo(20, 10), oo(21, 20), oo(40, 0), op(30, 20, "Lcl Rotation"), op(31, 30, "d|Y")]),
    ])
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 1e-6)
}

#[test]
fn a_camera_is_read_with_its_parents_animation_and_lens() {
    for zip in [false, true] {
        let s = read_cameras(&scene(zip), None).unwrap();
        assert_eq!((s.fps, s.z_up, s.cameras.len()), (Some(25.0), false, 2));
        let c = &s.cameras[0];
        assert_eq!(c.path, "/cam01");
        // Keys at frames 1 and 3 of 24 fps time, sampled at the file's 25 fps: 1.04 → 1, 3.125 → 3.
        let frames: Vec<f64> = c.frames.iter().map(|f| f.frame).collect();
        assert_eq!(frames, [1.0, 2.0, 3.0]);
        // At rest it looks down −Z as in Nuke; turned 90° about Y, along −X; up stays +Y.
        let [right, up, look] = c.frames[0].axes.unwrap();
        assert!(close(look, [0.0, 0.0, -1.0]) && close(up, [0.0, 1.0, 0.0]) && close(right, [1.0, 0.0, 0.0]), "{:?}", c.frames[0].axes);
        let end = c.frames.last().unwrap();
        let last_look = end.axes.unwrap()[2];
        // The last key's 90° is reached at 3/24 s; frame 3 at 25 fps is 3/25 s, a little before.
        assert!(last_look[0] < -0.99 && last_look[2].abs() < 0.1, "{last_look:?}");
        // The group's translation carries the camera's.
        assert!(close(end.translate, [1.0, 2.0, 8.0]), "{:?}", end.translate);
        let hfov = c.frames[0].hfov.unwrap();
        assert!((hfov - 2.0 * (12.288f64 / 50.0).atan().to_degrees()).abs() < 1e-6, "{hfov}");
        // The still camera: one frame, no lens.
        let still = &s.cameras[1];
        assert_eq!(still.frames.len(), 1);
        assert!(still.frames[0].hfov.is_none());
        // The frame rate asked for wins over the file's.
        assert_eq!(read_cameras(&scene(zip), Some(24.0)).unwrap().cameras[0].frames.len(), 3);
        assert_eq!(settings(&scene(zip)).unwrap(), (Some(25.0), false));
    }
}

#[test]
fn a_z_up_file_says_so() {
    let f = file(&[N("GlobalSettings", vec![], vec![N("Properties70", vec![], vec![p("UpAxis", &[2.0])])])]);
    assert_eq!(settings(&f).unwrap(), (None, true));
    assert!(read_cameras(&f, None).unwrap().cameras.is_empty());
}

#[test]
fn broken_and_foreign_files_are_errors_not_panics() {
    assert!(read_cameras(b"", None).is_err());
    assert!(read_cameras(b"hello world", None).unwrap_err().contains("not an FBX"));
    let ascii = b"; FBX 7.4.0 project file\nFBXHeaderExtension:  {\n";
    assert!(read_cameras(ascii, None).unwrap_err().contains("binary"));
    let good = scene(true);
    // Every truncation and a sweep of corrupted bytes: an error or a result, never a panic.
    for n in 0..good.len() {
        let _ = read_cameras(&good[..n], None);
    }
    for i in (27..good.len()).step_by(3) {
        for v in [0u8, 0xff, 0x7f, b'l', b'S'] {
            let mut bad = good.clone();
            bad[i] = v;
            let _ = read_cameras(&bad, None);
        }
    }
}
