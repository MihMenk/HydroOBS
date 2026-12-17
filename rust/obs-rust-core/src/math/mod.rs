//! Graphics 2D/3D math library replacing `libobs/graphics/{vec2,vec3,vec4,axisang,plane,bounds,quat,matrix3,matrix4,math-extra}.c`.

pub mod geom;
pub mod matrix;
pub mod quat;
pub mod vec;

pub const LARGE_EPSILON: f32 = 1e-2;
pub const EPSILON: f32 = 1e-4;
pub const TINY_EPSILON: f32 = 1e-5;
pub const M_INFINITE: f32 = 3.4e38;

#[inline]
pub fn close_float(f1: f32, f2: f32, precision: f32) -> bool {
    (f1 - f2).abs() <= precision
}

/// Exact C-ABI mirror of `struct vec2`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

/// Exact C-ABI mirror of `struct vec3` (`__m128` 16-byte aligned).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// Exact C-ABI mirror of `struct vec4` (`__m128` 16-byte aligned).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Vec4 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// Exact C-ABI mirror of `struct axisang` (4-byte aligned, 4 floats).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct AxisAng {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// Exact C-ABI mirror of `struct quat` (`__m128` 16-byte aligned).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// Exact C-ABI mirror of `struct plane`.
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Plane {
    pub dir: Vec3,
    pub dist: f32,
}

/// Exact C-ABI mirror of `struct bounds`.
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Bounds {
    pub min: Vec3,
    pub max: Vec3,
}

/// Exact C-ABI mirror of `struct matrix3` (3x4 matrix stored as 4 `Vec3` rows).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Matrix3 {
    pub x: Vec3,
    pub y: Vec3,
    pub z: Vec3,
    pub t: Vec3,
}

/// Exact C-ABI mirror of `struct matrix4` (4x4 matrix stored as 4 `Vec4` rows).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Matrix4 {
    pub x: Vec4,
    pub y: Vec4,
    pub z: Vec4,
    pub t: Vec4,
}
