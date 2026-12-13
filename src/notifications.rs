use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::sync::Mutex;
use tracing::debug;

/// 跨平台桌面系统通知发送器，带基础节流保护避免同步风暴刷屏。
#[derive(Clone)]
pub struct DesktopNotifier {
    enabled: Arc<AtomicBool>,
    last_sent: Arc<Mutex<Option<Instant>>>,
}

impl DesktopNotifier {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            last_sent: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 异步发送一条桌面通知（最多每 600ms 一条，防止批量消息瞬间刷屏）。
    pub async fn notify(&self, title: String, body: String) {
        if !self.is_enabled() {
            return;
        }
        let trimmed_title = title.trim();
        let trimmed_body = body.trim();
        if trimmed_title.is_empty() && trimmed_body.is_empty() {
            return;
        }

        {
            let mut guard = self.last_sent.lock().await;
            let now = Instant::now();
            if let Some(prev) = *guard
                && now.duration_since(prev) < Duration::from_millis(600)
            {
                return;
            }
            *guard = Some(now);
        }

        let summary = truncate_notification_text(trimmed_title, 96);
        let content = truncate_notification_text(trimmed_body, 220);

        #[cfg(target_os = "linux")]
        {
            if send_linux_dbus_notification(&summary, &content).await.is_ok() {
                return;
            }
            let _ = tokio::task::spawn_blocking(move || {
                let _ = std::process::Command::new("notify-send")
                    .args(["--app-name=KomiraChat", &summary, &content])
                    .status();
            })
            .await;
        }

        #[cfg(target_os = "macos")]
        {
            let _ = tokio::task::spawn_blocking(move || {
                let escaped_title = summary.replace('\\', "\\\\").replace('"', "\\\"");
                let escaped_body = content.replace('\\', "\\\\").replace('"', "\\\"");
                let script = format!(
                    "display notification \"{escaped_body}\" with title \"{escaped_title}\""
                );
                let _ = std::process::Command::new("osascript")
                    .args(["-e", &script])
                    .status();
            })
            .await;
        }

        #[cfg(target_os = "windows")]
        {
            let _ = tokio::task::spawn_blocking(move || {
                let escaped_title = summary.replace('\'', "''");
                let escaped_body = content.replace('\'', "''");
                let script = format!(
                    "Add-Type -AssemblyName System.Windows.Forms; \
                     $n = New-Object System.Windows.Forms.NotifyIcon; \
                     $n.Icon = [System.Drawing.SystemIcons]::Information; \
                     $n.Visible = $true; \
                     $n.ShowBalloonTip(4000, '{escaped_title}', '{escaped_body}', [System.Windows.Forms.ToolTipIcon]::Info); \
                     Start-Sleep -Milliseconds 100; \
                     $n.Dispose()"
                );
                let _ = std::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", &script])
                    .status();
            })
            .await;
        }
    }
}

#[cfg(target_os = "linux")]
async fn send_linux_dbus_notification(summary: &str, body: &str) -> Result<(), zbus::Error> {
    use std::collections::HashMap;
    use zbus::zvariant::Value;

    let connection = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await?;

    let actions: Vec<&str> = Vec::new();
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("desktop-entry", Value::from("komirachat"));

    let _id: u32 = proxy
        .call(
            "Notify",
            &(
                "KomiraChat",
                0u32,
                "komirachat",
                summary,
                body,
                actions,
                hints,
                5000i32,
            ),
        )
        .await?;
    debug!("sent desktop notification via org.freedesktop.Notifications");
    Ok(())
}

fn truncate_notification_text(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_chars * 4));
    for (idx, ch) in input.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        if ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_notification_replaces_newlines_and_caps_length() {
        assert_eq!(truncate_notification_text("hello\nworld", 20), "hello world");
        assert_eq!(truncate_notification_text("abcdef", 4), "abcd…");
    }
}
