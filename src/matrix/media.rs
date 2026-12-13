use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use matrix_sdk::{
    Client, StoreSizes,
    media::{
        MediaFormat, MediaRequestParameters, MediaRetentionPolicy, MediaThumbnailSettings,
    },
    ruma::{
        OwnedMxcUri, UInt,
        api::client::media::get_content_thumbnail::v3::Method,
        events::room::MediaSource,
    },
};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::bridge::DecodedImage;

#[derive(Clone, Default)]
pub struct MediaCache {
    inner: Arc<Mutex<MediaCacheInner>>,
}

#[derive(Default)]
struct MediaCacheInner {
    images: HashMap<String, DecodedImage>,
    in_flight: HashSet<String>,
}

impl MediaCache {
    pub async fn get(&self, key: &str) -> Option<DecodedImage> {
        let guard = self.inner.lock().await;
        guard.images.get(key).cloned()
    }

    pub async fn clear(&self) {
        let mut guard = self.inner.lock().await;
        guard.images.clear();
        guard.in_flight.clear();
    }

    pub async fn stats(&self) -> (usize, u64) {
        let guard = self.inner.lock().await;
        let count = guard.images.len();
        let bytes: u64 = guard
            .images
            .values()
            .map(|img| u64::try_from(img.rgba.len()).unwrap_or(0))
            .sum();
        (count, bytes)
    }

    pub async fn decode_avatar_bytes(&self, bytes: Vec<u8>) -> Option<DecodedImage> {
        decode_image_bytes(bytes, 96).await
    }

    /// 尝试标记某 key 正在下载；如果已在缓存或正在下载中则返回 `false`。
    async fn try_begin_fetch(&self, key: &str) -> bool {
        let mut guard = self.inner.lock().await;
        if guard.images.contains_key(key) || guard.in_flight.contains(key) {
            return false;
        }
        guard.in_flight.insert(key.to_owned());
        true
    }

    async fn finish_fetch(&self, key: &str, decoded: Option<DecodedImage>) {
        let mut guard = self.inner.lock().await;
        guard.in_flight.remove(key);
        if let Some(img) = decoded {
            // 简单容量保护，避免无限增长
            if guard.images.len() > 256 {
                guard.images.clear();
            }
            guard.images.insert(key.to_owned(), img);
        }
    }

    /// 异步拉取并解码头像（优先请求 96x96 缩略图）。
    pub async fn fetch_avatar(
        &self,
        client: &Client,
        mxc: &OwnedMxcUri,
    ) -> Option<DecodedImage> {
        let cache_key = format!("avatar:{mxc}");
        if let Some(cached) = self.get(&cache_key).await {
            return Some(cached);
        }
        if !self.try_begin_fetch(&cache_key).await {
            return None;
        }

        let request = MediaRequestParameters {
            source: MediaSource::Plain(mxc.clone()),
            format: MediaFormat::Thumbnail(MediaThumbnailSettings::with_method(
                Method::Crop,
                UInt::from(96u32),
                UInt::from(96u32),
            )),
        };

        let bytes = match client.media().get_media_content(&request, true).await {
            Ok(data) => data,
            Err(err) => {
                debug!(%mxc, ?err, "failed to fetch avatar thumbnail");
                self.finish_fetch(&cache_key, None).await;
                return None;
            }
        };

        let decoded = decode_image_bytes(bytes, 96).await;
        self.finish_fetch(&cache_key, decoded.clone()).await;
        decoded
    }

    /// 异步拉取并解码时间线中的图片消息（支持加密附件与明文 MXC）。
    pub async fn fetch_media_image(
        &self,
        client: &Client,
        cache_key: String,
        source: MediaSource,
    ) -> Option<DecodedImage> {
        if let Some(cached) = self.get(&cache_key).await {
            return Some(cached);
        }
        if !self.try_begin_fetch(&cache_key).await {
            return None;
        }

        let request = MediaRequestParameters {
            source,
            format: MediaFormat::File,
        };

        let bytes = match client.media().get_media_content(&request, true).await {
            Ok(data) => data,
            Err(err) => {
                debug!(%cache_key, ?err, "failed to fetch media image");
                self.finish_fetch(&cache_key, None).await;
                return None;
            }
        };

        let decoded = decode_image_bytes(bytes, 720).await;
        self.finish_fetch(&cache_key, decoded.clone()).await;
        decoded
    }

    /// 拉取并自动解密任意附件内容（文件 / 音频 / 视频 / 原图），保存到目标路径。
    pub async fn download_media_to_path(
        &self,
        client: &Client,
        source: MediaSource,
        dest_path: &Path,
    ) -> Result<usize> {
        let request = MediaRequestParameters {
            source,
            format: MediaFormat::File,
        };
        let bytes = client
            .media()
            .get_media_content(&request, true)
            .await
            .context("failed to download media content from homeserver")?;
        if let Some(parent) = dest_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .with_context(|| format!("failed to create directory {}", parent.display()))?;
        }
        tokio::fs::write(dest_path, &bytes)
            .await
            .with_context(|| format!("failed to write media file {}", dest_path.display()))?;
        Ok(bytes.len())
    }

    /// 将用户配置的磁盘媒体缓存保留策略应用到 SDK 的 SQLite `MediaStore`。
    pub async fn apply_retention_policy(
        client: &Client,
        max_cache_mb: u32,
        expiry_days: u32,
    ) {
        let max_bytes = u64::from(max_cache_mb.max(32)) * 1024 * 1024;
        let max_file_bytes = (max_bytes / 4).max(16 * 1024 * 1024);
        let expiry = Duration::from_secs(u64::from(expiry_days.max(1)) * 86_400);

        let mut policy = MediaRetentionPolicy::empty();
        policy.max_cache_size = Some(max_bytes);
        policy.max_file_size = Some(max_file_bytes);
        policy.last_access_expiry = Some(expiry);
        policy.cleanup_frequency = Some(Duration::from_secs(3600));
        if let Err(err) = client.media().set_media_retention_policy(policy).await {
            warn!(?err, "failed to set SDK media retention policy");
        }
    }

    /// 立即触发 SDK 磁盘媒体缓存清理（过期项 + 超限项），并清空内存图片缓存。
    pub async fn clear_all(&self, client: Option<&Client>) {
        self.clear().await;
        if let Some(client) = client {
            // 先设置极短保留触发立即清空，再恢复策略由调用方负责
            let mut purge_policy = MediaRetentionPolicy::empty();
            purge_policy.max_cache_size = Some(1);
            purge_policy.max_file_size = Some(1);
            purge_policy.last_access_expiry = Some(Duration::from_secs(1));
            purge_policy.cleanup_frequency = None;
            let prev = client.media().media_retention_policy().await;
            let _ = client.media().set_media_retention_policy(purge_policy).await;
            if let Err(err) = client.media().clean().await {
                warn!(?err, "failed to clean SDK disk media cache");
            }
            if let Ok(prev_policy) = prev {
                let _ = client.media().set_media_retention_policy(prev_policy).await;
            }
        }
    }

    /// 查询 SDK 底层四大 SQLite 库的精细体积分布。
    pub async fn measure_store_sizes(client: &Client) -> Option<StoreSizes> {
        client.get_store_sizes().await.ok()
    }
}

/// 推算保存下载文件的默认下载目录与不重名路径。
pub fn default_download_path(suggested_name: &str) -> PathBuf {
    let base_dir = directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(Path::to_path_buf))
        .unwrap_or_else(std::env::temp_dir);

    let sanitized: String = suggested_name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean_name = if sanitized.trim().is_empty() {
        "komira_attachment".to_owned()
    } else {
        sanitized
    };

    let candidate = base_dir.join(&clean_name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(&clean_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("attachment");
    let ext = Path::new(&clean_name)
        .extension()
        .and_then(|s| s.to_str());
    for n in 1..1000u32 {
        let name = match ext {
            Some(e) => format!("{stem}_{n}.{e}"),
            None => format!("{stem}_{n}"),
        };
        let next = base_dir.join(name);
        if !next.exists() {
            return next;
        }
    }
    candidate
}

async fn decode_image_bytes(bytes: Vec<u8>, max_dimension: u32) -> Option<DecodedImage> {
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?;
        let resized = if img.width() > max_dimension || img.height() > max_dimension {
            img.thumbnail(max_dimension, max_dimension)
        } else {
            img
        };
        let rgba = resized.to_rgba8();
        let (width, height) = rgba.dimensions();
        Some(DecodedImage {
            width,
            height,
            rgba: rgba.into_raw(),
        })
    })
    .await
    .ok()
    .flatten()
}
