use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use matrix_sdk::{
    Client,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{
        OwnedMxcUri, UInt,
        api::client::media::get_content_thumbnail::v3::Method,
        events::room::MediaSource,
    },
};
use tokio::sync::Mutex;
use tracing::debug;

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
