/// RGBA8 → NV12（Y 平面 w*h + 交错 UV w*h/2）。BT.601 limited range。
pub fn rgba_to_nv12(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let w = w as usize;
    let h = h as usize;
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
}
