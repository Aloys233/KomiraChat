use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use matrix_sdk::{
    Client,
    ruma::{
        OwnedDeviceId,
        api::client::uiaa::{self, MatrixUserIdentifier, Password, UserIdentifier},
    },
};
use matrix_sdk_base::crypto::{CollectStrategy, DecryptionSettings, TrustRequirement};
use matrix_sdk_ui::unable_to_decrypt_hook::{
    UnableToDecryptHook, UnableToDecryptInfo, UtdHookManager,
};
use tracing::{info, warn};

/// 根据用户偏好返回解密信任级别配置。
pub fn decryption_settings_for_pref(strict: bool) -> DecryptionSettings {
    let sender_device_trust_requirement = if strict {
        TrustRequirement::CrossSignedOrLegacy
    } else {
        TrustRequirement::Untrusted
    };
    DecryptionSettings {
        sender_device_trust_requirement,
    }
}

/// 根据用户偏好返回发送加密消息时收集目标设备的策略。
pub fn recipient_strategy_for_pref(strict: bool) -> CollectStrategy {
    if strict {
        CollectStrategy::OnlyTrustedDevices
    } else {
        CollectStrategy::AllDevices
    }
}

/// 修改指定设备的显示名称。
pub async fn rename_device(client: &Client, device_id: &str, new_name: &str) -> Result<()> {
    let trimmed_id = device_id.trim();
    let trimmed_name = new_name.trim();
    if trimmed_id.is_empty() || trimmed_name.is_empty() {
        return Err(anyhow!("device ID and display name must not be empty"));
    }
    let id = OwnedDeviceId::from(trimmed_id);
    client
        .rename_device(&id, trimmed_name)
        .await
        .context("failed to rename Matrix device")?;
    Ok(())
}

/// 删除远程设备（先无 UIAA 尝试，若服务器要求密码验证且提供了密码则自动完成 UIAA 密码确认）。
pub async fn delete_device(
    client: &Client,
    device_id: &str,
    password: Option<&str>,
) -> Result<()> {
    let trimmed_id = device_id.trim();
    if trimmed_id.is_empty() {
        return Err(anyhow!("device ID must not be empty"));
    }
    let devices = vec![OwnedDeviceId::from(trimmed_id)];

    match client.delete_devices(&devices, None).await {
        Ok(_) => Ok(()),
        Err(err) => {
            let Some(uiaa_info) = err.as_uiaa_response() else {
                return Err(err).context("failed to delete Matrix device");
            };
            let Some(pass) = password.map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(anyhow!(
                    "删除该设备需要输入当前账户密码以完成安全确认（UIAA）。"
                ));
            };
            let user_id = client
                .user_id()
                .ok_or_else(|| anyhow!("missing user ID for UIAA"))?;
            let mut pwd_auth = Password::new(
                UserIdentifier::Matrix(MatrixUserIdentifier::new(user_id.as_str().to_owned())),
                pass.to_owned(),
            );
            pwd_auth.session = uiaa_info.session.clone();
            client
                .delete_devices(&devices, Some(uiaa::AuthData::Password(pwd_auth)))
                .await
                .context("failed to delete Matrix device with password UIAA")?;
            Ok(())
        }
    }
}

/// 手动导出所有本地 E2EE 房间密钥到加密文件。
pub async fn export_room_keys_to_file(
    client: &Client,
    path: PathBuf,
    passphrase: &str,
) -> Result<()> {
    if passphrase.trim().is_empty() {
        return Err(anyhow!("请设置导出密钥文件的保护密码。"));
    }
    client
        .encryption()
        .export_room_keys(path, passphrase, |_| true)
        .await
        .context("failed to export E2EE room keys")?;
    Ok(())
}

/// 从加密导出文件手动导入 E2EE 房间密钥。
pub async fn import_room_keys_from_file(
    client: &Client,
    path: PathBuf,
    passphrase: &str,
) -> Result<(u64, u64)> {
    if passphrase.trim().is_empty() {
        return Err(anyhow!("请输入密钥文件的解密密码。"));
    }
    let res = client
        .encryption()
        .import_room_keys(path, passphrase)
        .await
        .context("failed to import E2EE room keys")?;
    Ok((
        u64::try_from(res.imported_count).unwrap_or(u64::MAX),
        u64::try_from(res.total_count).unwrap_or(u64::MAX),
    ))
}

/// 重置账户恢复密钥（重新生成并返回新密钥，需提醒用户妥善保存）。
pub async fn reset_recovery_key(client: &Client) -> Result<String> {
    let key = client
        .encryption()
        .recovery()
        .reset_key()
        .await
        .context("failed to reset E2EE recovery key")?;
    Ok(key)
}

/// 停用云端密钥恢复与备份。
pub async fn disable_recovery(client: &Client) -> Result<()> {
    client
        .encryption()
        .recovery()
        .disable()
        .await
        .context("failed to disable E2EE recovery")?;
    Ok(())
}

/// 使用已有恢复密钥修复损坏或不同步的云端密钥备份。
pub async fn recover_and_fix_backup(client: &Client, recovery_key: &str) -> Result<()> {
    let trimmed = recovery_key.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("请输入恢复密钥。"));
    }
    client
        .encryption()
        .recovery()
        .recover_and_fix_backup(trimmed)
        .await
        .context("failed to recover and fix E2EE key backup")?;
    Ok(())
}

/// 记录时间线中无法解密（UTD）事件和延迟解密统计的轻量 Hook。
#[derive(Debug, Default)]
pub struct KomiraUtdHook {
    utd_count: AtomicUsize,
}

impl UnableToDecryptHook for KomiraUtdHook {
    fn on_utd(&self, info: UnableToDecryptInfo) {
        let total = self.utd_count.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(delay) = info.time_to_decrypt {
            info!(
                event_id = %info.event_id,
                delay_ms = delay.as_millis(),
                total_utd = total,
                "late-decrypted message recovered"
            );
        } else {
            warn!(
                event_id = %info.event_id,
                total_utd = total,
                "encountered unable-to-decrypt event in timeline"
            );
        }
    }
}

/// 构造 `UtdHookManager`，挂到 `TimelineBuilder::with_unable_to_decrypt_hook` 追踪解密健康度。
pub async fn build_utd_hook_manager(client: Client) -> Option<Arc<UtdHookManager>> {
    let hook = Arc::new(KomiraUtdHook::default());
    let mut manager = UtdHookManager::new(hook, client).with_max_delay(Duration::from_secs(5));
    if let Err(err) = manager.reload_from_store().await {
        warn!(?err, "failed to reload UTD hook state from store");
    }
    Some(Arc::new(manager))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_and_default_e2ee_policies_differ() {
        assert!(matches!(
            decryption_settings_for_pref(false).sender_device_trust_requirement,
            TrustRequirement::Untrusted
        ));
        assert!(matches!(
            decryption_settings_for_pref(true).sender_device_trust_requirement,
            TrustRequirement::CrossSignedOrLegacy
        ));
        assert!(matches!(
            recipient_strategy_for_pref(false),
            CollectStrategy::AllDevices
        ));
        assert!(matches!(
            recipient_strategy_for_pref(true),
            CollectStrategy::OnlyTrustedDevices
        ));
    }
}
