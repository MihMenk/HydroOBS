//! `matrix3` and `matrix4` implementations replacing `libobs/graphics/matrix{3,4}.c`.

use super::quat::{quat_from_axisang};
use super::vec::{vec3_mirror, vec3_mirrorv, vec3_rotate, vec3_transform3x4, vec4_from_vec3};
use super::{AxisAng, Matrix3, Matrix4, Plane, Quat, Vec3, Vec4};

fn quat_rotation_rows(q: &Quat) -> (Vec3, Vec3, Vec3) {
    let norm = q.dot(q);
    let s = if norm > 0.0 { 2.0 / norm } else { 0.0 };

    let xx = q.x * q.x * s;
    let yy = q.y * q.y * s;
    let zz = q.z * q.z * s;
    let xy = q.x * q.y * s;
    let xz = q.x * q.z * s;
    let yz = q.y * q.z * s;
    let wx = q.w * q.x * s;
    let wy = q.w * q.y * s;
    let wz = q.w * q.z * s;

    (
        Vec3::new(1.0 - (yy + zz), xy + wz, xz - wy),
        Vec3::new(xy - wz, 1.0 - (xx + zz), yz + wx),
        Vec3::new(xz + wy, yz - wx, 1.0 - (xx + yy)),
    )
}

#[inline]
fn get_3x3_submatrix(m: &Matrix4, skip_row: usize, skip_col: usize) -> [f32; 9] {
    let mf = [
        [m.x.x, m.x.y, m.x.z, m.x.w],
        [m.y.x, m.y.y, m.y.z, m.y.w],
        [m.z.x, m.z.y, m.z.z, m.z.w],
        [m.t.x, m.t.y, m.t.z, m.t.w],
    ];
    let mut dst = [0.0f32; 9];
    let mut idst = 0usize;
    for (ti, row) in mf.iter().enumerate() {
        if ti == skip_row {
            continue;
        }
        let mut jdst = 0usize;
        for (tj, &val) in row.iter().enumerate() {
            if tj == skip_col {
                continue;
            }
            dst[idst * 3 + jdst] = val;
            jdst += 1;
        }
        idst += 1;
    }
    dst
}

#[inline]
fn det_3x3(m: &[f32; 9]) -> f32 {
    m[0] * (m[4] * m[8] - m[7] * m[5])
        - m[1] * (m[3] * m[8] - m[6] * m[5])
        + m[2] * (m[3] * m[7] - m[6] * m[4])
}

fn matrix4_mul_4x3_only(dst: *mut Matrix4, m1: *const Matrix4, m2: *const Matrix4) {
    let m1 = unsafe { &*m1 };
    let m2_copy = unsafe { *m2 };
    let mut tr = Matrix4::default();
    unsafe {
        matrix4_transpose(&mut tr, &m2_copy);
    }

    let x = Vec4::new(
        m1.x.dot(&tr.x),
        m1.x.dot(&tr.y),
        m1.x.dot(&tr.z),
        m1.x.dot(&tr.t),
    );
    let y = Vec4::new(
        m1.y.dot(&tr.x),
        m1.y.dot(&tr.y),
        m1.y.dot(&tr.z),
        m1.y.dot(&tr.t),
    );
    let z = Vec4::new(
        m1.z.dot(&tr.x),
        m1.z.dot(&tr.y),
        m1.z.dot(&tr.z),
        m1.z.dot(&tr.t),
    );

    unsafe {
        (*dst).x = x;
        (*dst).y = y;
        (*dst).z = z;
        (*dst).t = m2_copy.t;
    }
}

/* -------------------------------- matrix3 -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_from_quat(dst: *mut Matrix3, q: *const Quat) {
    let (x, y, z) = quat_rotation_rows(unsafe { &*q });
    unsafe {
        *dst = Matrix3 {
            x,
            y,
            z,
            t: Vec3::default(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_from_axisang(dst: *mut Matrix3, aa: *const AxisAng) {
    let mut q = Quat::default();
    unsafe {
        quat_from_axisang(&mut q, aa);
        matrix3_from_quat(dst, &q);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_from_matrix4(dst: *mut Matrix3, m: *const Matrix4) {
    let m = unsafe { &*m };
    unsafe {
        *dst = Matrix3 {
            x: Vec3::new(m.x.x, m.x.y, m.x.z),
            y: Vec3::new(m.y.x, m.y.y, m.y.z),
            z: Vec3::new(m.z.x, m.z.y, m.z.z),
            t: Vec3::new(m.t.x, m.t.y, m.t.z),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_mul(
    dst: *mut Matrix3,
    m1: *const Matrix3,
    m2: *const Matrix3,
) {
    let m1 = unsafe { *m1 };
    let m2 = unsafe { *m2 };
    let mut out = Matrix3::default();
    unsafe {
        vec3_rotate(&mut out.x, &m1.x, &m2);
        vec3_rotate(&mut out.y, &m1.y, &m2);
        vec3_rotate(&mut out.z, &m1.z, &m2);
        vec3_transform3x4(&mut out.t, &m1.t, &m2);
        *dst = out;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_rotate(dst: *mut Matrix3, m: *const Matrix3, q: *const Quat) {
    let mut temp = Matrix3::default();
    unsafe {
        matrix3_from_quat(&mut temp, q);
        matrix3_mul(dst, m, &temp);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_rotate_aa(
    dst: *mut Matrix3,
    m: *const Matrix3,
    aa: *const AxisAng,
) {
    let mut temp = Matrix3::default();
    unsafe {
        matrix3_from_axisang(&mut temp, aa);
        matrix3_mul(dst, m, &temp);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_scale(dst: *mut Matrix3, m: *const Matrix3, v: *const Vec3) {
    let (m, v) = unsafe { (&*m, &*v) };
    let scale = |r: &Vec3| Vec3::new(r.x * v.x, r.y * v.y, r.z * v.z);
    unsafe {
        *dst = Matrix3 {
            x: scale(&m.x),
            y: scale(&m.y),
            z: scale(&m.z),
            t: scale(&m.t),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_transpose(dst: *mut Matrix3, m: *const Matrix3) {
    let m = unsafe { *m };
    let mut t = Vec3::default();
    unsafe {
        vec3_rotate(&mut t, &m.t, &m);
    }
    unsafe {
        *dst = Matrix3 {
            x: Vec3::new(m.x.x, m.y.x, m.z.x),
            y: Vec3::new(m.x.y, m.y.y, m.z.y),
            z: Vec3::new(m.x.z, m.y.z, m.z.z),
            t: Vec3::new(-t.x, -t.y, -t.z),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_inv(dst: *mut Matrix3, m: *const Matrix3) {
    let mut m4 = Matrix4::default();
    let mut inv = Matrix4::default();
    unsafe {
        matrix4_from_matrix3(&mut m4, m);
        matrix4_inv(&mut inv, &m4);
        matrix3_from_matrix4(dst, &inv);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_mirror(dst: *mut Matrix3, m: *const Matrix3, p: *const Plane) {
    let (m, p) = unsafe { (*m, &*p) };
    unsafe {
        vec3_mirrorv(&mut (*dst).x, &m.x, &p.dir);
        vec3_mirrorv(&mut (*dst).y, &m.y, &p.dir);
        vec3_mirrorv(&mut (*dst).z, &m.z, &p.dir);
        vec3_mirror(&mut (*dst).t, &m.t, p);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix3_mirrorv(dst: *mut Matrix3, m: *const Matrix3, v: *const Vec3) {
    let m = unsafe { *m };
    unsafe {
        vec3_mirrorv(&mut (*dst).x, &m.x, v);
        vec3_mirrorv(&mut (*dst).y, &m.y, v);
        vec3_mirrorv(&mut (*dst).z, &m.z, v);
        vec3_mirrorv(&mut (*dst).t, &m.t, v);
    }
}

/* -------------------------------- matrix4 -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_from_matrix3(dst: *mut Matrix4, m: *const Matrix3) {
    let m = unsafe { &*m };
    unsafe {
        *dst = Matrix4 {
            x: Vec4::new(m.x.x, m.x.y, m.x.z, m.x.w),
            y: Vec4::new(m.y.x, m.y.y, m.y.z, m.y.w),
            z: Vec4::new(m.z.x, m.z.y, m.z.z, m.z.w),
            t: Vec4::new(m.t.x, m.t.y, m.t.z, 1.0),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_from_quat(dst: *mut Matrix4, q: *const Quat) {
    let (x, y, z) = quat_rotation_rows(unsafe { &*q });
    unsafe {
        *dst = Matrix4 {
            x: Vec4::new(x.x, x.y, x.z, 0.0),
            y: Vec4::new(y.x, y.y, y.z, 0.0),
            z: Vec4::new(z.x, z.y, z.z, 0.0),
            t: Vec4::new(0.0, 0.0, 0.0, 1.0),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_from_axisang(dst: *mut Matrix4, aa: *const AxisAng) {
    let mut q = Quat::default();
    unsafe {
        quat_from_axisang(&mut q, aa);
        matrix4_from_quat(dst, &q);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_mul(
    dst: *mut Matrix4,
    m1: *const Matrix4,
    m2: *const Matrix4,
) {
    let m1 = unsafe { *m1 };
    let mut tr = Matrix4::default();
    unsafe {
        matrix4_transpose(&mut tr, m2);
        *dst = Matrix4 {
            x: Vec4::new(
                m1.x.dot(&tr.x),
                m1.x.dot(&tr.y),
                m1.x.dot(&tr.z),
                m1.x.dot(&tr.t),
            ),
            y: Vec4::new(
                m1.y.dot(&tr.x),
                m1.y.dot(&tr.y),
                m1.y.dot(&tr.z),
                m1.y.dot(&tr.t),
            ),
            z: Vec4::new(
                m1.z.dot(&tr.x),
                m1.z.dot(&tr.y),
                m1.z.dot(&tr.z),
                m1.z.dot(&tr.t),
            ),
            t: Vec4::new(
                m1.t.dot(&tr.x),
                m1.t.dot(&tr.y),
                m1.t.dot(&tr.z),
                m1.t.dot(&tr.t),
            ),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_determinant(m: *const Matrix4) -> f32 {
    let m = unsafe { &*m };
    let top = [m.x.x, m.x.y, m.x.z, m.x.w];
    let mut result = 0.0f32;
    let mut sign = 1.0f32;
    for (n, &val) in top.iter().enumerate() {
        let sub = get_3x3_submatrix(m, 0, n);
        result += val * det_3x3(&sub) * sign;
        sign = -sign;
    }
    result
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_translate3v(
    dst: *mut Matrix4,
    m: *const Matrix4,
    v: *const Vec3,
) {
    let mut t = Vec4::default();
    unsafe {
        vec4_from_vec3(&mut t, v);
        matrix4_translate4v(dst, m, &t);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_translate4v(
    dst: *mut Matrix4,
    m: *const Matrix4,
    v: *const Vec4,
) {
    let temp = Matrix4 {
        x: Vec4::new(1.0, 0.0, 0.0, 0.0),
        y: Vec4::new(0.0, 1.0, 0.0, 0.0),
        z: Vec4::new(0.0, 0.0, 1.0, 0.0),
        t: unsafe { *v },
    };
    unsafe {
        matrix4_mul(dst, m, &temp);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_rotate(dst: *mut Matrix4, m: *const Matrix4, q: *const Quat) {
    let mut temp = Matrix4::default();
    unsafe {
        matrix4_from_quat(&mut temp, q);
        matrix4_mul(dst, m, &temp);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_rotate_aa(
    dst: *mut Matrix4,
    m: *const Matrix4,
    aa: *const AxisAng,
) {
    let mut temp = Matrix4::default();
    unsafe {
        matrix4_from_axisang(&mut temp, aa);
        matrix4_mul(dst, m, &temp);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_scale(dst: *mut Matrix4, m: *const Matrix4, v: *const Vec3) {
    let v = unsafe { &*v };
    let temp = Matrix4 {
        x: Vec4::new(v.x, 0.0, 0.0, 0.0),
        y: Vec4::new(0.0, v.y, 0.0, 0.0),
        z: Vec4::new(0.0, 0.0, v.z, 0.0),
        t: Vec4::new(0.0, 0.0, 0.0, 1.0),
    };
    unsafe {
        matrix4_mul(dst, m, &temp);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_inv(dst: *mut Matrix4, m: *const Matrix4) -> bool {
    if dst.is_null() || m.is_null() {
        return false;
    }
    let m = unsafe { *m };
    let det = unsafe { matrix4_determinant(&m) };
    if det.abs() < 0.0005 {
        return false;
    }

    let mut cols = [[0.0f32; 4]; 4];
    for (i, row_out) in cols.iter_mut().enumerate() {
        for (j, cell) in row_out.iter_mut().enumerate() {
            let sign = if (i + j) % 2 == 0 { 1.0f32 } else { -1.0f32 };
            let sub = get_3x3_submatrix(&m, i, j);
            *cell = det_3x3(&sub) * sign / det;
        }
    }

    // Notice C writes `dstv[j].ptr[i] = ...`, so transpose indices `(j, i)` -> row `j`, col `i`.
    unsafe {
        *dst = Matrix4 {
            x: Vec4::new(cols[0][0], cols[1][0], cols[2][0], cols[3][0]),
            y: Vec4::new(cols[0][1], cols[1][1], cols[2][1], cols[3][1]),
            z: Vec4::new(cols[0][2], cols[1][2], cols[2][2], cols[3][2]),
            t: Vec4::new(cols[0][3], cols[1][3], cols[2][3], cols[3][3]),
        };
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_transpose(dst: *mut Matrix4, m: *const Matrix4) {
    let m = unsafe { *m };
    unsafe {
        *dst = Matrix4 {
            x: Vec4::new(m.x.x, m.y.x, m.z.x, m.t.x),
            y: Vec4::new(m.x.y, m.y.y, m.z.y, m.t.y),
            z: Vec4::new(m.x.z, m.y.z, m.z.z, m.t.z),
            t: Vec4::new(m.x.w, m.y.w, m.z.w, m.t.w),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_translate3v_i(
    dst: *mut Matrix4,
    v: *const Vec3,
    m: *const Matrix4,
) {
    let mut v4 = Vec4::default();
    unsafe {
        vec4_from_vec3(&mut v4, v);
        matrix4_translate4v_i(dst, &v4, m);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_translate4v_i(
    dst: *mut Matrix4,
    v: *const Vec4,
    m: *const Matrix4,
) {
    let (v, m) = unsafe { (*v, *m) };
    let mut tr = Matrix4::default();
    unsafe {
        matrix4_transpose(&mut tr, &m);
        *dst = Matrix4 {
            x: m.x,
            y: m.y,
            z: m.z,
            t: Vec4::new(
                v.dot(&tr.x),
                v.dot(&tr.y),
                v.dot(&tr.z),
                v.dot(&tr.t),
            ),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_rotate_i(dst: *mut Matrix4, q: *const Quat, m: *const Matrix4) {
    let mut temp = Matrix4::default();
    unsafe {
        matrix4_from_quat(&mut temp, q);
    }
    matrix4_mul_4x3_only(dst, &temp, m);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_rotate_aa_i(
    dst: *mut Matrix4,
    aa: *const AxisAng,
    m: *const Matrix4,
) {
    let mut temp = Matrix4::default();
    unsafe {
        matrix4_from_axisang(&mut temp, aa);
    }
    matrix4_mul_4x3_only(dst, &temp, m);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn matrix4_scale_i(dst: *mut Matrix4, v: *const Vec3, m: *const Matrix4) {
    let v = unsafe { &*v };
    let temp = Matrix4 {
        x: Vec4::new(v.x, 0.0, 0.0, 0.0),
        y: Vec4::new(0.0, v.y, 0.0, 0.0),
        z: Vec4::new(0.0, 0.0, v.z, 0.0),
        t: Vec4::new(0.0, 0.0, 0.0, 1.0),
    };
    matrix4_mul_4x3_only(dst, &temp, m);
}
