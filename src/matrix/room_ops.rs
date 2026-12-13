use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use matrix_sdk::{
    Client, Room,
    notification_settings::RoomNotificationMode,
    ruma::{
        Int, OwnedEventId, OwnedUserId,
        events::{
            AnyMessageLikeEventContent,
            poll::{
                start::PollKind,
                unstable_end::UnstablePollEndEventContent,
                unstable_response::UnstablePollResponseEventContent,
                unstable_start::{
                    NewUnstablePollStartEventContent, UnstablePollAnswer,
                    UnstablePollStartContentBlock, UnstablePollStartEventContent,
                },
            },
            room::{
                history_visibility::HistoryVisibility, join_rules::JoinRule,
                message::LocationMessageEventContent,
            },
            sticker::{StickerEventContent, StickerMediaSource},
        },
    },
};
use matrix_sdk_ui::{image_packs, spaces::SpaceService, timeline::Timeline};

use crate::{
    bridge::{DecodedImage, StickerSnapshot},
    matrix::media::MediaCache,
};

/// 将房间通知模式编码为 UI 整数：0 = 全部消息，1 = 仅提及/关键词，2 = 静音。
pub fn notification_mode_to_int(mode: Option<RoomNotificationMode>) -> i32 {
    match mode {
        Some(RoomNotificationMode::AllMessages) | None => 0,
        Some(RoomNotificationMode::MentionsAndKeywordsOnly) => 1,
        Some(RoomNotificationMode::Mute) => 2,
    }
}

pub fn int_to_notification_mode(value: i32) -> RoomNotificationMode {
    match value {
        1 => RoomNotificationMode::MentionsAndKeywordsOnly,
        2 => RoomNotificationMode::Mute,
        _ => RoomNotificationMode::AllMessages,
    }
}

/// 查询某个房间当前生效的通知模式。
pub async fn get_room_notification_mode(room: &Room) -> i32 {
    notification_mode_to_int(room.notification_mode().await)
}

/// 设置房间级通知模式。
pub async fn set_room_notification_mode(client: &Client, room: &Room, mode_int: i32) -> Result<()> {
    let settings = client.notification_settings().await;
    settings
        .set_room_notification_mode(room.room_id(), int_to_notification_mode(mode_int))
        .await
        .context("failed to update room notification mode")?;
    Ok(())
}

/// 获取全局关键词提醒列表。
pub async fn get_notification_keywords(client: &Client) -> Vec<String> {
    let settings = client.notification_settings().await;
    settings.enabled_keywords().await.into_iter().collect()
}

/// 新增全局提醒关键词。
pub async fn add_notification_keyword(client: &Client, keyword: &str) -> Result<()> {
    let trimmed = keyword.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("关键词不能为空。"));
    }
    let settings = client.notification_settings().await;
    settings
        .add_keyword(trimmed.to_owned())
        .await
        .context("failed to add notification keyword")?;
    Ok(())
}

/// 移除全局提醒关键词。
pub async fn remove_notification_keyword(client: &Client, keyword: &str) -> Result<()> {
    let trimmed = keyword.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let settings = client.notification_settings().await;
    settings
        .remove_keyword(trimmed)
        .await
        .context("failed to remove notification keyword")?;
    Ok(())
}

/// 在当前时间线发起一个互动投票（MSC3381）。
pub async fn send_poll_start(
    timeline: &Timeline,
    question: String,
    options: Vec<String>,
    disclosed: bool,
) -> Result<()> {
    let q = question.trim().to_owned();
    if q.is_empty() {
        return Err(anyhow!("请输入投票主题。"));
    }
    let clean_opts: Vec<String> = options
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .take(20)
        .collect();
    if clean_opts.len() < 2 {
        return Err(anyhow!("请至少填写两个投票选项。"));
    }

    let answers: Vec<UnstablePollAnswer> = clean_opts
        .iter()
        .enumerate()
        .map(|(i, text)| UnstablePollAnswer::new(format!("opt_{i}"), text.clone()))
        .collect();
    let answers = answers
        .try_into()
        .map_err(|_| anyhow!("投票选项数量不符合规范（2-20 项）。"))?;

    let mut block = UnstablePollStartContentBlock::new(q.clone(), answers);
    block.kind = if disclosed {
        PollKind::Disclosed
    } else {
        PollKind::Undisclosed
    };
    let fallback = format!(
        "{q}\n{}",
        clean_opts
            .iter()
            .enumerate()
            .map(|(i, t)| format!("{}. {t}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let content = UnstablePollStartEventContent::New(NewUnstablePollStartEventContent::plain_text(
        fallback, block,
    ));
    timeline
        .send(AnyMessageLikeEventContent::UnstablePollStart(content))
        .await
        .context("failed to send poll start event")?;
    Ok(())
}

/// 对指定投票投出选定选项。
pub async fn send_poll_vote(
    timeline: &Timeline,
    poll_event_id: OwnedEventId,
    answer_id: String,
) -> Result<()> {
    let content = UnstablePollResponseEventContent::new(vec![answer_id], poll_event_id);
    timeline
        .send(AnyMessageLikeEventContent::UnstablePollResponse(content))
        .await
        .context("failed to send poll vote")?;
    Ok(())
}

/// 结束一个投票。
pub async fn send_poll_end(
    timeline: &Timeline,
    poll_event_id: OwnedEventId,
    summary_text: String,
) -> Result<()> {
    let content = UnstablePollEndEventContent::new(summary_text, poll_event_id);
    timeline
        .send(AnyMessageLikeEventContent::UnstablePollEnd(content))
        .await
        .context("failed to end poll")?;
    Ok(())
}

/// 发送一条带地理坐标的位置消息（`geo:lat,lon`）。
pub async fn send_location_message(
    timeline: &Timeline,
    label: String,
    lat: f64,
    lon: f64,
) -> Result<()> {
    let geo_uri = format!("geo:{lat:.6},{lon:.6}");
    let body = if label.trim().is_empty() {
        format!("位置：{lat:.5}, {lon:.5}")
    } else {
        format!("{} ({lat:.5}, {lon:.5})", label.trim())
    };
    let content = LocationMessageEventContent::new(body, geo_uri);
    timeline
        .send(AnyMessageLikeEventContent::RoomMessage(
            matrix_sdk::ruma::events::room::message::RoomMessageEventContent::new(
                matrix_sdk::ruma::events::room::message::MessageType::Location(content),
            ),
        ))
        .await
        .context("failed to send location message")?;
    Ok(())
}

/// 拉取房间可用自定义表情/贴纸包（MSC2545 / Matrix v1.19）。
pub async fn load_room_stickers(
    client: &Client,
    room: &Room,
    space_service: &Arc<SpaceService>,
    media: &MediaCache,
) -> Vec<StickerSnapshot> {
    let Ok(packs) = image_packs::image_packs(room, space_service).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for pack in packs {
        let pack_name = pack
            .content
            .pack
            .display_name
            .clone()
            .unwrap_or_else(|| "表情包".to_owned());
        let is_sticker = pack.is_sticker_pack();
        for (shortcode, image) in pack.content.images {
            let preview: Option<DecodedImage> =
                media.get(&format!("avatar:{}", image.url)).await;
            let body = image
                .body
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| shortcode.clone());
            out.push(StickerSnapshot {
                pack_name: pack_name.clone(),
                shortcode,
                mxc_uri: image.url.to_string(),
                body,
                is_sticker,
                preview,
            });
            if out.len() >= 60 {
                return out;
            }
        }
    }
    let _ = client;
    out
}

/// 发送一条自定义贴纸消息（使用表情包中的 MXC URI）。
pub async fn send_sticker_by_mxc(
    timeline: &Timeline,
    mxc_str: &str,
    body: String,
) -> Result<()> {
    let mxc = matrix_sdk::ruma::OwnedMxcUri::from(mxc_str);
    let info = matrix_sdk::ruma::events::room::ImageInfo::default();
    let content = StickerEventContent::new(body, info, mxc);
    // 兼容检查：确保 MXC 格式有效
    if let StickerMediaSource::Plain(uri) = &content.source
        && !uri.as_str().starts_with("mxc://")
    {
        return Err(anyhow!("无效的贴纸 MXC 地址。"));
    }
    timeline
        .send(AnyMessageLikeEventContent::Sticker(content))
        .await
        .context("failed to send sticker")?;
    Ok(())
}

/// 记录常用 Emoji 到账号数据（跨设备同步，依赖 `experimental-element-recent-emojis`）。
pub async fn record_recent_emoji(client: &Client, emoji: &str) {
    let trimmed = emoji.trim();
    if trimmed.is_empty() {
        return;
    }
    let _ = client.account().add_recent_emoji(trimmed).await;
}

/// 读取用户常用 Emoji 列表（若为空则返回默认常用表情组）。
pub async fn load_recent_emojis(client: &Client) -> Vec<String> {
    let default_emojis = vec![
        "👍".to_owned(),
        "❤️".to_owned(),
        "😂".to_owned(),
        "🎉".to_owned(),
        "😮".to_owned(),
        "🙏".to_owned(),
        "🔥".to_owned(),
        "👀".to_owned(),
    ];
    match client.account().get_recent_emojis(false).await {
        Ok(list) if !list.is_empty() => list.into_iter().map(|(e, _)| e).take(16).collect(),
        _ => default_emojis,
    }
}

/// 成员管理：修改成员在房间内的权限等级（0 = 普通成员, 50 = 版主, 100 = 管理员）。
pub async fn set_member_power_level(
    room: &Room,
    user_id: &OwnedUserId,
    level: i64,
) -> Result<()> {
    let clamped = Int::try_from(level.clamp(0, 100))
        .map_err(|_| anyhow!("invalid power level"))?;
    room.update_power_levels(vec![(user_id.as_ref(), clamped)])
        .await
        .context("failed to update member power level")?;
    Ok(())
}

/// 修改房间加入规则：0 = 仅邀请, 1 = 公开, 2 = 需申请加入(Knock)。
pub async fn set_room_join_rule(room: &Room, rule_index: i32) -> Result<()> {
    let rule = match rule_index {
        1 => JoinRule::Public,
        2 => JoinRule::Knock,
        _ => JoinRule::Invite,
    };
    room.privacy_settings()
        .update_join_rule(rule)
        .await
        .context("failed to update room join rule")?;
    Ok(())
}

/// 修改房间历史消息可见性：0 = 仅加入后可见, 1 = 共享, 2 = 邀请后可见, 3 = 公开可读。
pub async fn set_room_history_visibility(room: &Room, vis_index: i32) -> Result<()> {
    let vis = match vis_index {
        1 => HistoryVisibility::Shared,
        2 => HistoryVisibility::Invited,
        3 => HistoryVisibility::WorldReadable,
        _ => HistoryVisibility::Joined,
    };
    room.privacy_settings()
        .update_room_history_visibility(vis)
        .await
        .context("failed to update room history visibility")?;
    Ok(())
}

/// 探测 Homeserver 的 MatrixRTC / LiveKit 服务能力与房间的 Element Call 打开链接。
pub async fn discover_room_call_url(client: &Client, room: &Room) -> Result<String> {
    let transports = client
        .discover_rtc_transports()
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let room_id_encoded = room.room_id().as_str().replace('!', "%21").replace(':', "%3A");
    if let Some(first) = transports.first() {
        tracing::info!(?first, "discovered MatrixRTC transport");
    }
    let hs = client.homeserver();
    let url = format!(
        "https://call.element.io/room/#/?roomId={room_id_encoded}&homeserver={hs}"
    );
    Ok(url)
}
