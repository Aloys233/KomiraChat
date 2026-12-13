use qrcode::{Color, QrCode};

use crate::bridge::DecodedImage;

/// 将 `QrCode` 矩阵渲染为高清无锯齿 RGBA 图像（白底黑块 + 四周 4 模块静音区）。
pub fn render_qr_code_to_image(code: &QrCode, target_size_px: u32) -> DecodedImage {
    let module_width = u32::try_from(code.width()).unwrap_or(21).max(1);
    let quiet_zone: u32 = 4;
    let total_modules = module_width + quiet_zone * 2;
    let scale = (target_size_px / total_modules).max(4);
    let img_size = total_modules * scale;

    let mut rgba = vec![255u8; (img_size as usize) * (img_size as usize) * 4];
    let colors = code.to_colors();

    for my in 0..module_width {
        for mx in 0..module_width {
            let idx = (my * module_width + mx) as usize;
            if colors.get(idx).copied() != Some(Color::Dark) {
                continue;
            }
            let px0 = (mx + quiet_zone) * scale;
            let py0 = (my + quiet_zone) * scale;
            for dy in 0..scale {
                let row_offset = ((py0 + dy) * img_size + px0) as usize * 4;
                for dx in 0..scale {
                    let p = row_offset + (dx as usize) * 4;
                    rgba[p] = 18;
                    rgba[p + 1] = 18;
                    rgba[p + 2] = 22;
                    rgba[p + 3] = 255;
                }
            }
        }
    }

    DecodedImage {
        width: img_size,
        height: img_size,
        rgba,
    }
}

/// 将任意字节序列编码为二维码图像（可用于分享房间链接、登录二维码等）。
pub fn encode_bytes_to_qr_image(bytes: &[u8], target_size_px: u32) -> Option<DecodedImage> {
    let code = QrCode::new(bytes).ok()?;
    Some(render_qr_code_to_image(&code, target_size_px))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_qr_into_square_rgba_buffer() {
        let img = encode_bytes_to_qr_image(b"https://matrix.to/#/#komira:example.com", 240)
            .expect("encode qr");
        assert_eq!(img.width, img.height);
        assert!(img.width >= 100);
        assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
        // 左上角静音区应为纯白
        assert_eq!(&img.rgba[0..4], &[255, 255, 255, 255]);
    }
}
