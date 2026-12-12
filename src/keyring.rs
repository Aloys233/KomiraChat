#[cfg(target_os = "linux")]
use std::{
    collections::HashMap,
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use anyhow::{Context, bail};
#[cfg(target_os = "linux")]
use futures_util::StreamExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tracing::debug;
#[cfg(target_os = "linux")]
use tracing::warn;
#[cfg(target_os = "linux")]
use zbus::{
    Connection, Proxy,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
const SECRET_SERVICE_BUS: &str = "org.freedesktop.secrets";
#[cfg(target_os = "linux")]
const SECRET_SERVICE_PATH: &str = "/org/freedesktop/secrets";
#[cfg(target_os = "linux")]
const DEFAULT_COLLECTION_PATH: &str = "/org/freedesktop/secrets/aliases/default";

#[cfg(target_os = "linux")]
const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
#[cfg(target_os = "linux")]
const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
#[cfg(target_os = "linux")]
const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
#[cfg(target_os = "linux")]
const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
#[cfg(target_os = "linux")]
const PROMPT_IFACE: &str = "org.freedesktop.Secret.Prompt";

#[cfg(target_os = "linux")]
const ATTR_APP_KEY: &str = "application";
#[cfg(target_os = "linux")]
const ATTR_APP_VAL: &str = "komirachat";
#[cfg(target_os = "linux")]
const ATTR_SERVICE_KEY: &str = "service";
#[cfg(any(target_os = "linux", target_os = "macos"))]
const ATTR_SERVICE_VAL: &str = "io.komirachat.KomiraChat";
#[cfg(target_os = "linux")]
const ATTR_ENTRY_KEY: &str = "key";

#[cfg(target_os = "linux")]
const PROMPT_TIMEOUT: Duration = Duration::from_secs(30);

/// 实际承接系统密钥环存储的后端类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyringBackend {
    /// 通过 D-Bus 直连 FreeDesktop Secret Service（GNOME Keyring / KDE KWallet / KeePassXC）。
    #[cfg(target_os = "linux")]
    SecretServiceDbus,
    /// 通过 libsecret 的 `secret-tool` 命令行工具访问系统密钥环。
    #[cfg(target_os = "linux")]
    SecretToolCli,
    /// 通过 macOS 系统自带 `security` 工具访问系统钥匙串。
    #[cfg(target_os = "macos")]
    MacOsKeychain,
    /// 其他平台的系统密钥环占位类型。
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    SystemDefault,
}

impl KeyringBackend {
    pub fn display_name(self) -> &'static str {
        #[cfg(target_os = "linux")]
        match self {
            Self::SecretServiceDbus | Self::SecretToolCli => "系统安全存储",
        }
        #[cfg(target_os = "macos")]
        match self {
            Self::MacOsKeychain => "系统钥匙串",
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        match self {
            Self::SystemDefault => "系统安全存储",
        }
    }
}

/// 当前本地加密密钥库（SQLite Crypto Store）与会话凭证的实际保护状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreProtectionStatus {
    /// SQLite 密钥库已加密，且口令与会话均由系统密钥环安全保管。
    KeyringEncrypted(KeyringBackend),
    /// SQLite 密钥库已加密，但未检测到系统密钥环，口令回退保存在 0600 本地密钥文件。
    FallbackFileEncrypted,
    /// 升级前遗留的未加密会话与密钥库（退出并重新登录即可自动迁移至系统密钥环加密）。
    LegacyUnencrypted,
}

impl StoreProtectionStatus {
    pub fn label(self) -> String {
        match self {
            Self::KeyringEncrypted(backend) => format!("已开启 · {}", backend.display_name()),
            Self::FallbackFileEncrypted => "本地加密保护".to_owned(),
            Self::LegacyUnencrypted => "未加密（重新登录可开启）".to_owned(),
        }
    }

    pub fn is_ok(self) -> bool {
        matches!(self, Self::KeyringEncrypted(_))
    }
}

/// 使用操作系统 CSPRNG 生成 256-bit 高熵随机十六进制口令（用于加密本地 SQLite 密钥库）。
pub fn generate_store_passphrase() -> Result<Zeroizing<String>> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| anyhow!("failed to generate random key: {err}"))?;
    let encoded = Zeroizing::new(hex::encode(bytes));
    zeroize::Zeroize::zeroize(&mut bytes);
    Ok(encoded)
}

/// 从系统密钥环读取指定键的秘密值。
///
/// 返回 `Ok(Some((secret, backend)))` 表示命中，`Ok(None)` 表示密钥环可用但无该条目，
/// `Err(_)` 表示所有系统密钥环后端均不可用或访问被拒绝。
#[cfg(target_os = "linux")]
pub async fn get_secret(entry_key: &str) -> Result<Option<(Zeroizing<String>, KeyringBackend)>> {
    match dbus_get_secret(entry_key).await {
        Ok(Some(secret)) => Ok(Some((secret, KeyringBackend::SecretServiceDbus))),
        Ok(None) => Ok(None),
        Err(dbus_err) => {
            debug!(?dbus_err, entry_key, "D-Bus Secret Service unavailable, trying secret-tool");
            match cli_get_secret(entry_key).await {
                Ok(Some(secret)) => Ok(Some((secret, KeyringBackend::SecretToolCli))),
                Ok(None) => Ok(None),
                Err(cli_err) => Err(anyhow!(
                    "system keyring unavailable (dbus: {dbus_err}; secret-tool: {cli_err})"
                )),
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub async fn get_secret(entry_key: &str) -> Result<Option<(Zeroizing<String>, KeyringBackend)>> {
    let key = entry_key.to_owned();
    let res = tokio::task::spawn_blocking(move || {
        let output = Command::new("security")
            .args(["find-generic-password", "-s", ATTR_SERVICE_VAL, "-a", &key, "-w"])
            .output()
            .context("failed to execute macOS security lookup")?;
        if output.status.success() {
            let text = String::from_utf8(output.stdout)
                .context("keychain secret is not valid UTF-8")?;
            let trimmed = text.trim_end_matches(['\r', '\n']).to_owned();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Zeroizing::new(trimmed)))
            }
        } else if output.status.code() == Some(44) {
            // errSecItemNotFound
            Ok(None)
        } else {
            let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!("security find-generic-password failed: {err_msg}")
        }
    })
    .await
    .context("macOS keychain lookup task panicked")??;
    Ok(res.map(|secret| (secret, KeyringBackend::MacOsKeychain)))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub async fn get_secret(_entry_key: &str) -> Result<Option<(Zeroizing<String>, KeyringBackend)>> {
    Err(anyhow!("system keyring not configured on this platform"))
}

/// 向系统密钥环写入（或覆盖）指定键的秘密值。
#[cfg(target_os = "linux")]
pub async fn set_secret(entry_key: &str, label: &str, secret: &str) -> Result<KeyringBackend> {
    match dbus_set_secret(entry_key, label, secret).await {
        Ok(()) => Ok(KeyringBackend::SecretServiceDbus),
        Err(dbus_err) => {
            debug!(?dbus_err, entry_key, "D-Bus Secret Service write failed, trying secret-tool");
            match cli_set_secret(entry_key, label, secret).await {
                Ok(()) => Ok(KeyringBackend::SecretToolCli),
                Err(cli_err) => Err(anyhow!(
                    "failed to store secret in system keyring (dbus: {dbus_err}; secret-tool: {cli_err})"
                )),
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub async fn set_secret(entry_key: &str, label: &str, secret: &str) -> Result<KeyringBackend> {
    let key = entry_key.to_owned();
    let label = label.to_owned();
    let secret = Zeroizing::new(secret.to_owned());
    tokio::task::spawn_blocking(move || {
        let output = Command::new("security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                ATTR_SERVICE_VAL,
                "-a",
                &key,
                "-l",
                &label,
                "-w",
                secret.as_str(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .context("failed to execute macOS security store")?;
        if !output.status.success() {
            let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!("security add-generic-password failed: {err_msg}")
        }
        Ok(())
    })
    .await
    .context("macOS keychain store task panicked")??;
    Ok(KeyringBackend::MacOsKeychain)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub async fn set_secret(_entry_key: &str, _label: &str, _secret: &str) -> Result<KeyringBackend> {
    Err(anyhow!("system keyring not configured on this platform"))
}

/// 从系统密钥环删除指定键的条目（若后端不可用或条目不存在则静默忽略并返回日志）。
#[cfg(target_os = "linux")]
pub async fn delete_secret(entry_key: &str) {
    if let Err(err) = dbus_delete_secret(entry_key).await {
        debug!(?err, entry_key, "D-Bus Secret Service delete skipped");
        if let Err(cli_err) = cli_delete_secret(entry_key).await {
            debug!(?cli_err, entry_key, "secret-tool delete skipped");
        }
    }
}

#[cfg(target_os = "macos")]
pub async fn delete_secret(entry_key: &str) {
    let key = entry_key.to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        let status = Command::new("security")
            .args(["delete-generic-password", "-s", ATTR_SERVICE_VAL, "-a", &key])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(err) = status {
            debug!(?err, key, "macOS keychain delete skipped");
        }
    })
    .await;
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub async fn delete_secret(_entry_key: &str) {}

#[cfg(target_os = "linux")]
fn entry_attributes(entry_key: &str) -> HashMap<String, String> {
    HashMap::from([
        (ATTR_APP_KEY.to_owned(), ATTR_APP_VAL.to_owned()),
        (ATTR_SERVICE_KEY.to_owned(), ATTR_SERVICE_VAL.to_owned()),
        (ATTR_ENTRY_KEY.to_owned(), entry_key.to_owned()),
    ])
}

// ==================== FreeDesktop Secret Service (D-Bus) ====================

#[cfg(target_os = "linux")]
async fn dbus_get_secret(entry_key: &str) -> Result<Option<Zeroizing<String>>> {
    let conn = Connection::session()
        .await
        .context("failed to connect to session D-Bus")?;
    let service = Proxy::new(&conn, SECRET_SERVICE_BUS, SECRET_SERVICE_PATH, SERVICE_IFACE)
        .await
        .context("failed to create Secret.Service proxy")?;

    let (_output, session_path): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Value::from("")))
        .await
        .context("Secret.Service OpenSession failed")?;

    let result = async {
        let attrs = entry_attributes(entry_key);
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = service
            .call("SearchItems", &(attrs,))
            .await
            .context("Secret.Service SearchItems failed")?;

        let item_path = if let Some(path) = unlocked.into_iter().next() {
            path
        } else if let Some(locked_path) = locked.into_iter().next() {
            let (now_unlocked, prompt_path): (Vec<OwnedObjectPath>, OwnedObjectPath) = service
                .call("Unlock", &(vec![locked_path.as_ref()],))
                .await
                .context("Secret.Service Unlock item failed")?;
            if prompt_path.as_str() != "/" {
                resolve_dbus_prompt(&conn, &prompt_path).await?;
            }
            now_unlocked.into_iter().next().unwrap_or(locked_path)
        } else {
            return Ok(None);
        };

        let item_proxy = Proxy::new(&conn, SECRET_SERVICE_BUS, item_path.as_ref(), ITEM_IFACE)
            .await
            .context("failed to create Secret.Item proxy")?;
        let (_sess, _params, value_bytes, _content_type): (
            OwnedObjectPath,
            Vec<u8>,
            Vec<u8>,
            String,
        ) = item_proxy
            .call("GetSecret", &(session_path.as_ref(),))
            .await
            .context("Secret.Item GetSecret failed")?;

        let secret =
            String::from_utf8(value_bytes).context("keyring secret is not valid UTF-8")?;
        Ok(Some(Zeroizing::new(secret)))
    }
    .await;

    close_dbus_session(&conn, &session_path).await;
    result
}

#[cfg(target_os = "linux")]
async fn dbus_set_secret(entry_key: &str, label: &str, secret: &str) -> Result<()> {
    let conn = Connection::session()
        .await
        .context("failed to connect to session D-Bus")?;
    let service = Proxy::new(&conn, SECRET_SERVICE_BUS, SECRET_SERVICE_PATH, SERVICE_IFACE)
        .await
        .context("failed to create Secret.Service proxy")?;

    let (_output, session_path): (OwnedValue, OwnedObjectPath) = service
        .call("OpenSession", &("plain", Value::from("")))
        .await
        .context("Secret.Service OpenSession failed")?;

    let result = async {
        // 确保默认集合已解锁
        let default_col_path = ObjectPath::try_from(DEFAULT_COLLECTION_PATH)
            .context("invalid default collection object path")?;
        let (_unlocked, unlock_prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = service
            .call("Unlock", &(vec![default_col_path.clone()],))
            .await
            .context("Secret.Service Unlock default collection failed")?;
        if unlock_prompt.as_str() != "/" {
            resolve_dbus_prompt(&conn, &unlock_prompt).await?;
        }

        let collection = Proxy::new(
            &conn,
            SECRET_SERVICE_BUS,
            default_col_path,
            COLLECTION_IFACE,
        )
        .await
        .context("failed to create Secret.Collection proxy")?;

        let attrs = entry_attributes(entry_key);
        let mut props: HashMap<&str, Value<'_>> = HashMap::with_capacity(2);
        props.insert("org.freedesktop.Secret.Item.Label", Value::from(label));
        props.insert("org.freedesktop.Secret.Item.Attributes", Value::from(attrs));

        let secret_tuple = (
            session_path.as_ref(),
            Vec::<u8>::new(),
            secret.as_bytes().to_vec(),
            "text/plain; charset=utf8",
        );

        let (_item_path, prompt_path): (OwnedObjectPath, OwnedObjectPath) = collection
            .call("CreateItem", &(props, secret_tuple, true))
            .await
            .context("Secret.Collection CreateItem failed")?;

        if prompt_path.as_str() != "/" {
            resolve_dbus_prompt(&conn, &prompt_path).await?;
        }
        Ok(())
    }
    .await;

    close_dbus_session(&conn, &session_path).await;
    result
}

#[cfg(target_os = "linux")]
async fn dbus_delete_secret(entry_key: &str) -> Result<()> {
    let conn = Connection::session()
        .await
        .context("failed to connect to session D-Bus")?;
    let service = Proxy::new(&conn, SECRET_SERVICE_BUS, SECRET_SERVICE_PATH, SERVICE_IFACE)
        .await
        .context("failed to create Secret.Service proxy")?;

    let attrs = entry_attributes(entry_key);
    let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = service
        .call("SearchItems", &(attrs,))
        .await
        .context("Secret.Service SearchItems failed")?;

    for item_path in unlocked.into_iter().chain(locked) {
        let item_proxy = Proxy::new(&conn, SECRET_SERVICE_BUS, item_path.as_ref(), ITEM_IFACE)
            .await
            .context("failed to create Secret.Item proxy")?;
        let prompt_path: OwnedObjectPath = item_proxy
            .call("Delete", &())
            .await
            .context("Secret.Item Delete failed")?;
        if prompt_path.as_str() != "/" {
            resolve_dbus_prompt(&conn, &prompt_path).await?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn resolve_dbus_prompt(conn: &Connection, prompt_path: &OwnedObjectPath) -> Result<()> {
    let prompt_proxy = Proxy::new(conn, SECRET_SERVICE_BUS, prompt_path.as_ref(), PROMPT_IFACE)
        .await
        .context("failed to create Secret.Prompt proxy")?;

    let mut completed_stream = prompt_proxy
        .receive_signal("Completed")
        .await
        .context("failed to subscribe to Secret.Prompt Completed signal")?;

    prompt_proxy
        .call_noreply("Prompt", &("",))
        .await
        .context("Secret.Prompt Prompt() call failed")?;

    let signal = tokio::time::timeout(PROMPT_TIMEOUT, completed_stream.next())
        .await
        .context("timed out waiting for system keyring unlock prompt")?
        .context("Secret.Prompt Completed stream ended unexpectedly")?;

    let (dismissed, _result): (bool, OwnedValue) = signal
        .body()
        .deserialize()
        .context("failed to decode Secret.Prompt Completed payload")?;

    if dismissed {
        bail!("system keyring prompt was dismissed by user");
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn close_dbus_session(conn: &Connection, session_path: &OwnedObjectPath) {
    if let Ok(proxy) = Proxy::new(conn, SECRET_SERVICE_BUS, session_path.as_ref(), SESSION_IFACE).await
        && let Err(err) = proxy.call_noreply("Close", &()).await
    {
        warn!(?err, "failed to close Secret.Session cleanly");
    }
}

// ==================== libsecret secret-tool 备选后端 ====================

#[cfg(target_os = "linux")]
async fn cli_get_secret(entry_key: &str) -> Result<Option<Zeroizing<String>>> {
    let key = entry_key.to_owned();
    tokio::task::spawn_blocking(move || {
        let output = Command::new("secret-tool")
            .args([
                "lookup",
                ATTR_APP_KEY,
                ATTR_APP_VAL,
                ATTR_SERVICE_KEY,
                ATTR_SERVICE_VAL,
                ATTR_ENTRY_KEY,
                &key,
            ])
            .output()
            .context("failed to execute secret-tool lookup")?;

        if output.status.success() {
            let text = String::from_utf8(output.stdout)
                .context("secret-tool output is not valid UTF-8")?;
            if text.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Zeroizing::new(text)))
            }
        } else if output.status.code() == Some(1) && output.stderr.is_empty() {
            // 未查到对应条目时 secret-tool 返回退出码 1 且无 stderr
            Ok(None)
        } else {
            let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!("secret-tool lookup failed: {err_msg}")
        }
    })
    .await
    .context("secret-tool lookup task panicked")?
}

#[cfg(target_os = "linux")]
async fn cli_set_secret(entry_key: &str, label: &str, secret: &str) -> Result<()> {
    let key = entry_key.to_owned();
    let label = label.to_owned();
    let secret_bytes = Zeroizing::new(secret.as_bytes().to_vec());
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &label,
                ATTR_APP_KEY,
                ATTR_APP_VAL,
                ATTR_SERVICE_KEY,
                ATTR_SERVICE_VAL,
                ATTR_ENTRY_KEY,
                &key,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to spawn secret-tool store")?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&secret_bytes)
                .context("failed to pipe secret to secret-tool")?;
        }

        let output = child
            .wait_with_output()
            .context("failed to wait for secret-tool store")?;
        if !output.status.success() {
            let err_msg = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!("secret-tool store failed: {err_msg}");
        }
        Ok(())
    })
    .await
    .context("secret-tool store task panicked")?
}

#[cfg(target_os = "linux")]
async fn cli_delete_secret(entry_key: &str) -> Result<()> {
    let key = entry_key.to_owned();
    tokio::task::spawn_blocking(move || {
        let status = Command::new("secret-tool")
            .args([
                "clear",
                ATTR_APP_KEY,
                ATTR_APP_VAL,
                ATTR_SERVICE_KEY,
                ATTR_SERVICE_VAL,
                ATTR_ENTRY_KEY,
                &key,
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("failed to execute secret-tool clear")?;
        if !status.success() {
            bail!("secret-tool clear exited with {status}");
        }
        Ok(())
    })
    .await
    .context("secret-tool clear task panicked")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_passphrase_is_64_hex_chars_and_unique() {
        let k1 = generate_store_passphrase().expect("first key");
        let k2 = generate_store_passphrase().expect("second key");
        assert_eq!(k1.len(), 64);
        assert_eq!(k2.len(), 64);
        assert_ne!(k1.as_str(), k2.as_str());
        assert!(k1.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn protection_status_labels_and_ok_flags() {
        #[cfg(target_os = "linux")]
        {
            let ok_status =
                StoreProtectionStatus::KeyringEncrypted(KeyringBackend::SecretServiceDbus);
            assert!(ok_status.is_ok());
            assert!(ok_status.label().contains("系统安全存储"));
        }
        #[cfg(target_os = "macos")]
        {
            let ok_status =
                StoreProtectionStatus::KeyringEncrypted(KeyringBackend::MacOsKeychain);
            assert!(ok_status.is_ok());
            assert!(ok_status.label().contains("系统钥匙串"));
        }

        let fallback = StoreProtectionStatus::FallbackFileEncrypted;
        assert!(!fallback.is_ok());
        assert!(fallback.label().contains("本地加密"));

        let legacy = StoreProtectionStatus::LegacyUnencrypted;
        assert!(!legacy.is_ok());
        assert!(legacy.label().contains("未加密"));
    }
}
