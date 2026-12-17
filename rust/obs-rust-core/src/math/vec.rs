//! `vec2`, `vec3`, and `vec4` implementations replacing `libobs/graphics/vec{2,3,4}.c`.

use core::ffi::c_int;

use super::geom::rand_float;
use super::matrix::matrix4_transpose;
use super::{Matrix3, Matrix4, Plane, Vec2, Vec3, Vec4, close_float};

impl Vec2 {
    #[inline]
    pub fn len(&self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }
}

impl Vec3 {
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z, w: 0.0 }
    }

    #[inline]
    pub fn dot(&self, other: &Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    #[inline]
    pub fn len(&self) -> f32 {
        self.dot(self).sqrt()
    }

    #[inline]
    pub fn cross(&self, other: &Self) -> Self {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    #[inline]
    pub fn sub(&self, other: &Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }

    #[inline]
    pub fn add(&self, other: &Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }

    #[inline]
    pub fn mulf(&self, f: f32) -> Self {
        Self::new(self.x * f, self.y * f, self.z * f)
    }

    #[inline]
    pub fn norm(&self) -> Self {
        let l = self.len();
        if l > 0.0 {
            self.mulf(1.0 / l)
        } else {
            *self
        }
    }

    #[inline]
    pub fn as_array(&self) -> [f32; 4] {
        [self.x, self.y, self.z, self.w]
    }
}

impl Vec4 {
    #[inline]
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub fn dot(&self, other: &Self) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z + self.w * other.w
    }
}

/* -------------------------------- vec2 -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec2_abs(dst: *mut Vec2, v: *const Vec2) {
    let v = unsafe { &*v };
    unsafe {
        *dst = Vec2 {
            x: v.x.abs(),
            y: v.y.abs(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec2_floor(dst: *mut Vec2, v: *const Vec2) {
    let v = unsafe { &*v };
    unsafe {
        *dst = Vec2 {
            x: v.x.floor(),
            y: v.y.floor(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec2_ceil(dst: *mut Vec2, v: *const Vec2) {
    let v = unsafe { &*v };
    unsafe {
        *dst = Vec2 {
            x: v.x.ceil(),
            y: v.y.ceil(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec2_close(v1: *const Vec2, v2: *const Vec2, epsilon: f32) -> c_int {
    if v1.is_null() || v2.is_null() {
        return 0;
    }
    let (v1, v2) = unsafe { (&*v1, &*v2) };
    c_int::from(close_float(v1.x, v2.x, epsilon) && close_float(v1.y, v2.y, epsilon))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec2_norm(dst: *mut Vec2, v: *const Vec2) {
    let v = unsafe { &*v };
    let len = v.len();
    if len > 0.0 {
        let inv = 1.0 / len;
        unsafe {
            *dst = Vec2 {
                x: v.x * inv,
                y: v.y * inv,
            };
        }
    }
}

/* -------------------------------- vec3 -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_from_vec4(dst: *mut Vec3, v: *const Vec4) {
    let v = unsafe { &*v };
    unsafe {
        *dst = Vec3::new(v.x, v.y, v.z);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_plane_dist(v: *const Vec3, p: *const Plane) -> f32 {
    let (v, p) = unsafe { (&*v, &*p) };
    v.dot(&p.dir) - p.dist
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_rotate(dst: *mut Vec3, v: *const Vec3, m: *const Matrix3) {
    let (temp, m) = unsafe { (*v, &*m) };
    unsafe {
        *dst = Vec3::new(temp.dot(&m.x), temp.dot(&m.y), temp.dot(&m.z));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_transform(dst: *mut Vec3, v: *const Vec3, m: *const Matrix4) {
    let v = unsafe { &*v };
    let mut v4 = Vec4::new(v.x, v.y, v.z, 1.0);
    unsafe {
        vec4_transform(&mut v4, &v4, m);
        vec3_from_vec4(dst, &v4);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_transform3x4(dst: *mut Vec3, v: *const Vec3, m: *const Matrix3) {
    let (v, m) = unsafe { (&*v, &*m) };
    let temp = v.sub(&m.t);
    unsafe {
        *dst = Vec3::new(temp.dot(&m.x), temp.dot(&m.y), temp.dot(&m.z));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_mirror(dst: *mut Vec3, v: *const Vec3, p: *const Plane) {
    let (v, p) = unsafe { (&*v, &*p) };
    let dist = v.dot(&p.dir) - p.dist;
    let offset = p.dir.mulf(dist * 2.0);
    unsafe {
        *dst = v.sub(&offset);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_mirrorv(dst: *mut Vec3, v: *const Vec3, vec: *const Vec3) {
    let (v, vec) = unsafe { (&*v, &*vec) };
    let offset = vec.mulf(v.dot(vec) * 2.0);
    unsafe {
        *dst = v.sub(&offset);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec3_rand(dst: *mut Vec3, positive_only: c_int) {
    unsafe {
        *dst = Vec3::new(
            rand_float(positive_only),
            rand_float(positive_only),
            rand_float(positive_only),
        );
    }
}

/* -------------------------------- vec4 -------------------------------- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec4_from_vec3(dst: *mut Vec4, v: *const Vec3) {
    let v = unsafe { &*v };
    unsafe {
        *dst = Vec4::new(v.x, v.y, v.z, 1.0);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vec4_transform(dst: *mut Vec4, v: *const Vec4, m: *const Matrix4) {
    let v = unsafe { *v };
    let mut tr = Matrix4::default();
    unsafe {
        matrix4_transpose(&mut tr, m);
        *dst = Vec4::new(
            tr.x.dot(&v),
            tr.y.dot(&v),
            tr.z.dot(&v),
            tr.t.dot(&v),
        );
    }
}
