use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use matrix_sdk::{
    AuthSession,
    authentication::{matrix::MatrixSession, oauth::OAuthSession},
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use zeroize::Zeroizing;

use crate::keyring::{
    self, KeyringBackend, StoreProtectionStatus, generate_store_passphrase,
};

const KEYRING_STORE_PASSPHRASE: &str = "store_passphrase";
const KEYRING_MATRIX_SESSION: &str = "matrix_session";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefLayoutMode {
    #[default]
    Bubble,
    Compact,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefFontScale {
    Small,
    #[default]
    Normal,
    Large,
    ExtraLarge,
}

impl PrefFontScale {
    pub fn from_index(index: i32) -> Self {
        match index {
            0 => Self::Small,
            2 => Self::Large,
            3 => Self::ExtraLarge,
            _ => Self::Normal,
        }
    }

    pub fn as_index(self) -> i32 {
        match self {
            Self::Small => 0,
            Self::Normal => 1,
            Self::Large => 2,
            Self::ExtraLarge => 3,
        }
    }

    pub fn message_font_size(self) -> f32 {
        match self {
            Self::Small => 12.5,
            Self::Normal => 13.5,
            Self::Large => 15.0,
            Self::ExtraLarge => 16.5,
        }
    }
}

pub fn normalize_history_page_size(value: u16) -> u16 {
    match value {
        ..=24 => 20,
        25..=39 => 30,
        40..=74 => 50,
        75.. => 100,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppPreferences {
    pub dark_mode: bool,
    pub layout_mode: PrefLayoutMode,
    pub font_scale: PrefFontScale,
    pub use_24h_time: bool,
    pub show_state_events: bool,
    pub group_consecutive_messages: bool,
    pub default_show_room_info: bool,
    pub send_typing_notices: bool,
    pub send_read_receipts: bool,
    pub send_markdown: bool,
    pub auto_load_images: bool,
    pub history_page_size: u16,
    pub default_encrypted_rooms: bool,
    /// 点击窗口关闭按钮时最小化到系统托盘并在后台继续同步（而非退出程序）。
    pub close_to_tray: bool,
    /// 登录系统后自动启动 KomiraChat。
    pub launch_at_login: bool,
    /// 启动时不显示主窗口，仅驻留系统托盘。
    pub silent_start: bool,
    /// 后台收到新消息时发送系统桌面弹窗通知。
    pub enable_desktop_notifications: bool,
    /// 可选 HTTP / HTTPS / SOCKS5 代理地址（留空表示直连；修改后对新会话或重启生效）。
    pub proxy_url: String,
    /// 严格端到端加密模式：仅向已验证设备发送房间密钥，并要求更严格的解密信任级别。
    pub strict_e2ee_decryption: bool,
    /// 启用话题串（Threads）模式，将话题内回复归入独立话题视图。
    pub enable_threads: bool,
    /// 启用后台自动回填历史消息（改善最新消息预览、未读定位与本地搜索覆盖率）。
    pub auto_back_pagination: bool,
    /// 本地媒体磁盘缓存上限（MB，默认 256 MB）。
    pub media_cache_max_mb: u32,
    /// 本地媒体磁盘缓存最长保留天数（天，默认 30 天）。
    pub media_cache_expiry_days: u32,
    pub last_homeserver: String,
    pub last_username: String,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            dark_mode: false,
            layout_mode: PrefLayoutMode::Bubble,
            font_scale: PrefFontScale::Normal,
            use_24h_time: true,
            show_state_events: true,
            group_consecutive_messages: true,
            default_show_room_info: false,
            send_typing_notices: true,
            send_read_receipts: true,
            send_markdown: true,
            auto_load_images: true,
            history_page_size: 30,
            default_encrypted_rooms: true,
            close_to_tray: true,
            launch_at_login: false,
            silent_start: false,
            enable_desktop_notifications: true,
            proxy_url: String::new(),
            strict_e2ee_decryption: false,
            enable_threads: true,
            auto_back_pagination: true,
            media_cache_max_mb: 256,
            media_cache_expiry_days: 30,
            last_homeserver: String::new(),
            last_username: String::new(),
        }
    }
}

impl AppPreferences {
    /// 将用户可调偏好恢复为默认值，同时保留上次登录服务器与用户名记忆。
    pub fn reset_user_settings(&mut self) {
        let last_homeserver = std::mem::take(&mut self.last_homeserver);
        let last_username = std::mem::take(&mut self.last_username);
        *self = Self {
            last_homeserver,
            last_username,
            ..Self::default()
        };
    }
}

/// 持久化存储的登录会话内容（同时兼容 Matrix 密码/SSO 会话与 OAuth 2.0 会话）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredAuthData {
    OAuth { oauth_session: OAuthSession },
    Matrix { session: MatrixSession },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub homeserver: String,
    #[serde(flatten)]
    pub auth: StoredAuthData,
}

impl StoredSession {
    pub fn from_auth_session(homeserver: String, auth_session: AuthSession) -> Self {
        let auth = match auth_session {
            AuthSession::Matrix(session) => StoredAuthData::Matrix { session },
            AuthSession::OAuth(oauth_session) => StoredAuthData::OAuth {
                oauth_session: *oauth_session,
            },
            _ => unreachable!("unsupported auth session variant"),
        };
        Self { homeserver, auth }
    }

    pub fn into_auth_session(self) -> AuthSession {
        match self.auth {
            StoredAuthData::Matrix { session } => AuthSession::Matrix(session),
            StoredAuthData::OAuth { oauth_session } => {
                AuthSession::OAuth(Box::new(oauth_session))
            }
        }
    }
}

/// 加载后的会话与对应本地加密密钥库（SQLite）的解锁凭据。
pub struct LoadedSession {
    pub stored: StoredSession,
    pub store_passphrase: Option<Zeroizing<String>>,
    pub protection: StoreProtectionStatus,
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub store_dir: PathBuf,
    pub search_index_dir: PathBuf,
    pub session_file: PathBuf,
    pub store_key_file: PathBuf,
    pub prefs_file: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Result<Self> {
        let project_dirs = ProjectDirs::from("io", "komirachat", "KomiraChat")
            .context("unable to resolve XDG application directories")?;
        let data_dir = project_dirs.data_local_dir().to_path_buf();
        let config_dir = project_dirs.config_dir().to_path_buf();
        let store_dir = data_dir.join("matrix_store");
        let search_index_dir = data_dir.join("search_index");
        let session_file = data_dir.join("session.json");
        let store_key_file = data_dir.join(".store_key");
        let prefs_file = config_dir.join("preferences.json");

        std::fs::create_dir_all(&data_dir).context("failed to create data directory")?;
        std::fs::create_dir_all(&config_dir).context("failed to create config directory")?;
        std::fs::create_dir_all(&store_dir).context("failed to create matrix store directory")?;
        std::fs::create_dir_all(&search_index_dir)
            .context("failed to create search index directory")?;

        Ok(Self {
            data_dir,
            store_dir,
            search_index_dir,
            session_file,
            store_key_file,
            prefs_file,
        })
    }

    pub fn load_preferences(&self) -> AppPreferences {
        let mut prefs = match std::fs::read_to_string(&self.prefs_file) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|err| {
                warn!(?err, "failed to parse preferences.json, using defaults");
                AppPreferences::default()
            }),
            Err(_) => AppPreferences::default(),
        };
        let hs = prefs.last_homeserver.trim();
        if hs == "https://" || hs == "http://" {
            prefs.last_homeserver.clear();
        }
        prefs.history_page_size = normalize_history_page_size(prefs.history_page_size);
        prefs
    }

    pub fn save_preferences(&self, prefs: &AppPreferences) -> Result<()> {
        let json = serde_json::to_string_pretty(prefs).context("failed to serialize preferences")?;
        std::fs::write(&self.prefs_file, json).context("failed to write preferences.json")?;
        Ok(())
    }

    /// 为全新登录生成随机 256-bit SQLite 加密口令，并优先存入系统密钥环。
    /// 若系统未启用密钥环服务，则降级写入 `0o600` 本地密钥文件并明确标记降级状态。
    pub async fn prepare_fresh_store_passphrase(
        &self,
    ) -> Result<(Zeroizing<String>, StoreProtectionStatus)> {
        let passphrase = generate_store_passphrase()?;
        match keyring::set_secret(
            KEYRING_STORE_PASSPHRASE,
            "KomiraChat 本地加密保护密钥",
            &passphrase,
        )
        .await
        {
            Ok(backend) => {
                let _ = remove_if_exists(&self.store_key_file).await;
                info!(?backend, "stored SQLite crypto store passphrase in system keyring");
                Ok((passphrase, StoreProtectionStatus::KeyringEncrypted(backend)))
            }
            Err(err) => {
                warn!(
                    ?err,
                    "system keyring unavailable, falling back to restricted local key file"
                );
                write_restricted_file(&self.store_key_file, passphrase.as_bytes())
                    .await
                    .context("failed to write fallback .store_key")?;
                Ok((passphrase, StoreProtectionStatus::FallbackFileEncrypted))
            }
        }
    }

    /// 加载上次保存的会话与本地密钥库口令：
    /// 1. 优先从系统密钥环读取；
    /// 2. 兼容降级本地密钥文件；
    /// 3. 平滑兼容升级前遗留的明文 `session.json` + 未加密 SQLite 密钥库。
    pub async fn load_session_secure(&self) -> Result<Option<LoadedSession>> {
        let keyring_pass = match keyring::get_secret(KEYRING_STORE_PASSPHRASE).await {
            Ok(v) => v,
            Err(err) => {
                warn!(?err, "failed to query store passphrase from system keyring");
                None
            }
        };

        let keyring_session = match keyring::get_secret(KEYRING_MATRIX_SESSION).await {
            Ok(v) => v,
            Err(err) => {
                warn!(?err, "failed to query matrix session from system keyring");
                None
            }
        };

        if let Some((raw_session, session_backend)) = keyring_session {
            let stored: StoredSession = serde_json::from_str(&raw_session)
                .context("failed to deserialize matrix session from system keyring")?;
            if let Some((pass, pass_backend)) = keyring_pass {
                return Ok(Some(LoadedSession {
                    stored,
                    store_passphrase: Some(pass),
                    protection: StoreProtectionStatus::KeyringEncrypted(pass_backend),
                }));
            }
            if let Some(local_pass) = read_optional_secret_file(&self.store_key_file).await? {
                return Ok(Some(LoadedSession {
                    stored,
                    store_passphrase: Some(local_pass),
                    protection: StoreProtectionStatus::FallbackFileEncrypted,
                }));
            }
            info!(
                ?session_backend,
                "loaded session from keyring without store passphrase (legacy store)"
            );
            return Ok(Some(LoadedSession {
                stored,
                store_passphrase: None,
                protection: StoreProtectionStatus::LegacyUnencrypted,
            }));
        }

        // 回退读取本地 session.json（降级模式或升级前遗留会话）
        if !tokio::fs::try_exists(&self.session_file)
            .await
            .unwrap_or(false)
        {
            return Ok(None);
        }
        let raw = tokio::fs::read_to_string(&self.session_file)
            .await
            .context("failed to read session.json")?;
        let stored: StoredSession =
            serde_json::from_str(&raw).context("failed to deserialize session.json")?;

        if let Some((pass, backend)) = keyring_pass {
            return Ok(Some(LoadedSession {
                stored,
                store_passphrase: Some(pass),
                protection: StoreProtectionStatus::KeyringEncrypted(backend),
            }));
        }
        if let Some(local_pass) = read_optional_secret_file(&self.store_key_file).await? {
            return Ok(Some(LoadedSession {
                stored,
                store_passphrase: Some(local_pass),
                protection: StoreProtectionStatus::FallbackFileEncrypted,
            }));
        }

        Ok(Some(LoadedSession {
            stored,
            store_passphrase: None,
            protection: StoreProtectionStatus::LegacyUnencrypted,
        }))
    }

    /// 保存 Matrix 会话：优先写入系统密钥环（并移除磁盘明文 session.json），不可用时降级写入 0600 文件。
    pub async fn save_session_secure(
        &self,
        session: &StoredSession,
    ) -> Result<Option<KeyringBackend>> {
        let json = Zeroizing::new(
            serde_json::to_string(session).context("failed to serialize matrix session")?,
        );
        match keyring::set_secret(
            KEYRING_MATRIX_SESSION,
            "KomiraChat 登录凭证",
            &json,
        )
        .await
        {
            Ok(backend) => {
                let _ = remove_if_exists(&self.session_file).await;
                info!(?backend, "stored Matrix session in system keyring");
                Ok(Some(backend))
            }
            Err(err) => {
                warn!(
                    ?err,
                    "system keyring unavailable for session storage, writing restricted session.json"
                );
                let pretty = serde_json::to_string_pretty(session)
                    .context("failed to serialize session")?;
                write_restricted_file(&self.session_file, pretty.as_bytes())
                    .await
                    .context("failed to write session.json")?;
                Ok(None)
            }
        }
    }

    pub async fn clear_session_and_store(&self) -> Result<()> {
        keyring::delete_secret(KEYRING_MATRIX_SESSION).await;
        keyring::delete_secret(KEYRING_STORE_PASSPHRASE).await;
        remove_if_exists(&self.session_file).await?;
        remove_if_exists(&self.store_key_file).await?;
        if tokio::fs::try_exists(&self.store_dir).await.unwrap_or(false) {
            tokio::fs::remove_dir_all(&self.store_dir)
                .await
                .context("failed to clear matrix_store")?;
        }
        tokio::fs::create_dir_all(&self.store_dir)
            .await
            .context("failed to recreate matrix_store")?;
        if tokio::fs::try_exists(&self.search_index_dir)
            .await
            .unwrap_or(false)
        {
            tokio::fs::remove_dir_all(&self.search_index_dir)
                .await
                .context("failed to clear search_index")?;
        }
        tokio::fs::create_dir_all(&self.search_index_dir)
            .await
            .context("failed to recreate search_index")?;
        Ok(())
    }

    pub async fn measure_store_bytes(&self) -> u64 {
        let store_dir = self.store_dir.clone();
        tokio::task::spawn_blocking(move || compute_dir_size_bytes(&store_dir))
            .await
            .unwrap_or(0)
    }
}

async fn read_optional_secret_file(path: &Path) -> Result<Option<Zeroizing<String>>> {
    if !tokio::fs::try_exists(path).await.unwrap_or(false) {
        return Ok(None);
    }
    let raw = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("failed to read {}", path.display()))?;
    let trimmed = raw.trim().to_owned();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Zeroizing::new(trimmed)))
    }
}

async fn write_restricted_file(path: &Path, content: &[u8]) -> Result<()> {
    tokio::fs::write(path, content)
        .await
        .with_context(|| format!("failed to write {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o600);
        if let Err(err) = tokio::fs::set_permissions(path, perms).await {
            warn!(?err, path = %path.display(), "failed to restrict file permissions to 0600");
        }
    }
    Ok(())
}

fn compute_dir_size_bytes(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

async fn remove_if_exists(path: &Path) -> Result<()> {
    if tokio::fs::try_exists(path).await.unwrap_or(false) {
        tokio::fs::remove_file(path)
            .await
            .with_context(|| format!("failed to remove {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_roundtrip_defaults() {
        let prefs = AppPreferences::default();
        assert!(!prefs.dark_mode);
        assert_eq!(prefs.layout_mode, PrefLayoutMode::Bubble);
        assert_eq!(prefs.font_scale, PrefFontScale::Normal);
        assert!(prefs.use_24h_time);
        assert!(prefs.show_state_events);
        assert!(prefs.group_consecutive_messages);
        assert!(!prefs.default_show_room_info);
        assert!(prefs.send_typing_notices);
        assert!(prefs.send_read_receipts);
        assert!(prefs.send_markdown);
        assert!(prefs.auto_load_images);
        assert_eq!(prefs.history_page_size, 30);
        assert!(prefs.default_encrypted_rooms);
        assert!(prefs.close_to_tray);
        assert!(!prefs.launch_at_login);
        assert!(!prefs.silent_start);

        let json = serde_json::to_string(&prefs).expect("serialize prefs");
        let parsed: AppPreferences = serde_json::from_str(&json).expect("deserialize prefs");
        assert_eq!(parsed, prefs);
    }

    #[test]
    fn preferences_backward_compat_and_reset() {
        let legacy_json = r#"{"dark_mode":true,"layout_mode":"compact","last_homeserver":"example.com","last_username":"alice"}"#;
        let mut parsed: AppPreferences =
            serde_json::from_str(legacy_json).expect("deserialize legacy prefs");
        assert!(parsed.dark_mode);
        assert_eq!(parsed.layout_mode, PrefLayoutMode::Compact);
        assert_eq!(parsed.history_page_size, 30);
        assert!(parsed.send_markdown);
        assert!(parsed.close_to_tray);
        assert!(!parsed.launch_at_login);

        parsed.font_scale = PrefFontScale::Large;
        parsed.use_24h_time = false;
        parsed.reset_user_settings();

        assert!(!parsed.dark_mode);
        assert_eq!(parsed.layout_mode, PrefLayoutMode::Bubble);
        assert_eq!(parsed.font_scale, PrefFontScale::Normal);
        assert!(parsed.use_24h_time);
        assert_eq!(parsed.last_homeserver, "example.com");
        assert_eq!(parsed.last_username, "alice");
    }

    #[test]
    fn normalize_history_page_size_snaps_to_presets() {
        assert_eq!(normalize_history_page_size(10), 20);
        assert_eq!(normalize_history_page_size(30), 30);
        assert_eq!(normalize_history_page_size(50), 50);
        assert_eq!(normalize_history_page_size(200), 100);
    }
}
