//! 跨平台「开机自启动」管理：
//! - Linux：`$XDG_CONFIG_HOME/autostart/komirachat.desktop`
//! - macOS：`~/Library/LaunchAgents/io.komirachat.KomiraChat.plist`
//! - Windows：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`

use anyhow::{Context, Result};

/// 开启或关闭开机自启动（幂等）。开启时会以当前可执行文件路径覆盖旧条目。
pub fn set_enabled(enabled: bool) -> Result<()> {
    if enabled {
        let exe = std::env::current_exe().context("无法获取当前可执行文件路径")?;
        platform::install(&exe)
    } else {
        platform::uninstall()
    }
}

/// 系统中当前是否已存在自启动条目。
pub fn is_enabled() -> bool {
    platform::exists()
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::PathBuf;

    use anyhow::{Context, Result};

    const AUTOSTART_ID: &str = "komirachat";

    fn entry_path() -> Result<PathBuf> {
        let dirs = directories::BaseDirs::new().context("无法解析用户配置目录")?;
        Ok(dirs
            .config_dir()
            .join("autostart")
            .join(format!("{AUTOSTART_ID}.desktop")))
    }

    /// 按 Desktop Entry 规范转义 `Exec` 中的可执行文件路径。
    fn quote_exec(path: &str) -> String {
        let mut out = String::with_capacity(path.len() + 2);
        out.push('"');
        for ch in path.chars() {
            match ch {
                '"' | '`' | '$' | '\\' => {
                    out.push('\\');
                    out.push(ch);
                }
                '%' => out.push_str("%%"),
                _ => out.push(ch),
            }
        }
        out.push('"');
        out
    }

    pub fn install(exe: &std::path::Path) -> Result<()> {
        let path = entry_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("无法创建 autostart 目录")?;
        }
        let content = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=KomiraChat\n\
             Comment=KomiraChat Matrix 客户端\n\
             Exec={}\n\
             Terminal=false\n\
             Categories=Network;InstantMessaging;\n\
             X-GNOME-Autostart-enabled=true\n",
            quote_exec(&exe.to_string_lossy())
        );
        std::fs::write(&path, content)
            .with_context(|| format!("无法写入 {}", path.display()))
    }

    pub fn uninstall() -> Result<()> {
        let path = entry_path()?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("无法删除 {}", path.display())),
        }
    }

    pub fn exists() -> bool {
        entry_path().is_ok_and(|p| p.exists())
    }

    #[cfg(test)]
    pub(super) fn quote_exec_for_test(path: &str) -> String {
        quote_exec(path)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::path::PathBuf;

    use anyhow::{Context, Result};

    const LABEL: &str = "io.komirachat.KomiraChat";

    fn entry_path() -> Result<PathBuf> {
        let dirs = directories::BaseDirs::new().context("无法解析用户目录")?;
        Ok(dirs
            .home_dir()
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist")))
    }

    fn xml_escape(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    pub fn install(exe: &std::path::Path) -> Result<()> {
        let path = entry_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("无法创建 LaunchAgents 目录")?;
        }
        let content = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n\
             <dict>\n\
             \t<key>Label</key>\n\
             \t<string>{LABEL}</string>\n\
             \t<key>ProgramArguments</key>\n\
             \t<array>\n\
             \t\t<string>{}</string>\n\
             \t</array>\n\
             \t<key>RunAtLoad</key>\n\
             \t<true/>\n\
             </dict>\n\
             </plist>\n",
            xml_escape(&exe.to_string_lossy())
        );
        std::fs::write(&path, content)
            .with_context(|| format!("无法写入 {}", path.display()))
    }

    pub fn uninstall() -> Result<()> {
        let path = entry_path()?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| format!("无法删除 {}", path.display())),
        }
    }

    pub fn exists() -> bool {
        entry_path().is_ok_and(|p| p.exists())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use anyhow::{Context, Result};
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "KomiraChat";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn reg() -> Command {
        let mut cmd = Command::new("reg");
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    pub fn install(exe: &std::path::Path) -> Result<()> {
        let value = format!("\"{}\"", exe.display());
        let status = reg()
            .args(["add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d"])
            .arg(value)
            .arg("/f")
            .status()
            .context("无法执行 reg.exe")?;
        anyhow::ensure!(status.success(), "写入注册表自启动项失败: {status}");
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        if !exists() {
            return Ok(());
        }
        let status = reg()
            .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
            .status()
            .context("无法执行 reg.exe")?;
        anyhow::ensure!(status.success(), "删除注册表自启动项失败: {status}");
        Ok(())
    }

    pub fn exists() -> bool {
        reg()
            .args(["query", RUN_KEY, "/v", VALUE_NAME])
            .output()
            .is_ok_and(|out| out.status.success())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod platform {
    use anyhow::Result;

    pub fn install(_exe: &std::path::Path) -> Result<()> {
        anyhow::bail!("当前平台暂不支持开机自启动")
    }

    pub fn uninstall() -> Result<()> {
        Ok(())
    }

    pub fn exists() -> bool {
        false
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn exec_path_is_quoted_and_escaped() {
        assert_eq!(
            super::platform::quote_exec_for_test("/opt/my app/komira$chat"),
            "\"/opt/my app/komira\\$chat\""
        );
        assert_eq!(super::platform::quote_exec_for_test("/a%b"), "\"/a%%b\"");
    }
}
