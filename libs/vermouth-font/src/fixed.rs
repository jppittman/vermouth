//! Fixed-point arithmetic with FreeType's exact rounding, so metrics match
//! what Wine's FreeType backend produced. 16.16 for scales and matrices,
//! 26.6 for coordinates.

pub type Fixed = i64;
pub type Pos = i64;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Vector {
    pub x: Pos,
    pub y: Pos,
}

impl Vector {
    pub const fn new(x: Pos, y: Pos) -> Self {
        Self { x, y }
    }
}

/// FT_Matrix: [xx xy; yx yy] in 16.16.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Matrix {
    pub xx: Fixed,
    pub xy: Fixed,
    pub yx: Fixed,
    pub yy: Fixed,
}

impl Matrix {
    pub const IDENTITY: Matrix = Matrix {
        xx: 1 << 16,
        xy: 0,
        yx: 0,
        yy: 1 << 16,
    };
}

/// FT_MulFix: (a * b) / 0x10000, rounded to nearest, ties away from zero.
pub fn mul_fix(a: i64, b: i64) -> i64 {
    let s = (a < 0) ^ (b < 0);
    let c = ((a.unsigned_abs() as u128 * b.unsigned_abs() as u128 + 0x8000) >> 16) as i64;
    if s {
        -c
    } else {
        c
    }
}

/// FT_MulDiv: (a * b) / c, rounded to nearest.
pub fn mul_div(a: i64, b: i64, c: i64) -> i64 {
    let s = (a < 0) ^ (b < 0) ^ (c < 0);
    let (a, b, c) = (
        a.unsigned_abs() as u128,
        b.unsigned_abs() as u128,
        c.unsigned_abs() as u128,
    );
    let d = (a * b + (c >> 1))
        .checked_div(c)
        .map_or(0x7FFF_FFFF, |q| q as i64);
    if s {
        -d
    } else {
        d
    }
}

/// FT_DivFix: (a << 16) / b, rounded to nearest.
pub fn div_fix(a: i64, b: i64) -> i64 {
    mul_div(a, 0x10000, b)
}

/// FT_Matrix_Multiply(a, b): b = a * b.
pub fn matrix_multiply(a: &Matrix, b: &mut Matrix) {
    let xx = mul_fix(a.xx, b.xx) + mul_fix(a.xy, b.yx);
    let xy = mul_fix(a.xx, b.xy) + mul_fix(a.xy, b.yy);
    let yx = mul_fix(a.yx, b.xx) + mul_fix(a.yy, b.yx);
    let yy = mul_fix(a.yx, b.xy) + mul_fix(a.yy, b.yy);
    *b = Matrix { xx, xy, yx, yy };
}

/// FT_Vector_Transform.
pub fn vector_transform(v: &mut Vector, m: &Matrix) {
    let x = mul_fix(v.x, m.xx) + mul_fix(v.y, m.xy);
    let y = mul_fix(v.x, m.yx) + mul_fix(v.y, m.yy);
    v.x = x;
    v.y = y;
}

/// FT_Vector_Length.
pub fn vector_length(v: &Vector) -> Pos {
    if v.x == 0 {
        return v.y.abs();
    }
    if v.y == 0 {
        return v.x.abs();
    }
    ((v.x as f64).hypot(v.y as f64)).round() as Pos
}

/// FT_Vector_Unit: unit vector in 16.16 for an angle in 16.16 degrees.
pub fn vector_unit(angle: Fixed) -> Vector {
    let rad = (angle as f64 / 65536.0).to_radians();
    Vector::new(
        (rad.cos() * 65536.0).round() as Pos,
        (rad.sin() * 65536.0).round() as Pos,
    )
}

pub fn fixed_from_float(f: f64) -> Fixed {
    (f * 65536.0) as Fixed
}

pub const fn pix_floor(x: Pos) -> Pos {
    x & -64
}
pub const fn pix_round(x: Pos) -> Pos {
    (x + 32) & -64
}
pub const fn pix_ceil(x: Pos) -> Pos {
    (x + 63) & -64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_fix_rounds_like_freetype() {
        assert_eq!(mul_fix(3 << 16, 2 << 16), 6 << 16);
        assert_eq!(mul_fix(1, 0x8000), 1);
        assert_eq!(mul_fix(-1, 0x8000), -1);
        assert_eq!(mul_fix(-1000, 0x10000), -1000);
    }

    #[test]
    fn mul_div_rounds_like_freetype() {
        assert_eq!(mul_div(2048, 16, 2048), 16);
        assert_eq!(mul_div(5, 1, 2), 3);
        assert_eq!(mul_div(-5, 1, 2), -3);
        assert_eq!(mul_div(1, 1, 0), 0x7FFF_FFFF);
    }

    #[test]
    fn unit_vectors() {
        assert_eq!(vector_unit(0), Vector::new(65536, 0));
        assert_eq!(vector_unit(90 << 16), Vector::new(0, 65536));
    }
}
