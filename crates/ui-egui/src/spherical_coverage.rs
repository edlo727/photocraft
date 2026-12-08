//! Window › Spherical › Camera Coverage Map: import a shot camera (Alembic `.abc` or `.chan`) and mask the selected
//! layer softly to the part of the latlong the shot sees (`spherical.cameraCoverage`), or crop the
//! latlong to it (`spherical.coverageBounds`, then `image.crop`). The camera's
//! path is drawn on the panel's latlong map, here and on the View tab.

use photocraft_engine::alembic::{AbcCamera, frames_json, read_cameras};
use photocraft_engine::coverage_cmds::{self, ShotView};
use photocraft_engine::shot_camera::{CameraFrame, parse_chan};
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::theme::Tokens;
use crate::spherical_widgets as widgets;
use photocraft_doc::DocId;

const CMD: &str = "spherical.cameraCoverage";
const BOUNDS: &str = "spherical.coverageBounds";

/// Rotation orders for a `.chan` camera (the first axis turned first); Nuke's default first.
const ORDERS: [&str; 6] = ["ZXY", "XYZ", "XZY", "YXZ", "YZX", "ZYX"];

/// Common frame rates for an Alembic file's frame numbers.
const RATES: [f32; 9] = [23.976, 24.0, 25.0, 29.97, 30.0, 48.0, 50.0, 59.94, 60.0];

/// Plate formats for Plate Aspect: name and width ÷ height.
const PLATES: [(&str, f32); 8] = [
    ("16:9 HD / UHD", 16.0 / 9.0),
    ("1.85 Flat", 1.85),
    ("1.90 DCI Full", 2048.0 / 1080.0),
    ("2.39 Scope", 2.39),
    ("2:1", 2.0),
    ("3:2 Full Frame", 1.5),
    ("4:3", 4.0 / 3.0),
    ("1:1", 1.0),
];

/// The live mask preview's grid on the panel's map.
const PREVIEW: [usize; 2] = [256, 128];

/// The Import Camera dialog: how to read the file, with what it found, before it is imported.
struct ImportDialog {
    name: String,
    bytes: Vec<u8>,
    abc: bool,
    fps: f32,
    up_z: bool,
    order: usize,
    vfov: f32,
    yaw_offset: f32,
    flip: bool,
    pick: usize,
    /// What the file holds, read with these settings.
    cams: Vec<AbcCamera>,
    chan: Vec<CameraFrame>,
    read_fps: f32,
    error: Option<String>,
}

impl ImportDialog {
    fn new(name: String, bytes: Vec<u8>, c: &CoverageUi) -> Self {
        let abc = is_scene(&name);
        let mut d = Self {
            name,
            bytes,
            abc,
            fps: c.fps,
            up_z: c.up_z,
            order: c.order,
            vfov: c.vfov,
            yaw_offset: c.yaw_offset,
            flip: c.flip,
            pick: if abc { c.pick } else { 0 },
            cams: Vec::new(),
            chan: Vec::new(),
            read_fps: 0.0,
            error: None,
        };
        // An FBX file says its frame rate and up axis: start from them.
        if is_fbx(&d.name)
            && let Ok((fps, z_up)) = photocraft_engine::fbx::settings(&d.bytes)
        {
            if let Some(f) = fps {
                d.fps = f as f32;
            }
            d.up_z = z_up;
        }
        d.read();
        d
    }

    /// Read the file with the dialog's frame rate.
    fn read(&mut self) {
        self.read_fps = self.fps;
        self.error = None;
        if self.abc {
            match read_scene(&self.name, &self.bytes, f64::from(self.fps)) {
                Ok(cams) if !cams.is_empty() => {
                    self.pick = self.pick.min(cams.len() - 1);
                    self.cams = cams;
                }
                Ok(_) => self.error = Some(tl!("No camera in the file.").into()),
                Err(e) => self.error = Some(e),
            }
        } else {
            match parse_chan(&String::from_utf8_lossy(&self.bytes)) {
                Ok(f) => self.chan = f,
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn frames(&self) -> &[CameraFrame] {
        if self.abc { self.cams.get(self.pick).map_or(&[], |c| c.frames.as_slice()) } else { &self.chan }
    }

    fn ok(&self) -> bool {
        self.error.is_none() && !self.frames().is_empty()
    }
}

/// A crop to the coverage that kept the pixels outside it (Delete Cropped Pixels off).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cropped {
    /// `[x, y, width, height]` in the full latlong, and its size.
    rect: [u64; 4],
    full: [u64; 2],
    /// The coverage mask's layer, when the crop turned it off.
    mask_off: Option<u64>,
}

/// The map's colour for shot `i` (the first is the single camera's orange; blue is the frame
/// looked through).
fn shot_color(i: usize, alpha: u8) -> egui::Color32 {
    const C: [(u8, u8, u8); 8] =
        [(255, 170, 60), (240, 110, 170), (130, 210, 90), (170, 140, 255), (240, 220, 80), (240, 90, 80), (60, 210, 180), (220, 220, 220)];
    let (r, g, b) = C.get(i % C.len()).copied().unwrap_or((255, 255, 255));
    egui::Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

/// What Create Coverage Mask and Crop use when there are several shots.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Combine {
    /// Seen by any shot ticked into the mask.
    Union,
    /// The share of those shots that see it: brightest where most look.
    Overlap,
    /// Only the selected shot.
    Selected,
}

/// One shot of a multi-shot environment: its camera and its plate. The selected shot lives in
/// the panel's own fields while it is being edited; the others wait here.
#[derive(Clone)]
struct Shot {
    file: String,
    chan: String,
    abc_bytes: Vec<u8>,
    abc: Vec<AbcCamera>,
    pick: usize,
    fps: f32,
    up_z: bool,
    order: usize,
    frames: usize,
    range: [f64; 2],
    has_fov: bool,
    vfov: f32,
    aspect: f32,
    overscan_pct: f32,
    /// In the mask and the crop (Union, Overlap).
    include: bool,
}

impl Shot {
    fn name(&self) -> String {
        name_of(&self.abc, self.pick, &self.file)
    }

    fn part(&self) -> Value {
        shot_part(&self.abc, self.pick, &self.chan, self.order, self.up_z, self.has_fov, self.vfov, self.aspect, self.overscan_pct)
    }
}

/// A camera's name: its file's name without the folders and extension (`cam02.abc` → `cam02`),
/// and for an Alembic file holding several cameras, the picked one's transform too
/// (`cam02 · Camera1`).
fn name_of(abc: &[AbcCamera], pick: usize, file: &str) -> String {
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let stem = base.rsplit_once('.').map_or(base, |(stem, _)| stem).to_string();
    match abc.get(pick) {
        Some(c) if abc.len() > 1 => {
            let parts: Vec<&str> = c.path.split('/').filter(|p| !p.is_empty()).collect();
            let cam = parts.len().checked_sub(2).and_then(|i| parts.get(i)).or(parts.last()).map_or("Camera", |p| *p);
            format!("{stem} · {cam}")
        }
        _ => stem,
    }
}

/// One shot's camera and lens keys of `spherical.cameraCoverage` params.
#[allow(clippy::too_many_arguments)]
fn shot_part(abc: &[AbcCamera], pick: usize, chan: &str, order: usize, up_z: bool, has_fov: bool, vfov: f32, aspect: f32, overscan_pct: f32) -> Value {
    let mut p = json!({
        "aspect": f64::from(aspect),
        "overscan": f64::from(overscan_pct) / 100.0,
    });
    match abc.get(pick) {
        Some(c) => p["camera"] = frames_json(&c.frames),
        None => {
            p["chan"] = json!(chan);
            p["rotationOrder"] = json!(ORDERS.get(order).copied().unwrap_or("ZXY"));
        }
    }
    if up_z {
        p["upAxis"] = json!("z");
    }
    if !has_fov {
        p["vfov"] = json!(f64::from(vfov));
    }
    p
}

/// A shot as it is kept in the document: its camera (a `.chan`'s text, or the picked Alembic
/// camera's frames: the file itself isn't kept) and its plate.
fn shot_json(s: &Shot) -> Value {
    let mut v = json!({
        "file": s.file,
        "fps": s.fps,
        "upZ": s.up_z,
        "order": s.order,
        "frames": s.frames,
        "range": s.range,
        "hasFov": s.has_fov,
        "vfov": s.vfov,
        "aspect": s.aspect,
        "overscan": s.overscan_pct,
        "include": s.include,
    });
    match s.abc.get(s.pick) {
        Some(c) => v["abc"] = json!({"path": c.path, "times": c.times, "frames": frames_json(&c.frames)}),
        None => v["chan"] = json!(s.chan),
    }
    v
}

/// [`shot_json`] read back; `None` for one with no camera.
fn shot_from_json(v: &Value) -> Option<Shot> {
    let f = |k: &str, d: f64| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()).unwrap_or(d);
    let b = |k: &str, d: bool| v.get(k).and_then(Value::as_bool).unwrap_or(d);
    let abc = match v.get("abc") {
        Some(a) => {
            let frames = coverage_cmds::frames_from_json(a.get("frames")?).ok()?;
            let times = a.get("times").and_then(Value::as_array).map(|t| t.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
            vec![AbcCamera { path: a.get("path").and_then(Value::as_str).unwrap_or_default().to_string(), times, frames }]
        }
        None => Vec::new(),
    };
    let chan = v.get("chan").and_then(Value::as_str).unwrap_or_default().to_string();
    if abc.is_empty() && parse_chan(&chan).is_err() {
        return None;
    }
    let range = v
        .get("range")
        .and_then(Value::as_array)
        .map_or([0.0; 2], |r| [r.first().and_then(Value::as_f64).unwrap_or(0.0), r.get(1).and_then(Value::as_f64).unwrap_or(0.0)]);
    Some(Shot {
        file: v.get("file").and_then(Value::as_str).unwrap_or_default().to_string(),
        chan,
        abc_bytes: Vec::new(),
        abc,
        pick: 0,
        fps: f("fps", 24.0).clamp(1.0, 1000.0) as f32,
        up_z: b("upZ", false),
        order: (f("order", 0.0).max(0.0) as usize).min(ORDERS.len().saturating_sub(1)),
        frames: f("frames", 0.0).max(0.0) as usize,
        range,
        has_fov: b("hasFov", false),
        vfov: f("vfov", 40.0).clamp(1.0, 170.0) as f32,
        aspect: f("aspect", 16.0 / 9.0).clamp(0.5, 3.0) as f32,
        overscan_pct: f("overscan", 0.0).clamp(0.0, 400.0) as f32,
        include: b("include", true),
    })
}

/// A camera file with a scene's transforms (Alembic or FBX), not a `.chan`.
fn is_scene(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".abc") || n.ends_with(".fbx")
}

fn is_fbx(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".fbx")
}

/// The cameras of an Alembic or FBX file, frames numbered at `fps`.
fn read_scene(name: &str, bytes: &[u8], fps: f64) -> Result<Vec<AbcCamera>, String> {
    if is_fbx(name) { photocraft_engine::fbx::read_cameras(bytes, Some(fps)).map(|s| s.cameras) } else { read_cameras(bytes, fps) }
}

/// `b`'s keys over `a`'s.
fn merged(mut a: Value, b: Value) -> Value {
    if let (Some(a), Value::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}

/// The imported camera and the panel's settings for it.
pub(crate) struct CoverageUi {
    /// The camera file's name and, for a `.chan`, its text; empty: none imported.
    file: String,
    chan: String,
    /// For an Alembic file: its bytes (read again when the frame rate changes), its cameras and
    /// the one picked.
    abc_bytes: Vec<u8>,
    abc: Vec<AbcCamera>,
    pick: usize,
    /// Frames per second, for an Alembic file's frame numbers (it stores seconds).
    fps: f32,
    /// Bumped when the camera changes: the path is worked out again.
    generation: u64,
    /// The scene has Z up (Blender, 3ds Max, Unreal), not Y (Nuke, Maya, Houdini).
    up_z: bool,
    /// A `.chan` camera's rotation order ([`ORDERS`]).
    order: usize,
    /// The Import Camera dialog, while it is open.
    dialog: Option<ImportDialog>,
    frames: usize,
    range: [f64; 2],
    /// Every frame of the file has a vertical field of view.
    has_fov: bool,
    vfov: f32,
    aspect: f32,
    overscan_pct: f32,
    margin: f32,
    yaw_offset: f32,
    flip: bool,
    pub(crate) show_path: bool,
    /// Crop the image to what the shot sees instead of adding a masked layer.
    crop: bool,
    /// The last crop: Nuke nodes that put it back in the full latlong.
    uncrop: Option<String>,
    /// The layer the last coverage mask went on.
    mask_layer: Option<u64>,
    /// The document while cropped to the coverage: the crop and the full latlong's size, and the
    /// coverage mask turned off for it (turned on again by Uncrop).
    cropped: Option<Cropped>,
    /// The camera's path on a unit latlong, for the settings it was worked out with.
    outlines: Vec<Vec<[f64; 2]>>,
    outlined: Option<String>,
    /// Shade what the shot doesn't see on the map, as the mask would.
    pub(crate) show_mask: bool,
    mask_tex: Option<egui::TextureHandle>,
    masked: Option<String>,
    /// The frame (an index into the camera's frames) to look through, and its view.
    look: usize,
    shot: Option<ShotView>,
    shot_key: Option<String>,
    /// Look Through Camera is on: the perspective view follows the Frame slider. `looked` is
    /// the yaw, pitch and field of view it last set (a view turned since by hand turns it off).
    looking: bool,
    looked: Option<[f32; 3]>,
    /// The frame and settings (`shot_key`), and whether previewing, the view was last turned to.
    looked_key: Option<String>,
    /// A view for document `.0`'s canvas to take on its next frame (the canvas owns the view,
    /// so the panel doesn't write it under it).
    pending: Option<(usize, [f32; 3])>,
    /// How far the view looking through is pulled back from the camera's own framing (as
    /// tangents): with the gate, a little, so it shows round the plate. Zooming by hand changes
    /// it, and the next frames keep it. `zoom_gate`: the gate setting it was set for.
    zoom: f32,
    zoom_gate: Option<bool>,
    /// While looking through: draw the plate's resolution gate over the main view, and how
    /// dark outside it is (0..1).
    pub(crate) gate: bool,
    pub(crate) gate_dim: f32,
    /// Lock Camera View: while looking through, a drag on the canvas doesn't turn the view (or
    /// stop following); the wheel still zooms.
    pub(crate) lock: bool,
    /// Several shots of one environment: all of them, the selected one stale (it is edited in
    /// the fields above). Empty: one camera, the default.
    shots: Vec<Shot>,
    active: usize,
    combine: Combine,
    /// Bumped when the shots change (added, removed, selected, ticked).
    shots_gen: u64,
    /// The other shots' paths on the map, and for what.
    others: Vec<(usize, Vec<Vec<[f64; 2]>>)>,
    others_key: Option<String>,
    /// How far apart the shots' cameras are (scene units), for `shots_gen`.
    spread: Option<(u64, f64)>,
    /// The Import Camera dialog adds a shot instead of replacing the camera.
    adding: bool,
    /// Keeping the setup in the document ([`sync`]): the document it belongs to, the setup text
    /// last written to or read from it, what the camera setup and the view were then, and the
    /// other open documents' setups while they wait in the background.
    synced: Option<DocId>,
    written: Option<std::sync::Arc<str>>,
    written_keys: (String, String),
    /// The view as last seen and since when (seconds): kept once it has been still a moment.
    view_seen: (String, f64),
    stash: Vec<(DocId, Box<CoverageUi>)>,
    error: Option<String>,
    result: Option<String>,
}

impl Default for CoverageUi {
    fn default() -> Self {
        Self {
            file: String::new(),
            chan: String::new(),
            abc_bytes: Vec::new(),
            abc: Vec::new(),
            pick: 0,
            fps: 24.0,
            generation: 0,
            up_z: false,
            order: 0,
            dialog: None,
            frames: 0,
            range: [0.0, 0.0],
            has_fov: false,
            vfov: 40.0,
            aspect: 16.0 / 9.0,
            overscan_pct: 0.0,
            margin: 5.0,
            yaw_offset: 0.0,
            flip: true,
            show_path: true,
            crop: false,
            uncrop: None,
            mask_layer: None,
            cropped: None,
            outlines: Vec::new(),
            outlined: None,
            show_mask: true,
            mask_tex: None,
            masked: None,
            look: 0,
            shot: None,
            shot_key: None,
            looking: false,
            looked: None,
            looked_key: None,
            pending: None,
            zoom: 1.0,
            zoom_gate: None,
            gate: true,
            gate_dim: 0.6,
            lock: false,
            shots: Vec::new(),
            active: 0,
            combine: Combine::Union,
            shots_gen: 0,
            others: Vec::new(),
            others_key: None,
            spread: None,
            adding: false,
            synced: None,
            written: None,
            written_keys: (String::new(), String::new()),
            view_seen: (String::new(), 0.0),
            stash: Vec::new(),
            error: None,
            result: None,
        }
    }
}

impl CoverageUi {
    /// The canvas is cropped to the coverage (not the whole latlong).
    pub(crate) fn is_cropped(&self) -> bool {
        self.cropped.is_some()
    }

    fn imported(&self) -> bool {
        !self.chan.is_empty() || !self.abc.is_empty()
    }

    /// The camera's name: see [`name_of`].
    fn name(&self) -> String {
        name_of(&self.abc, self.pick, &self.file)
    }

    /// The camera setup as the document keeps it: `None` with no camera.
    fn state_json(&self) -> Option<Value> {
        if !self.imported() {
            return None;
        }
        let shots: Vec<Value> = if self.multi() {
            self.shots.iter().enumerate().map(|(i, s)| if i == self.active { shot_json(&self.snapshot()) } else { shot_json(s) }).collect()
        } else {
            vec![shot_json(&self.snapshot())]
        };
        Some(json!({
            "shots": shots,
            "active": self.active,
            "combine": match self.combine { Combine::Union => "union", Combine::Overlap => "overlap", Combine::Selected => "selected" },
            "margin": self.margin,
            "yawOffset": self.yaw_offset,
            "flip": self.flip,
            "maskLayer": self.mask_layer,
            "crop": self.cropped.map(|c| json!({"rect": c.rect, "full": c.full, "maskOff": c.mask_off})),
            "uncrop": self.uncrop,
        }))
    }

    /// A setup read back from [`Self::state_json`]; the panel's other settings as they are.
    fn load_state(&mut self, v: &Value) {
        let shots: Vec<Shot> = v.get("shots").and_then(Value::as_array).map(|a| a.iter().take(16).filter_map(shot_from_json).collect()).unwrap_or_default();
        let f = |k: &str| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite());
        if let Some(m) = f("margin") {
            self.margin = m.clamp(0.0, 90.0) as f32;
        }
        if let Some(y) = f("yawOffset") {
            self.yaw_offset = y.clamp(-360.0, 360.0) as f32;
        }
        if let Some(fl) = v.get("flip").and_then(Value::as_bool) {
            self.flip = fl;
        }
        self.combine = match v.get("combine").and_then(Value::as_str) {
            Some("overlap") => Combine::Overlap,
            Some("selected") => Combine::Selected,
            _ => Combine::Union,
        };
        self.mask_layer = v.get("maskLayer").and_then(Value::as_u64);
        self.uncrop = v.get("uncrop").and_then(Value::as_str).map(str::to_string);
        self.cropped = v.get("crop").and_then(|c| {
            let n = |a: Option<&Value>, i: usize| a.and_then(Value::as_array).and_then(|a| a.get(i)).and_then(Value::as_u64);
            let (r, fu) = (c.get("rect"), c.get("full"));
            Some(Cropped { rect: [n(r, 0)?, n(r, 1)?, n(r, 2)?, n(r, 3)?], full: [n(fu, 0)?, n(fu, 1)?], mask_off: c.get("maskOff").and_then(Value::as_u64) })
        });
        let active = f("active").map_or(0, |a| a.max(0.0) as usize).min(shots.len().saturating_sub(1));
        match shots.len() {
            0 => {}
            1 => {
                if let Some(s) = shots.into_iter().next() {
                    self.restore(s);
                }
            }
            _ => {
                self.shots = shots;
                self.active = active;
                if let Some(s) = self.shots.get(active).cloned() {
                    self.restore(s);
                }
            }
        }
        self.shots_gen += 1;
    }

    /// What changes the kept camera setup (not the view): the file is modified when it does.
    fn setup_key(&self) -> String {
        let crop = self.cropped.map(|c| format!("{:?} {:?} {:?}", c.rect, c.full, c.mask_off));
        format!("{} {:?} {:?} {}", self.mask_key(), self.mask_layer, crop, self.uncrop.is_some())
    }

    /// The selected camera as a [`Shot`].
    fn snapshot(&self) -> Shot {
        Shot {
            file: self.file.clone(),
            chan: self.chan.clone(),
            abc_bytes: self.abc_bytes.clone(),
            abc: self.abc.clone(),
            pick: self.pick,
            fps: self.fps,
            up_z: self.up_z,
            order: self.order,
            frames: self.frames,
            range: self.range,
            has_fov: self.has_fov,
            vfov: self.vfov,
            aspect: self.aspect,
            overscan_pct: self.overscan_pct,
            include: self.shots.get(self.active).is_none_or(|s| s.include),
        }
    }

    /// Edit shot `s` in the panel's fields.
    fn restore(&mut self, s: Shot) {
        (self.file, self.chan, self.abc_bytes, self.abc, self.pick, self.fps) = (s.file, s.chan, s.abc_bytes, s.abc, s.pick, s.fps);
        (self.up_z, self.order, self.frames, self.range, self.has_fov) = (s.up_z, s.order, s.frames, s.range, s.has_fov);
        (self.vfov, self.aspect, self.overscan_pct) = (s.vfov, s.aspect, s.overscan_pct);
        self.generation += 1;
        self.look = 0;
        self.looking = false;
        self.shot = None;
        self.result = None;
        self.error = None;
    }

    /// Keep the selected shot's edits in its slot.
    fn store(&mut self) {
        if self.active < self.shots.len() {
            let s = self.snapshot();
            if let Some(slot) = self.shots.get_mut(self.active) {
                *slot = s;
            }
        }
    }

    /// Select shot `i` to edit and look through.
    fn switch(&mut self, i: usize) {
        if i == self.active || i >= self.shots.len() {
            return;
        }
        self.store();
        if let Some(s) = self.shots.get(i).cloned() {
            self.active = i;
            self.restore(s);
            self.shots_gen += 1;
        }
    }

    /// Add the camera the dialog read as another shot, and select it. The first added shot
    /// turns the one camera into the first of the shots.
    fn add_shot(&mut self, d: ImportDialog) {
        let mut t = CoverageUi { fps: self.fps, aspect: self.aspect, overscan_pct: self.overscan_pct, ..CoverageUi::default() };
        t.apply_import(d);
        if !t.imported() {
            self.error = t.error;
            return;
        }
        if self.shots.len() >= 16 {
            self.error = Some(tl!("At most 16 shots.").into());
            return;
        }
        if self.shots.is_empty() {
            let first = self.snapshot();
            self.shots.push(first);
        } else {
            self.store();
        }
        // The dialog's latlong orientation is shared by every shot.
        (self.yaw_offset, self.flip) = (t.yaw_offset, t.flip);
        let mut new = t.snapshot();
        new.include = true;
        self.shots.push(new.clone());
        self.active = self.shots.len() - 1;
        self.restore(new);
        self.shots_gen += 1;
    }

    /// Remove shot `i`; down to one, back to the single camera.
    fn remove_shot(&mut self, i: usize) {
        if self.shots.len() < 2 || i >= self.shots.len() {
            return;
        }
        self.store();
        self.shots.remove(i);
        if self.shots.len() == 1 {
            let last = self.shots.remove(0);
            self.active = 0;
            self.restore(last);
        } else if i < self.active {
            self.active -= 1;
        } else if i == self.active {
            self.active = self.active.min(self.shots.len() - 1);
            if let Some(s) = self.shots.get(self.active).cloned() {
                self.restore(s);
            }
        }
        self.shots_gen += 1;
    }

    /// Several shots, not the one camera.
    fn multi(&self) -> bool {
        self.shots.len() > 1
    }

    /// The settings every shot shares: the latlong's orientation and the soft edge.
    fn shared(&self) -> Value {
        json!({
            "margin": f64::from(self.margin),
            "yawOffset": f64::from(self.yaw_offset),
            "flip": self.flip,
            "mode": "coverage",
        })
    }

    /// The selected shot's camera and lens keys.
    fn live_part(&self) -> Value {
        shot_part(&self.abc, self.pick, &self.chan, self.order, self.up_z, self.has_fov, self.vfov, self.aspect, self.overscan_pct)
    }

    /// Params for the mask and the crop: the selected camera, or with several shots those
    /// ticked into the mask, combined as Union or Overlap.
    fn mask_params(&self) -> Value {
        if !self.multi() || self.combine == Combine::Selected {
            return self.params();
        }
        let shots: Vec<Value> =
            self.shots.iter().enumerate().filter(|(_, s)| s.include).map(|(i, s)| if i == self.active { self.live_part() } else { s.part() }).collect();
        if shots.is_empty() {
            return self.params();
        }
        let mut p = self.shared();
        p["shots"] = json!(shots);
        p["combine"] = json!(if self.combine == Combine::Overlap { "overlap" } else { "union" });
        p
    }

    /// What the mask preview depends on, beyond the selected shot's shape.
    fn mask_key(&self) -> String {
        let ticks: String = self.shots.iter().map(|s| if s.include { '1' } else { '0' }).collect();
        format!("{} {} {:?} {ticks}", self.shape_key(), self.shots_gen, self.combine)
    }

    /// The other shots' paths on the map, worked out again when the shots or the shared
    /// settings changed.
    fn refresh_others(&mut self) {
        if !self.multi() {
            self.others.clear();
            self.others_key = None;
            return;
        }
        let key = format!("{} {} {} {}", self.shots_gen, self.margin, self.yaw_offset, self.flip);
        if self.others_key.as_deref() == Some(key.as_str()) {
            return;
        }
        let shared = self.shared();
        self.others = self
            .shots
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != self.active)
            .map(|(i, s)| (i, coverage_cmds::outlines(&merged(shared.clone(), s.part()), 24).map(|(l, _, _)| l).unwrap_or_default()))
            .collect();
        self.others_key = Some(key);
    }

    /// How far apart the shots' cameras are, for the shots as they are now.
    fn shots_spread(&mut self) -> Option<f64> {
        if !self.multi() {
            return None;
        }
        if let Some((g, d)) = self.spread
            && g == self.shots_gen
        {
            return Some(d);
        }
        self.store();
        let shots: Vec<Value> = self.shots.iter().map(Shot::part).collect();
        let mut p = self.shared();
        p["shots"] = json!(shots);
        let d = coverage_cmds::spread(&p).ok()?;
        self.spread = Some((self.shots_gen, d));
        Some(d)
    }

    /// The picked camera's frames, summarised for the panel.
    fn take_frames(&mut self, frames: &[CameraFrame]) {
        self.range = frames.iter().fold([f64::MAX, f64::MIN], |r, f| [r[0].min(f.frame), r[1].max(f.frame)]);
        self.frames = frames.len();
        self.has_fov = frames.iter().all(|f| f.hfov.is_some() || f.vfov.is_some());
        self.look = 0;
        self.result = None;
        self.generation += 1;
    }

    /// Pick camera `i` of the Alembic file.
    fn select(&mut self, i: usize) {
        if let Some(c) = self.abc.get(i) {
            let frames = c.frames.clone();
            self.pick = i;
            self.take_frames(&frames);
        }
    }

    /// `spherical.cameraCoverage` params for the selected camera.
    fn params(&self) -> Value {
        let mut p = merged(self.shared(), self.live_part());
        p["name"] = json!(self.name());
        p
    }

    /// Read a camera file's bytes: Alembic (`.abc`) or `.chan`.
    fn load(&mut self, name: String, bytes: &[u8]) {
        if is_scene(&name) {
            match read_scene(&name, bytes, f64::from(self.fps)) {
                Ok(cams) if !cams.is_empty() => {
                    self.abc = cams;
                    self.abc_bytes = bytes.to_vec();
                    self.chan.clear();
                    self.file = name;
                    self.error = None;
                    self.select(0);
                }
                Ok(_) => self.error = Some(format!("{name}: {}", tl!("no camera in the file"))),
                Err(e) => self.error = Some(format!("{name}: {e}")),
            }
            return;
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        match parse_chan(&text) {
            Ok(frames) => {
                self.abc.clear();
                self.abc_bytes.clear();
                self.file = name;
                self.chan = text;
                self.error = None;
                self.take_frames(&frames);
            }
            Err(e) => self.error = Some(format!("{name}: {e}")),
        }
    }

    /// Import with the dialog's settings.
    fn apply_import(&mut self, d: ImportDialog) {
        (self.fps, self.up_z, self.order, self.vfov, self.yaw_offset, self.flip) = (d.fps, d.up_z, d.order, d.vfov, d.yaw_offset, d.flip);
        self.load(d.name, &d.bytes);
        if d.abc {
            self.select(d.pick);
        }
        self.generation += 1;
        self.shots_gen += 1;
    }

    /// Open the dialog again on the imported file, to change how it is read.
    fn reopen(&mut self) {
        if !self.abc.is_empty() && self.abc_bytes.is_empty() {
            // Read back from the document: the Alembic or FBX file itself wasn't kept.
            self.error = Some(tl!("Import the camera file again to change how it's read.").into());
            return;
        }
        let bytes = if self.abc.is_empty() { self.chan.as_bytes().to_vec() } else { self.abc_bytes.clone() };
        if !bytes.is_empty() {
            self.dialog = Some(ImportDialog::new(self.file.clone(), bytes, self));
        }
    }

    /// Work the path out again when the settings that shape it changed.
    fn refresh_outlines(&mut self) {
        if !self.imported() {
            self.outlines.clear();
            return;
        }
        let key = self.shape_key();
        if self.outlined.as_deref() == Some(key.as_str()) {
            return;
        }
        self.outlines = coverage_cmds::outlines(&self.params(), 40).map(|(l, _, _)| l).unwrap_or_default();
        self.outlined = Some(key);
    }

    /// The settings that shape the path and the mask, and which camera: not the camera's frames
    /// themselves.
    fn shape_key(&self) -> String {
        format!(
            "{} {} {} {} {} {} {} {} {}",
            self.generation, self.vfov, self.aspect, self.overscan_pct, self.margin, self.yaw_offset, self.flip, self.up_z, self.order
        )
    }

    /// Work the live mask preview out again when its settings changed: a small grid, shaded
    /// where the shot doesn't see.
    fn refresh_mask(&mut self, ctx: &egui::Context) {
        if !self.show_mask || !self.imported() {
            return;
        }
        let key = self.mask_key();
        if self.masked.as_deref() == Some(key.as_str()) {
            return;
        }
        self.masked = Some(key);
        let [gw, gh] = PREVIEW;
        let Ok(g) = coverage_cmds::preview_grid(&self.mask_params(), gw, gh) else {
            self.mask_tex = None;
            return;
        };
        let px: Vec<egui::Color32> = g.iter().map(|v| egui::Color32::from_black_alpha(((1.0 - v.clamp(0.0, 1.0)) * 170.0) as u8)).collect();
        let img = egui::ColorImage { size: [gw, gh], source_size: egui::vec2(gw as f32, gh as f32), pixels: px };
        match &mut self.mask_tex {
            Some(t) => t.set(img, egui::TextureOptions::LINEAR),
            None => self.mask_tex = Some(ctx.load_texture("pc-coverage-mask-preview", img, egui::TextureOptions::LINEAR)),
        }
    }

    /// The view through frame `look`, worked out again when it or the settings changed.
    fn refresh_shot(&mut self) {
        if !self.imported() {
            self.shot = None;
            return;
        }
        let key = format!("{} {}", self.shape_key(), self.look);
        if self.shot_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.shot = coverage_cmds::look_through(&self.params(), self.look).ok();
        self.shot_key = Some(key);
    }
}

/// Draw the imported camera's path on a latlong map drawn in `rect`.
/// Work out what the map draws (the paths, the mask preview, the frame looked through) when
/// its settings changed: the View tab's map shows them as the Camera Coverage Map tab's does.
pub(crate) fn refresh_map(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let c = &mut app.spherical_coverage;
    if !c.imported() || c.cropped.is_some() {
        return;
    }
    c.refresh_outlines();
    c.refresh_others();
    c.refresh_mask(ctx);
    c.refresh_shot();
}

pub(crate) fn draw_path(app: &PhotocraftApp, painter: &egui::Painter, rect: egui::Rect) {
    let c = &app.spherical_coverage;
    // Cropped, the map isn't the whole latlong: the path would be drawn in the wrong place.
    if !c.imported() || c.cropped.is_some() {
        return;
    }
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    if c.show_mask
        && let Some(t) = &c.mask_tex
    {
        painter.image(t.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
    let line = |l: &Vec<[f64; 2]>, stroke: egui::Stroke| {
        let pts: Vec<egui::Pos2> = l.iter().map(|p| rect.min + egui::vec2(p[0] as f32 * rect.width(), p[1] as f32 * rect.height())).collect();
        painter.add(egui::Shape::line(pts, stroke));
    };
    if c.show_path {
        for (i, ls) in &c.others {
            let alpha = if c.shots.get(*i).is_some_and(|s| s.include) { 110 } else { 45 };
            for l in ls {
                line(l, egui::Stroke::new(1.0, shot_color(*i, alpha)));
            }
        }
        let stroke = egui::Stroke::new(1.0, shot_color(if c.multi() { c.active } else { 0 }, 170));
        for l in &c.outlines {
            line(l, stroke);
        }
    }
    // The frame picked to look through.
    if let Some(v) = &c.shot {
        for l in &v.outline {
            line(l, egui::Stroke::new(1.5, egui::Color32::from_rgb(90, 200, 255)));
        }
    }
}

/// The tangent of half of `fov` degrees.
fn tan_half(fov: f32) -> f32 {
    (fov.to_radians() / 2.0).tan()
}

/// Whether view `b` looks somewhere else than `a` (yaw, pitch; the field of view aside).
fn turned(a: [f32; 3], b: [f32; 3]) -> bool {
    let dyaw = (a[0] - b[0] + 540.0).rem_euclid(360.0) - 180.0;
    dyaw.abs() > 0.01 || (a[1] - b[1]).abs() > 0.01
}

/// The resolution gate over document `idx`'s perspective view (`rect`, field of view `fov`
/// degrees) while looking through the shot camera: the plate's frame, dimmed outside, the
/// overscan dashed, and the plate's aspect and frame number.
pub(crate) fn draw_gate(app: &PhotocraftApp, painter: &egui::Painter, rect: egui::Rect, idx: usize, view: [f32; 3]) {
    let c = &app.spherical_coverage;
    if !c.looking || !c.gate || app.session.active_index() != Some(idx) {
        return;
    }
    let (Some(v), Some(l)) = (&c.shot, c.looked) else { return };
    // Turned by hand: the panel turns Look Through off; draw nothing meanwhile.
    if turned(l, view) {
        return;
    }
    let k = rect.height() / 2.0 / tan_half(view[2]).max(1e-6);
    let c0 = rect.center();
    let at = |t: [f64; 2]| egui::Rect::from_center_size(c0, egui::vec2(2.0 * t[0] as f32 * k, 2.0 * t[1] as f32 * k));
    let gate = at(v.plate);
    if !(gate.width().is_finite() && gate.height().is_finite()) {
        return;
    }
    // Dim outside the plate: four bands round it.
    let dim = egui::Color32::from_black_alpha((c.gate_dim.clamp(0.0, 1.0) * 255.0) as u8);
    let inner = gate.intersect(rect);
    for band in [
        egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x, inner.min.y)),
        egui::Rect::from_min_max(egui::pos2(rect.min.x, inner.max.y), rect.max),
        egui::Rect::from_min_max(egui::pos2(rect.min.x, inner.min.y), egui::pos2(inner.min.x, inner.max.y)),
        egui::Rect::from_min_max(egui::pos2(inner.max.x, inner.min.y), egui::pos2(rect.max.x, inner.max.y)),
    ] {
        if band.is_positive() {
            painter.rect_filled(band, 0.0, dim);
        }
    }
    let line = egui::Color32::from_rgba_unmultiplied(255, 255, 255, 200);
    painter.rect_stroke(gate, 0.0, egui::Stroke::new(1.0, line), egui::StrokeKind::Middle);
    if v.overscan != v.plate {
        let o = at(v.overscan);
        let corners = [o.left_top(), o.right_top(), o.right_bottom(), o.left_bottom(), o.left_top()];
        let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(255, 255, 255, 120));
        for w in corners.windows(2) {
            if let [a, b] = w {
                painter.extend(egui::Shape::dashed_line(&[*a, *b], stroke, 6.0, 4.0));
            }
        }
    }
    let aspect = if v.plate[1] > 0.0 { v.plate[0] / v.plate[1] } else { 0.0 };
    let label = format!("{aspect:.2}:1  ·  {} {}", tl!("frame"), v.frame);
    let pos = egui::pos2(gate.min.x.max(rect.min.x) + 6.0, gate.min.y.max(rect.min.y) + 4.0);
    painter.text(pos, egui::Align2::LEFT_TOP, label, egui::FontId::proportional(12.0), line);
}

/// Document `idx`'s perspective spherical view: its yaw, pitch and field of view. `None` when
/// the view isn't spherical, or shows the flat latlong.
fn perspective(app: &PhotocraftApp, idx: usize) -> Option<[f32; 3]> {
    if !crate::live_projection::active(app, idx) {
        return None;
    }
    app.ui.views.get(idx).and_then(|v| v.projection).filter(|p| !p.latlong).map(|p| [p.yaw, p.pitch, p.fov])
}

/// Turn document `idx`'s perspective view to look through the shot camera at frame `v`: where
/// the camera points, with its field of view (no roll: the perspective view stays level).
/// Returns what it set.
/// `zoom` scales the field of view (as tangents: 1 is the camera's own). The canvas takes it on
/// its next frame ([`take_look`]).
fn look_through(c: &mut CoverageUi, idx: usize, v: &ShotView, zoom: f32) -> [f32; 3] {
    let fov = 2.0 * (tan_half(v.vfov as f32) * zoom.clamp(0.01, 100.0)).atan().to_degrees();
    let fov = if fov.is_finite() { fov.clamp(0.5, 150.0) } else { (v.vfov as f32).clamp(0.5, 150.0) };
    let set = [crate::live_projection::wrap_yaw(v.yaw as f32), (v.pitch as f32).clamp(-89.9, 89.9), fov];
    c.pending = Some((idx, set));
    set
}

/// How far the view pulls back to show the gate (as tangents).
const PREVIEW_ZOOM: f32 = 1.35;

/// The live projection canvas of document `idx`, at the start of its frame: take a view Look
/// Through Camera set. Only a drag on the canvas stops looking through ([`turned_by_hand`]);
/// turned some other way since (the map, the arrow keys, Home), the view goes back to the
/// camera. A zoom keeps looking through, and the frames after it keep that zoom.
pub(crate) fn take_look(app: &mut PhotocraftApp, idx: usize, cam: &mut crate::live_projection::ProjectionView) {
    let c = &mut app.spherical_coverage;
    if cam.latlong {
        c.pending = None;
        return;
    }
    if let Some((i, [yaw, pitch, fov])) = c.pending
        && i == idx
    {
        (cam.yaw, cam.pitch, cam.fov) = (yaw, pitch, fov);
        c.pending = None;
        return;
    }
    let Some(l) = c.looked.filter(|_| c.looking) else { return };
    if turned(l, [cam.yaw, cam.pitch, cam.fov]) {
        (cam.yaw, cam.pitch) = (l[0], l[1]);
    } else if (l[2] - cam.fov).abs() > 0.01
        && let Some(v) = &c.shot
    {
        let zoom = tan_half(cam.fov) / tan_half(v.vfov as f32).max(1e-6);
        if zoom.is_finite() && zoom > 0.0 {
            c.zoom = zoom;
        }
        c.looked = Some([l[0], l[1], cam.fov]);
    }
}

/// The spherical view of document `idx` as the document keeps it: on or off, and where it looks.
fn view_json(app: &PhotocraftApp, idx: usize) -> Option<Value> {
    let p = app.ui.views.get(idx).and_then(|v| v.projection)?;
    Some(json!({
        "latlong": p.latlong,
        "yaw": p.yaw,
        "pitch": p.pitch,
        "fov": p.fov,
        "roll": p.roll,
        "scale": p.scale,
        "centerV": p.center_v,
    }))
}

/// Keep Window › Spherical's setup in the active document, so `.pcraft` saves it: write it
/// (`spherical.setState`) when the camera setup changes (marking the file modified) or the view
/// settles somewhere new (not), and again when undo brought back an older copy. A document
/// becoming active brings its own setup back: from the background, or as the file kept it
/// (turning the spherical view back on as it was). Runs every frame, the panel shown or not.
pub(crate) fn sync(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some(idx) = app.session.active_index() else {
        app.spherical_coverage.synced = None;
        return;
    };
    let Some((id, kept)) = app.session.active().map(|d| (d.doc.id, d.doc.spherical.clone())) else { return };
    if app.spherical_coverage.synced != Some(id) {
        switch_to(app, idx, id, kept);
        return;
    }
    let view = view_json(app, idx);
    let view_key = view.as_ref().map(|v| format!("{v}")).unwrap_or_default();
    let now = ctx.input(|i| i.time);
    if app.spherical_coverage.view_seen.0 != view_key {
        app.spherical_coverage.view_seen = (view_key.clone(), now);
    }
    let c = &app.spherical_coverage;
    let setup = c.setup_key();
    let replaced = match (&kept, &c.written) {
        (Some(a), Some(b)) => !std::sync::Arc::ptr_eq(a, b),
        (None, None) => false,
        _ => true,
    };
    let setup_changed = setup != c.written_keys.0;
    // The view is kept once it settles (still for half a second, nothing held down): not every
    // frame of a drag or a held arrow key. Each write is a new revision.
    let settled = now - c.view_seen.1 > 0.5 && !ctx.input(|i| i.pointer.any_down());
    let view_changed = view_key != c.written_keys.1 && settled;
    if view_key != c.written_keys.1 && !settled {
        ctx.request_repaint_after(std::time::Duration::from_millis(600));
    }
    if !(setup_changed || view_changed || replaced) {
        return;
    }
    let state = match (c.state_json(), view) {
        (None, None) => Value::Null,
        (coverage, view) => json!({"version": 1, "coverage": coverage, "view": view}),
    };
    // A new document's first look at a setup it doesn't keep isn't an edit.
    let modified = setup_changed && !(c.written.is_none() && c.state_json().is_none());
    if app.session.execute("spherical.setState", json!({"state": state, "modified": modified})).is_ok() {
        let kept = app.session.active().and_then(|d| d.doc.spherical.clone());
        let c = &mut app.spherical_coverage;
        c.written = kept;
        c.written_keys = (setup, view_key);
    }
}

/// Document `id` (at `idx`) became active: put the last one's setup in the background and bring
/// this one's back.
fn switch_to(app: &mut PhotocraftApp, idx: usize, id: DocId, kept: Option<std::sync::Arc<str>>) {
    let open: Vec<DocId> = app.session.documents().iter().map(|d| d.doc.id).collect();
    let mut old = std::mem::take(&mut app.spherical_coverage);
    let mut stash = std::mem::take(&mut old.stash);
    if let Some(prev) = old.synced
        && open.contains(&prev)
    {
        stash.push((prev, Box::new(old)));
    }
    stash.retain(|(d, _)| open.contains(d));
    let mut next = match stash.iter().position(|(d, _)| *d == id) {
        Some(i) => *stash.swap_remove(i).1,
        None => {
            // As the file kept it.
            let mut c = CoverageUi::default();
            let v: Option<Value> = kept.as_deref().and_then(|t| serde_json::from_str(t).ok());
            if let Some(cov) = v.as_ref().and_then(|v| v.get("coverage")).filter(|c| c.is_object()) {
                c.load_state(cov);
            }
            if let Some(view) = v.as_ref().and_then(|v| v.get("view")).filter(|v| v.is_object()) {
                restore_view(app, idx, view);
            }
            c.written = kept.clone();
            c.written_keys = (c.setup_key(), view_json(app, idx).map(|v| format!("{v}")).unwrap_or_default());
            c
        }
    };
    next.stash = stash;
    next.synced = Some(id);
    app.spherical_coverage = next;
}

/// Turn document `idx`'s spherical view back on as `v` (from [`view_json`]) keeps it.
fn restore_view(app: &mut PhotocraftApp, idx: usize, v: &Value) {
    if crate::live_projection::active(app, idx) {
        return;
    }
    if crate::live_projection::toggle(app, idx, Some(true)).is_err() {
        return;
    }
    let f = |k: &str| v.get(k).and_then(Value::as_f64).filter(|x| x.is_finite()).map(|x| x as f32);
    if let Some(p) = app.ui.views.get_mut(idx).and_then(|w| w.projection.as_mut()) {
        p.latlong = v.get("latlong").and_then(Value::as_bool).unwrap_or(p.latlong);
        p.yaw = f("yaw").unwrap_or(p.yaw);
        p.pitch = f("pitch").unwrap_or(p.pitch).clamp(-90.0, 90.0);
        p.fov = f("fov").unwrap_or(p.fov).clamp(0.5, 150.0);
        p.roll = f("roll").unwrap_or(p.roll);
        p.scale = f("scale").unwrap_or(p.scale).max(0.0);
        p.center_v = f("centerV").unwrap_or(p.center_v);
        p.clamp_latlong();
    }
}

/// Whether document `idx`'s perspective view shows mirrored: while looking through the shot
/// camera with Flip on, so the view matches the plate Nuke renders (its Sphere shows the latlong
/// mirrored from inside).
pub(crate) fn mirrors(app: &PhotocraftApp, idx: usize) -> bool {
    let c = &app.spherical_coverage;
    c.looking && c.flip && app.session.active_index() == Some(idx)
}

/// Document `idx`'s perspective view's roll (degrees): the shot camera's while looking through
/// it, else level.
pub(crate) fn view_roll(app: &PhotocraftApp, idx: usize) -> f32 {
    let c = &app.spherical_coverage;
    match &c.shot {
        Some(v) if c.looking && app.session.active_index() == Some(idx) && v.roll.is_finite() => v.roll as f32,
        _ => 0.0,
    }
}

/// Lock Camera View holds document `idx`'s view: looking through it, with the lock on. A drag
/// on the canvas then doesn't turn it.
pub(crate) fn locked(app: &PhotocraftApp, idx: usize) -> bool {
    let c = &app.spherical_coverage;
    c.looking && c.lock && app.session.active_index() == Some(idx)
}

/// The canvas's drag doesn't turn document `idx`'s view: a Perspective view (not `latlong`)
/// held by Lock Camera View.
pub(crate) fn holds_turn(app: &PhotocraftApp, idx: usize, latlong: bool) -> bool {
    !latlong && locked(app, idx)
}

/// The canvas turned the view from `before` to `after` this frame (a drag, not a zoom): Look
/// Through Camera stops following, as Blender's camera view ends when you orbit.
pub(crate) fn turned_by_hand(app: &mut PhotocraftApp, before: [f32; 3], after: [f32; 3]) {
    if app.spherical_coverage.looking && turned(before, after) {
        app.spherical_coverage.looking = false;
    }
}

/// The Coverage tab.
pub(crate) fn panel(app: &mut PhotocraftApp, ui: &mut egui::Ui, idx: usize) {
    let t = Tokens::get(ui.ctx());
    let hint = |ui: &mut egui::Ui, s: &str| {
        ui.label(egui::RichText::new(s).color(t.text_faint).size(11.0));
    };
    let import_tip = if app.spherical_coverage.multi() {
        tl!("Replace the selected shot's camera: an Alembic (.abc) or FBX (.fbx) camera, as Nuke's WriteGeo writes them, or a .chan file")
    } else {
        tl!(
            "An Alembic (.abc) or FBX (.fbx, binary) camera, as Nuke's WriteGeo writes them, or a .chan file (frame, translate, rotate, vertical field of view per line)"
        )
    };
    if widgets::compact_button(ui, tl!("Import Camera…"), 22.0).on_hover_text(import_tip).clicked() {
        app.spherical_coverage.adding = false;
        let r = app.pick_file_bytes_filtered(&["abc", "fbx", "chan"], |app, name, bytes| {
            let d = ImportDialog::new(name, bytes, &app.spherical_coverage);
            app.spherical_coverage.dialog = Some(d);
            Ok(Value::Null)
        });
        if let Err(e) = r {
            app.ui.status = e;
        }
    }
    import_dialog(app, ui.ctx());
    if let Some(e) = app.spherical_coverage.error.clone() {
        ui.label(egui::RichText::new(e).color(t.danger).size(11.0));
    }
    if !app.spherical_coverage.imported() {
        hint(ui, tl!("Import the shot camera (.abc or .chan) to see which part of the latlong it films, and mask the rest away."));
        return;
    }
    app.spherical_coverage.refresh_outlines();
    app.spherical_coverage.refresh_others();
    app.spherical_coverage.refresh_mask(ui.ctx());
    app.spherical_coverage.refresh_shot();
    let c = &app.spherical_coverage;
    let summary = format!("{} · {} {} ({}–{})", c.name(), c.frames, tl!("frames"), c.range[0], c.range[1]);
    let (settings, add) = ui
        .horizontal(|ui| {
            ui.label(summary);
            let settings =
                widgets::compact_button(ui, tl!("Import Settings…"), 20.0).on_hover_text(tl!("Frame rate, up axis, camera and latlong orientation")).clicked();
            let add = widgets::compact_button(ui, tl!("Add Shot…"), 20.0)
                .on_hover_text(tl!("Another shot of this environment: its camera joins the map, the mask and the crop"))
                .clicked();
            (settings, add)
        })
        .inner;
    if settings {
        app.spherical_coverage.reopen();
    }
    if add {
        app.spherical_coverage.adding = true;
        let r = app.pick_file_bytes_filtered(&["abc", "fbx", "chan"], |app, name, bytes| {
            let d = ImportDialog::new(name, bytes, &app.spherical_coverage);
            app.spherical_coverage.dialog = Some(d);
            Ok(Value::Null)
        });
        if let Err(e) = r {
            app.spherical_coverage.adding = false;
            app.ui.status = e;
        }
    }
    shots_section(app, ui);

    // The latlong with the camera's path.
    ui.add_space(4.0);
    let rect = crate::spherical_panel::thumbnail(app, ui, idx);
    draw_path(app, ui.painter(), rect);
    ui.add_space(4.0);

    let c = &mut app.spherical_coverage;
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tl!("Plate")).size(11.5));
        let current =
            PLATES.iter().find(|(_, a)| (a - c.aspect).abs() < 0.005).map_or_else(|| format!("{} ({:.3})", tl!("Custom"), c.aspect), |(n, _)| (*n).to_string());
        egui::ComboBox::from_id_salt("pc-coverage-plate").selected_text(current).width(150.0).show_ui(ui, |ui| {
            for (n, a) in PLATES {
                if ui.selectable_label((a - c.aspect).abs() < 0.005, format!("{n}  ({a:.3})")).clicked() {
                    c.aspect = a;
                }
            }
        });
    });
    widgets::slider_row(ui, tl!("Plate Aspect"), &mut c.aspect, 0.5..=3.0, "", None).on_hover_text(tl!("The plate's width ÷ height"));
    widgets::slider_row(ui, tl!("Overscan"), &mut c.overscan_pct, 0.0..=50.0, "%", None).on_hover_text(tl!("Extra plate added on every side"));
    widgets::slider_row(ui, tl!("Soft Edge"), &mut c.margin, 0.0..=30.0, "°", None).on_hover_text(tl!("How far past the frame the mask fades out"));
    ui.horizontal(|ui| {
        widgets::checkbox(ui, &mut c.show_path, tl!("Show Camera Path"));
        widgets::checkbox(ui, &mut c.show_mask, tl!("Preview Mask")).on_hover_text(tl!("Shade on the map what the shot doesn't see, as the mask would"));
        widgets::checkbox(ui, &mut c.flip, tl!("Flip")).on_hover_text(tl!("Mirror left and right: for a latlong stitched the other way round"));
    });
    // A crop undone (or the canvas changed) since: forget it.
    if let Some(cr) = app.spherical_coverage.cropped {
        let size = app.session.active().map(|d| [u64::from(d.doc.size.width), u64::from(d.doc.size.height)]);
        if size != Some([cr.rect[2], cr.rect[3]]) {
            app.spherical_coverage.cropped = None;
        }
    }
    look_section(app, ui, idx);
    ui.add_space(4.0);
    if let Some(cr) = app.spherical_coverage.cropped {
        let [x, y, w, h] = cr.rect;
        hint(
            ui,
            &format!(
                "{} {w} × {h} {} {x}, {y} {} {} × {}. {}",
                tl!("Cropped to"),
                tl!("at"),
                tl!("of"),
                cr.full[0],
                cr.full[1],
                tl!("The rest of the latlong is kept outside the canvas.")
            ),
        );
        ui.horizontal(|ui| {
            if widgets::compact_button(ui, tl!("Uncrop to Latlong"), 22.0)
                .on_hover_text(tl!("Back to the full latlong, with everything painted since in place"))
                .clicked()
            {
                uncrop(app);
            }
            copy_nuke(app, ui);
        });
        if let Some(r) = app.spherical_coverage.result.clone() {
            hint(ui, &r);
        }
        return;
    }
    let c = &mut app.spherical_coverage;
    ui.horizontal(|ui| {
        if ui
            .selectable_label(!c.crop, tl!("Layer Mask"))
            .on_hover_text(tl!("Mask the selected layer to what the shot sees (the Background becomes Layer 0)"))
            .clicked()
        {
            c.crop = false;
        }
        if ui
            .selectable_label(c.crop, tl!("Crop Image"))
            .on_hover_text(tl!("Crop the latlong to the part the shot sees (soft edge included), keeping the rest outside the canvas: Uncrop puts it back"))
            .clicked()
        {
            c.crop = true;
        }
    });
    let label = if c.crop { tl!("Crop to Coverage") } else { tl!("Create Coverage Mask") };
    if widgets::compact_button(ui, label, 22.0).clicked() {
        let p = app.spherical_coverage.mask_params();
        if app.spherical_coverage.crop {
            crop(app, p);
        } else {
            match app.run(CMD, p) {
                Ok(v) => {
                    let pct = v["coverage"].as_f64().unwrap_or(0.0) * 100.0;
                    let replaced = if v["replaced"].as_bool().unwrap_or(false) { tl!(" (its old mask replaced)") } else { "" };
                    app.spherical_coverage.mask_layer = v["layer"].as_u64();
                    let shots = v["shots"].as_u64().unwrap_or(1);
                    let who = if shots > 1 { format!("{shots} {}", tl!("shots see")) } else { tl!("The shot sees").to_string() };
                    let mut s = format!("{}{replaced}. {who} {pct:.1}% {}", tl!("Layer masked to the coverage"), tl!("of the sphere."));
                    s.push_str(&travel_note(&v));
                    app.spherical_coverage.result = Some(s);
                }
                Err(e) => app.spherical_coverage.result = Some(e),
            }
        }
    }
    if let Some(r) = app.spherical_coverage.result.clone() {
        hint(ui, &r);
    }
}

/// Several shots: the list (select one to edit and look through, tick it into the mask,
/// remove it), what the mask and crop take, and a warning when the cameras were far apart.
fn shots_section(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    if !app.spherical_coverage.multi() {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let c = &mut app.spherical_coverage;
    let (mut select, mut remove) = (None, None);
    let mut ticked = false;
    let active = c.active;
    // The selected shot's slot is stale while it is edited: its name and frames from the fields.
    let active_label = format!("{}  ·  {} {}", c.name(), c.frames, tl!("frames"));
    for (i, shot) in c.shots.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
            ui.painter().rect_filled(r, 2.0, shot_color(i, 255));
            let label = if i == active { active_label.clone() } else { format!("{}  ·  {} {}", shot.name(), shot.frames, tl!("frames")) };
            if ui.selectable_label(i == active, label).on_hover_text(tl!("Edit this shot, and look through its camera")).clicked() {
                select = Some(i);
            }
            if widgets::checkbox(ui, &mut shot.include, "").on_hover_text(tl!("In the mask and the crop")).changed() {
                ticked = true;
            }
            if ui.small_button("×").on_hover_text(tl!("Remove this shot")).clicked() {
                remove = Some(i);
            }
        });
    }
    if ticked {
        c.shots_gen += 1;
    }
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tl!("Mask")).size(11.5));
        for (m, name, tip) in [
            (Combine::Union, tl!("All Shots"), tl!("Seen by any ticked shot")),
            (Combine::Overlap, tl!("Overlap"), tl!("Brightest where most ticked shots look: where a fix must hold for several shots")),
            (Combine::Selected, tl!("Selected Shot"), tl!("Only the selected shot: its own mask, or its own crop")),
        ] {
            if ui.selectable_label(c.combine == m, name).on_hover_text(tip).clicked() && c.combine != m {
                c.combine = m;
            }
        }
    });
    if let Some(d) = c.shots_spread()
        && d > 1e-3
    {
        ui.label(
            egui::RichText::new(format!(
                "{} {d:.2} {}",
                tl!("The shots' cameras are up to"),
                tl!("units apart: one latlong fits exactly only shots filmed from about one place.")
            ))
            .color(t.text_faint)
            .size(11.0),
        );
    }
    if let Some(i) = remove {
        c.remove_shot(i);
    } else if let Some(i) = select {
        c.switch(i);
    }
}

/// Frame and Look Through Camera: scrub the shot's frames, its outline drawn on the map; while
/// Look Through Camera is on, the main window's perspective view follows. Only in Perspective
/// spherical mode, and not while cropped (the canvas isn't the whole latlong then).
fn look_section(app: &mut PhotocraftApp, ui: &mut egui::Ui, idx: usize) {
    let t = Tokens::get(ui.ctx());
    let view = perspective(app, idx);
    let cropped = app.spherical_coverage.cropped.is_some();
    let c = &mut app.spherical_coverage;
    let why = if cropped { Some(tl!("Not while cropped: uncrop to the latlong first")) } else { None };
    // Off when it can't run, or when the view left Perspective some other way (the View tab).
    if why.is_some() || c.shot.is_none() || (c.looking && view.is_none()) {
        c.looking = false;
    }
    let last = c.frames.saturating_sub(1);
    let section = ui.scope(|ui| {
        ui.add_enabled_ui(!cropped, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(tl!("Frame")).size(11.5));
                if ui.add_enabled(c.look > 0, egui::Button::new("◀").small()).on_hover_text(tl!("Previous frame")).clicked() {
                    c.look -= 1;
                }
                ui.add_enabled(last > 0, egui::Slider::new(&mut c.look, 0..=last).show_value(false));
                if ui.add_enabled(c.look < last, egui::Button::new("▶").small()).on_hover_text(tl!("Next frame")).clicked() {
                    c.look += 1;
                }
                if let Some(v) = &c.shot {
                    ui.label(egui::RichText::new(format!("{}", v.frame)).size(11.5));
                }
            });
        });
        // The frame just picked: its view, so the outline and the camera follow at once.
        c.refresh_shot();
        let mut on = c.looking;
        let resp = ui.add_enabled_ui(why.is_none() && c.shot.is_some(), |ui| widgets::toggle(ui, &mut on, tl!("Look Through Camera"))).inner;
        match why {
            Some(w) => {
                resp.on_disabled_hover_text(w);
                ui.label(egui::RichText::new(w).color(t.text_faint).size(11.0));
            }
            None => {
                resp.on_hover_text(tl!(
                    "The main window looks through the shot camera in a spherical Perspective view, following the Frame slider; off, back to the Latlong view. Dragging in the canvas turns it off (unless the camera view is locked)"
                ));
            }
        }
        ui.add_enabled_ui(c.looking || on, |ui| {
            ui.horizontal(|ui| {
                widgets::checkbox(ui, &mut c.gate, tl!("Resolution Gate")).on_hover_text(tl!(
                    "The main view pulls back a little to show the plate's frame, dimmed outside (overscan dashed). It stays until a drag in the canvas ends Look Through; zooming keeps it"
                ));
                if c.gate {
                    ui.add(egui::Slider::new(&mut c.gate_dim, 0.0..=1.0).show_value(false)).on_hover_text(tl!("How dark outside the gate"));
                }
            });
            widgets::checkbox(ui, &mut c.lock, tl!("Lock Camera View")).on_hover_text(tl!(
                "Dragging in the canvas doesn't turn the view or stop looking through: paint without knocking it off the camera. The wheel still zooms"
            ));
        });
        let toggled = (on != c.looking).then_some(on);
        if on != c.looking {
            c.looking = on;
            c.looked = None;
            c.looked_key = None;
        }
        toggled
    });
    let toggled = section.inner;
    // On: spherical projection in Perspective (turned on if it was off); off: back to Latlong.
    match toggled {
        Some(true) => {
            if !crate::live_projection::active(app, idx)
                && let Err(e) = crate::live_projection::toggle(app, idx, Some(true))
            {
                app.spherical_coverage.looking = false;
                app.ui.status = e;
                app.ui.status_error = true;
                return;
            }
            if let Some(p) = app.ui.views.get_mut(idx).and_then(|v| v.projection.as_mut()) {
                p.latlong = false;
            }
        }
        Some(false) => {
            if let Some(p) = app.ui.views.get_mut(idx).and_then(|v| v.projection.as_mut()) {
                p.latlong = true;
            }
        }
        None => {}
    }
    let c = &mut app.spherical_coverage;
    if !c.looking {
        c.looked = None;
        c.looked_key = None;
        c.pending = None;
        c.zoom_gate = None;
        return;
    }
    // Turned on, or the gate ticked or unticked: pulled back to show the gate, or not. A zoom by
    // hand since is kept for the next frames.
    if c.zoom_gate != Some(c.gate) {
        c.zoom = if c.gate { PREVIEW_ZOOM } else { 1.0 };
        c.zoom_gate = Some(c.gate);
    }
    // Turn the view when turned on, when the frame (or a setting) changed, or the gate did.
    let key = c.shot_key.as_ref().map(|k| format!("{k} {}", c.gate));
    if c.looked_key != key
        && let Some(v) = c.shot.clone()
    {
        let zoom = c.zoom;
        let set = look_through(c, idx, &v, zoom);
        c.looked = Some(set);
        c.looked_key = key;
        ui.ctx().request_repaint();
    }
}

/// Copy Nuke Uncrop Nodes: only while cropped to the coverage.
fn copy_nuke(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    if let Some(nk) = app.spherical_coverage.uncrop.clone()
        && widgets::compact_button(ui, tl!("Copy Nuke Uncrop Nodes"), 22.0)
            .on_hover_text(tl!("Position and Crop nodes that put the cropped latlong back in place: paste them below its Read in Nuke"))
            .clicked()
    {
        ui.ctx().copy_text(nk);
        app.ui.status = tl!("Nuke uncrop nodes copied").into();
    }
}

/// The Import Camera dialog, while it is open: how to read the file, with what it found.
fn import_dialog(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some(d) = app.spherical_coverage.dialog.as_mut() else { return };
    let t = Tokens::get(ctx);
    let (mut import, mut cancel) = (false, false);
    let title = if app.spherical_coverage.adding { tl!("Add Shot") } else { tl!("Import Camera") };
    egui::Window::new(title)
        .id(egui::Id::unique("pc-coverage-import"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
        .show(ctx, |ui| {
            ui.set_width(360.0);
            ui.label(egui::RichText::new(&d.name).strong());
            // What the file holds, with these settings.
            match &d.error {
                Some(e) => {
                    ui.label(egui::RichText::new(e).color(t.danger));
                }
                None => {
                    let f = d.frames();
                    let (a, b) = f.iter().fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x.frame), b.max(x.frame)));
                    let mut found = if d.abc {
                        format!("{} {} · {} {} ({a}–{b})", d.cams.len(), if d.cams.len() == 1 { tl!("camera") } else { tl!("cameras") }, f.len(), tl!("frames"))
                    } else {
                        format!("{} {} ({a}–{b})", f.len(), tl!("frames"))
                    };
                    match f.first().map(|x| (x.hfov, x.vfov)) {
                        Some((Some(h), Some(v))) => found.push_str(&format!(" · {} {h:.1}° × {v:.1}°", tl!("field of view"))),
                        Some((None, Some(v))) => found.push_str(&format!(" · {} {v:.1}°", tl!("vertical field of view"))),
                        _ => found.push_str(&format!(" · {}", tl!("no field of view in the file"))),
                    }
                    ui.label(egui::RichText::new(found).color(t.text_faint).size(11.0));
                }
            }
            ui.add_space(6.0);
            egui::Grid::new("pc-coverage-import-grid").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                if d.abc && d.cams.len() > 1 {
                    ui.label(tl!("Camera"));
                    egui::ComboBox::from_id_salt("pc-coverage-import-camera")
                        .selected_text(d.cams.get(d.pick).map_or("", |c| c.path.as_str()).to_string())
                        .show_ui(ui, |ui| {
                            for (i, c) in d.cams.iter().enumerate() {
                                ui.selectable_value(&mut d.pick, i, c.path.as_str());
                            }
                        });
                    ui.end_row();
                }
                if d.abc {
                    ui.label(tl!("Frame Rate")).on_hover_text(tl!("Alembic and FBX store seconds: the frame rate turns them into frame numbers"));
                    ui.horizontal(|ui| {
                        egui::ComboBox::from_id_salt("pc-coverage-import-fps").selected_text(format!("{}", d.fps)).width(80.0).show_ui(ui, |ui| {
                            for r in RATES {
                                ui.selectable_value(&mut d.fps, r, format!("{r}"));
                            }
                        });
                        ui.add(egui::DragValue::new(&mut d.fps).range(1.0..=240.0).speed(0.1).suffix(" fps"));
                    });
                    ui.end_row();
                }
                ui.label(tl!("Scene Up Axis"));
                ui.vertical(|ui| {
                    ui.radio_value(&mut d.up_z, false, tl!("Y up: Nuke, Maya, Houdini"));
                    ui.radio_value(&mut d.up_z, true, tl!("Z up: Blender, 3ds Max, Unreal"));
                });
                ui.end_row();
                if !d.abc {
                    ui.label(tl!("Rotation Order")).on_hover_text(tl!("The camera's rotation order in Nuke (its Rotation Order knob)"));
                    egui::ComboBox::from_id_salt("pc-coverage-import-order").selected_text(ORDERS.get(d.order).copied().unwrap_or("ZXY")).show_ui(ui, |ui| {
                        for (i, o) in ORDERS.iter().enumerate() {
                            ui.selectable_value(&mut d.order, i, if i == 0 { format!("{o} (Nuke)") } else { (*o).to_string() });
                        }
                    });
                    ui.end_row();
                    if d.chan.iter().any(|f| f.vfov.is_none()) {
                        ui.label(tl!("Vertical FOV")).on_hover_text(tl!("The file has no field of view"));
                        ui.add(egui::DragValue::new(&mut d.vfov).range(1.0..=170.0).speed(0.1).suffix("°"));
                        ui.end_row();
                    }
                }
            });
            egui::CollapsingHeader::new(tl!("Latlong Orientation")).id_salt("pc-coverage-import-latlong").default_open(d.yaw_offset != 0.0 || d.flip).show(
                ui,
                |ui| {
                    ui.label(
                        egui::RichText::new(tl!(
                            "As in Nuke, a camera at rest looks at the middle of the latlong. Change this only for a latlong set up another way."
                        ))
                        .color(t.text_faint)
                        .size(11.0),
                    );
                    ui.horizontal(|ui| {
                        ui.label(tl!("Yaw Offset"));
                        ui.add(egui::DragValue::new(&mut d.yaw_offset).range(-180.0..=180.0).speed(0.5).suffix("°"));
                        ui.checkbox(&mut d.flip, tl!("Flip")).on_hover_text(tl!("Mirror left and right"));
                    });
                },
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(d.ok(), egui::Button::new(tl!("Import"))).clicked() {
                        import = true;
                    }
                    if ui.button(tl!("Cancel")).clicked() {
                        cancel = true;
                    }
                });
            });
        });
    if (d.fps - d.read_fps).abs() > 1e-4 {
        d.read();
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        cancel = true;
    }
    if import {
        if let Some(d) = app.spherical_coverage.dialog.take() {
            let c = &mut app.spherical_coverage;
            if std::mem::take(&mut c.adding) {
                c.add_shot(d);
            } else {
                c.apply_import(d);
            }
        }
    } else if cancel {
        app.spherical_coverage.dialog = None;
        app.spherical_coverage.adding = false;
    }
}

/// " The camera moves …" when it travels, for the result line.
fn travel_note(v: &Value) -> String {
    let travel = v["travel"].as_f64().unwrap_or(0.0);
    if travel > 1e-3 {
        format!(" {} {travel:.2} {}", tl!("The camera moves"), tl!("units: a latlong fits exactly only a camera that turns in place."))
    } else {
        String::new()
    }
}

/// Crop the document to what the shot sees (`spherical.coverageBounds`, then `image.crop`) and
/// keep the Nuke nodes that put it back.
fn crop(app: &mut PhotocraftApp, p: Value) {
    let b = match app.run(BOUNDS, p) {
        Ok(b) => b,
        Err(e) => {
            app.spherical_coverage.result = Some(e);
            return;
        }
    };
    let g = |k: &str| b[k].as_u64().unwrap_or(0);
    let (x, y, w, h, iw, ih) = (g("x"), g("y"), g("width"), g("height"), g("docWidth"), g("docHeight"));
    if x == 0 && y == 0 && w == iw && h == ih {
        app.spherical_coverage.result = Some(tl!("The shot sees the whole latlong: nothing to crop.").into());
        return;
    }
    // The cropped canvas isn't a latlong any more: the main window goes back to the flat view
    // (lands any stroke still being written first).
    if let Some(idx) = app.session.active_index()
        && crate::live_projection::active(app, idx)
        && let Err(e) = crate::live_projection::toggle(app, idx, Some(false))
    {
        app.spherical_coverage.result = Some(e);
        return;
    }
    // Delete Cropped Pixels off: the rest of the latlong stays on the layers, outside the canvas.
    match app.run("image.crop", json!({"x": x, "y": y, "width": w, "height": h, "deleteCroppedPixels": false})) {
        Ok(_) => {
            // The crop already keeps only what the shot sees: the coverage mask goes off.
            let mask_off = app.spherical_coverage.mask_layer.filter(|id| {
                let on = app.session.active().and_then(|d| d.doc.layer(photocraft_doc::LayerId(*id))).and_then(|l| l.mask.as_ref()).is_some_and(|m| m.enabled);
                on && app.run("layer.layerMask.enabled", json!({"layer": id, "enabled": false})).is_ok()
            });
            let mut s = String::new();
            if b["wraps"].as_bool().unwrap_or(false) {
                s.push_str(tl!("The shot looks across the ±180° seam, so the crop keeps the full width."));
            }
            // Shots looking apart: the crop holds the gap between them.
            let unseen = b["unseen"].as_f64().unwrap_or(0.0);
            if unseen > 0.33 {
                s.push_str(&format!(
                    " {:.0}% {}",
                    unseen * 100.0,
                    tl!("of the crop's width is between shots and seen by none: crop to one shot at a time (Mask: Selected Shot) for less.")
                ));
            }
            if mask_off.is_some() {
                s.push_str(&format!(" {}", tl!("The coverage mask is off while cropped.")));
            }
            app.spherical_coverage.result = (!s.is_empty()).then(|| s.trim().to_string());
            app.spherical_coverage.uncrop = b["nuke"].as_str().map(str::to_string);
            app.spherical_coverage.cropped = Some(Cropped { rect: [x, y, w, h], full: [iw, ih], mask_off });
        }
        Err(e) => app.spherical_coverage.result = Some(e),
    }
}

/// Back to the full latlong: a crop growing the canvas around the cropped part to the latlong's
/// size, so the pixels kept outside it and everything painted since land where they belong.
fn uncrop(app: &mut PhotocraftApp) {
    let Some(cr) = app.spherical_coverage.cropped else { return };
    let ([x, y, _, _], [iw, ih]) = (cr.rect, cr.full);
    let to_i = |v: u64| i64::try_from(v).unwrap_or(0);
    match app.run("image.crop", json!({"x": -to_i(x), "y": -to_i(y), "width": iw, "height": ih, "deleteCroppedPixels": false})) {
        Ok(_) => {
            if let Some(id) = cr.mask_off {
                let _ = app.run("layer.layerMask.enabled", json!({"layer": id, "enabled": true}));
            }
            app.spherical_coverage.cropped = None;
            app.spherical_coverage.result = Some(tl!("Back to the full latlong.").into());
        }
        Err(e) => app.spherical_coverage.result = Some(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_imported_camera_gives_the_command_its_params_and_a_path() {
        let mut c = CoverageUi::default();
        c.load("C:\\shots\\sh010_cam.v03.chan".into(), b"1001 0 0 0 0 0 0\n1002 0 0 0 0 -5 0\n");
        assert!(c.imported());
        assert_eq!(c.name(), "sh010_cam.v03");
        assert_eq!((c.frames, c.range), (2, [1001.0, 1002.0]));
        assert!(!c.has_fov);
        let p = c.params();
        assert_eq!(p["vfov"], 40.0);
        assert_eq!(p["mode"], "coverage");
        c.refresh_outlines();
        assert!(!c.outlines.is_empty());
        // A file that isn't a camera keeps the one imported and says why.
        c.load("notes.chan".into(), b"hello");
        assert!(c.error.as_deref().is_some_and(|e| e.starts_with("notes.chan")));
        assert_eq!(c.frames, 2);
        // Nor does an .abc that isn't Alembic; the .chan camera stays.
        c.load("shot.abc".into(), b"not alembic at all");
        assert!(c.error.as_deref().is_some_and(|e| e.starts_with("shot.abc")));
        assert!(c.abc.is_empty() && c.params().get("chan").is_some());
    }

    #[test]
    fn the_setup_the_document_keeps_comes_back_the_same() {
        // One camera, cropped.
        let mut c = CoverageUi::default();
        c.load("sh010.chan".into(), b"1 0 0 0 0 10 0 40\n2 0 0 0 0 20 0 40\n");
        (c.aspect, c.overscan_pct, c.margin, c.yaw_offset, c.flip) = (2.39, 10.0, 7.0, 15.0, false);
        c.cropped = Some(Cropped { rect: [10, 20, 300, 100], full: [720, 360], mask_off: Some(4) });
        c.uncrop = Some("Position {}".into());
        let v = c.state_json().unwrap();
        let mut back = CoverageUi::default();
        back.load_state(&serde_json::from_str(&v.to_string()).unwrap());
        assert_eq!((back.name(), back.frames, back.range), ("sh010".to_string(), 2, [1.0, 2.0]));
        assert_eq!((back.aspect, back.overscan_pct, back.margin, back.yaw_offset, back.flip), (2.39, 10.0, 7.0, 15.0, false));
        assert_eq!(back.cropped, c.cropped);
        assert_eq!(back.uncrop, c.uncrop);
        assert!(!back.multi());
        assert_eq!(back.params(), c.params());
        // Several shots, one an Alembic camera kept as its frames.
        let d = ImportDialog::new("b.chan".into(), b"1 0 0 0 0 180 0 30\n".to_vec(), &c);
        c.add_shot(d);
        let frames = parse_chan("5 0 0 0 0 90 0 35\n6 0 0 0 0 95 0 35").unwrap();
        let axes: Vec<CameraFrame> =
            frames.iter().map(|f| CameraFrame { axes: Some(photocraft_engine::shot_camera::frame_axes(f, [2, 0, 1])), ..*f }).collect();
        c.store();
        c.shots.push(Shot {
            abc: vec![AbcCamera { path: "/cam03/cam03Shape".into(), times: vec![0.2, 0.25], frames: axes }],
            chan: String::new(),
            file: "cam03.abc".into(),
            ..c.shots[0].clone()
        });
        c.shots[1].include = false;
        c.combine = Combine::Overlap;
        let v = c.state_json().unwrap();
        let mut back = CoverageUi::default();
        back.load_state(&serde_json::from_str(&v.to_string()).unwrap());
        assert_eq!((back.shots.len(), back.active, back.combine), (3, 1, Combine::Overlap));
        assert_eq!(back.name(), "b");
        assert!(!back.shots[1].include && back.shots[2].include);
        assert_eq!(back.shots[2].name(), "cam03");
        assert_eq!(back.shots[2].abc.first().map(|a| a.frames.len()), Some(2));
        let m = back.mask_params();
        assert_eq!((m["shots"].as_array().map(Vec::len), m["combine"].as_str()), (Some(2), Some("overlap")));
        // The Alembic file itself isn't kept: reading it again needs the file.
        back.switch(2);
        back.reopen();
        assert!(back.dialog.is_none() && back.error.is_some());
        // Nothing imported keeps nothing; a broken shot is dropped.
        assert!(CoverageUi::default().state_json().is_none());
        let mut none = CoverageUi::default();
        none.load_state(&json!({"shots": [{"chan": "nonsense"}, 4]}));
        assert!(!none.imported());
    }

    #[test]
    fn shots_add_select_and_remove_and_the_mask_takes_them_all() {
        let mut c = CoverageUi::default();
        c.load("a.chan".into(), b"1 0 0 0 0 0 0 40\n");
        assert!(!c.multi() && c.mask_params().get("shots").is_none());
        // Adding a shot keeps the first as shot 0 and selects the new one.
        let d = ImportDialog::new("b.chan".into(), b"1 0 0 0 0 180 0 30\n2 0 0 0 0 170 0 30\n".to_vec(), &c);
        c.add_shot(d);
        assert!(c.multi());
        assert_eq!((c.shots.len(), c.active, c.frames, c.name()), (2, 1, 2, "b".to_string()));
        let p = c.mask_params();
        assert_eq!(p["shots"].as_array().map(Vec::len), Some(2));
        assert_eq!(p["combine"], "union");
        assert!(coverage_cmds::preview_grid(&p, 32, 16).is_ok());
        // Each shot keeps its own plate.
        c.aspect = 2.39;
        c.switch(0);
        assert_eq!((c.name(), c.frames), ("a".to_string(), 1));
        assert!((c.aspect - 2.39).abs() > 0.1 && (c.shots[1].aspect - 2.39).abs() < 1e-6);
        // Unticked, a shot leaves the mask; Selected Shot is just the selected camera.
        c.shots[1].include = false;
        assert_eq!(c.mask_params()["shots"].as_array().map(Vec::len), Some(1));
        c.combine = Combine::Selected;
        assert!(c.mask_params().get("shots").is_none());
        // A file that isn't a camera adds nothing.
        let bad = ImportDialog::new("x.chan".into(), b"hello".to_vec(), &c);
        c.add_shot(bad);
        assert_eq!(c.shots.len(), 2);
        // Down to one shot: the single camera again, the one left selected.
        c.remove_shot(0);
        assert!(!c.multi() && c.shots.is_empty());
        assert_eq!(c.name(), "b");
        assert!(c.mask_params().get("shots").is_none());
    }

    #[test]
    fn looking_through_only_a_drag_stops_it_and_a_zoom_is_kept() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        // 0.24's session has no active document until one is opened (VFX's always had index 0), and Lock Camera View
        // holds only the active document's view.
        app.run("file.new", serde_json::json!({"width": 200, "height": 100})).unwrap();
        let c = &mut app.spherical_coverage;
        c.load("cam.chan".into(), b"1 0 0 0 0 10 0 40\n2 0 0 0 0 20 0 40\n");
        c.refresh_shot();
        c.looking = true;
        // Looked through with the gate: pulled back a little.
        let v = c.shot.clone().unwrap();
        let set = look_through(c, 0, &v, PREVIEW_ZOOM);
        c.looked = Some(set);
        let mut cam = crate::live_projection::ProjectionView { latlong: false, ..Default::default() };
        take_look(&mut app, 0, &mut cam);
        assert_eq!([cam.yaw, cam.pitch, cam.fov], set);
        // Zoomed in by hand: still looking, and the zoom is kept for the next frame.
        cam.fov = set[2] * 0.5;
        take_look(&mut app, 0, &mut cam);
        let c = &app.spherical_coverage;
        assert!(c.looking);
        let want = tan_half(cam.fov) / tan_half(v.vfov as f32);
        assert!((c.zoom - want).abs() < 1e-4 && c.zoom < PREVIEW_ZOOM);
        // Turned some other way (the arrow keys, the map): back to the camera, still looking.
        let looked = app.spherical_coverage.looked.unwrap();
        cam.yaw += 5.0;
        take_look(&mut app, 0, &mut cam);
        assert!(app.spherical_coverage.looking);
        assert_eq!([cam.yaw, cam.pitch], [looked[0], looked[1]]);
        // Locked, the canvas holds it; unlocked, a drag ends looking through (the gate with it).
        app.spherical_coverage.lock = true;
        assert!(locked(&app, 0) && holds_turn(&app, 0, false) && !holds_turn(&app, 0, true));
        app.spherical_coverage.lock = false;
        assert!(!locked(&app, 0));
        turned_by_hand(&mut app, [cam.yaw, cam.pitch, cam.fov], [cam.yaw + 5.0, cam.pitch, cam.fov]);
        assert!(!app.spherical_coverage.looking && !locked(&app, 0));
    }

    #[test]
    fn the_import_dialog_reads_the_file_before_it_is_imported() {
        let mut c = CoverageUi::default();
        let bytes = b"1001 0 0 0 0 0 0 40\n1002 0 0 0 0 5 0 40\n".to_vec();
        let mut d = ImportDialog::new("cam.chan".into(), bytes, &c);
        assert!(d.ok() && !d.abc);
        assert_eq!(d.frames().len(), 2);
        // Nuke's defaults.
        assert_eq!((ORDERS[d.order], d.up_z, d.fps), ("ZXY", false, 24.0));
        (d.order, d.up_z) = (1, true);
        c.apply_import(d);
        let p = c.params();
        assert_eq!((p["rotationOrder"].as_str(), p["upAxis"].as_str()), (Some("XYZ"), Some("z")));
        assert_eq!(c.frames, 2);
        // A file that isn't a camera can't be imported.
        let bad = ImportDialog::new("cam.abc".into(), b"nope".to_vec(), &c);
        assert!(!bad.ok() && bad.error.is_some());
        // Settings reopen on the imported file.
        c.reopen();
        assert!(c.dialog.as_ref().is_some_and(|d| d.ok() && d.order == 1 && d.up_z));
    }
}
