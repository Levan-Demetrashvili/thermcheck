//! App icon drawn in code: a teal rounded square with a white heartbeat line.

const TEAL: [f32; 3] = [20.0, 160.0, 140.0];
const LINE: [(f32, f32); 7] =
    [(0.14, 0.55), (0.34, 0.55), (0.42, 0.33), (0.52, 0.74), (0.60, 0.48), (0.66, 0.55), (0.86, 0.55)];

fn seg_dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    let (cx, cy) = (a.0 + t * dx - p.0, a.1 + t * dy - p.1);
    (cx * cx + cy * cy).sqrt()
}

fn in_rounded_rect(x: f32, y: f32, r: f32) -> bool {
    let cx = x.clamp(r, 1.0 - r);
    let cy = y.clamp(r, 1.0 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// RGBA pixels (straight alpha), `size` x `size`.
pub fn rgba(size: u32) -> Vec<u8> {
    const SS: u32 = 4; // 4x4 supersampling for smooth edges
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    let half_w = 0.0375;
    for py in 0..size {
        for px in 0..size {
            let (mut cover, mut white) = (0.0f32, 0.0f32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) / size as f32;
                    if in_rounded_rect(x, y, 0.22) {
                        cover += 1.0;
                        let d = LINE.windows(2).map(|w| seg_dist((x, y), w[0], w[1])).fold(f32::MAX, f32::min);
                        if d <= half_w {
                            white += 1.0;
                        }
                    }
                }
            }
            let n = (SS * SS) as f32;
            if cover == 0.0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let w = white / cover;
            let px_rgb = |c: f32| (c * (1.0 - w) + 255.0 * w).round() as u8;
            out.extend_from_slice(&[
                px_rgb(TEAL[0]),
                px_rgb(TEAL[1]),
                px_rgb(TEAL[2]),
                (cover / n * 255.0).round() as u8,
            ]);
        }
    }
    out
}

/// A Windows .ico file holding the icon at each of `sizes` (32-bit BMP entries).
/// Used by build.rs to give the exe and the installer their icon.
#[cfg_attr(not(test), allow(dead_code))] // only build.rs and the tests call it
pub fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&s| ico_bitmap(s)).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]); // reserved, type = icon
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&size, img) in sizes.iter().zip(&images) {
        let dim = if size >= 256 { 0 } else { size as u8 }; // 0 means 256
        out.extend_from_slice(&[dim, dim, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += img.len() as u32;
    }
    for img in images {
        out.extend_from_slice(&img);
    }
    out
}

/// BITMAPINFOHEADER + bottom-up BGRA pixels + an all-zero AND mask.
#[cfg_attr(not(test), allow(dead_code))]
fn ico_bitmap(size: u32) -> Vec<u8> {
    let px = rgba(size);
    let mask_row = size.div_ceil(32) * 4;
    let mut out = Vec::new();
    for v in [40u32, size, size * 2] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    for v in [0u32, size * size * 4 + mask_row * size, 0, 0, 0, 0] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            out.extend_from_slice(&[px[i + 2], px[i + 1], px[i], px[i + 3]]);
        }
    }
    out.resize(out.len() + (mask_row * size) as usize, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ico_file_layout() {
        let sizes = [16u32, 32, 256];
        let f = ico(&sizes);
        let u16_at = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([f[i], f[i + 1], f[i + 2], f[i + 3]]);
        assert_eq!((u16_at(0), u16_at(2), u16_at(4)), (0, 1, 3));
        let mut end = 6 + 16 * 3;
        for (n, &size) in sizes.iter().enumerate() {
            let e = 6 + 16 * n;
            assert_eq!(f[e] as u32, size % 256, "width byte (0 = 256)");
            assert_eq!(u16_at(e + 6), 32);
            let (len, off) = (u32_at(e + 8) as usize, u32_at(e + 12) as usize);
            assert_eq!(off, end, "images are packed in order");
            assert_eq!(u32_at(off), 40, "BITMAPINFOHEADER");
            assert_eq!(u32_at(off + 4), size);
            assert_eq!(u32_at(off + 8), size * 2, "height includes the AND mask");
            assert_eq!(len, 40 + (size * size * 4 + size.div_ceil(32) * 4 * size) as usize);
            end = off + len;
        }
        assert_eq!(end, f.len());
    }

    #[test]
    fn icon_shape() {
        for size in [16u32, 32, 64] {
            let px = rgba(size);
            assert_eq!(px.len(), (size * size * 4) as usize);
            let at = |x: u32, y: u32| &px[((y * size + x) * 4) as usize..((y * size + x) * 4 + 4) as usize];
            assert_eq!(at(0, 0)[3], 0, "rounded corner is transparent");
            assert_eq!(at(size - 1, size - 1)[3], 0);
            assert_eq!(at(size / 2, size / 8)[3], 255, "inside is opaque");
        }
        let px = rgba(64);
        let has_white = px.chunks(4).any(|p| p[0] > 240 && p[1] > 240 && p[2] > 240 && p[3] == 255);
        let has_teal = px.chunks(4).any(|p| p == [20, 160, 140, 255]);
        assert!(has_white && has_teal);
    }
}
