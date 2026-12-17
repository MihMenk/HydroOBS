//! `axisang` and `quat` implementations replacing `libobs/graphics/{axisang,quat}.c`.

use super::matrix::matrix3_from_quat;
use super::{AxisAng, EPSILON, Matrix3, Matrix4, Quat, Vec3, close_float};

impl Quat {
    #[inline]
    pub const fn identity() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        }
    }

    #[inline]
    pub fn dot(&self, other: &Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z + self.w * other.w
    }

    #[inline]
    pub fn mulf(&self, f: f32) -> Self {
        Self {
            x: self.x * f,
            y: self.y * f,
            z: self.z * f,
            w: self.w * f,
        }
    }

    #[inline]
    pub fn add(&self, other: &Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
            z: self.z + other.z,
            w: self.w + other.w,
        }
    }

    #[inline]
    pub fn sub(&self, other: &Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
            z: self.z - other.z,
            w: self.w - other.w,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn axisang_from_quat(dst: *mut AxisAng, q: *const Quat) {
    let q = unsafe { &*q };
    let len = q.x * q.x + q.y * q.y + q.z * q.z;
    unsafe {
        if !close_float(len, 0.0, EPSILON) {
            let inv = 1.0 / len.sqrt();
            *dst = AxisAng {
                x: q.x * inv,
                y: q.y * inv,
                z: q.z * inv,
                w: q.w.acos() * 2.0,
            };
        } else {
            *dst = AxisAng::default();
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_mul(dst: *mut Quat, q1: *const Quat, q2: *const Quat) {
    let (q1, q2) = unsafe { (&*q1, &*q2) };
    let q1axis = Vec3::new(q1.x, q1.y, q1.z);
    let q2axis = Vec3::new(q2.x, q2.y, q2.z);

    let temp1 = q2axis.mulf(q1.w).add(&q1axis.mulf(q2.w));
    let temp2 = q1axis.cross(&q2axis);
    let axis = temp1.add(&temp2);

    unsafe {
        *dst = Quat {
            x: axis.x,
            y: axis.y,
            z: axis.z,
            w: q1.w * q2.w - q1axis.dot(&q2axis),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_from_axisang(dst: *mut Quat, aa: *const AxisAng) {
    let aa = unsafe { &*aa };
    let halfa = aa.w * 0.5;
    let sine = halfa.sin();
    unsafe {
        *dst = Quat {
            x: aa.x * sine,
            y: aa.y * sine,
            z: aa.z * sine,
            w: halfa.cos(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_from_matrix3(dst: *mut Quat, m: *const Matrix3) {
    unsafe {
        quat_from_matrix4(dst, m.cast::<Matrix4>());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_from_matrix4(dst: *mut Quat, m: *const Matrix4) {
    let m = unsafe { &*m };
    let tr = m.x.x + m.y.y + m.z.z;
    if tr > 0.0 {
        let four_d = (tr + 1.0).sqrt();
        let inv_half = 0.5 / four_d;
        unsafe {
            *dst = Quat {
                x: (m.y.z - m.z.y) * inv_half,
                y: (m.z.x - m.x.z) * inv_half,
                z: (m.x.y - m.y.x) * inv_half,
                w: four_d * 0.5,
            };
        }
    } else {
        let val = [
            [m.x.x, m.x.y, m.x.z, m.x.w],
            [m.y.x, m.y.y, m.y.z, m.y.w],
            [m.z.x, m.z.y, m.z.z, m.z.w],
            [m.t.x, m.t.y, m.t.z, m.t.w],
        ];
        let mut i = usize::from(m.x.x <= m.y.y);
        if m.z.z > val[i][i] {
            i = 2;
        }
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;

        let four_d = ((val[i][i] - val[j][j] - val[k][k]) + 1.0).sqrt();
        let inv_half = 0.5 / four_d;

        let mut arr = [0.0f32; 4];
        arr[i] = four_d * 0.5;
        arr[j] = (val[i][j] + val[j][i]) * inv_half;
        arr[k] = (val[i][k] + val[k][i]) * inv_half;
        arr[3] = (val[j][k] - val[k][j]) * inv_half;

        unsafe {
            *dst = Quat {
                x: arr[0],
                y: arr[1],
                z: arr[2],
                w: arr[3],
            };
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_get_dir(dst: *mut Vec3, q: *const Quat) {
    let mut m = Matrix3::default();
    unsafe {
        matrix3_from_quat(&mut m, q);
        *dst = m.z;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_set_look_dir(dst: *mut Quat, dir: *const Vec3) {
    let dir = unsafe { &*dir };
    let norm = dir.norm();
    let new_dir = Vec3::new(-norm.x, -norm.y, -norm.z);

    let mut xz_rot = Quat::identity();
    let mut yz_rot = Quat::identity();

    let xz_valid = close_float(new_dir.x, 0.0, EPSILON) || close_float(new_dir.z, 0.0, EPSILON);
    let yz_valid = close_float(new_dir.y, 0.0, EPSILON);

    unsafe {
        if xz_valid {
            let aa = AxisAng {
                x: 0.0,
                y: 1.0,
                z: 0.0,
                w: new_dir.x.atan2(new_dir.z),
            };
            quat_from_axisang(&mut xz_rot, &aa);
        }
        if yz_valid {
            let aa = AxisAng {
                x: -1.0,
                y: 0.0,
                z: 0.0,
                w: new_dir.y.asin(),
            };
            quat_from_axisang(&mut yz_rot, &aa);
        }

        if !xz_valid {
            *dst = yz_rot;
        } else if !yz_valid {
            *dst = xz_rot;
        } else {
            quat_mul(dst, &xz_rot, &yz_rot);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_log(dst: *mut Quat, q: *const Quat) {
    let q = unsafe { *q };
    let angle = q.w.acos();
    let sine = angle.sin();
    let mut out = Quat { w: 0.0, ..q };
    if q.w.abs() < 1.0 && sine.abs() >= EPSILON {
        out = out.mulf(angle / sine);
    }
    unsafe {
        *dst = out;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_exp(dst: *mut Quat, q: *const Quat) {
    let q = unsafe { *q };
    let length = (q.x * q.x + q.y * q.y + q.z * q.z).sqrt();
    let sine = if length > EPSILON {
        length.sin() / length
    } else {
        1.0
    };
    let mut out = q.mulf(sine);
    out.w = length.cos();
    unsafe {
        *dst = out;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_interpolate(
    dst: *mut Quat,
    q1: *const Quat,
    q2: *const Quat,
    t: f32,
) {
    let (q1, q2) = unsafe { (&*q1, &*q2) };
    let dot = q1.dot(q2);
    let anglef = dot.acos();
    let out = if anglef >= EPSILON {
        let sinei = 1.0 / anglef.sin();
        let sinet = (anglef * t).sin() * sinei;
        let sineti = (anglef * (1.0 - t)).sin() * sinei;
        q1.mulf(sineti).add(&q2.mulf(sinet))
    } else {
        q2.sub(q1).mulf(t).add(q1)
    };
    unsafe {
        *dst = out;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_get_tangent(
    dst: *mut Quat,
    prev: *const Quat,
    q: *const Quat,
    next: *const Quat,
) {
    let (prev, q, next) = unsafe { (&*prev, &*q, &*next) };
    unsafe {
        *dst = q.sub(prev).add(next).sub(q).mulf(0.5);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn quat_interpolate_cubic(
    dst: *mut Quat,
    q1: *const Quat,
    q2: *const Quat,
    m1: *const Quat,
    m2: *const Quat,
    t: f32,
) {
    let mut temp1 = Quat::default();
    let mut temp2 = Quat::default();
    unsafe {
        quat_interpolate(&mut temp1, q1, q2, t);
        quat_interpolate(&mut temp2, m1, m2, t);
        quat_interpolate(dst, &temp1, &temp2, 2.0 * (1.0 - t) * t);
    }
}
