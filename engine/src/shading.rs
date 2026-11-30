//! Shading by the buildings, trees and other objects of the layout map (near shading), and the orientations of an array whose
//! layout areas have their own tilt and azimuth (src/shading.{hpp,cpp}).
use crate::json::Error;
use crate::layout::{layout_used, validate_layout};
use crate::model::{Crown, LayoutArea, Obstacle, PVParams, PlanPoint, Project, Roof, Shape, Shaped};
use crate::pv::{horizon_at, sky_cells, SkyCells};
use crate::solar::sin_cos;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex, OnceLock};

const D2R: f64 = PI / 180.0;
const R2D: f64 = 180.0 / PI;
use crate::pv::{max, min};

/// Near horizon azimuths 0, 2, ... 358 deg from north
pub const NEAR_BINS: usize = 180;
/// Near horizon azimuth of any azimuth (deg): the nearest of 0, 2, ... 358, so each one stands for [az - 1, az + 1)
pub fn near_bin(azimuth: f64) -> usize {
    let a = azimuth % 360.0;
    ((if a < 0.0 { a + 360.0 } else { a }) / 2.0 + 0.5).floor() as usize % NEAR_BINS
}

/// A point on the tables (or on a PV area without tables), m; table: index in SiteLayout::tables, -1 for a point of an area
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadePoint {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub table: i32,
}

#[derive(Clone, Copy)]
struct Bounds {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

fn bounds(v: &[PlanPoint]) -> Bounds {
    let mut b = Bounds { x0: v[0][0], y0: v[0][1], x1: v[0][0], y1: v[0][1] };
    for q in v {
        b.x0 = min(b.x0, q[0]);
        b.x1 = max(b.x1, q[0]);
        b.y0 = min(b.y0, q[1]);
        b.y1 = max(b.y1, q[1]);
    }
    b
}

fn inside(x: f64, y: f64, poly: &[PlanPoint]) -> bool {
    let mut is_in = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > y) != (b[1] > y) && x < (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]) + a[0] { is_in = !is_in; }
        j = i;
    }
    is_in
}

fn plan_area(poly: &[PlanPoint]) -> f64 {
    let mut s = 0.0;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        s += (poly[j][0] + poly[i][0]) * (poly[j][1] - poly[i][1]);
        j = i;
    }
    (s / 2.0).abs()
}

fn wrap180(a: f64) -> f64 {
    let a = (a + 180.0) % 360.0;
    (if a < 0.0 { a + 360.0 } else { a }) - 180.0
}

/// Distance from (x, y) along the unit direction (dx, dy) to the nearest edge of the polygon, or -1 when the ray misses it
fn ray_hit(x: f64, y: f64, dx: f64, dy: f64, poly: &[PlanPoint]) -> f64 {
    let mut best = -1.0;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (ax, ay) = (poly[j][0] - x, poly[j][1] - y);
        let (ex, ey) = (poly[i][0] - poly[j][0], poly[i][1] - poly[j][1]);
        let den = dx * ey - dy * ex;
        if den.abs() >= 1e-12 {
            let t = (ax * ey - ay * ex) / den;
            let u = (ax * dy - ay * dx) / den;
            if t > 0.0 && u >= -1e-9 && u <= 1.0 + 1e-9 && (best < 0.0 || t < best) { best = t; }
        }
        j = i;
    }
    best
}

/// What stands on a footprint, made ready for the casts
enum Form {
    Flat,
    /// a pitched roof, as high as the lowest of its planes h = c[0] + c[1] x + c[2] y; keys: where its ridges and hips end, so
    /// a cast goes through each
    /// a cast through each end of a bin when `edges` (the shapes past gable, hip and shed: those three keep their casts)
    Roof { planes: Vec<[f64; 3]>, keys: Vec<PlanPoint>, convex: bool, edges: bool },
    Crown { kind: Crown, c: PlanPoint, r: f64 },
    /// a roof whose height is not the lowest of planes: a parapet, butterfly, sawtooth, vault, cone or dome
    Field(Field),
}

/// The roofs of Form::Field over walls `h` high. (sa, ca): sine and cosine of the shape's azimuth; v = x ca - y sa runs across it.
enum Field {
    /// a flat roof at h with a wall up to `top` along the outline (as thin as the outline)
    Parapet { h: f64, top: f64 },
    /// h + k |v - vc|: two planes rising from a valley along the azimuth
    Butterfly { h: f64, sa: f64, ca: f64, vc: f64, k: f64 },
    /// teeth w wide from u0 on, u = -(x sa + y ca): each rises at k from h to h + k w and drops back, a vertical face
    Sawtooth { h: f64, sa: f64, ca: f64, u0: f64, u1: f64, w: f64, k: f64 },
    /// a vault along the azimuth: h + d cap(|v - vc| / b) over the half span b across it
    Barrel { h: f64, sa: f64, ca: f64, vc: f64, b: f64, d: f64 },
    /// over the ellipse of centre c, axes a along u and b across it: h + d cap(rho) (a dome) or h + d (1 - rho) (a cone)
    Cap { h: f64, c: PlanPoint, u: PlanPoint, a: f64, b: f64, d: f64, cone: bool },
}

/// A dome's profile over rho (0 at its top, 1 at its rim) for a height e times its half width: a spherical cap up to a
/// hemisphere (e = 1), a half ellipsoid stretched upward past it
pub fn cap_profile(rho: f64, e: f64) -> f64 {
    if rho >= 1.0 || rho.is_nan() { return 0.0; }
    if e >= 1.0 { return (1.0 - rho * rho).sqrt(); }
    let s = (1.0 + e * e) / (2.0 * e);
    ((s * s - rho * rho).sqrt() - (s - e)) / e
}

/// The largest ellipse of the outline's own proportions that fits inside it: its centre (the centroid), its long axis u (a unit
/// vector) and half axes a >= b, from the second moments of the outline's area; None for an outline whose centroid lies
/// outside it or that is too thin. As ellipseFit in ui/src/lib/layout/solids.js.
pub fn ellipse_fit(pts: &[PlanPoint]) -> Option<(PlanPoint, PlanPoint, f64, f64)> {
    let n = pts.len();
    if n < 3 { return None; }
    let (mx, my) = pts.iter().fold((0.0, 0.0), |s, q| (s.0 + q[0] / n as f64, s.1 + q[1] / n as f64));
    let (mut a2, mut sx, mut sy, mut ixx, mut iyy, mut ixy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..n {
        let (p, q) = (pts[i], pts[(i + 1) % n]);
        let (x0, y0, x1, y1) = (p[0] - mx, p[1] - my, q[0] - mx, q[1] - my);
        let cr = x0 * y1 - x1 * y0;
        a2 += cr;
        sx += (x0 + x1) * cr;
        sy += (y0 + y1) * cr;
        ixx += (x0 * x0 + x0 * x1 + x1 * x1) * cr;
        iyy += (y0 * y0 + y0 * y1 + y1 * y1) * cr;
        ixy += (x0 * y1 + 2.0 * x0 * y0 + 2.0 * x1 * y1 + x1 * y0) * cr;
    }
    if a2.abs() <= 1e-9 || a2.is_nan() { return None; }
    let (cx, cy) = (sx / (3.0 * a2), sy / (3.0 * a2));
    let (sxx, syy, sxy) = (ixx / (6.0 * a2) - cx * cx, iyy / (6.0 * a2) - cy * cy, ixy / (12.0 * a2) - cx * cy);
    let (mid, dev) = ((sxx + syy) / 2.0, (((sxx - syy) / 2.0).powi(2) + sxy * sxy).sqrt());
    let (l1, l2) = (mid + dev, mid - dev);
    if l2 <= 0.0 || l2.is_nan() { return None; }
    let th = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let (u, q) = ([th.cos(), th.sin()], (l1 / l2).sqrt());
    let c = [cx + mx, cy + my];
    if !inside(c[0], c[1], pts) { return None; }
    // the nearest outline in the frame where the ellipse is a circle: its radius
    let loc = |p: &PlanPoint| { let (dx, dy) = (p[0] - c[0], p[1] - c[1]); [(dx * u[0] + dy * u[1]) / q, -dx * u[1] + dy * u[0]] };
    let mut t = f64::INFINITY;
    for i in 0..n {
        let (p, r) = (loc(&pts[i]), loc(&pts[(i + 1) % n]));
        let (ex, ey) = (r[0] - p[0], r[1] - p[1]);
        let l = ex * ex + ey * ey;
        let s = if l > 0.0 { (-(p[0] * ex + p[1] * ey) / l).clamp(0.0, 1.0) } else { 0.0 };
        t = min(t, (p[0] + s * ex).hypot(p[1] + s * ey));
    }
    if t <= 0.01 || t.is_nan() { return None; }
    Some((c, u, q * t, t))
}

fn field_h(f: &Field, x: f64, y: f64) -> f64 {
    match *f {
        Field::Parapet { h, .. } => h,
        Field::Butterfly { h, sa, ca, vc, k } => h + k * (x * ca - y * sa - vc).abs(),
        Field::Sawtooth { h, sa, ca, u0, w, k, .. } => h + k * tooth(-(x * sa + y * ca) - u0, w),
        Field::Barrel { h, sa, ca, vc, b, d } => h + d * cap_profile((x * ca - y * sa - vc).abs() / b, d / b),
        Field::Cap { h, c, u, a, b, d, cone } => {
            let (dx, dy) = (x - c[0], y - c[1]);
            let rho = ((dx * u[0] + dy * u[1]) / a).hypot((-dx * u[1] + dy * u[0]) / b);
            if cone { h + d * max(0.0, 1.0 - rho) } else { h + d * cap_profile(rho, d / b) }
        }
    }
}

/// How far up its tooth a point d past the first tooth's foot is: 0 to w, w on a step (the top of the vertical face)
fn tooth(d: f64, w: f64) -> f64 { if d <= 1e-9 { 0.0 } else { d - w * ((d / w - 1e-9).ceil() - 1.0) } }

/// The largest of f over [a, b] for an f with one hump (a concave height over the distance: (h - z) / t then has one), by
/// golden sections; the ends are looked at too
fn hump_max(f: &impl Fn(f64) -> f64, a: f64, b: f64) -> f64 {
    const G: f64 = 0.618_033_988_749_895;
    let (mut a, mut b) = (a, b);
    let best = max(f(a), f(b));
    let (mut c, mut d) = (b - G * (b - a), a + G * (b - a));
    let (mut fc, mut fd) = (f(c), f(d));
    for _ in 0..48 {
        if fc >= fd {
            b = d;
            d = c;
            fd = fc;
            c = b - G * (b - a);
            fc = f(c);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + G * (b - a);
            fd = f(d);
        }
    }
    max(best, max(fc, fd))
}

struct Footprint<'a> {
    o: &'a Obstacle,
    b: Bounds,
    /// its highest point: the flat top, the ridge or the top of the crown
    top: f64,
    form: Form,
}

fn footprints(obstacles: &[Obstacle]) -> Vec<Footprint<'_>> {
    obstacles.iter().filter(|o| o.pts.len() >= 3 && o.height > 0.0).map(|o| {
        let (form, top) = match o.shape {
            Shape::Roof { kind, pitch, ridge_az } if pitch > 0.0 && pitch < 90.0 && ridge_az.is_finite() => {
                let (planes, top) = roof_planes(&o.pts, o.height, kind, pitch, ridge_az);
                let keys = roof_keys(&o.pts, &planes);
                (Form::Roof { planes, keys, convex: convex(&o.pts), edges: false }, top)
            }
            Shape::Crown { kind, center, r } if r > 0.0 && r.is_finite() && center[0].is_finite() && center[1].is_finite() => {
                (Form::Crown { kind, c: center, r }, o.height)
            }
            Shape::Shaped { kind, pitch, pitch2, rise, width, az } if az.is_finite() => shaped_form(&o.pts, o.height, kind, [pitch, pitch2, rise, width], az),
            _ => (Form::Flat, o.height),
        };
        Footprint { o, b: bounds(&o.pts), top, form }
    }).collect()
}

/// The planes of a pitched roof over a footprint with its eaves at height h, and the roof's top. Across the ridge (azimuth
/// ridge_az) the footprint spans v0..v1, along it u0..u1; a gable rises at the pitch from both long sides to the ridge in the
/// middle, a hip from all four, a shed from its low side (towards ridge_az) to the far side. The layout map draws the same.
fn roof_planes(pts: &[PlanPoint], h: f64, kind: Roof, pitch: f64, ridge_az: f64) -> (Vec<[f64; 3]>, f64) {
    let (sa, ca) = (ridge_az * D2R).sin_cos();
    let k = (pitch * D2R).tan();
    let (mut u0, mut u1, mut v0, mut v1) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    for q in pts {
        let (u, v) = (q[0] * sa + q[1] * ca, q[0] * ca - q[1] * sa);
        (u0, u1, v0, v1) = (min(u0, u), max(u1, u), min(v0, v), max(v1, v));
    }
    let (uc, vc, a, b) = ((u0 + u1) / 2.0, (v0 + v1) / 2.0, (u1 - u0) / 2.0, (v1 - v0) / 2.0);
    // h + k (s0 + su u + sv v) in x and y, with u = x sin + y cos along the ridge and v = x cos - y sin across it
    let plane = |s0: f64, su: f64, sv: f64| [h + k * s0, k * (su * sa + sv * ca), k * (su * ca - sv * sa)];
    let sides = [plane(b + vc, 0.0, -1.0), plane(b - vc, 0.0, 1.0)];
    match kind {
        Roof::Gable => (sides.to_vec(), h + k * b),
        Roof::Hip => (vec![sides[0], sides[1], plane(a + uc, -1.0, 0.0), plane(a - uc, 1.0, 0.0)], h + k * min(a, b)),
        Roof::Shed => (vec![plane(u1, -1.0, 0.0)], h + k * (u1 - u0)),
    }
}

/// The planes of a mansard (four sides) or gambrel (two) roof: each side rising at k1 to `rise` over the eaves, then at k2
/// (k2 <= k1); a pyramid: the long sides at k1, the ends at the pitch that meets them at the centre. As roof_planes.
fn broken_planes(pts: &[PlanPoint], h: f64, kind: Shaped, k1: f64, k2: f64, rise: f64, az: f64) -> (Vec<[f64; 3]>, f64) {
    let (sa, ca) = (az * D2R).sin_cos();
    let (mut u0, mut u1, mut v0, mut v1) = (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    for q in pts {
        let (u, v) = (q[0] * sa + q[1] * ca, q[0] * ca - q[1] * sa);
        (u0, u1, v0, v1) = (min(u0, u), max(u1, u), min(v0, v), max(v1, v));
    }
    let (uc, vc, a, b) = ((u0 + u1) / 2.0, (v0 + v1) / 2.0, (u1 - u0) / 2.0, (v1 - v0) / 2.0);
    // z0 + k (s0 + su u + sv v): the distances to the sides across (v) and to the ends (u)
    let plane = |z0: f64, k: f64, s0: f64, su: f64, sv: f64| [z0 + k * s0, k * (su * sa + sv * ca), k * (su * ca - sv * sa)];
    let sides = [(b + vc, 0.0, -1.0), (b - vc, 0.0, 1.0)];
    let ends = [(a + uc, -1.0, 0.0), (a - uc, 1.0, 0.0)];
    let mut planes = Vec::new();
    if kind == Shaped::Pyramid {
        for (s0, su, sv) in sides { planes.push(plane(h, k1, s0, su, sv)); }
        for (s0, su, sv) in ends { planes.push(plane(h, k1 * b / a, s0, su, sv)); }
        return (planes, h + k1 * b);
    }
    let all = if kind == Shaped::Mansard { [sides, ends].concat() } else { sides.to_vec() };
    for &(s0, su, sv) in &all {
        planes.push(plane(h, k1, s0, su, sv));
        planes.push(plane(h + rise - k2 * rise / k1, k2, s0, su, sv));
    }
    let d = if kind == Shaped::Mansard { min(a, b) } else { b };
    (planes, h + min(k1 * d, rise + k2 * (d - rise / k1)))
}

/// The form of a roof shape and its top; flat when its geometry does not fit the footprint
fn shaped_form(pts: &[PlanPoint], h: f64, kind: Shaped, p: [f64; 4], az: f64) -> (Form, f64) {
    let [pitch, pitch2, rise, width] = p;
    let k = (pitch * D2R).tan();
    let (sa, ca) = (az * D2R).sin_cos();
    let span = |f: &dyn Fn(&PlanPoint) -> f64| pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| (min(lo, f(q)), max(hi, f(q))));
    let pitched = pitch > 0.0 && pitch < 90.0;
    match kind {
        Shaped::Parapet if rise > 0.0 => (Form::Field(Field::Parapet { h, top: h + rise }), h + rise),
        Shaped::Mansard | Shaped::Gambrel | Shaped::Pyramid if pitched && (kind == Shaped::Pyramid || (pitch2 > 0.0 && pitch2 <= pitch && rise > 0.0)) => {
            let (planes, top) = broken_planes(pts, h, kind, k, (pitch2 * D2R).tan(), rise, az);
            if !top.is_finite() || planes.iter().any(|p| !p.iter().all(|v| v.is_finite())) { return (Form::Flat, h); }
            let keys = roof_keys(pts, &planes);
            (Form::Roof { planes, keys, convex: convex(pts), edges: true }, top)
        }
        Shaped::Butterfly if pitched => {
            let (v0, v1) = span(&|q| q[0] * ca - q[1] * sa);
            (Form::Field(Field::Butterfly { h, sa, ca, vc: (v0 + v1) / 2.0, k }), h + k * (v1 - v0) / 2.0)
        }
        Shaped::Sawtooth if pitched && width > 0.0 => {
            let (u0, u1) = span(&|q| -(q[0] * sa + q[1] * ca));
            (Form::Field(Field::Sawtooth { h, sa, ca, u0, u1, w: width, k }), h + k * min(width, u1 - u0))
        }
        Shaped::Barrel => {
            let (v0, v1) = span(&|q| q[0] * ca - q[1] * sa);
            let b = (v1 - v0) / 2.0;
            if b <= 0.0 || b.is_nan() { return (Form::Flat, h); }
            let d = if rise > 0.0 { rise } else { b / 2.0 };
            (Form::Field(Field::Barrel { h, sa, ca, vc: (v0 + v1) / 2.0, b, d }), h + d)
        }
        Shaped::Cone | Shaped::Dome => match ellipse_fit(pts) {
            Some((c, u, a, b)) => {
                let cone = kind == Shaped::Cone;
                let d = if rise > 0.0 { rise } else if cone { b } else { b / 2.0 };
                (Form::Field(Field::Cap { h, c, u, a, b, d, cone }), h + d)
            }
            None => (Form::Flat, h),
        },
        _ => (Form::Flat, h),
    }
}

/// Height of an object's top at a plan point: its roof (a parapet's roof, not the parapet) or crown, None off its footprint.
/// The near horizon casts what this gives.
pub fn object_height(o: &Obstacle, x: f64, y: f64) -> Option<f64> {
    if o.pts.len() < 3 || !inside(x, y, &o.pts) { return None; }
    let f = footprints(std::slice::from_ref(o));
    let f = f.first()?;
    Some(match &f.form {
        Form::Flat => o.height,
        Form::Roof { planes, .. } => roof_h(planes, x, y),
        Form::Crown { kind, c, r } => crown_h(*kind, o.height, *r, (x - c[0]).hypot(y - c[1])),
        Form::Field(fl) => field_h(fl, x, y),
    })
}

/// Whether an outline turns one way only at every corner, once round
fn convex(pts: &[PlanPoint]) -> bool {
    let n = pts.len();
    let (mut pos, mut neg, mut turn) = (false, false, 0.0f64);
    for i in 0..n {
        let (a, b, c) = (pts[i], pts[(i + 1) % n], pts[(i + 2) % n]);
        let (ux, uy, vx, vy) = (b[0] - a[0], b[1] - a[1], c[0] - b[0], c[1] - b[1]);
        let cross = ux * vy - uy * vx;
        if cross > 0.0 { pos = true; } else if cross < 0.0 { neg = true; }
        turn += cross.atan2(ux * vx + uy * vy);
    }
    !(pos && neg) && turn.abs() < 3.0 * PI
}

fn roof_h(planes: &[[f64; 3]], x: f64, y: f64) -> f64 { planes.iter().fold(f64::INFINITY, |m, p| min(m, p[0] + p[1] * x + p[2] * y)) }

/// Whether plane p is (one of) the lowest at (x, y), so the roof follows it there
fn on_roof(planes: &[[f64; 3]], p: &[f64; 3], x: f64, y: f64) -> bool {
    let h = roof_h(planes, x, y);
    p[0] + p[1] * x + p[2] * y <= h + 1e-9 * (1.0 + h.abs())
}

/// The ends of the ridges and hips of a roof other than its corners: where two of its planes meet on the outline, or three
/// inside it
fn roof_keys(pts: &[PlanPoint], planes: &[[f64; 3]]) -> Vec<PlanPoint> {
    let mut keys: Vec<PlanPoint> = Vec::new();
    let mut add = |q: PlanPoint| {
        let near = |p: &PlanPoint| (p[0] - q[0]).abs() + (p[1] - q[1]).abs() < 1e-6;
        if !pts.iter().any(near) && !keys.iter().any(near) { keys.push(q); }
    };
    let diff = |p: &[f64; 3], q: &[f64; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
    for j in 0..planes.len() {
        for k in j + 1..planes.len() {
            let d = diff(&planes[j], &planes[k]);
            let at = |q: &PlanPoint| d[0] + d[1] * q[0] + d[2] * q[1];
            let mut i0 = pts.len() - 1;
            for i1 in 0..pts.len() {
                let (a, b) = (at(&pts[i0]), at(&pts[i1]));
                if (a <= 0.0) != (b <= 0.0) {
                    let s = a / (a - b);
                    let q = [pts[i0][0] + s * (pts[i1][0] - pts[i0][0]), pts[i0][1] + s * (pts[i1][1] - pts[i0][1])];
                    if on_roof(planes, &planes[j], q[0], q[1]) { add(q); }
                }
                i0 = i1;
            }
            for l in k + 1..planes.len() {
                let e = diff(&planes[j], &planes[l]);
                let det = d[1] * e[2] - d[2] * e[1];
                if det.abs() < 1e-12 { continue; }
                let q = [(-d[0] * e[2] + d[2] * e[0]) / det, (-d[1] * e[0] + d[0] * e[1]) / det];
                if inside(q[0], q[1], pts) && on_roof(planes, &planes[j], q[0], q[1]) { add(q); }
            }
        }
    }
    keys
}

/// Height of a shaped crown of height h and radius r at a plan distance d from its centre
fn crown_h(kind: Crown, h: f64, r: f64, d: f64) -> f64 {
    match kind {
        Crown::Round => {
            let rv = min(r, h / 2.0);
            (h - rv) + rv * max(0.0, 1.0 - (d / r) * (d / r)).sqrt()
        }
        Crown::Cone => h - (h - 0.16 * h) * (d / r),
        Crown::Palm => max(0.0, h - 0.5 * d),
    }
}

/// The near horizon of a pitched roof or a shaped crown from (x, y, z), each cast's elevation into put(bin, deg); true when the
/// point is under it (below its roof or in its crown), with nothing put. Along a ray a roof's height is linear between the
/// outline and the lines where its planes meet, so the highest elevation is at one of those; a crown's chord is sampled at 24
/// points and the closest approach to its centre. A point above its own roof sees the rest of the roof all round.
fn shaped_horizon(f: &Footprint, x: f64, y: f64, z: f64, dmin: f64, put: &mut impl FnMut(usize, f32)) -> bool {
    let pts = &f.o.pts;
    match &f.form {
        Form::Roof { planes, keys, convex, edges } => {
            // the planes at the point; along a ray at bearing (s, c) plane j is at[j] + t (planes[j][1] s + planes[j][2] c)
            let n = planes.len();
            let mut at = [0.0; 8];
            for (a, p) in at.iter_mut().zip(planes) { *a = p[0] + p[1] * x + p[2] * y; }
            let is_in = dmin == 0.0 && inside(x, y, pts);
            if is_in && z < at[..n].iter().fold(f64::INFINITY, |m, &a| min(m, a)) { return true; }
            let mut cast0 = |az: f64| {
                let (s, c) = sin_cos(az * D2R);
                let mut sl = [0.0; 8];
                for (q, p) in sl.iter_mut().zip(planes) { *q = p[1] * s + p[2] * c; }
                let h_at = |t: f64| (0..n).fold(f64::INFINITY, |m, j| min(m, at[j] + t * sl[j]));
                let mut m = 0.0f64;   // the steepest (height - z) / distance
                let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);   // where the ray first enters and last leaves
                let mut j = pts.len() - 1;
                for i in 0..pts.len() {
                    let (ax, ay) = (pts[j][0] - x, pts[j][1] - y);
                    let (ex, ey) = (pts[i][0] - pts[j][0], pts[i][1] - pts[j][1]);
                    let den = s * ey - c * ex;
                    if den.abs() >= 1e-12 {
                        let t = (ax * ey - ay * ex) / den;
                        let u = (ax * c - ay * s) / den;
                        if t > 0.0 && (-1e-9..=1.0 + 1e-9).contains(&u) {
                            let h = h_at(t);
                            if h > z { m = max(m, (h - z) / t); }
                            (lo, hi) = (min(lo, t), max(hi, t));
                        }
                    }
                    j = i;
                }
                if is_in { lo = 0.0; }
                for a in 0..n {
                    for b in a + 1..n {
                        let ds = sl[a] - sl[b];
                        if ds.abs() < 1e-12 { continue; }
                        let t = (at[b] - at[a]) / ds;
                        if !(t > lo && t < hi) { continue; }
                        let h = h_at(t);
                        let (px, py) = (x + t * s, y + t * c);
                        if h > z && at[a] + t * sl[a] <= h + 1e-9 * (1.0 + h.abs()) && (*convex || inside(px, py, pts)) { m = max(m, (h - z) / t); }
                    }
                }
                if m > 0.0 { put(near_bin(az), (m.atan() * R2D) as f32); }
            };
            let edges = *edges;
            let mut cast = |az: f64| {
                cast0(az);
                if edges && az == az.round() && (az as i64).rem_euclid(2) == 1 { cast0(az - 1e-7); }
            };
            for q in keys { cast((q[0] - x).atan2(q[1] - y) * R2D); }
            if is_in {
                for q in pts { cast((q[0] - x).atan2(q[1] - y) * R2D); }
                for a in 0..720 { cast(f64::from(a) * 0.5); }
                return false;
            }
            sweep(pts, x, y, &mut cast);
        }
        Form::Crown { kind, c: o, r } => {
            let (kind, r, top) = (*kind, *r, f.o.height);
            let (qx, qy) = (o[0] - x, o[1] - y);
            let d = qx.hypot(qy);
            if d < r && z < crown_h(kind, top, r, d) { return true; }
            let mut cast = |az: f64| {
                let (s, c) = sin_cos(az * D2R);
                let tc = qx * s + qy * c;
                let d2 = qx * qx + qy * qy - tc * tc;
                if d2 >= r * r { return; }
                let half = (r * r - d2).sqrt();
                let (t0, t1) = (max(tc - half, 0.0), tc + half);
                let mut m = 0.0f64;
                let mut see = |t: f64| {
                    if t <= 0.0 { return; }
                    let h = crown_h(kind, top, r, min(r, (x + t * s - o[0]).hypot(y + t * c - o[1])));
                    if h > z { m = max(m, (h - z) / t); }
                };
                for i in 0..24 { see(t0 + (t1 - t0) * f64::from(i) / 23.0); }
                see(tc);
                if m > 0.0 { put(near_bin(az), (m.atan() * R2D) as f32); }
            };
            if d < r {
                for a in 0..720 { cast(f64::from(a) * 0.5); }
                return false;
            }
            let (bc, half) = (qx.atan2(qy) * R2D, (r / d).asin() * R2D);
            cast(bc);
            let mut a = ((bc - half) * 2.0).floor() / 2.0;
            while a <= bc + half {
                cast(a);
                a += 0.5;
            }
        }
        Form::Field(fl) => {
            let is_in = dmin == 0.0 && inside(x, y, pts);
            if is_in && z < field_h(fl, x, y) { return true; }
            let mut cast0 = |az: f64| {
                let (s, c) = sin_cos(az * D2R);
                let mut m = 0.0f64;
                let mut see = |t: f64, h: f64| if t > 0.0 && h > z { m = max(m, (h - z) / t); };
                // the outline: a wall up to the roof's edge (a parapet's top)
                let mut ts: Vec<f64> = Vec::new();
                let mut j = pts.len() - 1;
                for i in 0..pts.len() {
                    let (ax, ay) = (pts[j][0] - x, pts[j][1] - y);
                    let (ex, ey) = (pts[i][0] - pts[j][0], pts[i][1] - pts[j][1]);
                    let den = s * ey - c * ex;
                    if den.abs() >= 1e-12 {
                        let t = (ax * ey - ay * ex) / den;
                        let u = (ax * c - ay * s) / den;
                        if t > 0.0 && (-1e-9..=1.0 + 1e-9).contains(&u) {
                            see(t, if let Field::Parapet { top, .. } = fl { *top } else { field_h(fl, x + t * s, y + t * c) });
                            ts.push(t);
                        }
                    }
                    j = i;
                }
                // a parapet's roof lies below its top, a butterfly's planes fall to the valley: nothing inside rises above the edges
                if !matches!(fl, Field::Parapet { .. } | Field::Butterfly { .. }) {
                    // the stretches of the ray over the footprint
                    ts.sort_by(f64::total_cmp);
                    ts.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
                    if is_in { ts.insert(0, 0.0); }
                    let over: Vec<(f64, f64)> = ts.windows(2).map(|w| (w[0], w[1]))
                        .filter(|&(a, b)| { let t = (a + b) / 2.0; inside(x + t * s, y + t * c, pts) }).collect();
                    let elev = |t: f64| (field_h(fl, x + t * s, y + t * c) - z) / t;
                    match *fl {
                        Field::Sawtooth { h, sa, ca, u0, u1, w, k } => {
                            // the tops of the vertical faces, where the roof steps down
                            let du = -(s * sa + c * ca);
                            if du.abs() > 1e-12 {
                                let up = -(x * sa + y * ca);
                                let mut q = u0 + w;
                                while q < u1 - 1e-9 {
                                    let t = (q - up) / du;
                                    if over.iter().any(|&(a, b)| t > a && t < b) { see(t, h + k * w); }
                                    q += w;
                                }
                            }
                        }
                        Field::Barrel { .. } => {
                            for &(a, b) in &over { m = max(m, hump_max(&elev, max(a, 1e-6), b)); }
                        }
                        Field::Cap { c: o, u, a, b, .. } => {
                            // the chord through the ellipse, in the frame where it is the unit circle
                            let (dx, dy) = (x - o[0], y - o[1]);
                            let (p0, p1) = ((dx * u[0] + dy * u[1]) / a, (-dx * u[1] + dy * u[0]) / b);
                            let (d0, d1) = ((s * u[0] + c * u[1]) / a, (-s * u[1] + c * u[0]) / b);
                            let (qa, qb, qc) = (d0 * d0 + d1 * d1, 2.0 * (p0 * d0 + p1 * d1), p0 * p0 + p1 * p1 - 1.0);
                            let disc = qb * qb - 4.0 * qa * qc;
                            if disc > 0.0 && qa > 0.0 {
                                let (t0, t1) = ((-qb - disc.sqrt()) / (2.0 * qa), (-qb + disc.sqrt()) / (2.0 * qa));
                                if t1 > 1e-6 { m = max(m, hump_max(&elev, max(t0, 1e-6), t1)); }
                            }
                        }
                        _ => {}
                    }
                }
                if m > 0.0 { put(near_bin(az), (m.atan() * R2D) as f32); }
            };
            // a cast on an odd degree opens a bin: the bin below takes one just short of it too, so each bin sees both its ends
            let mut cast = |az: f64| {
                cast0(az);
                if az == az.round() && (az as i64).rem_euclid(2) == 1 { cast0(az - 1e-7); }
            };
            // a cast through each end of a sawtooth's vertical faces, where its top meets the walls (as a roof's keys)
            if let Field::Sawtooth { sa, ca, u0, u1, w, .. } = *fl {
                let mut j = pts.len() - 1;
                for i in 0..pts.len() {
                    let (p, q) = (pts[j], pts[i]);
                    let (up, uq) = (-(p[0] * sa + p[1] * ca), -(q[0] * sa + q[1] * ca));
                    let mut s = u0 + w * (((min(up, uq) - u0) / w).floor() + 1.0);
                    while s < max(up, uq) && s < u1 - 1e-9 {
                        let f = (s - up) / (uq - up);
                        cast((p[0] + f * (q[0] - p[0]) - x).atan2(p[1] + f * (q[1] - p[1]) - y) * R2D);
                        s += w;
                    }
                    j = i;
                }
            }
            if is_in {
                for q in pts { cast((q[0] - x).atan2(q[1] - y) * R2D); }
                for a in 0..720 { cast(f64::from(a) * 0.5); }
                return false;
            }
            sweep(pts, x, y, &mut cast);
        }
        Form::Flat => {}
    }
    false
}

/// Casts at the bearings of a footprint's corners and every 0.5 deg across them. The footprint lies outside the point, so the
/// corners' bearings unwrap to a span of less than a full turn.
fn sweep(pts: &[PlanPoint], x: f64, y: f64, cast: &mut impl FnMut(f64)) {
    let b0 = (pts[0][0] - x).atan2(pts[0][1] - y) * R2D;
    let (mut prev, mut rel, mut lo, mut hi) = (b0, 0.0, 0.0, 0.0);
    for q in pts {
        let b = (q[0] - x).atan2(q[1] - y) * R2D;
        rel += wrap180(b - prev);
        prev = b;
        lo = min(lo, rel);
        hi = max(hi, rel);
        cast(b);
    }
    let mut a = ((b0 + lo) * 2.0).floor() / 2.0;
    while a <= b0 + hi {
        cast(a);
        a += 0.5;
    }
}

/// What footprint f casts on the near horizon of the point (x, y, z), each bin's elevation passed to put; true when the point
/// is under it (90° all round, left to the caller)
fn casts(f: &Footprint, x: f64, y: f64, z: f64, put: &mut impl FnMut(usize, f32)) -> bool {
    let dh = f.top - z;
    if dh <= 0.0 { return false; }
    let ox = max(max(f.b.x0 - x, 0.0), x - f.b.x1);
    let oy = max(max(f.b.y0 - y, 0.0), y - f.b.y1);
    let dmin = ox.hypot(oy);
    if dmin * (2.0 * D2R).tan() >= dh { return false; }
    if !matches!(f.form, Form::Flat) { return shaped_horizon(f, x, y, z, dmin, put); }
    let pts = &f.o.pts;
    if dmin == 0.0 && inside(x, y, pts) { return true; }   // under a roof or a crown
    sweep(pts, x, y, &mut |az: f64| {
        let (s, c) = sin_cos(az * D2R);   // as the compiled C++ takes them
        let t = ray_hit(x, y, s, c, pts);
        if t > 0.0 { put(near_bin(az), (dh.atan2(t) * R2D) as f32); }
    });
    false
}

fn horizon_of(x: f64, y: f64, z: f64, fp: &[Footprint]) -> [f32; NEAR_BINS] {
    let mut h = [0f32; NEAR_BINS];
    for f in fp {
        if casts(f, x, y, z, &mut |j, v| if h[j] < v { h[j] = v; }) { return [90.0; NEAR_BINS]; }
    }
    h
}

/// The near horizon of a point in two layers: solid objects (buildings, trees without transmission) and the crowns that pass
/// light, with at each azimuth the highest crown (`id`: its index in `layer`, the translucent crowns of fp)
struct Layers {
    solid: [f32; NEAR_BINS],
    tree: [f32; NEAR_BINS],
    id: [u16; NEAR_BINS],
}

fn horizon_layers(x: f64, y: f64, z: f64, fp: &[Footprint], layer: &[Option<u16>]) -> Layers {
    let mut l = Layers { solid: [0f32; NEAR_BINS], tree: [0f32; NEAR_BINS], id: [0u16; NEAR_BINS] };
    for (f, lay) in fp.iter().zip(layer) {
        let mut put = |j: usize, v: f32| match lay {
            None => { if l.solid[j] < v { l.solid[j] = v; } }
            Some(t) => { if l.tree[j] < v { l.tree[j] = v; l.id[j] = *t; } }
        };
        if casts(f, x, y, z, &mut put) { for j in 0..NEAR_BINS { put(j, 90.0); } }
    }
    l
}

/// The electrical effect of a partial shadow of the objects on a string of modules
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NearModel {
    /// the beam lost on the shaded share of the points
    Linear,
    /// bypass diodes per module substring: the inverter picks the string current, substrings that cannot carry it are bypassed;
    /// local: it stops at the first power maximum below the full string voltage, not at the highest one (`bypass_power`)
    Bypass { local: bool },
    /// no bypass diode conducts: the string current follows its most shaded substring
    String,
    /// linear plus a share of the difference to the string model
    Factor(f64),
}

/// Power of a string of substrings with bypass diodes, per substring at full light, from the current each substring can carry
/// (0-1). Taking the string current of the k-th strongest substring bypasses the weaker ones, so the k strongest give k times
/// that current: a stepped power curve over the string voltage, with a maximum on each step. The tracker takes the highest
/// maximum; with `local` it starts at the full string voltage (all substrings carrying current) and moves to lower voltage only
/// while the power rises, as a perturb and observe tracker does, so it can stop at a lower maximum (Kumar et al. 2023).
pub fn bypass_power(b: &mut [f64], local: bool) -> f64 {
    b.sort_by(|x, y| y.partial_cmp(x).unwrap_or(std::cmp::Ordering::Equal));
    let p = |i: usize| b[i] * (i + 1) as f64;
    let best = if local && !b.is_empty() {
        let mut i = b.len() - 1;
        while i > 0 && p(i - 1) > p(i) { i -= 1; }
        p(i)
    } else {
        b.iter().enumerate().fold(0.0f64, |best, (i, &x)| best.max(x * (i + 1) as f64))
    };
    best / b.len() as f64
}

/// The tables of a set of points for the electrical model: of each table its strings, of each string its substrings (blocks
/// behind one bypass diode) with the points on each (a block without a point of its own takes the nearest), and the points
/// on each string
#[derive(Debug, Clone, Default)]
pub struct StringLayout {
    pub tables: Vec<TableStrings>,
    /// the table (index in `tables`) of each point
    pub table_of: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct TableStrings {
    pub blocks: Vec<Vec<Vec<u32>>>,
    pub points: Vec<Vec<u32>>,
    /// its modules over those of a full table, so a short table on a roof weighs what it carries
    pub weight: f64,
}

/// Elevation (deg) of the highest object edge above a point's horizontal at each NEAR_BINS azimuth: the largest over rays
/// every 0.5 deg within 1 deg of it and to the objects' corners (and a roof's ridge ends). Inside a footprint: 90 deg (under
/// a pitched roof or a shaped crown only below it). Objects below 2 deg are left out.
pub fn near_horizon(x: f64, y: f64, z: f64, obstacles: &[Obstacle]) -> [f32; NEAR_BINS] { horizon_of(x, y, z, &footprints(obstacles)) }

/// Near horizons of a non-empty set of points: the share that sees the sun behind an object, and the sky left in view by
/// the objects and the terrain horizon `far` (empty for none), averaged over up to 48 points. With crowns that pass light
/// (leaf transmission by month) or an electrical model of the strings, the light the points get comes from a table by sun
/// position (2 deg of azimuth, 1 deg of elevation) and month, filled as the sun reaches each cell.
#[derive(Debug, Clone)]
pub struct NearShading {
    pts: Vec<ShadePoint>,
    /// near horizon of point k at h[k * NEAR_BINS + j]
    h: Vec<f32>,
    sorted: Vec<Vec<f32>>,
    sky: SkyCells,
    /// with translucent crowns: the solid layer, the crown layer and its crown at each point and azimuth, and the
    /// transmission of each crown by month
    solid: Vec<f32>,
    tree: Vec<f32>,
    tree_id: Vec<u16>,
    trans: Vec<[f64; 12]>,
    strings: Option<(StringLayout, NearModel)>,
    /// light by (month, azimuth bin), then by elevation degree, each row made when the sun first reaches it; empty: the share
    /// behind the objects from `sorted`
    memo: Vec<OnceLock<Vec<OnceLock<f32>>>>,
    months: usize,
}

impl NearShading {
    pub fn new(pts: Vec<ShadePoint>, obstacles: &[Obstacle], far: &[f64]) -> NearShading { Self::with_options(pts, obstacles, far, &[], None) }

    /// transmission: per object, empty for a solid one or 12 monthly shares of the beam its crown passes; strings: the
    /// points' tables and the electrical model
    pub fn with_options(pts: Vec<ShadePoint>, obstacles: &[Obstacle], far: &[f64], transmission: &[Vec<f64>],
                        strings: Option<(StringLayout, NearModel)>) -> NearShading {
        let n = pts.len();
        let mut h = vec![0f32; n * NEAR_BINS];
        let fp = footprints(obstacles);
        // the translucent crowns among the footprints, numbered
        let mut trans: Vec<[f64; 12]> = Vec::new();
        let layer: Vec<Option<u16>> = obstacles.iter().enumerate().filter(|(_, o)| o.pts.len() >= 3 && o.height > 0.0).map(|(k, _)| {
            let t = transmission.get(k).filter(|t| t.len() == 12 && t.iter().any(|&x| x > 0.0))?;
            if trans.len() >= u16::MAX as usize { return None; }
            let mut m = [0.0; 12];
            m.copy_from_slice(t);
            trans.push(m);
            Some((trans.len() - 1) as u16)
        }).collect();
        let layered = !trans.is_empty();
        let (mut solid, mut tree, mut tree_id) = if layered { (vec![0f32; n * NEAR_BINS], vec![0f32; n * NEAR_BINS], vec![0u16; n * NEAR_BINS]) } else { (vec![], vec![], vec![]) };
        const CHUNK: usize = 256;
        let threads = std::thread::available_parallelism().map_or(1, |x| x.get());
        let per = n.div_ceil(CHUNK).div_ceil(threads).max(1) * CHUNK;
        std::thread::scope(|sc| {
            if !layered {
                for (c, out) in h.chunks_mut(per * NEAR_BINS).enumerate() {
                    let (pts, fp) = (&pts, &fp);
                    sc.spawn(move || {
                        for (r, dst) in out.chunks_mut(NEAR_BINS).enumerate() {
                            let p = pts[c * per + r];
                            dst.copy_from_slice(&horizon_of(p.x, p.y, p.z, fp));
                        }
                    });
                }
            } else {
                let parts = solid.chunks_mut(per * NEAR_BINS).zip(tree.chunks_mut(per * NEAR_BINS)).zip(tree_id.chunks_mut(per * NEAR_BINS));
                for (c, ((so, tr), id)) in parts.enumerate() {
                    let (pts, fp, layer) = (&pts, &fp, &layer);
                    sc.spawn(move || {
                        for r in 0..so.len() / NEAR_BINS {
                            let p = pts[c * per + r];
                            let l = horizon_layers(p.x, p.y, p.z, fp, layer);
                            so[r * NEAR_BINS..(r + 1) * NEAR_BINS].copy_from_slice(&l.solid);
                            tr[r * NEAR_BINS..(r + 1) * NEAR_BINS].copy_from_slice(&l.tree);
                            id[r * NEAR_BINS..(r + 1) * NEAR_BINS].copy_from_slice(&l.id);
                        }
                    });
                }
            }
        });
        if layered { for q in 0..h.len() { h[q] = solid[q].max(tree[q]); } }   // the highest edge of either layer
        let mut sorted = vec![vec![0f32; n]; NEAR_BINS];
        for (j, s) in sorted.iter_mut().enumerate() {
            for k in 0..n { s[k] = h[k * NEAR_BINS + j]; }
            s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        }
        // Sky cells over the objects and the terrain, averaged over up to 48 points spread through the set; a crown that
        // passes light leaves its mean transmission of the cells behind it
        let m = n.min(48);
        let mut far_at = vec![0.0; NEAR_BINS];
        if !far.is_empty() { for j in 0..NEAR_BINS { far_at[j] = horizon_at(far, 2.0 * j as f64); } }
        let mut sky = SkyCells::default();
        let mut prof = vec![0.0; NEAR_BINS];
        let t_mean: Vec<f64> = trans.iter().map(|t| t.iter().sum::<f64>() / 12.0).collect();
        for i in 0..m {
            let k = i * n / m;
            let hk = &h[k * NEAR_BINS..(k + 1) * NEAR_BINS];
            for j in 0..NEAR_BINS { prof[j] = max(f64::from(hk[j]), far_at[j]); }
            let mut c = sky_cells(&prof);
            if layered {
                for j in 0..NEAR_BINS { prof[j] = max(f64::from(solid[k * NEAR_BINS + j]), far_at[j]); }
                let below = sky_cells(&prof);   // the sky above the solid layer and the terrain
                for jj in 0..c.band.len() {
                    let j = (jj * NEAR_BINS / c.band.len()).min(NEAR_BINS - 1);
                    let t = if tree[k * NEAR_BINS + j] > 0.0 { t_mean[tree_id[k * NEAR_BINS + j] as usize] } else { 0.0 };
                    c.band[jj] += t * (below.band[jj] - c.band[jj]);
                    for e in 0..90 { let q = jj * 90 + e; c.sky[q] += t * (below.sky[q] - c.sky[q]); }
                }
            }
            if sky.sky.is_empty() { sky = SkyCells { sky: vec![0.0; c.sky.len()], band: vec![0.0; c.band.len()] }; }
            for k in 0..c.sky.len() { sky.sky[k] += c.sky[k] / m as f64; }
            for k in 0..c.band.len() { sky.band[k] += c.band[k] / m as f64; }
        }
        let months = if trans.iter().any(|t| t.iter().any(|&x| x != t[0])) { 12 } else { 1 };
        let elec = strings.as_ref().is_some_and(|s| s.1 != NearModel::Linear && !s.0.tables.is_empty());
        let memo = if layered || elec { (0..months * NEAR_BINS).map(|_| OnceLock::new()).collect() } else { Vec::new() };
        NearShading { pts, h, sorted, sky, solid, tree, tree_id, trans, strings: if elec { strings } else { None }, memo, months }
    }
    pub fn points(&self) -> &[ShadePoint] { &self.pts }
    pub fn horizon(&self, k: usize) -> &[f32] { &self.h[k * NEAR_BINS..(k + 1) * NEAR_BINS] }
    /// Share of the points with the sun (azimuth from north, elevation, deg) behind an object
    pub fn shaded(&self, azimuth: f64, elevation: f64) -> f64 {
        let v = &self.sorted[near_bin(azimuth)];
        let e = elevation as f32;
        (v.len() - v.partition_point(|&x| !(e < x))) as f64 / v.len() as f64
    }
    pub fn sky(&self) -> &SkyCells { &self.sky }
    /// The elevations of all points at near horizon azimuth j, in ascending order
    pub fn sorted(&self, j: usize) -> &[f32] { &self.sorted[j] }

    /// Share of the beam the points turn into power with the sun at (azimuth, elevation) in a local month (0-11): 1 minus the
    /// share behind an object, or with translucent crowns and the electrical model as the table by sun position gives it
    pub fn lit(&self, azimuth: f64, elevation: f64, month: usize) -> f64 {
        if self.memo.is_empty() { return 1.0 - self.shaded(azimuth, elevation); }
        // linear between the cells, which hold the light at the middle of each degree of elevation
        let (j, m) = (near_bin(azimuth), if self.months > 1 { month.min(11) } else { 0 });
        let x = (elevation - 0.5).clamp(0.0, 89.0);
        let (e0, f) = (x.floor() as usize, x - x.floor());
        let row = self.memo[m * NEAR_BINS + j].get_or_init(|| (0..90).map(|_| OnceLock::new()).collect());
        let cell = |e: usize| f64::from(*row[e].get_or_init(|| self.lit_cell(j, e as f32 + 0.5, m) as f32));
        if f > 0.0 { (1.0 - f) * cell(e0) + f * cell(e0 + 1) } else { cell(e0) }
    }

    /// The beam each point gets (0-1) with the sun at azimuth bin j and elevation e
    fn point_light(&self, j: usize, e: f32, m: usize) -> Vec<f64> {
        (0..self.pts.len()).map(|k| {
            let q = k * NEAR_BINS + j;
            if self.solid.is_empty() { return if e < self.h[q] { 0.0 } else { 1.0 }; }
            if e < self.solid[q] { 0.0 } else if e < self.tree[q] { self.trans[self.tree_id[q] as usize][m] } else { 1.0 }
        }).collect()
    }

    fn lit_cell(&self, j: usize, e: f32, m: usize) -> f64 {
        let l = self.point_light(j, e, m);
        let Some((lay, model)) = &self.strings else { return l.iter().sum::<f64>() / l.len() as f64 };
        // only the tables with a point short of the full beam need their strings worked out
        let mut touched = vec![false; lay.tables.len()];
        for (k, &x) in l.iter().enumerate() {
            if x < 1.0 { if let Some(t) = lay.table_of.get(k) { if let Some(f) = touched.get_mut(*t as usize) { *f = true; } } }
        }
        // each table weighted by its modules (full tables 1, so a layout of full tables takes the plain mean)
        let mut total = lay.tables.iter().zip(&touched).filter(|x| !*x.1).fold(0.0, |s, x| s + x.0.weight);
        for (table, _) in lay.tables.iter().zip(&touched).filter(|x| *x.1) {
            let mut t = 0.0;
            for (string, own) in table.blocks.iter().zip(&table.points) {
                // each substring carries the current of its most shaded point
                let mut b: Vec<f64> = string.iter().map(|blk| blk.iter().fold(1.0f64, |a, &k| a.min(l[k as usize]))).collect();
                let worst = b.iter().fold(1.0f64, |a, &x| a.min(x));
                t += match model {
                    NearModel::String => worst,
                    NearModel::Bypass { local } => bypass_power(&mut b, *local),
                    NearModel::Factor(f) => {
                        let lin = if own.is_empty() { b.iter().sum::<f64>() / b.len() as f64 } else { own.iter().map(|&k| l[k as usize]).sum::<f64>() / own.len() as f64 };
                        lin + f * (worst - lin)
                    }
                    NearModel::Linear => b.iter().sum::<f64>() / b.len() as f64,
                };
            }
            total += table.weight * (t / table.blocks.len().max(1) as f64);
        }
        total / lay.tables.iter().fold(0.0, |s, x| s + x.weight)
    }

    /// With translucent crowns: the solid layer, the crown layer and its crowns' mean transmission at point k
    pub fn crown_layers(&self, k: usize) -> Option<(&[f32], &[f32], Vec<f64>)> {
        if self.solid.is_empty() { return None; }
        let r = k * NEAR_BINS..(k + 1) * NEAR_BINS;
        let t = self.tree_id[r.clone()].iter().map(|&i| self.trans[i as usize].iter().sum::<f64>() / 12.0).collect();
        Some((&self.solid[r.clone()], &self.tree[r], t))
    }
}

/// One orientation of the array: tilt and azimuth (east_west: half the tables face azimuth + 180; own_tilt: the tilt of its
/// areas, not the project's), its share of the modules, its tables and their near shading
#[derive(Debug, Clone)]
pub struct ArrayGroup {
    pub tilt: f64,
    pub azimuth: f64,
    pub east_west: bool,
    pub own_tilt: bool,
    pub share: f64,
    /// one plane of tables: the hourly model runs without row shading
    pub canopy: bool,
    pub tables: Vec<i32>,
    /// None without objects
    pub near: Option<Arc<NearShading>>,
    /// a canopy's width up its plane (m), from its tables or its areas
    pub canopy_width: Option<f64>,
    /// ground slope of its areas (deg) and the azimuth it falls towards (None: the PV parameters')
    pub slope: Option<[f64; 2]>,
    /// with edge rows: the shares of its tables with no table in front of them and with none behind them (None: from the
    /// number of rows of the PV parameters)
    pub edge: Option<[f64; 2]>,
}

impl ArrayGroup {
    pub fn new(tilt: f64, azimuth: f64) -> ArrayGroup {
        ArrayGroup { tilt, azimuth, east_west: false, own_tilt: false, share: 1.0, canopy: false, tables: vec![], near: None, canopy_width: None, slope: None, edge: None }
    }

    /// Shares of the tables at the front and at the back edge of the array: as the layout's tables stand, or one row of
    /// row_count at each edge; none for east-west pairs and canopies
    pub fn edge_share(&self, pv: &crate::model::PVParams) -> [f64; 2] {
        if !pv.edge_rows || self.east_west || self.canopy { return [0.0, 0.0]; }
        if let Some(e) = self.edge { return e; }
        if pv.row_count >= 1.0 { let w = 1.0 / pv.row_count.floor(); [w, w] } else { [0.0, 0.0] }
    }
}

/// Shares of the tables with no table in front of them and with none behind them. Across the rows the tables face the
/// azimuth (fixed) or lie across the axis (trackers, whose front turns from east to west over the day, so both shares are
/// their mean). A table counts as covered when another stands 0.25 to 1.5 pitches ahead of it (behind it) with centres less
/// than half a table apart along the row.
fn edge_shares(tables: &[[PlanPoint; 4]], ids: &[i32], facing: f64, pitch: f64, tracker: bool) -> [f64; 2] {
    let (sf, cf) = sin_cos(facing * D2R);
    let pos: Vec<[f64; 3]> = ids.iter().map(|&t| {
        let c = &tables[t as usize];
        let (x, y) = ((c[0][0] + c[1][0] + c[2][0] + c[3][0]) / 4.0, (c[0][1] + c[1][1] + c[2][1] + c[3][1]) / 4.0);
        [x * cf - y * sf, x * sf + y * cf, max(0.1, (c[1][0] - c[0][0]).hypot(c[1][1] - c[0][1]))]   // along, across (ahead), length
    }).collect();
    if pos.is_empty() || !(pitch > 0.0) { return [0.0, 0.0]; }
    let cell = pos.iter().fold(0.0, |m, q| max(m, q[2]));
    let key = |q: &[f64; 3]| ((q[0] / cell).floor() as i64, (q[1] / pitch).floor() as i64);
    let mut grid: std::collections::HashMap<(i64, i64), Vec<usize>> = std::collections::HashMap::new();
    for (i, q) in pos.iter().enumerate() { grid.entry(key(q)).or_default().push(i); }
    let covered = |i: usize, dir: f64| {
        let q = pos[i];
        let (ku, kv) = key(&q);
        for du in -1..=1 {
            for dv in -2..=2 {
                let Some(v) = grid.get(&(ku + du, kv + dv)) else { continue };
                for &j in v {
                    let d = (pos[j][1] - q[1]) * dir;
                    if d > 0.25 * pitch && d < 1.5 * pitch && (pos[j][0] - q[0]).abs() < 0.5 * q[2] { return true; }
                }
            }
        }
        false
    };
    let n = pos.len() as f64;
    let front = (0..pos.len()).filter(|&i| !covered(i, 1.0)).count() as f64 / n;
    let back = (0..pos.len()).filter(|&i| !covered(i, -1.0)).count() as f64 / n;
    if tracker { let m = (front + back) / 2.0; [m, m] } else { [front, back] }
}

/// Points along and down a table at spacing s, at least one each way
fn grid(c: &[PlanPoint; 4], s: f64) -> [usize; 2] {
    [(((c[1][0] - c[0][0]).hypot(c[1][1] - c[0][1]) / s).round() as i64).max(1) as usize,
     (((c[3][0] - c[0][0]).hypot(c[3][1] - c[0][1]) / s).round() as i64).max(1) as usize]
}

/// Table centre height of an area above its surface: its own, else the PV parameters'
fn table_height(a: &LayoutArea, pv: &PVParams) -> f64 { if a.h0.is_finite() { a.h0 } else { pv.mount_height } }

/// The ground of a sloped area under fixed tables as [cx, cy, gx, gy]: its height at (x, y) is gx (x - cx) + gy (y - cy) from
/// the mean of its corners, falling by its slope towards its slope azimuth (else the way its tables face), as the layout map
/// raises the tables. None on level ground and under trackers.
fn ground_fall(a: &LayoutArea, pv: &PVParams) -> Option<[f64; 4]> {
    let sloped = pv.mount != "tracker" && a.slope > 0.0 && !a.pts.is_empty();
    if !sloped { return None; }
    let n = a.pts.len() as f64;
    let (cx, cy) = a.pts.iter().fold((0.0, 0.0), |s, q| (s.0 + q[0], s.1 + q[1]));
    let down = if a.slope_azimuth.is_finite() { a.slope_azimuth } else if a.azimuth.is_finite() { a.azimuth } else { pv.azimuth };
    let (sd, cd) = (down * D2R).sin_cos();
    let t = (a.slope * D2R).tan();
    Some([cx / n, cy / n, -t * sd, -t * cd])
}

/// Work of one cast at an object in corners of a flat one: a roof also looks where each two of its planes meet (against its
/// whole outline when that is not convex), a shaped crown samples its chord at 25 points
fn cast_cost(o: &Obstacle) -> usize {
    let n = o.pts.len();
    match o.shape {
        Shape::Flat => n,
        Shape::Roof { kind, .. } => n + match kind { Roof::Shed => 0, Roof::Gable => 1, Roof::Hip => 6 } * if convex(&o.pts) { 2 } else { n },
        Shape::Crown { .. } => 25,
        Shape::Shaped { kind, width, .. } => n + match kind {
            Shaped::Parapet | Shaped::Butterfly => 0,
            Shaped::Mansard => 28 * if convex(&o.pts) { 2 } else { n },
            Shaped::Gambrel | Shaped::Pyramid => 6 * if convex(&o.pts) { 2 } else { n },
            Shaped::Sawtooth => { let b = bounds(&o.pts); ((b.x1 - b.x0).hypot(b.y1 - b.y0) / max(width, 1.0)) as usize + n }
            Shaped::Barrel | Shaped::Cone | Shaped::Dome => 100 + n,
        },
    }
}

/// The bits of every number that sets the orientations and near shading, each list preceded by its length, so keys are equal
/// only for equal inputs (a hash would let a forged project match another's layout)
fn layout_key(p: &Project) -> Vec<u64> {
    let (pv, l) = (&p.pv, &p.layout);
    let mut k: Vec<u64> = Vec::new();
    let num = |k: &mut Vec<u64>, v: f64| k.push(v.to_bits());
    let text = |k: &mut Vec<u64>, s: &str| { k.push(s.len() as u64); k.extend(s.bytes().map(u64::from)); };
    let pts = |k: &mut Vec<u64>, v: &[PlanPoint]| { k.push(v.len() as u64); for q in v { k.push(q[0].to_bits()); k.push(q[1].to_bits()); } };
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    text(&mut k, &pv.mount);
    for v in [pv.tilt, pv.azimuth, pv.mount_height, pv.row_width, flag(pv.near_shading)] { num(&mut k, v); }
    for v in [flag(pv.edge_rows), pv.gcr, pv.tracker_axis_azimuth] { num(&mut k, v); }
    text(&mut k, &pv.horizon_beam);
    k.push(pv.horizon.len() as u64);
    for &x in &pv.horizon { num(&mut k, x); }
    k.push(l.areas.len() as u64);
    for a in &l.areas {
        pts(&mut k, &a.pts);
        for v in [a.base, a.tilt, a.azimuth, flag(a.east_west), flag(a.canopy), a.slope, a.slope_azimuth, a.h0] { num(&mut k, v); }
    }
    k.push(l.obstacles.len() as u64);
    for o in &l.obstacles {
        pts(&mut k, &o.pts);
        num(&mut k, o.height);
        match o.shape {
            Shape::Flat => k.push(0),
            Shape::Roof { kind, pitch, ridge_az } => { k.push(1 + kind as u64); num(&mut k, pitch); num(&mut k, ridge_az); }
            Shape::Crown { kind, center, r } => { k.push(4 + kind as u64); for v in [center[0], center[1], r] { num(&mut k, v); } }
            Shape::Shaped { kind, pitch, pitch2, rise, width, az } => { k.push(10 + kind as u64); for v in [pitch, pitch2, rise, width, az] { num(&mut k, v); } }
        }
    }
    k.push(l.transmission.len() as u64);
    for t in &l.transmission { k.push(t.len() as u64); for &x in t { num(&mut k, x); } }
    text(&mut k, &pv.near_model);
    for v in [pv.near_factor, f64::from(pv.modules_along), f64::from(pv.modules_up), flag(pv.portrait), f64::from(pv.bypass_blocks), flag(pv.mppt_local)] { num(&mut k, v); }
    k.push(l.tables.len() as u64);
    for t in &l.tables { for q in t { num(&mut k, q[0]); num(&mut k, q[1]); } }
    k.push(l.table_area.len() as u64);
    for &a in &l.table_area { num(&mut k, f64::from(a)); }
    k.push(l.table_modules.len() as u64);
    for &m in &l.table_modules { num(&mut k, f64::from(m)); }
    k
}

/// The strings of one table whose points start at `first`, n[0] along by n[1] up the slant (along outer): one string per
/// module up the table along the row, the substrings of a module side by side along it in portrait and stacked up it in
/// landscape (three per module), or the typed number of bypass-diode blocks up the table. A substring without a point of its
/// own takes the point nearest its centre.
/// `along`: the modules along this table. `budget`: the most substrings the table may have, so the whole layout keeps a
/// bounded number of them.
fn table_strings(n: [usize; 2], first: usize, pv: &crate::model::PVParams, along: i32, budget: usize) -> TableStrings {
    let up = pv.modules_up.max(1) as usize;
    let bu = if pv.bypass_blocks > 0 { pv.bypass_blocks as usize } else { up * if pv.portrait { 1 } else { 3 } };
    let bu = bu.min(budget.max(1));
    let strings = up.min(bu);
    let ba = (along.max(1) as usize * if pv.portrait { 3 } else { 1 }).min(300).min((budget / bu).max(1));
    let mut blk = vec![vec![Vec::<u32>::new(); ba]; bu];
    let mut points = vec![Vec::new(); strings];
    let at = |i: usize, j: usize| (first + i * n[1] + j) as u32;
    for i in 0..n[0] {
        for j in 0..n[1] {
            let (u, v) = ((i as f64 + 0.5) / n[0] as f64, (j as f64 + 0.5) / n[1] as f64);
            let r = ((v * bu as f64) as usize).min(bu - 1);
            blk[r][((u * ba as f64) as usize).min(ba - 1)].push(at(i, j));
            points[r * strings / bu].push(at(i, j));
        }
    }
    for (r, row) in blk.iter_mut().enumerate() {
        for (c, b) in row.iter_mut().enumerate() {
            if b.is_empty() {
                let (u, v) = ((c as f64 + 0.5) / ba as f64, (r as f64 + 0.5) / bu as f64);
                b.push(at(((u * n[0] as f64) as usize).min(n[0] - 1), ((v * n[1] as f64) as usize).min(n[1] - 1)));
            }
        }
    }
    let mut blocks = vec![Vec::new(); strings];
    for (r, row) in blk.into_iter().enumerate() { blocks[r * strings / bu].extend(row); }
    TableStrings { blocks, points, weight: f64::from(along.max(1)) / f64::from(pv.modules_along.max(along.max(1))) }
}

fn build_groups(p: &Project) -> Result<Vec<ArrayGroup>, Error> {
    let (pv, l) = (&p.pv, &p.layout);
    let fixed = pv.mount != "tracker";
    let mut groups: Vec<ArrayGroup> = Vec::new();
    let group_for = |groups: &mut Vec<ArrayGroup>, a: i32| -> usize {
        let mut g = ArrayGroup { share: 0.0, ..ArrayGroup::new(pv.tilt, pv.azimuth) };
        if a >= 0 && fixed {
            let ar = &l.areas[a as usize];
            if ar.tilt.is_finite() { g.tilt = ar.tilt; g.own_tilt = true; }
            if ar.azimuth.is_finite() { g.azimuth = ar.azimuth; }
            g.east_west = ar.east_west;
            g.canopy = ar.canopy && !ar.east_west;
            if ar.slope > 0.0 { g.slope = Some([ar.slope, ar.slope_azimuth]); }
        }
        let same = |x: &ArrayGroup| x.slope.map(|s| [s[0].to_bits(), s[1].to_bits()]) == g.slope.map(|s| [s[0].to_bits(), s[1].to_bits()]);
        if let Some(k) = groups.iter().position(|x| x.tilt == g.tilt && x.azimuth == g.azimuth && x.east_west == g.east_west && x.canopy == g.canopy && same(x)) {
            return k;
        }
        groups.push(g);
        groups.len() - 1
    };
    let area_group: Vec<usize> = (0..l.areas.len()).map(|a| group_for(&mut groups, a as i32)).collect();
    // The area of each table as the layout map filled it, or else the first area that holds its centre
    let mut table_area = l.table_area.clone();
    if table_area.len() != l.tables.len() {
        let bx: Vec<Bounds> = l.areas.iter().map(|a| bounds(&a.pts)).collect();
        table_area = vec![-1; l.tables.len()];
        for (t, c) in l.tables.iter().enumerate() {
            let cx = (c[0][0] + c[1][0] + c[2][0] + c[3][0]) / 4.0;
            let cy = (c[0][1] + c[1][1] + c[2][1] + c[3][1]) / 4.0;
            for a in 0..l.areas.len() {
                if table_area[t] >= 0 { break; }
                let b = bx[a];
                if cx >= b.x0 && cx <= b.x1 && cy >= b.y0 && cy <= b.y1 && inside(cx, cy, &l.areas[a].pts) { table_area[t] = a as i32; }
            }
        }
    }
    for t in 0..l.tables.len() {
        let g = if table_area[t] >= 0 { area_group[table_area[t] as usize] } else { group_for(&mut groups, -1) };
        groups[g].tables.push(t as i32);
    }
    if groups.is_empty() { group_for(&mut groups, -1); }
    // The width of each canopy up its plane: the extent of its tables (or of its areas) across the way they face
    for (gi, g) in groups.iter_mut().enumerate() {
        if !g.canopy { continue; }
        let (sf, cf) = sin_cos(g.azimuth * D2R);
        let ahead = |q: &PlanPoint| q[0] * sf + q[1] * cf;
        let pts: Vec<PlanPoint> = if g.tables.is_empty() {
            l.areas.iter().enumerate().filter(|(a, _)| area_group[*a] == gi).flat_map(|(_, a)| a.pts.clone()).collect()
        } else {
            g.tables.iter().flat_map(|&t| l.tables[t as usize].to_vec()).collect()
        };
        if pts.is_empty() { continue; }
        let (lo, hi) = pts.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| (min(lo, ahead(q)), max(hi, ahead(q))));
        let c = (g.tilt * D2R).cos();
        if hi > lo && c > 0.05 { g.canopy_width = Some((hi - lo) / c); }
    }
    if pv.edge_rows && !l.tables.is_empty() && pv.gcr > 0.0 {
        let pitch = pv.row_width / pv.gcr;   // across the rows on the plan
        for g in &mut groups {
            if g.tables.is_empty() || g.east_west || g.canopy { continue; }
            let facing = if fixed { g.azimuth } else { pv.tracker_axis_azimuth + 90.0 };
            g.edge = Some(edge_shares(&l.tables, &g.tables, facing, pitch, !fixed));
        }
    }
    if !l.tables.is_empty() && l.table_modules.len() == l.tables.len() {
        // shorter tables: each group's share of the modules
        let mods = |ts: &[i32]| ts.iter().map(|&t| f64::from(l.table_modules[t as usize].max(0))).sum::<f64>();
        let total = l.table_modules.iter().map(|&m| f64::from(m.max(0))).sum::<f64>();
        for g in &mut groups { g.share = if total > 0.0 { mods(&g.tables) / total } else { g.tables.len() as f64 / l.tables.len() as f64 }; }
    } else if !l.tables.is_empty() {
        for g in &mut groups { g.share = g.tables.len() as f64 / l.tables.len() as f64; }
    } else {
        let mut area = vec![0.0; groups.len()];
        for a in 0..l.areas.len() { area[area_group[a]] += plan_area(&l.areas[a].pts); }
        let total = area.iter().fold(0.0, |s, x| s + x);
        let n = groups.len() as f64;
        for (g, x) in groups.iter_mut().zip(&area) { g.share = if total > 0.0 { x / total } else { 1.0 / n }; }
    }

    if pv.near_shading && !l.obstacles.is_empty() {
        let mut pts: Vec<Vec<ShadePoint>> = vec![Vec::new(); groups.len()];
        let model = match pv.near_model.as_str() {
            "bypass" => NearModel::Bypass { local: pv.mppt_local },
            "string" => NearModel::String,
            "factor" => NearModel::Factor(pv.near_factor.clamp(0.0, 1.0)),
            _ => NearModel::Linear,
        };
        let mut lays: Vec<StringLayout> = vec![StringLayout::default(); groups.len()];
        let falls: Vec<Option<[f64; 4]>> = l.areas.iter().map(|a| ground_fall(a, pv)).collect();
        if !l.tables.is_empty() {
            // Points spread over each table, up the slant from its upper edge [0]-[1] towards the lower edge [3]-[2], at a
            // spacing for about 20 000 points; at least one per table, so many tables raise the spacing until the count fits
            let plan = l.tables.iter().fold(0.0, |s, c| s + plan_area(c));
            let count = |s: f64| l.tables.iter().map(|c| { let g = grid(c, s); g[0] * g[1] }).sum::<usize>();
            let mut s = max(1.0, (plan / 20000.0).sqrt());
            while count(s) > 22000 && s < 2e5 { s *= 1.25; }   // thin tables have little plan area; past 200 km each gets one point
            for ((g, gp), lay) in groups.iter().zip(pts.iter_mut()).zip(lays.iter_mut()) {
                for &t in &g.tables {
                    let c = &l.tables[t as usize];
                    let n = grid(c, s);
                    if model != NearModel::Linear {
                        lay.table_of.resize(gp.len(), u32::MAX);
                        lay.table_of.extend(std::iter::repeat_n(lay.tables.len() as u32, n[0] * n[1]));
                        let along = l.table_modules.get(t as usize).map_or(pv.modules_along, |&m| m.min(pv.modules_along));
                        lay.tables.push(table_strings(n, gp.len(), pv, along, 2_000_000 / l.tables.len().max(1)));
                    }
                    let (ax, ay, dx, dy) = (c[1][0] - c[0][0], c[1][1] - c[0][1], c[3][0] - c[0][0], c[3][1] - c[0][1]);
                    let ta = table_area[t as usize];
                    let (ar, fall) = if ta >= 0 { (Some(&l.areas[ta as usize]), falls[ta as usize]) } else { (None, None) };
                    let base = match ar { Some(a) => a.base + table_height(a, pv), None => pv.mount_height };
                    // a table is rigid: it stands on the ground at its centre, as the 3D view draws it, and tilts from there
                    let (tx, ty) = ((c[0][0] + c[1][0] + c[2][0] + c[3][0]) / 4.0, (c[0][1] + c[1][1] + c[2][1] + c[3][1]) / 4.0);
                    // a canopy (a carport, a roof face) is one plane at its tilt through the area's centre, as scene.js draws it:
                    // each row lower by its way along the facing azimuth from the centre times tan(tilt), whatever the ground
                    // slope (capped at 45 deg on a roof face), not every row at the centre height
                    let canopy = ar.filter(|_| g.canopy).map(|a| {
                        let m = a.pts.iter().fold([0.0, 0.0], |s, q| [s[0] + q[0], s[1] + q[1]]).map(|s| s / a.pts.len() as f64);
                        let (sa, ca) = (g.azimuth * D2R).sin_cos();
                        (m, sa, ca, (g.tilt * D2R).tan())
                    });
                    let drop = |x: f64, y: f64| canopy.map_or(0.0, |(m, sa, ca, k)| ((x - m[0]) * sa + (y - m[1]) * ca) * k);
                    let base = if canopy.is_some() { base - drop(tx, ty) } else { base + fall.map_or(0.0, |f| f[2] * (tx - f[0]) + f[3] * (ty - f[1])) };
                    // what a point stands on: the ground or roof of its area, under a canopy its plane moved down by the table height
                    let surface = |x: f64, y: f64| match ar {
                        Some(a) if canopy.is_some() => a.base - drop(x, y),
                        Some(a) => a.base + fall.map_or(0.0, |f| f[2] * (x - f[0]) + f[3] * (y - f[1])),
                        None => 0.0,
                    };
                    let rise = if fixed { pv.row_width * (g.tilt * D2R).sin() } else { 0.0 };
                    for i in 0..n[0] {
                        for j in 0..n[1] {
                            let (u, v) = ((i as f64 + 0.5) / n[0] as f64, (j as f64 + 0.5) / n[1] as f64);
                            let (x, y) = (c[0][0] + u * ax + v * dx, c[0][1] + u * ay + v * dy);
                            // the low edge of a low table stays above the roof or ground it stands on, not inside the building
                            gp.push(ShadePoint { x, y, z: max(base + (0.5 - v) * rise, surface(x, y) + 0.05), table: t });
                        }
                    }
                }
            }
        } else {
            // No tables: a grid over the areas at the table centre height
            let total = l.areas.iter().fold(0.0, |s, a| s + plan_area(&a.pts));
            let s0 = max(1.0, (total / 5000.0).sqrt());
            for (a, ar) in l.areas.iter().enumerate() {
                let b = bounds(&ar.pts);
                let s = max(s0, ((b.x1 - b.x0) * (b.y1 - b.y0) / 20000.0).sqrt());   // at most about 20 000 tries per area
                let z0 = ar.base + table_height(ar, pv);
                let fall = falls[a];
                let z = |x: f64, y: f64| if let Some(f) = fall { z0 + f[2] * (x - f[0]) + f[3] * (y - f[1]) } else { z0 };
                let gp = &mut pts[area_group[a]];
                let before = gp.len();
                let mut y = b.y0 + s / 2.0;
                while y < b.y1 {
                    let mut x = b.x0 + s / 2.0;
                    while x < b.x1 {
                        if inside(x, y, &ar.pts) { gp.push(ShadePoint { x, y, z: z(x, y), table: -1 }); }
                        x += s;
                    }
                    y += s;
                }
                if gp.len() == before {
                    let (x, y) = ((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
                    gp.push(ShadePoint { x, y, z: z(x, y), table: -1 });
                }
            }
        }
        // The near horizons cost about (points x object corners); refuse a layout that would take minutes
        let n_pts: usize = pts.iter().map(Vec::len).sum();
        let corners: usize = l.obstacles.iter().map(cast_cost).sum();
        if n_pts as f64 * corners as f64 > 1e9 {
            return Err(Error("Too many building and tree corners for the size of the layout: simplify the outlines or remove distant objects.".into()));
        }
        let far: &[f64] = if !pv.horizon.is_empty() && pv.horizon_beam != "data" { &pv.horizon } else { &[] };
        for ((g, gp), lay) in groups.iter_mut().zip(pts).zip(lays) {
            if gp.is_empty() { continue; }
            let strings = if lay.tables.is_empty() { None } else { Some((lay, model)) };
            g.near = Some(Arc::new(NearShading::with_options(gp, &l.obstacles, far, &l.transmission, strings)));
        }
    }
    groups.retain(|g| !(g.share <= 0.0));
    Ok(groups)
}

type Kept = Vec<(Vec<u64>, Vec<ArrayGroup>)>;
static KEPT: Mutex<Kept> = Mutex::new(Vec::new());

/// The orientations of the array: one from the PV parameters, or one per layout area orientation (fixed tables only), each
/// with its share of the tables (of the areas' plan area without tables). Near shading samples about 20 000 points in all (at
/// least one per table), or over the areas without tables. The last two layouts' results are kept.
pub fn array_groups(p: &Project) -> Result<Vec<ArrayGroup>, Error> {
    if !layout_used(p) { return Ok(vec![ArrayGroup::new(p.pv.tilt, p.pv.azimuth)]); }
    // The lock is held while one is built, so parallel runs on the same layout wait for it rather than each building it
    let key = layout_key(p);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = kept.iter().position(|k| k.0 == key) {
        let item = kept.remove(i);   // most recent last
        let groups = item.1.clone();
        kept.push(item);
        return Ok(groups);
    }
    validate_layout(&p.layout)?;   // a layout seen before was checked then
    let mut groups = build_groups(p)?;
    if groups.is_empty() { groups = vec![ArrayGroup::new(p.pv.tilt, p.pv.azimuth)]; }   // areas without plan area: the PV parameters
    if kept.len() >= 2 { kept.remove(0); }
    kept.push((key, groups.clone()));
    Ok(groups)
}
