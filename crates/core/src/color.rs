/// RGBA8 → NV12（Y 平面 w*h + 交错 UV w*h/2）。BT.601 limited range。
///
/// 使用 Q8 定点整数系数（与 libyuv 等常用实现同一组 66/129/25、-38/-74/112、
/// 112/-94/-18 系数），替代逐像素 f32 乘加 + `round()`：无浮点往返、便于 LLVM
/// 自动向量化，且结果跨平台确定。调用方需保证宽高为偶数（MF 编码器要求）。
///
/// 实现拆成 Y 面与 UV 面两遍：Y 循环体无 `x%2/y%2` 分支，是连续 4 字节→1 字节
/// 的紧映射，release 下可整体自动向量化；UV 按 2x2 块遍历（与历史单遍实现一致，
/// 取每块左上角像素）。系数值域保证 Y∈[16,235]、U/V∈[16,240]，无需逐像素 clamp。
pub fn rgba_to_nv12(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
    debug_assert!(w % 2 == 0 && h % 2 == 0, "NV12 requires even width/height");
    debug_assert_eq!(rgba.len(), w * h * 4);
    let mut out = vec![0u8; w * h * 3 / 2];
    let (y_plane, uv_plane) = out.split_at_mut(w * h);

    // Y 面：逐像素定点转换，无分支、无插值。
    for (px, y_out) in rgba.chunks_exact(4).zip(y_plane.iter_mut()) {
        let r = px[0] as i32;
        let g = px[1] as i32;
        let b = px[2] as i32;
        *y_out = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
    }

    // UV 面：每 2x2 块取左上角像素，交错写入 U,V；NV12 行跨度等于 w 字节。
    let uv_w = w / 2;
    for by in 0..h / 2 {
        let uv_row = &mut uv_plane[by * uv_w * 2..by * uv_w * 2 + w];
        let src_row = by * 2;
        for bx in 0..uv_w {
            let i = (src_row * w + bx * 2) * 4;
            let r = rgba[i] as i32;
            let g = rgba[i + 1] as i32;
            let b = rgba[i + 2] as i32;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            uv_row[bx * 2] = u as u8;
            uv_row[bx * 2 + 1] = v as u8;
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

    /// 重构前的单遍 Q8 实现（含 clamp 与 x%2/y%2 分支），用于逐字节锁定
    /// Y/UV 两遍重构的数值等价性。
    fn legacy_single_pass_q8(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 3 / 2];
        let uv_off = w * h;
        let row_bytes = w * 4;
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

    #[test]
    fn split_pass_is_byte_identical_to_legacy() {
        // 确定性 LCG 伪随机 RGBA（含 alpha=0/255 混合，转换不读 alpha）。
        let (w, h) = (64usize, 36usize);
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u8
        };
        let rgba: Vec<u8> = (0..w * h * 4).map(|_| next()).collect();
        let got = rgba_to_nv12(&rgba, w as u32, h as u32);
        let want = legacy_single_pass_q8(&rgba, w, h);
        assert_eq!(got, want, "split-pass NV12 differs from legacy single-pass");
    }
}
