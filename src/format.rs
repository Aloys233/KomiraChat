use chrono::{DateTime, Local, TimeZone};

/// 克制的 Apple 中性石墨/蓝灰系头像色板，避免花哨高饱和混搭。
const AVATAR_PALETTE: &[(u8, u8, u8)] = &[
    (0, 113, 227),   // Apple Blue
    (66, 133, 214),  // Slate Blue
    (90, 108, 128),  // Cool Steel
    (110, 110, 115), // Apple Neutral Gray
    (72, 72, 74),    // Graphite
    (52, 120, 168),  // Ocean Muted
    (88, 117, 138),  // Mist Blue
    (99, 99, 102),   // Space Gray
];

/// 根据 Matrix ID 稳定生成一个克制雅致的 RGB 颜色。
pub fn color_rgb_for_id(id: &str) -> (u8, u8, u8) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let idx = (hash as usize) % AVATAR_PALETTE.len();
    AVATAR_PALETTE[idx]
}

/// 提取用于头像占位符的首字符（跳过 `@` / `#` / `!` 前缀）。
pub fn avatar_initial(name: &str) -> String {
    let trimmed = name
        .trim()
        .trim_start_matches(['@', '#', '!'])
        .trim();
    match trimmed.chars().next() {
        Some(ch) => ch.to_uppercase().collect(),
        None => "?".to_owned(),
    }
}

/// 将多行文本折叠为干净的单行摘要（用于房间列表预览、顶栏副标题和引用预览）。
pub fn collapse_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(160));
    for part in input.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

/// 等比计算图片在聊天气泡中的展示宽高，避免拉伸变形或黑边。
pub fn fit_image_dimensions(
    width: u32,
    height: u32,
    max_w: u32,
    max_h: u32,
    min_w: u32,
    min_h: u32,
) -> (i32, i32) {
    if width == 0 || height == 0 {
        return (
            i32::try_from(min_w).unwrap_or(160),
            i32::try_from(min_h).unwrap_or(120),
        );
    }

    let wf = f64::from(width);
    let hf = f64::from(height);
    let max_wf = f64::from(max_w);
    let max_hf = f64::from(max_h);

    let scale = (max_wf / wf).min(max_hf / hf).min(1.0);
    let mut out_w = (wf * scale).round();
    let mut out_h = (hf * scale).round();

    let min_wf = f64::from(min_w);
    let min_hf = f64::from(min_h);
    if out_w < min_wf {
        out_w = min_wf;
    }
    if out_h < min_hf {
        out_h = min_hf;
    }

    (out_w as i32, out_h as i32)
}

/// 根据文件扩展名推断常见 MIME 类型（用于图片与文件附件上传）。
pub fn guess_mime_from_path(path: &std::path::Path) -> mime::Mime {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);

    let mime_str = match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("txt" | "md" | "rs" | "toml" | "json") => "text/plain",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    };

    mime_str
        .parse()
        .unwrap_or(mime::APPLICATION_OCTET_STREAM)
}

/// 解析登录时的服务器目标（支持根域名自动 `.well-known` 委派、二级域名/完整 URL，或从 `@user:domain` 自动提取）。
pub fn resolve_server_target(homeserver_input: &str, username_input: &str) -> Result<String, String> {
    let trimmed_hs = homeserver_input.trim();
    if !trimmed_hs.is_empty() && trimmed_hs != "https://" && trimmed_hs != "http://" {
        return Ok(trimmed_hs.to_owned());
    }

    let trimmed_user = username_input.trim();
    if let Some(rest) = trimmed_user.strip_prefix('@')
        && let Some((_, server_name)) = rest.split_once(':')
    {
        let server_name = server_name.trim();
        if !server_name.is_empty() {
            return Ok(server_name.to_owned());
        }
    }

    Err("请输入服务器地址（如 example.com），或填写完整用户名（如 @alice:example.com）。".to_owned())
}

/// 按 24 小时制或 12 小时制格式化毫秒级时间戳。
pub fn format_time_with_clock(millis: i64, use_24h: bool) -> String {
    let Some(dt) = millis_to_local(millis) else {
        return String::new();
    };
    if use_24h {
        dt.format("%H:%M").to_string()
    } else {
        let period = if dt.format("%p").to_string() == "AM" {
            "上午"
        } else {
            "下午"
        };
        format!("{period} {}", dt.format("%I:%M"))
    }
}

/// 将房间最后消息时间格式化为简短易读格式（今天显示时分，昨天显示 `昨天`，其余显示 `MM-DD`）。
pub fn format_room_timestamp_with_clock(millis: i64, use_24h: bool) -> String {
    let Some(dt) = millis_to_local(millis) else {
        return String::new();
    };
    let today = Local::now().date_naive();
    let msg_date = dt.date_naive();
    if msg_date == today {
        format_time_with_clock(millis, use_24h)
    } else if Some(msg_date) == today.pred_opt() {
        "昨天".to_owned()
    } else if msg_date.format("%Y").to_string() == today.format("%Y").to_string() {
        dt.format("%m-%d").to_string()
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

/// 将字节大小格式化为人类可读字符串（如 `1.8 MB`）。
pub fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 将 Ed25519 设备指纹按 4 字符一组以空格分隔，便于人工核对。
pub fn format_device_fingerprint(raw: &str) -> String {
    let clean: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(clean.len() + clean.len() / 4);
    for (idx, ch) in clean.chars().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// 将时间线日期分割线时间戳格式化为中文日期标签。
pub fn format_date_divider(millis: i64) -> String {
    let Some(dt) = millis_to_local(millis) else {
        return String::new();
    };
    let today = Local::now().date_naive();
    let msg_date = dt.date_naive();
    if msg_date == today {
        "今天".to_owned()
    } else if Some(msg_date) == today.pred_opt() {
        "昨天".to_owned()
    } else {
        dt.format("%Y年%m月%d日").to_string()
    }
}

fn millis_to_local(millis: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(millis).single()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn resolve_server_supports_domain_url_and_mxid() {
        assert_eq!(
            resolve_server_target("example.com", "alice").expect("bare domain"),
            "example.com"
        );
        assert_eq!(
            resolve_server_target("https://matrix.example.com", "alice").expect("full url"),
            "https://matrix.example.com"
        );
        assert_eq!(
            resolve_server_target("", "@alice:example.com").expect("mxid fallback"),
            "example.com"
        );
        assert_eq!(
            resolve_server_target("https://", "@alice:example.com").expect("ignore bare scheme"),
            "example.com"
        );
        assert!(resolve_server_target("", "alice").is_err());
    }

    #[test]
    fn avatar_initial_handles_sigils_and_cjk() {
        assert_eq!(avatar_initial("@alice:example.com"), "A");
        assert_eq!(avatar_initial("#general:example.com"), "G");
        assert_eq!(avatar_initial("猫娘茶馆"), "猫");
        assert_eq!(avatar_initial(""), "?");
    }

    #[test]
    fn collapse_single_line_flattens_newlines_and_whitespace() {
        assert_eq!(
            collapse_single_line("频道：@demo\n官网：example.com\r\n  禁止广告\t规则"),
            "频道：@demo 官网：example.com 禁止广告 规则"
        );
        assert_eq!(collapse_single_line("   \n\t  "), "");
    }

    #[test]
    fn color_is_deterministic() {
        assert_eq!(
            color_rgb_for_id("@alice:tuwunel.local"),
            color_rgb_for_id("@alice:tuwunel.local")
        );
    }

    #[test]
    fn fit_image_dimensions_preserves_aspect_ratio() {
        let (w, h) = fit_image_dimensions(1920, 1080, 320, 240, 120, 80);
        assert_eq!(w, 320);
        assert_eq!(h, 180);

        let (pw, ph) = fit_image_dimensions(600, 1200, 320, 240, 120, 80);
        assert_eq!(pw, 120);
        assert_eq!(ph, 240);
    }

    #[test]
    fn guess_mime_handles_common_extensions() {
        assert_eq!(guess_mime_from_path(Path::new("photo.PNG")), mime::IMAGE_PNG);
        assert_eq!(guess_mime_from_path(Path::new("doc.pdf")), "application/pdf");
        assert_eq!(
            guess_mime_from_path(Path::new("unknown.bin")),
            mime::APPLICATION_OCTET_STREAM
        );
    }

    #[test]
    fn format_byte_size_scales_units() {
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(2048), "2.0 KB");
        assert_eq!(format_byte_size(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn format_device_fingerprint_groups_by_four() {
        assert_eq!(
            format_device_fingerprint("ABCDEFGH123456"),
            "ABCD EFGH 1234 56"
        );
        assert_eq!(format_device_fingerprint("   "), "");
    }
}
