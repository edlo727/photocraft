pub(super) const CANVAS_WGSL: &str = r#"
struct View {
    a: vec4<f32>, // screen_w, screen_h, scale (device px per doc px), pixels_per_point
    b: vec4<f32>, // doc origin x, y (device px), doc w, h (doc px)
    c: vec4<f32>, // filter mode, lod, grid alpha, checker square (device px)
    d: vec4<f32>, // pattern preview offset x, y (doc px), display (0 none, 1 LUT, 2 LUT + gamut, 3 matrix/shaper, 4 OCIO viewer), output linear
    e: vec4<f32>, // checker light rgb, gamut warning opacity
    f: vec4<f32>, // checker dark rgb, 32-bit preview gain (2^exposure; 0 = off)
    g: vec4<f32>, // gamut warning rgb, 32-bit preview 1 / gamma
    h: vec4<f32>, // cos, sin, center_doc_x, center_doc_y
    i: vec4<f32>, // viewer channel (0 RGB, 1 R, 2 G, 3 B, 4 A, 5 luminance), perspective roll (radians), unused ×2
    j: vec4<f32>, // live projection: on (1), yaw, pitch (radians), view-plane units per device px
    k: vec4<f32>, // live projection: view centre x, y (device px); rotated latlong: panorama height (device px); perspective mirrored (1)
    l: vec4<f32>, // rotated latlong: rotation column 0 (shown right → document), panorama origin x (device px)
    m: vec4<f32>, // rotated latlong: rotation column 1 (up), panorama origin y (device px)
    n: vec4<f32>, // rotated latlong: rotation column 2 (forward), panorama width (device px)
};
struct Tile { r: vec4<f32>, core: vec4<f32> }; // x, y, w, h in doc px; drawn x0, y0, x1, y1

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var samp: sampler;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var<uniform> tile: Tile;
@group(2) @binding(0) var lut: texture_3d<f32>;
@group(2) @binding(1) var display_curves: texture_2d<f32>;
struct DisplayMatrix { r: vec4<f32>, g: vec4<f32>, b: vec4<f32> };
@group(2) @binding(2) var<uniform> display_matrix: DisplayMatrix;
// Large Brush Mode (stroke_overlay.rs): up to four strokes' coverage in document space (one
// being drawn, the rest waiting for their full-precision writes), and their paint.
struct StrokeOverlay {
    color: array<vec4<f32>, 4>, // per slot: paint rgb in the texture's encoding, opacity
    p: array<vec4<f32>, 4>,     // per slot: coverage texels per doc px, on, linear document, unused
    order: vec4<f32>,           // slots to lay over the document, oldest stroke first
    n: vec4<f32>,               // how many of `order` show
    hide: array<vec4<f32>, 4>,  // per slot: doc rect (x0, y0, x1, y1) its landed write already shows in
};
@group(3) @binding(0) var stroke_cov0: texture_2d<f32>;
@group(3) @binding(1) var stroke_cov1: texture_2d<f32>;
@group(3) @binding(2) var stroke_cov2: texture_2d<f32>;
@group(3) @binding(3) var stroke_cov3: texture_2d<f32>;
@group(3) @binding(4) var<uniform> stroke: StrokeOverlay;

// Coverage texture `t` at texel-space point `q` (texel centres at +0.5), bilinear by hand: a
// 32-bit float coverage texture isn't filterable everywhere. Clamped at the edges.
fn cov_bilinear(t: texture_2d<f32>, q: vec2<f32>) -> f32 {
    let dim = vec2<i32>(textureDimensions(t)) - 1;
    let x = q - 0.5;
    let i = vec2<i32>(floor(x));
    let f = x - floor(x);
    let a = textureLoad(t, clamp(i, vec2(0), dim), 0).r;
    let b = textureLoad(t, clamp(i + vec2(1, 0), vec2(0), dim), 0).r;
    let c = textureLoad(t, clamp(i + vec2(0, 1), vec2(0), dim), 0).r;
    let e = textureLoad(t, clamp(i + vec2(1, 1), vec2(0), dim), 0).r;
    return mix(mix(a, b, f.x), mix(c, e, f.x), f.y);
}

// Stroke slot `k`'s coverage at document pixel `d`.
fn stroke_coverage(k: i32, d: vec2<f32>) -> f32 {
    let q = d * stroke.p[k].x;
    switch k {
        case 0: { return cov_bilinear(stroke_cov0, q); }
        case 1: { return cov_bilinear(stroke_cov1, q); }
        case 2: { return cov_bilinear(stroke_cov2, q); }
        default: { return cov_bilinear(stroke_cov3, q); }
    }
}

fn curve_entry(index: u32) -> vec3<f32> {
    let width = textureDimensions(display_curves).x;
    return textureLoad(display_curves, vec2<i32>(i32(index % width), i32(index / width)), 0).rgb;
}

fn display_curve(c: vec3<f32>, offset: u32, intervals: f32) -> vec3<f32> {
    let p = clamp(c, vec3(0.0), vec3(1.0)) * intervals;
    let lo = vec3<u32>(floor(p));
    let hi = min(lo + vec3(1u), vec3(u32(intervals)));
    let f = fract(p);
    return vec3(
        mix(curve_entry(offset + lo.r).r, curve_entry(offset + hi.r).r, f.r),
        mix(curve_entry(offset + lo.g).g, curve_entry(offset + hi.g).g, f.g),
        mix(curve_entry(offset + lo.b).b, curve_entry(offset + hi.b).b, f.b)
    );
}

fn matrix_display(c: vec3<f32>) -> vec3<f32> {
    // Layout matches cms::GpuMatrixShaper: 4097 input entries, then 4096 inverse-curve
    // entries indexed by the fourth root. This preserves near-black precision without
    // interpolating across clipped corners of a coarse RGB cube.
    let v = vec4(display_curve(c, 0u, 4096.0), 1.0);
    let linear = vec3(dot(display_matrix.r, v), dot(display_matrix.g, v), dot(display_matrix.b, v));
    let u = sqrt(sqrt(clamp(linear, vec3(0.0), vec3(1.0))));
    return display_curve(u, 4097u, 4095.0);
}

struct VOut { @builtin(position) pos: vec4<f32> };

// Interleaved gradient noise (Jimenez 2014): 0..1, evenly spread, no texture needed.
fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(floor(p), vec2(0.06711056, 0.00583715))));
}

fn corner(i: u32) -> vec2<f32> {
    var c = array<vec2<f32>, 6>(vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0));
    return c[i];
}

fn px_to_clip(p: vec2<f32>) -> vec4<f32> {
    let n = p / view.a.xy * 2.0 - 1.0;
    return vec4(n.x, -n.y, 0.0, 1.0);
}

fn screen_center() -> vec2<f32> {
    return view.b.xy + view.h.zw * view.a.z;
}

fn doc_to_px(d: vec2<f32>) -> vec2<f32> {
    let cs = view.h.xy;
    let q = d - view.h.zw;
    let r = vec2(q.x * cs.x - q.y * cs.y, q.x * cs.y + q.y * cs.x);
    return screen_center() + r * view.a.z;
}

fn px_to_doc(p: vec2<f32>) -> vec2<f32> {
    let cs = view.h.xy;
    let q = (p - screen_center()) / view.a.z;
    return vec2(q.x * cs.x + q.y * cs.y, -q.x * cs.y + q.y * cs.x) + view.h.zw;
}

fn doc_min() -> vec2<f32> { return view.b.xy; }
fn doc_max() -> vec2<f32> { return view.b.xy + view.b.zw * view.a.z; }

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3(2.4));
    return select(hi, lo, c <= vec3(0.04045));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let hi = 1.055 * pow(max(c, vec3(1e-12)), vec3(1.0 / 2.4)) - 0.055;
    return select(hi, c * 12.92, c <= vec3(0.0031308));
}

// --- drop shadow ---------------------------------------------------------------------------

fn erf2(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    var t = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    t = t * t;
    return s - s / (t * t);
}

// Coverage of the box [lo, hi] blurred by a Gaussian of std-dev `sigma`, at point p.
fn box_blur(p: vec2<f32>, lo: vec2<f32>, hi: vec2<f32>, sigma: f32) -> f32 {
    let k = 0.70710678 / sigma;
    let q = (erf2((p - lo) * k) - erf2((p - hi) * k)) * 0.5;
    return q.x * q.y;
}

@vertex
fn vs_shadow(@builtin(vertex_index) vi: u32) -> VOut {
    let pad = 64.0 * view.a.w;
    let c0 = doc_to_px(vec2(0.0, 0.0));
    let c1 = doc_to_px(vec2(view.b.z, 0.0));
    let c2 = doc_to_px(vec2(view.b.z, view.b.w));
    let c3 = doc_to_px(vec2(0.0, view.b.w));
    let lo = min(min(c0, c1), min(c2, c3)) - vec2(pad);
    let hi = max(max(c0, c1), max(c2, c3)) + vec2(pad);
    let p = mix(lo, hi, corner(vi));
    return VOut(px_to_clip(p));
}

@fragment
fn fs_shadow(in: VOut) -> @location(0) vec4<f32> {
    let p = in.pos.xy;
    let d = px_to_doc(p);
    if (all(d >= vec2(0.0)) && all(d < view.b.zw)) {
        discard;
    }
    let p_align = view.b.xy + d * view.a.z;
    let lo = doc_min();
    let hi = doc_max();
    let u = view.a.w;
    let ambient = box_blur(p_align - vec2(0.0, 7.0 * u), lo, hi, 16.0 * u) * 0.40;
    let contact = box_blur(p_align - vec2(0.0, 0.75 * u), lo, hi, 1.25 * u) * 0.30;
    let a = 1.0 - (1.0 - ambient) * (1.0 - contact);
    return vec4(0.0, 0.0, 0.0, a);
}

// --- document tiles ------------------------------------------------------------------------

@vertex
fn vs_tile(@builtin(vertex_index) vi: u32) -> VOut {
    // A View › Pattern Preview copy sits a whole number of document sizes away (view.d.xy).
    let p = doc_to_px(view.d.xy + tile.r.xy + tile.r.zw * corner(vi));
    return VOut(px_to_clip(p));
}

// Cells are screen-sized (view.c.w device px) but anchored to the document's top-left corner, so
// the pattern moves with the image as it is panned or zoomed. `d` is in document pixels (each
// Pattern Preview copy has the same cells).
fn checker(d: vec2<f32>) -> vec3<f32> {
    if (view.c.w <= 0.0) {
        return vec3(1.0);
    }
    let c = floor(d * view.a.z / view.c.w);
    let odd = fract((c.x + c.y) * 0.5) > 0.25;
    return select(view.e.xyz, view.f.xyz, odd);
}

@fragment
fn fs_tile(in: VOut) -> @location(0) vec4<f32> {
    let p = in.pos.xy;
    let scale = view.a.z;
    let d = px_to_doc(p) - view.d.xy;      // document pixel coordinates (within this copy)
    // A viewport page's apron is only sampled; its neighbour draws those pixels.
    if (any(d < tile.core.xy) || any(d >= tile.core.zw)) { discard; }
    let size = tile.r.zw;
    let t = d - tile.r.xy;                 // texel coordinates within this tile
    let mode = view.c.x;
    var col: vec4<f32>;
    if (mode < 0.5) {
        // Zoomed out: trilinear through the mip chain.
        col = textureSampleLevel(tex, samp, t / size, view.c.y);
    } else if (mode < 1.5) {
        col = textureSampleLevel(tex, samp, t / size, 0.0);
    } else {
        // Crisp texels with a one-device-pixel anti-aliased edge ("sharp bilinear"), worked out
        // in stored texels: a reduced viewport page's texel covers several document pixels, so
        // the edge must not depend on the reduction, only on where and how large it is drawn
        // (#11122). `per` is texels per document pixel (1 for a full-resolution texture).
        let texels = vec2<f32>(textureDimensions(tex, 0));
        let per = texels / size;
        let tt = t * per - 0.5;
        let i = floor(tt);
        let f = clamp((tt - i - 0.5) * (scale / per) + 0.5, vec2(0.0), vec2(1.0));
        col = textureSampleLevel(tex, samp, (i + 0.5 + f) / texels, 0.0);
    }
    // Large Brush Mode: the strokes drawn so far, oldest first, each Normal over the document as
    // its commit will paint it; a linear document blends in linear light.
    let strokes = i32(stroke.n.x);
    for (var j = 0; j < strokes; j++) {
        let k = clamp(i32(stroke.order[j]), 0, 3);
        if (stroke.p[k].y < 0.5) {
            continue;
        }
        let h = stroke.hide[k];
        if (d.x >= h.x && d.x < h.z && d.y >= h.y && d.y < h.w) {
            continue;
        }
        let a = clamp(stroke_coverage(k, d), 0.0, 1.0) * stroke.color[k].a;
        if (a > 0.0) {
            let paint_enc = max(stroke.color[k].rgb, vec3(0.0));
            let out_a = a + col.a * (1.0 - a);
            if (stroke.p[k].z > 0.5) {
                let below = srgb_to_linear(max(col.rgb / max(col.a, 1e-6), vec3(0.0))) * col.a;
                let lin = srgb_to_linear(paint_enc) * a + below * (1.0 - a);
                col = vec4(linear_to_srgb(lin / max(out_a, 1e-6)) * out_a, out_a);
            } else {
                col = vec4(paint_enc * a + col.rgb * (1.0 - a), out_a);
            }
        }
    }
    return shade(col, d, view.c.z, scale, p);
}

// The 32-bit preview, display LUT, checkerboard, pixel grid and output encoding of a sampled
// document colour `col` at document point `d`; `p` is the screen pixel (dither noise).
fn shade(col_in: vec4<f32>, d: vec2<f32>, grid_alpha: f32, scale: f32, p: vec2<f32>) -> vec4<f32> {
    var col = col_in;
    if (view.f.w > 0.0 && col.a > 0.0 && view.d.z < 3.5) {
        // View › 32-bit Preview Options: exposure and gamma in linear light on the sRGB-encoded
        // texture value, before the display LUT. A float canvas keeps values above 1.0, so they
        // are brought into range by the exposure instead of clipped.
        let lin = srgb_to_linear(max(col.rgb / col.a, vec3(0.0))) * view.f.w;
        let v = linear_to_srgb(min(pow(max(lin, vec3(1e-12)), vec3(view.g.w)), vec3(1.0)));
        col = vec4(v * col.a, col.a);
    }
    let channel = view.i.x;
    if (channel > 0.5) {
        // View › Viewer Channel (Nuke's R/G/B/A/Y): one channel as grey, display only. Alpha shows
        // the coverage itself (opaque); the others the straight colour value, over the checker.
        let straight = select(vec3(0.0), col.rgb / max(col.a, 1e-6), col.a > 0.0);
        if (channel > 4.5) {
            // Rec.709 luminance of the linear light the texture value encodes.
            let y = dot(srgb_to_linear(max(straight, vec3(0.0))), vec3(0.2126, 0.7152, 0.0722));
            col = vec4(linear_to_srgb(vec3(y)) * col.a, col.a);
        } else if (channel > 3.5) {
            col = vec4(vec3(col.a), 1.0);
        } else {
            let v = select(select(straight.b, straight.g, channel < 2.5), straight.r, channel < 1.5);
            col = vec4(vec3(v) * col.a, col.a);
        }
    }
    if (view.d.z > 3.5 && col.a > 0.0) {
        // View › OCIO Viewer (photocraft_engine::ocio_viewer): scene-linear light (exposure applied
        // as a gain, as Nuke's viewer does) through a log2 shaper over 2^-12 .. 2^12, then the
        // baked display / view LUT; gamma on the display values after it. Values above 1.0
        // tone-map through the view instead of clipping.
        let gain = select(1.0, view.f.w, view.f.w > 0.0);
        let lin = srgb_to_linear(max(col.rgb / col.a, vec3(0.0))) * gain;
        let u = clamp((log2(max(lin, vec3(exp2(-12.0)))) + 12.0) / 24.0, vec3(0.0), vec3(1.0));
        let n = f32(textureDimensions(lut).x);
        var shown = textureSampleLevel(lut, samp, (u * (n - 1.0) + 0.5) / n, 0.0).rgb;
        if (view.f.w > 0.0) {
            shown = pow(max(shown, vec3(0.0)), vec3(view.g.w));
        }
        col = vec4(shown * col.a, col.a);
    } else if (view.d.z > 0.5 && col.a > 0.0) {
        // Colour management, Proof Colors, Gamut Warning: the document's display LUT (alpha flags
        // out-of-gamut colours).
        let c = clamp(col.rgb / col.a, vec3(0.0), vec3(1.0));
        var shown: vec3<f32>;
        if (view.d.z > 2.5) {
            shown = matrix_display(c);
        } else {
            let n = f32(textureDimensions(lut).x);
            let l = textureSampleLevel(lut, samp, (c * (n - 1.0) + 0.5) / n, 0.0);
            shown = select(l.rgb, mix(l.rgb, view.g.xyz, view.e.w), view.d.z > 1.5 && l.a > 0.5);
        }
        col = vec4(shown * col.a, col.a);
    }
    var rgb = col.rgb + checker(d) * (1.0 - col.a);
    // The pixel grid is drawn over pixels with content, not over empty checker.
    let grid = grid_alpha * col.a;
    if (grid > 0.0) {
        let e = fract(d) * scale;
        if (e.x < 1.0 || e.y < 1.0) {
            // White over dark pixels, a weaker black over light ones, cross-faded by luma so a
            // mid-tone image never flips line colour from one cell to the next (pixel_grid.rs
            // `light_share`: same band, same numbers).
            let t = smoothstep(0.35, 0.75, dot(rgb, vec3(0.299, 0.587, 0.114)));
            let white = grid * (1.0 - t);
            let black = grid * 0.64 * t;
            rgb = rgb * (1.0 - white - black) + vec3(white);
        }
    }
    // Half a display code value of interleaved-gradient noise: soft gradients (a 32-bit linear
    // sky, a huge soft brush in the shadows) no longer band on 8- and 10-bit monitors. Display
    // only; the document's pixels are untouched.
    rgb = max(rgb + (ign(p) - 0.5) / 255.0, vec3(0.0));
    if (view.d.w > 0.5) {
        rgb = srgb_to_linear(rgb);
    }
    return vec4(rgb, 1.0);
}

// --- live projection -----------------------------------------------------------------------

@vertex
fn vs_proj(@builtin(vertex_index) vi: u32) -> VOut {
    // The whole screen; the scissor keeps it to the canvas.
    let c = corner(vi) * 2.0 - 1.0;
    return VOut(vec4(c.x, c.y, 0.0, 1.0));
}

const PI: f32 = 3.14159265358979;

// Mirror of `projection_lod` (Rust, tested): the mip level of one device pixel's footprint.
fn proj_lod(k: f32, dx: f32, dy: f32, lat: f32, size_doc: vec2<f32>) -> f32 {
    let r2 = dx * dx + dy * dy;
    let ang = k / sqrt(1.0 + r2);
    let along_lon = ang * size_doc.y / PI;
    let c = max(cos(lat), 0.0005);
    let along_lat = ang * size_doc.x / (2.0 * PI) / c;
    let near_pole = 1.0 - smoothstep(0.0, 0.035, c);
    // At most 4× the vertical footprint (two mip levels): any coarser and a level of a tile
    // near the pole averages the whole tile, which the pole fans out into visible wedges.
    let fp = max(along_lon, min(mix(along_lon, along_lat * 0.25, near_pole), along_lon * 4.0));
    return max(log2(max(fp, 1e-6)) - 0.5, 0.0);
}

@fragment
fn fs_proj(in: VOut) -> @location(0) vec4<f32> {
    // engine::equirect::ViewProjection::view_to_dir, then dir_to_equirect.
    let size_doc = view.b.zw;
    var dir: vec3<f32>;
    var lod_x = 0.0;
    if (view.j.x > 1.5) {
        // A rotated latlong (Window › Spherical): the shown panorama's own direction, turned.
        let pw = view.n.w;
        let ph = view.k.z;
        let e = in.pos.xy - vec2(view.l.w, view.m.w);
        if (e.y < 0.0 || e.y >= ph || e.x < 0.0 || e.x >= pw) {
            discard;
        }
        let lon0 = (e.x / pw - 0.5) * 2.0 * PI;
        let lat0 = clamp((0.5 - e.y / ph) * PI, -0.5 * PI, 0.5 * PI);
        let c0 = cos(lat0);
        let local = vec3(c0 * sin(lon0), sin(lat0), c0 * cos(lon0));
        dir = normalize(local.x * view.l.xyz + local.y * view.m.xyz + local.z * view.n.xyz);
        // Document pixels per device pixel, as on the flat canvas.
        lod_x = max(log2(max(size_doc.x / pw, 1e-6)) - 0.5, 0.0);
    } else {
        let k = view.j.w;
        // Mirrored (a shot camera looked through, as Nuke's Sphere shows it): right is left.
        let side = select(1.0, -1.0, view.k.w > 0.5);
        let dx = (in.pos.x - view.k.x) * k * side;
        let dy = -(in.pos.y - view.k.y) * k;
        let sy = sin(view.j.y);
        let cy = cos(view.j.y);
        let sp = sin(view.j.z);
        let cp = cos(view.j.z);
        let f = vec3(cp * sy, sp, cp * cy);
        let r = vec3(cy, 0.0, -sy);
        let u = vec3(-sp * sy, cp, -sp * cy);
        // Turned about the view direction (a shot camera's roll): ViewProjection::rolled.
        let rs = sin(view.i.y);
        let rc = cos(view.i.y);
        let r2 = r * rc - u * rs;
        let u2 = u * rc + r * rs;
        dir = normalize(f + dx * r2 + dy * u2);
        let lat_p = asin(clamp(dir.y, -1.0, 1.0));
        lod_x = proj_lod(k, dx, dy, lat_p, size_doc);
    }
    let lon = atan2(dir.x, dir.z);
    let lat = asin(clamp(dir.y, -1.0, 1.0));
    var d = vec2((lon / (2.0 * PI) + 0.5) * size_doc.x, (0.5 - lat / PI) * size_doc.y);
    // Rounding can land the wrap exactly on the width, where no tile is: a one-pixel gap down
    // the seam.
    d.x = clamp(d.x - floor(d.x / size_doc.x) * size_doc.x, 0.0, size_doc.x - 0.001);
    d.y = clamp(d.y, 0.0, size_doc.y - 0.001);
    let t = d - tile.r.xy;
    let size = tile.r.zw;
    if (any(t < vec2(0.0)) || any(t >= size)) {
        discard;
    }
    let col = textureSampleLevel(tex, samp, t / size, lod_x);
    return shade(col, d, 0.0, 1.0, in.pos.xy);
}
"#;

pub(super) const ENCODE_WGSL: &str = r#"
@group(0) @binding(0) var acc: texture_2d<f32>;
@group(0) @binding(1) var<uniform> offset: vec4<i32>; // x, y, encode sRGB, keep values above 1.0

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
}

fn srgb_encode(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3(0.0031308));
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(acc, vec2<i32>(floor(pos.xy)) - offset.xy, 0);
    let a = clamp(c.a, 0.0, 1.0);
    var rgb = max(c.rgb, vec3(0.0));
    if (offset.w == 0) {
        rgb = min(rgb, vec3(1.0));
    }
    if (offset.z != 0) {
        // Linear composite: store its sRGB encoding (8-bit precision where it matters).
        rgb = srgb_encode(rgb);
    }
    return vec4(rgb * a, a);
}
"#;

pub(super) const MIP_WGSL: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> V {
    let uv = vec2(f32((vi << 1u) & 2u), f32(vi & 2u));
    return V(vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}

@fragment
fn fs(in: V) -> @location(0) vec4<f32> {
    // A bilinear tap at the destination texel centre averages the 2×2 source block.
    return textureSampleLevel(src, samp, in.uv, 0.0);
}
"#;
