/// RGBA8 → NV12（Y 平面 w*h + 交错 UV w*h/2）。BT.601 limited range。
///
/// 使用 Q8 定点整数系数（与 libyuv 等常用实现同一组 66/129/25、-38/-74/112、
/// 112/-94/-18 系数），替代逐像素 f32 乘加 + `round()`：无浮点往返、便于 LLVM
/// 自动向量化，且结果跨平台确定。调用方需保证宽高为偶数（MF 编码器要求）。
pub fn rgba_to_nv12(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    debug_assert!(w % 2 == 0 && h % 2 == 0, "NV12 requires even width/height");
    debug_assert_eq!(rgba.len(), w * h * 4);
    let mut out = vec![0u8; w * h * 3 / 2];
    let uv_off = w * h;
    let row_bytes = w * 4;
    // 单遍扫描同时写 Y 与 2x2 子采样的 UV（与历史实现相同的遍历结构，避免两遍访存）。
    for (y, row) in rgba.chunks_exact(row_bytes).enumerate().take(h) {
        let y_row = y * w;
        let uv_row = uv_off + (y / 2) * w;
        for x in 0..w {
            let i = x * 4;
            let r = row[i] as i32;
            let g = row[i + 1] as i32;
            let b = row[i + 2] as i32;
            let yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            out[y_row + x] = yy.clamp(0, 255) as u8;
            if y % 2 == 0 && x % 2 == 0 {
                let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                let uv = uv_row + x;
                out[uv] = u.clamp(0, 255) as u8;
                out[uv + 1] = v.clamp(0, 255) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_size_and_white() {
        let rgba = vec![255u8; 2 * 2 * 4];
        let nv12 = rgba_to_nv12(&rgba, 2, 2);
        assert_eq!(nv12.len(), (2 * 2 * 3 / 2) as usize); // 6
        assert!(nv12[0] >= 230 && nv12[0] <= 240, "Y={}", nv12[0]);
        assert_eq!(nv12[4], 128); // U
        assert_eq!(nv12[5], 128); // V
    }

    #[test]
    fn nv12_black() {
        let rgba = vec![0u8; 4 * 4 * 4];
        let nv12 = rgba_to_nv12(&rgba, 4, 4);
        assert_eq!(nv12.len(), (4 * 4 * 3 / 2) as usize);
        assert!(nv12[0] <= 20, "black Y={}", nv12[0]); // ≈16
        assert_eq!(nv12[16], 128);
        assert_eq!(nv12[17], 128);
    }

    #[test]
    fn nv12_red_uv_not_neutral() {
        // 纯红 R=255,G=0,B=0 → U≈90, V≈240
        let mut rgba = vec![0u8; 2 * 2 * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = 255;
            px[3] = 255;
        }
        let nv12 = rgba_to_nv12(&rgba, 2, 2);
        assert!((85..=95).contains(&nv12[4]), "red U={}", nv12[4]);
        assert!((235..=245).contains(&nv12[5]), "red V={}", nv12[5]);
    }

    /// 旧 f32 参考实现，仅用于验证定点整数版的数值等价性。
    fn reference_rgba_to_nv12(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 3 / 2];
        let uv_off = w * h;
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let r = rgba[i] as f32;
                let g = rgba[i + 1] as f32;
                let b = rgba[i + 2] as f32;
                let yy = (0.257 * r + 0.504 * g + 0.098 * b + 16.0)
                    .round()
                    .clamp(0.0, 255.0);
                out[y * w + x] = yy as u8;
                if x % 2 == 0 && y % 2 == 0 {
                    let u = (-0.148 * r - 0.291 * g + 0.439 * b + 128.0)
                        .round()
                        .clamp(0.0, 255.0);
                    let v = (0.439 * r - 0.368 * g - 0.071 * b + 128.0)
                        .round()
                        .clamp(0.0, 255.0);
                    let uv = uv_off + (y / 2) * w + x;
                    out[uv] = u as u8;
                    out[uv + 1] = v as u8;
                }
            }
        }
        out
    }

    #[test]
    fn integer_matches_f32_reference_within_two_levels() {
        let (w, h) = (26usize, 14usize); // 偶数宽高，覆盖非 2 幂尺寸
        let levels = [0u8, 1, 16, 64, 128, 200, 255];
        let mut rgba = Vec::with_capacity(w * h * 4);
        for idx in 0..w * h {
            rgba.extend_from_slice(&[
                levels[(idx * 3) % levels.len()],
                levels[(idx * 5 + 2) % levels.len()],
                levels[(idx * 7 + 4) % levels.len()],
                255,
            ]);
        }
        let got = rgba_to_nv12(&rgba, w as u32, h as u32);
        let want = reference_rgba_to_nv12(&rgba, w, h);
        assert_eq!(got.len(), want.len());
        for (i, (a, b)) in got.iter().zip(want.iter()).enumerate() {
            assert!(
                (*a as i16 - *b as i16).abs() <= 2,
                "NV12 byte {i} differs: integer={a} f32={b}"
            );
        }
    }
}
