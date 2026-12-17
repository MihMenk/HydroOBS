//! `plane`, `bounds`, and `math-extra` implementations replacing `libobs/graphics/{plane,bounds,math-extra}.c`.

use core::ffi::c_int;
use core::sync::atomic::{AtomicU64, Ordering};

use super::matrix::{matrix3_transpose, matrix4_inv};
use super::vec::{vec3_plane_dist, vec3_transform, vec3_transform3x4};
use super::{
    Bounds, EPSILON, LARGE_EPSILON, M_INFINITE, Matrix3, Matrix4, Plane, TINY_EPSILON, Vec2, Vec3,
    close_float,
};

static PRNG_STATE: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);

fn classify_side(d: f32, precision: f32) -> i32 {
    if d >= precision {
        2
    } else if d <= -precision {
        1
    } else {
        0
    }
}

fn transform_bounds<F>(b: &Bounds, mut xform: F) -> Bounds
where
    F: FnMut(Vec3) -> Vec3,
{
    let mut temp = Bounds::default();
    for i in 0..8u32 {
        let mut p = Vec3::default();
        unsafe {
            bounds_get_point(&mut p, b, i);
        }
        p = xform(p);
        if i == 0 {
            temp.min = p;
            temp.max = p;
        } else {
            temp.min.x = temp.min.x.min(p.x);
            temp.max.x = temp.max.x.max(p.x);
            temp.min.y = temp.min.y.min(p.y);
            temp.max.y = temp.max.y.max(p.y);
            temp.min.z = temp.min.z.min(p.z);
            temp.max.z = temp.max.z.max(p.z);
        }
    }
    temp
}

/* -------------------------------- plane -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_from_tri(
    dst: *mut Plane,
    v1: *const Vec3,
    v2: *const Vec3,
    v3: *const Vec3,
) {
    let (v1, v2, v3) = unsafe { (&*v1, &*v2, &*v3) };
    let dir = v2.sub(v1).cross(&v3.sub(v1)).norm();
    let dist = v1.dot(&dir);
    unsafe {
        *dst = Plane { dir, dist };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_transform(dst: *mut Plane, p: *const Plane, m: *const Matrix4) {
    let p = unsafe { *p };
    let mut dir = Vec3::default();
    let mut temp = Vec3::default();
    unsafe {
        vec3_transform(&mut dir, &p.dir, m);
        dir = dir.norm();
        vec3_transform(&mut temp, &temp, m);
        *dst = Plane {
            dir,
            dist: p.dist - dir.dot(&temp),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_transform3x4(
    dst: *mut Plane,
    p: *const Plane,
    m: *const Matrix3,
) {
    let (p, m_ref) = unsafe { (*p, &*m) };
    let mut dir = Vec3::default();
    let mut temp = Vec3::default();
    unsafe {
        vec3_transform3x4(&mut dir, &p.dir, m);
        dir = dir.norm();
        vec3_transform3x4(&mut temp, &m_ref.t, m);
        *dst = Plane {
            dir,
            dist: p.dist - dir.dot(&temp),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_intersection_ray(
    p: *const Plane,
    orig: *const Vec3,
    dir: *const Vec3,
    t: *mut f32,
) -> bool {
    if p.is_null() || orig.is_null() || dir.is_null() {
        return false;
    }
    let (p, orig, dir) = unsafe { (&*p, &*orig, &*dir) };
    let c = p.dir.dot(dir);
    if c.abs() < EPSILON {
        if !t.is_null() {
            unsafe {
                *t = 0.0;
            }
        }
        false
    } else {
        if !t.is_null() {
            unsafe {
                *t = (p.dist - p.dir.dot(orig)) / c;
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_intersection_line(
    p: *const Plane,
    v1: *const Vec3,
    v2: *const Vec3,
    t: *mut f32,
) -> bool {
    if p.is_null() || v1.is_null() || v2.is_null() {
        return false;
    }
    let p1_dist = unsafe { vec3_plane_dist(v1, p) };
    let p2_dist = unsafe { vec3_plane_dist(v2, p) };

    if close_float(p1_dist, 0.0, EPSILON) {
        if close_float(p2_dist, 0.0, EPSILON) {
            return false;
        }
        if !t.is_null() {
            unsafe {
                *t = 0.0;
            }
        }
        return true;
    } else if close_float(p2_dist, 0.0, EPSILON) {
        if !t.is_null() {
            unsafe {
                *t = 1.0;
            }
        }
        return true;
    }

    if (p1_dist > 0.0) == (p2_dist > 0.0) {
        return false;
    }

    let p1_abs = p1_dist.abs();
    let dist2 = p1_abs + p2_dist.abs();
    if dist2 < EPSILON {
        return false;
    }

    if !t.is_null() {
        unsafe {
            *t = p1_abs / dist2;
        }
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_tri_inside(
    p: *const Plane,
    v1: *const Vec3,
    v2: *const Vec3,
    v3: *const Vec3,
    precision: f32,
) -> bool {
    if p.is_null() || v1.is_null() || v2.is_null() || v3.is_null() {
        return false;
    }
    let sides = unsafe {
        classify_side(vec3_plane_dist(v1, p), precision)
            | classify_side(vec3_plane_dist(v2, p), precision)
            | classify_side(vec3_plane_dist(v3, p), precision)
    };
    sides != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn plane_line_inside(
    p: *const Plane,
    v1: *const Vec3,
    v2: *const Vec3,
    precision: f32,
) -> bool {
    if p.is_null() || v1.is_null() || v2.is_null() {
        return false;
    }
    let sides = unsafe {
        classify_side(vec3_plane_dist(v1, p), precision)
            | classify_side(vec3_plane_dist(v2, p), precision)
    };
    sides != 0
}

/* -------------------------------- bounds -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_move(dst: *mut Bounds, b: *const Bounds, v: *const Vec3) {
    let (b, v) = unsafe { (&*b, &*v) };
    unsafe {
        *dst = Bounds {
            min: b.min.add(v),
            max: b.max.add(v),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_scale(dst: *mut Bounds, b: *const Bounds, v: *const Vec3) {
    let (b, v) = unsafe { (&*b, &*v) };
    let mul = |a: &Vec3| Vec3 {
        x: a.x * v.x,
        y: a.y * v.y,
        z: a.z * v.z,
        w: a.w * v.w,
    };
    unsafe {
        *dst = Bounds {
            min: mul(&b.min),
            max: mul(&b.max),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_merge(dst: *mut Bounds, b1: *const Bounds, b2: *const Bounds) {
    let (b1, b2) = unsafe { (&*b1, &*b2) };
    let vmin = |a: &Vec3, b: &Vec3| Vec3::new(a.x.min(b.x), a.y.min(b.y), a.z.min(b.z));
    let vmax = |a: &Vec3, b: &Vec3| Vec3::new(a.x.max(b.x), a.y.max(b.y), a.z.max(b.z));
    unsafe {
        *dst = Bounds {
            min: vmin(&b1.min, &b2.min),
            max: vmax(&b1.max, &b2.max),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_merge_point(dst: *mut Bounds, b: *const Bounds, v: *const Vec3) {
    let (b, v) = unsafe { (&*b, &*v) };
    unsafe {
        *dst = Bounds {
            min: Vec3::new(b.min.x.min(v.x), b.min.y.min(v.y), b.min.z.min(v.z)),
            max: Vec3::new(b.max.x.max(v.x), b.max.y.max(v.y), b.max.z.max(v.z)),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_get_point(dst: *mut Vec3, b: *const Bounds, mut i: u32) {
    if dst.is_null() || b.is_null() || i > 8 {
        return;
    }
    let b = unsafe { &*b };
    let x = if i > 3 {
        i -= 4;
        b.max.x
    } else {
        b.min.x
    };
    let y = if i > 1 {
        i -= 2;
        b.max.y
    } else {
        b.min.y
    };
    let z = if i == 1 { b.max.z } else { b.min.z };
    unsafe {
        (*dst).x = x;
        (*dst).y = y;
        (*dst).z = z;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_get_center(dst: *mut Vec3, b: *const Bounds) {
    let b = unsafe { &*b };
    unsafe {
        *dst = b.max.sub(&b.min).mulf(0.5).add(&b.min);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_transform(
    dst: *mut Bounds,
    b: *const Bounds,
    m: *const Matrix4,
) {
    let b = unsafe { &*b };
    let transformed = transform_bounds(b, |mut p| {
        unsafe { vec3_transform(&mut p, &p, m) };
        p
    });
    unsafe {
        *dst = transformed;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_transform3x4(
    dst: *mut Bounds,
    b: *const Bounds,
    m: *const Matrix3,
) {
    let b = unsafe { &*b };
    let transformed = transform_bounds(b, |mut p| {
        unsafe { vec3_transform3x4(&mut p, &p, m) };
        p
    });
    unsafe {
        *dst = transformed;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_intersection_ray(
    b: *const Bounds,
    orig: *const Vec3,
    dir: *const Vec3,
    t: *mut f32,
) -> bool {
    if b.is_null() || orig.is_null() || dir.is_null() {
        return false;
    }
    let (b, orig, dir) = unsafe { (&*b, &*orig, &*dir) };
    let mut t_max = M_INFINITE;
    let mut t_min = -M_INFINITE;

    let mut center = Vec3::default();
    unsafe {
        bounds_get_center(&mut center, b);
    }
    let max_offset = b.max.sub(&center).as_array();
    let box_offset = center.sub(orig).as_array();
    let dir_arr = dir.as_array();

    for i in 0..3 {
        let e = box_offset[i];
        let f = dir_arr[i];
        if f.abs() > 0.0 {
            let fi = 1.0 / f;
            let t1 = (e + max_offset[i]) * fi;
            let t2 = (e - max_offset[i]) * fi;
            if t1 > t2 {
                t_min = t_min.max(t2);
                t_max = t_max.min(t1);
            } else {
                t_min = t_min.max(t1);
                t_max = t_max.min(t2);
            }
            if t_min > t_max || t_max < 0.0 {
                return false;
            }
        } else if (-e - max_offset[i]) > 0.0 || (-e + max_offset[i]) < 0.0 {
            return false;
        }
    }

    if !t.is_null() {
        unsafe {
            *t = if t_min > 0.0 { t_min } else { t_max };
        }
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_intersection_line(
    b: *const Bounds,
    p1: *const Vec3,
    p2: *const Vec3,
    t: *mut f32,
) -> bool {
    if b.is_null() || p1.is_null() || p2.is_null() {
        return false;
    }
    let (p1_ref, p2_ref) = unsafe { (&*p1, &*p2) };
    let mut dir = p2_ref.sub(p1_ref);
    let length = dir.len();
    if length <= TINY_EPSILON {
        return false;
    }
    dir = dir.mulf(1.0 / length);
    if !unsafe { bounds_intersection_ray(b, p1, &dir, t) } {
        return false;
    }
    if !t.is_null() {
        unsafe {
            *t /= length;
        }
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_plane_test(b: *const Bounds, p: *const Plane) -> bool {
    if b.is_null() || p.is_null() {
        return false;
    }
    let (b, p_ref) = unsafe { (&*b, &*p) };
    let vmin = Vec3::new(
        if p_ref.dir.x >= 0.0 { b.min.x } else { b.max.x },
        if p_ref.dir.y >= 0.0 { b.min.y } else { b.max.y },
        if p_ref.dir.z >= 0.0 { b.min.z } else { b.max.z },
    );
    let vmax = Vec3::new(
        if p_ref.dir.x >= 0.0 { b.max.x } else { b.min.x },
        if p_ref.dir.y >= 0.0 { b.max.y } else { b.min.y },
        if p_ref.dir.z >= 0.0 { b.max.z } else { b.min.z },
    );

    if unsafe { vec3_plane_dist(&vmin, p) } > 0.0 {
        return true; // BOUNDS_OUTSIDE
    }
    if unsafe { vec3_plane_dist(&vmax, p) } >= 0.0 {
        return true; // BOUNDS_PARTIAL
    }
    true // BOUNDS_INSIDE
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_under_plane(b: *const Bounds, p: *const Plane) -> bool {
    if b.is_null() || p.is_null() {
        return false;
    }
    let (b, p) = unsafe { (&*b, &*p) };
    let vmin = Vec3::new(
        if p.dir.x < 0.0 { b.max.x } else { b.min.x },
        if p.dir.y < 0.0 { b.max.y } else { b.min.y },
        if p.dir.z < 0.0 { b.max.z } else { b.min.z },
    );
    vmin.dot(&p.dir) <= p.dist
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_intersects(
    b: *const Bounds,
    test: *const Bounds,
    epsilon: f32,
) -> bool {
    if b.is_null() || test.is_null() {
        return false;
    }
    let (b, test) = unsafe { (&*b, &*test) };
    (b.min.x - test.max.x) <= epsilon
        && (test.min.x - b.max.x) <= epsilon
        && (b.min.y - test.max.y) <= epsilon
        && (test.min.y - b.max.y) <= epsilon
        && (b.min.z - test.max.z) <= epsilon
        && (test.min.z - b.max.z) <= epsilon
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_intersects_obb(
    b: *const Bounds,
    test: *const Bounds,
    m: *const Matrix4,
    epsilon: f32,
) -> bool {
    if b.is_null() || test.is_null() || m.is_null() {
        return false;
    }
    let mut b_tr = Bounds::default();
    let mut test_tr = Bounds::default();
    let mut m_inv = Matrix4::default();
    unsafe {
        matrix4_inv(&mut m_inv, m);
        bounds_transform(&mut b_tr, b, m);
        bounds_transform(&mut test_tr, test, &m_inv);
        bounds_intersects(b, &test_tr, epsilon) && bounds_intersects(&b_tr, test, epsilon)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_intersects_obb3x4(
    b: *const Bounds,
    test: *const Bounds,
    m: *const Matrix3,
    epsilon: f32,
) -> bool {
    if b.is_null() || test.is_null() || m.is_null() {
        return false;
    }
    let mut b_tr = Bounds::default();
    let mut test_tr = Bounds::default();
    let mut m_inv = Matrix3::default();
    unsafe {
        matrix3_transpose(&mut m_inv, m);
        bounds_transform3x4(&mut b_tr, b, m);
        bounds_transform3x4(&mut test_tr, test, &m_inv);
        bounds_intersects(b, &test_tr, epsilon) && bounds_intersects(&b_tr, test, epsilon)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bounds_min_dist(b: *const Bounds, p: *const Plane) -> f32 {
    let (b_ref, p_ref) = unsafe { (&*b, &*p) };
    let diff = b_ref.max.sub(&b_ref.min);
    let abs_dir = Vec3::new(p_ref.dir.x.abs(), p_ref.dir.y.abs(), p_ref.dir.z.abs());
    let vec_len = diff.dot(&abs_dir) * 0.5;
    let mut center = Vec3::default();
    unsafe {
        bounds_get_center(&mut center, b);
    }
    let center_dist = unsafe { vec3_plane_dist(&center, p) };
    p_ref.dist + center_dist - vec_len
}

/* -------------------------------- math-extra -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn polar_to_cart(dst: *mut Vec3, v: *const Vec3) {
    let v = unsafe { &*v };
    let sinx = v.x.cos();
    let sinx_z = v.z * sinx;
    unsafe {
        *dst = Vec3::new(sinx_z * v.y.sin(), v.z * v.x.sin(), sinx_z * v.y.cos());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cart_to_polar(dst: *mut Vec3, v: *const Vec3) {
    let v = unsafe { &*v };
    let z = v.len();
    let out = if close_float(z, 0.0, EPSILON) {
        Vec3::default()
    } else {
        Vec3::new((v.y / z).asin(), v.x.atan2(v.z), z)
    };
    unsafe {
        *dst = out;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn norm_to_polar(dst: *mut Vec2, norm: *const Vec3) {
    let norm = unsafe { &*norm };
    unsafe {
        *dst = Vec2 {
            x: norm.x.atan2(norm.z),
            y: norm.y.asin(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn polar_to_norm(dst: *mut Vec3, polar: *const Vec2) {
    let polar = unsafe { &*polar };
    let sinx = polar.x.sin();
    unsafe {
        *dst = Vec3::new(sinx * polar.y.cos(), sinx * polar.y.sin(), polar.x.cos());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn calc_torquef(
    val1: f32,
    val2: f32,
    torque: f32,
    min_adjust: f32,
    t: f32,
) -> f32 {
    if close_float(val1, val2, EPSILON) {
        return val2;
    }
    let mut dist = (val2 - val1) * torque;
    if dist > 0.0 {
        if dist < min_adjust {
            dist = min_adjust;
        }
        (val1 + dist * t).min(val2)
    } else {
        if dist > -min_adjust {
            dist = -min_adjust;
        }
        (val1 + dist * t).max(val2)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn calc_torque(
    dst: *mut Vec3,
    v1: *const Vec3,
    v2: *const Vec3,
    torque: f32,
    min_adjust: f32,
    t: f32,
) {
    let (v1, v2) = unsafe { (&*v1, &*v2) };
    if close_float(v1.x, v2.x, EPSILON)
        && close_float(v1.y, v2.y, EPSILON)
        && close_float(v1.z, v2.z, EPSILON)
    {
        unsafe {
            *dst = *v2;
        }
        return;
    }

    let line = v2.sub(v1);
    let orig_dist = line.len();
    let dir = line.mulf(1.0 / orig_dist);
    let torque_dist = (orig_dist * torque).max(min_adjust);
    let adjust_dist = torque_dist * t;

    unsafe {
        *dst = if adjust_dist <= (orig_dist - LARGE_EPSILON) {
            dir.mulf(adjust_dist).add(v1)
        } else {
            *v2
        };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rand_float(positive_only: c_int) -> f32 {
    // SplitMix64 step for lock-free thread-safe uniform floats.
    let mut prev = PRNG_STATE.load(Ordering::Relaxed);
    loop {
        let next = prev.wrapping_add(0x9E37_79B9_7F4A_7C15);
        match PRNG_STATE.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => {
                let mut z = next;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                let unit = ((z >> 40) as f32) / ((1u32 << 24) as f32);
                return if positive_only != 0 {
                    unit
                } else {
                    unit * 2.0 - 1.0
                };
            }
            Err(actual) => prev = actual,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::matrix::{matrix4_inv, matrix4_mul, matrix4_translate3v};
    use super::super::quat::quat_from_axisang;
    use super::super::{AxisAng, Quat, Vec4};
    use super::*;

    #[test]
    fn matrix4_inverse_and_transform_roundtrip() {
        let mut m = Matrix4 {
            x: Vec4::new(1.0, 0.0, 0.0, 0.0),
            y: Vec4::new(0.0, 1.0, 0.0, 0.0),
            z: Vec4::new(0.0, 0.0, 1.0, 0.0),
            t: Vec4::new(0.0, 0.0, 0.0, 1.0),
        };
        let tr = Vec3::new(3.0, -4.0, 5.0);
        let mut inv = Matrix4::default();
        let mut prod = Matrix4::default();

        unsafe {
            matrix4_translate3v(&mut m, &m, &tr);
            assert!(matrix4_inv(&mut inv, &m));
            matrix4_mul(&mut prod, &m, &inv);
            assert!(close_float(prod.x.x, 1.0, EPSILON));
            assert!(close_float(prod.y.y, 1.0, EPSILON));
            assert!(close_float(prod.z.z, 1.0, EPSILON));
            assert!(close_float(prod.t.w, 1.0, EPSILON));
            assert!(close_float(prod.t.x, 0.0, EPSILON));
            assert!(close_float(prod.t.y, 0.0, EPSILON));
            assert!(close_float(prod.t.z, 0.0, EPSILON));
        }
    }

    #[test]
    fn quat_and_bounds_ray_intersection() {
        let aa = AxisAng {
            x: 0.0,
            y: 1.0,
            z: 0.0,
            w: core::f32::consts::FRAC_PI_2,
        };
        let mut q = Quat::default();
        unsafe {
            quat_from_axisang(&mut q, &aa);
        }
        assert!(close_float(q.dot(&q), 1.0, EPSILON));

        let b = Bounds {
            min: Vec3::new(-1.0, -1.0, -1.0),
            max: Vec3::new(1.0, 1.0, 1.0),
        };
        let orig = Vec3::new(0.0, 0.0, 5.0);
        let dir = Vec3::new(0.0, 0.0, -1.0);
        let mut t = 0.0f32;
        unsafe {
            assert!(bounds_intersection_ray(&b, &orig, &dir, &mut t));
            assert!(bounds_intersection_ray(&b, &orig, &dir, core::ptr::null_mut()));
            assert!(!bounds_intersection_ray(core::ptr::null(), &orig, &dir, &mut t));
            assert!(bounds_intersection_line(
                &b,
                &orig,
                &Vec3::new(0.0, 0.0, 0.0),
                core::ptr::null_mut(),
            ));
        }
        assert!(close_float(t, 4.0, EPSILON));
    }
}
