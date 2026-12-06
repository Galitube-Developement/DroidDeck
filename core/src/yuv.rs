//! NV12 to RGBA conversion for decoded video frames.

/// The YUV matrix of a video stream (limited range).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Matrix {
    #[default]
    Bt601,
    Bt709,
}

/// An NV12 frame: a Y plane, then interleaved U/V at half resolution.
pub struct Nv12<'a> {
    pub y: &'a [u8],
    pub uv: &'a [u8],
    pub y_stride: usize,
    pub uv_stride: usize,
    pub width: usize,
    pub height: usize,
}

/// Convert to tightly packed RGBA (`width * height * 4` bytes in `out`).
pub fn nv12_to_rgba(f: &Nv12, m: Matrix, out: &mut [u8]) {
    // Integer coefficients, scaled by 256.
    let (rv, gu, gv, bu) = match m {
        Matrix::Bt601 => (409, 100, 208, 516),
        Matrix::Bt709 => (459, 55, 136, 541),
    };
    let clamp = |v: i32| (v >> 8).clamp(0, 255) as u8;
    for row in 0..f.height {
        let y_row = &f.y[row * f.y_stride..row * f.y_stride + f.width];
        let uv_row = &f.uv[(row / 2) * f.uv_stride..];
        let out_row = &mut out[row * f.width * 4..(row + 1) * f.width * 4];
        for (col, (px, &yv)) in out_row.as_chunks_mut::<4>().0.iter_mut().zip(y_row).enumerate() {
            let c = 298 * (yv as i32 - 16) + 128;
            let d = uv_row[col & !1] as i32 - 128;
            let e = uv_row[(col & !1) + 1] as i32 - 128;
            px[0] = clamp(c + rv * e);
            px[1] = clamp(c - gu * d - gv * e);
            px[2] = clamp(c + bu * d);
            px[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(y: u8, u: u8, v: u8, m: Matrix) -> [u8; 4] {
        let ys = [y; 4];
        let uv = [u, v];
        let mut out = [0u8; 16];
        nv12_to_rgba(&Nv12 { y: &ys, uv: &uv, y_stride: 2, uv_stride: 2, width: 2, height: 2 }, m, &mut out);
        assert!(out.chunks(4).all(|p| p == &out[..4]));
        [out[0], out[1], out[2], out[3]]
    }

    #[test]
    fn greys_and_primaries() {
        assert_eq!(convert(16, 128, 128, Matrix::Bt601), [0, 0, 0, 255]);
        assert_eq!(convert(235, 128, 128, Matrix::Bt601), [255, 255, 255, 255]);
        assert_eq!(convert(126, 128, 128, Matrix::Bt709), [128, 128, 128, 255]);
        // BT.601 red is Y=81, U=90, V=240.
        let [r, g, b, _] = convert(81, 90, 240, Matrix::Bt601);
        assert!(r >= 250 && g <= 3 && b <= 3, "{r} {g} {b}");
    }

    #[test]
    fn strides_and_odd_sizes() {
        // 3x3 frame with stride 4: padding bytes must be ignored.
        let y = [16, 16, 235, 99, 16, 16, 235, 99, 16, 16, 235, 99];
        let uv = [128, 128, 128, 128, 128, 128, 128, 128];
        let mut out = [0u8; 36];
        nv12_to_rgba(&Nv12 { y: &y, uv: &uv, y_stride: 4, uv_stride: 4, width: 3, height: 3 }, Matrix::Bt601, &mut out);
        assert_eq!(&out[..12], &[0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(&out[24..], &[0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255]);
    }
}
