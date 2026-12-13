//! 系统托盘与后台驻留相关的辅助逻辑：托盘图标、托盘可用性探测与单实例守护。

use std::{
    fs::File,
    path::{Path, PathBuf},
};

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tracing::warn;

const ICON_SIZE: u32 = 64;
const TRAY_LOGO_PNG: &[u8] = include_bytes!("../ui/assets/logo_64.png");
const SHOW_REQUEST_FILE: &str = "show.request";
const LOCK_FILE: &str = "komirachat.lock";

/// 从嵌入的 64×64 应用 Logo PNG 解码生成系统托盘图标。
pub fn tray_icon_image() -> Image {
    match image::load_from_memory(TRAY_LOGO_PNG) {
        Ok(img) => {
            let rgba = img.into_rgba8();
            let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                rgba.as_raw(),
                rgba.width(),
                rgba.height(),
            );
            Image::from_rgba8(buffer)
        }
        Err(err) => {
            warn!(?err, "failed to decode embedded tray logo");
            Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::new(ICON_SIZE, ICON_SIZE))
        }
    }
}

/// 当前桌面环境是否存在可用的系统托盘宿主。
///
/// Linux 下检查会话总线上是否有 `StatusNotifierWatcher`（部分 GNOME 环境默认没有托盘），
/// 避免窗口被隐藏后用户无法找回；Windows / macOS 始终可用。
#[cfg(target_os = "linux")]
pub fn is_available() -> bool {
    use zbus::{blocking::Connection, blocking::fdo::DBusProxy, names::BusName};

    let probe = || -> zbus::Result<bool> {
        let conn = Connection::session()?;
        let dbus = DBusProxy::new(&conn)?;
        let name = BusName::try_from("org.kde.StatusNotifierWatcher")?;
        Ok(dbus.name_has_owner(name)?)
    };
    match probe() {
        Ok(available) => available,
        Err(err) => {
            warn!(?err, "failed to probe StatusNotifierWatcher");
            false
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn is_available() -> bool {
    true
}

/// 单实例守护：持有锁文件期间视为主实例。
pub struct InstanceGuard {
    _lock: File,
    request_file: PathBuf,
}

pub enum InstanceRole {
    /// 当前进程是唯一实例。
    Primary(InstanceGuard),
    /// 已有实例在运行，已通知其显示主窗口，当前进程应退出。
    Secondary,
}

impl InstanceGuard {
    pub fn acquire(data_dir: &Path) -> std::io::Result<InstanceRole> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data_dir.join(LOCK_FILE))?;
        let request_file = data_dir.join(SHOW_REQUEST_FILE);
        match lock.try_lock() {
            Ok(()) => {
                // 清理上次遗留的唤醒请求
                let _ = std::fs::remove_file(&request_file);
                Ok(InstanceRole::Primary(Self {
                    _lock: lock,
                    request_file,
                }))
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                std::fs::write(&request_file, b"show")?;
                Ok(InstanceRole::Secondary)
            }
            Err(std::fs::TryLockError::Error(err)) => Err(err),
        }
    }

    /// 取走其他实例发来的「显示主窗口」请求。
    pub fn take_show_request(&self) -> bool {
        std::fs::remove_file(&self.request_file).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_has_expected_size() {
        let img = tray_icon_image();
        assert_eq!(img.size().width, ICON_SIZE);
        assert_eq!(img.size().height, ICON_SIZE);
    }

    #[test]
    fn second_instance_signals_primary() {
        let dir = std::env::temp_dir().join(format!("komira-instance-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let InstanceRole::Primary(guard) = InstanceGuard::acquire(&dir).expect("first") else {
            panic!("first instance should be primary");
        };
        assert!(!guard.take_show_request());
        assert!(matches!(
            InstanceGuard::acquire(&dir).expect("second"),
            InstanceRole::Secondary
        ));
        assert!(guard.take_show_request());
        assert!(!guard.take_show_request());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
