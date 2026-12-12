use std::sync::Arc;

use matrix_sdk::ruma::{
    OwnedMxcUri,
    events::{
        StateEventContentChange,
        room::{MediaSource, message::MessageType},
    },
};
use matrix_sdk_ui::timeline::{
    AnyOtherStateEventContentChange, EmbeddedEvent, EventSendState, EventTimelineItem,
    InReplyToDetails, LatestEventValue, MembershipChange, MsgLikeKind, TimelineDetails,
    TimelineItem, TimelineItemContent, TimelineItemKind, VirtualTimelineItem,
};

use crate::{
    bridge::{DecodedImage, MessageSnapshot, ReactionSnapshot},
    config::AppPreferences,
    format::{
        avatar_initial, collapse_single_line, color_rgb_for_id, format_date_divider,
        format_time_with_clock,
    },
};

/// 控制时间线渲染与媒体加载行为的动态偏好快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineRenderOptions {
    pub use_24h_time: bool,
    pub show_state_events: bool,
    pub group_consecutive_messages: bool,
    pub auto_load_images: bool,
}

impl From<&AppPreferences> for TimelineRenderOptions {
    fn from(prefs: &AppPreferences) -> Self {
        Self {
            use_24h_time: prefs.use_24h_time,
            show_state_events: prefs.show_state_events,
            group_consecutive_messages: prefs.group_consecutive_messages,
            auto_load_images: prefs.auto_load_images,
        }
    }
}

/// 需要后台异步下载的媒体引用（图片消息或发送者头像）。
#[derive(Debug, Clone)]
pub enum PendingMedia {
    MessageImage {
        unique_key: String,
        cache_key: String,
        source: MediaSource,
    },
    SenderAvatar {
        sender_id: String,
        mxc: OwnedMxcUri,
    },
}

pub struct MappedTimeline {
    pub messages: Vec<MessageSnapshot>,
    pub pending_media: Vec<PendingMedia>,
    pub hit_start: bool,
}

/// 将 `TimelineItem` 列表映射为 Slint 渲染模型，同时计算连续同人消息合并 (`is_grouped`)。
pub fn map_timeline_items<F>(
    items: &[Arc<TimelineItem>],
    own_user_id: Option<&str>,
    options: TimelineRenderOptions,
    lookup_image: F,
) -> MappedTimeline
where
    F: Fn(&str) -> Option<DecodedImage>,
{
    let mut messages = Vec::with_capacity(items.len());
    let mut pending_media = Vec::new();
    let mut hit_start = false;
    let mut prev_sender: Option<(String, i64)> = None;

    for item in items {
        let unique_key = format!("{:?}", item.unique_id());
        match item.kind() {
            TimelineItemKind::Virtual(virtual_item) => {
                prev_sender = None;
                match virtual_item {
                    VirtualTimelineItem::DateDivider(ts) => {
                        let millis = i64::from(ts.get());
                        messages.push(make_virtual_item(
                            unique_key,
                            2,
                            format_date_divider(millis),
                        ));
                    }
                    VirtualTimelineItem::TimelineStart => {
                        hit_start = true;
                    }
                    VirtualTimelineItem::ReadMarker => {}
                }
            }
            TimelineItemKind::Event(event) => {
                let Some(mapped) = map_event_item(
                    unique_key,
                    event,
                    own_user_id,
                    options,
                    &mut prev_sender,
                    &lookup_image,
                    &mut pending_media,
                ) else {
                    continue;
                };
                messages.push(mapped);
            }
        }
    }

    MappedTimeline {
        messages,
        pending_media,
        hit_start,
    }
}

/// 将房间的 `LatestEventValue` 格式化为列表中的单行最新消息预览。
pub fn format_latest_event_preview(latest: &LatestEventValue, is_direct: bool) -> Option<String> {
    match latest {
        LatestEventValue::None => None,
        LatestEventValue::RemoteInvite { inviter, inviter_profile, .. } => {
            let name = match inviter {
                Some(uid) => extract_profile(uid.as_str(), inviter_profile).0,
                None => "有人".to_owned(),
            };
            Some(format!("{name} 邀请你加入房间"))
        }
        LatestEventValue::Remote {
            sender,
            is_own,
            profile,
            content,
            ..
        } => {
            let text = summarize_content(content)?;
            if *is_own {
                Some(format!("我: {text}"))
            } else if is_direct {
                Some(text)
            } else {
                let name = extract_profile(sender.as_str(), profile).0;
                Some(format!("{name}: {text}"))
            }
        }
        LatestEventValue::Local { content, .. } => {
            let text = summarize_content(content)?;
            Some(format!("我: {text}"))
        }
    }
}

fn summarize_content(content: &TimelineItemContent) -> Option<String> {
    match content {
        TimelineItemContent::MsgLike(msg) => match &msg.kind {
            MsgLikeKind::Message(m) => {
                let raw = match m.msgtype() {
                    MessageType::Text(t) => collapse_single_line(&t.body),
                    MessageType::Notice(n) => collapse_single_line(&n.body),
                    MessageType::Emote(e) => format!("* {}", collapse_single_line(&e.body)),
                    MessageType::Image(_) => "[图片]".to_owned(),
                    MessageType::File(f) => format!("[文件] {}", collapse_single_line(&f.body)),
                    MessageType::Audio(_) => "[语音/音频]".to_owned(),
                    MessageType::Video(_) => "[视频]".to_owned(),
                    _ => collapse_single_line(m.body()),
                };
                if raw.is_empty() { None } else { Some(raw) }
            }
            MsgLikeKind::Sticker(_) => Some("[贴纸]".to_owned()),
            MsgLikeKind::Redacted => Some("已撤回一条消息".to_owned()),
            MsgLikeKind::UnableToDecrypt(_) => Some("[加密消息]".to_owned()),
            MsgLikeKind::Poll(_) => Some("[投票]".to_owned()),
            MsgLikeKind::LiveLocation(_) => Some("[位置共享]".to_owned()),
            MsgLikeKind::Other(_) => None,
        },
        TimelineItemContent::MembershipChange(change) => {
            Some(format_membership_verb(change.change()).to_owned())
        }
        TimelineItemContent::OtherState(other) => match other.content() {
            AnyOtherStateEventContentChange::RoomName(_) => Some("修改了房间名称".to_owned()),
            AnyOtherStateEventContentChange::RoomTopic(_) => Some("更新了房间话题".to_owned()),
            AnyOtherStateEventContentChange::RoomEncryption(_) => Some("启用了端到端加密".to_owned()),
            _ => None,
        },
        _ => None,
    }
}

fn make_virtual_item(unique_key: String, kind: i32, body: String) -> MessageSnapshot {
    MessageSnapshot {
        unique_key,
        event_id: String::new(),
        sender_id: String::new(),
        sender_name: String::new(),
        avatar_letter: String::new(),
        sender_rgb: (0, 113, 227),
        avatar: None,
        body,
        timestamp: String::new(),
        is_own: false,
        is_grouped: false,
        is_editable: false,
        kind,
        media: None,
        reply_sender: String::new(),
        reply_preview: String::new(),
        reactions: Vec::new(),
        send_state: 0,
        is_edited: false,
    }
}

fn map_event_item<F>(
    unique_key: String,
    event: &EventTimelineItem,
    own_user_id: Option<&str>,
    options: TimelineRenderOptions,
    prev_sender: &mut Option<(String, i64)>,
    lookup_image: &F,
    pending_media: &mut Vec<PendingMedia>,
) -> Option<MessageSnapshot>
where
    F: Fn(&str) -> Option<DecodedImage>,
{
    let sender_id = event.sender().to_string();
    let (sender_name, sender_avatar_mxc) = extract_profile(&sender_id, event.sender_profile());
    let avatar_letter = avatar_initial(&sender_name);
    let sender_rgb = color_rgb_for_id(&sender_id);
    let millis = i64::from(event.timestamp().get());
    let timestamp = format_time_with_clock(millis, options.use_24h_time);
    let is_own = event.is_own();
    let event_id = event.event_id().map(ToString::to_string).unwrap_or_default();

    let send_state = match event.send_state() {
        Some(EventSendState::NotSentYet { .. }) => 1,
        Some(EventSendState::SendingFailed { .. }) => 2,
        _ => 0,
    };

    let reactions = extract_reactions(event, own_user_id);

    let avatar = if let Some(mxc) = sender_avatar_mxc {
        let key = format!("avatar:{mxc}");
        if let Some(img) = lookup_image(&key) {
            Some(img)
        } else {
            pending_media.push(PendingMedia::SenderAvatar {
                sender_id: sender_id.clone(),
                mxc,
            });
            None
        }
    } else {
        None
    };

    match event.content() {
        TimelineItemContent::MsgLike(msg_like) => {
            let (reply_sender, reply_preview) = extract_reply(msg_like.in_reply_to.as_ref());
            let is_grouped = options.group_consecutive_messages
                && is_consecutive_same_sender(prev_sender, &sender_id, millis);
            *prev_sender = Some((sender_id.clone(), millis));

            match &msg_like.kind {
                MsgLikeKind::Message(message) => {
                    let is_edited = message.is_edited();
                    let is_text_msg = matches!(message.msgtype(), MessageType::Text(_));
                    let is_editable = is_own && is_text_msg && event.is_editable();

                    let (kind, body, media) = match message.msgtype() {
                        MessageType::Text(text) => (0, text.body.clone(), None),
                        MessageType::Notice(notice) => (0, notice.body.clone(), None),
                        MessageType::Emote(emote) => {
                            (0, format!("* {} {}", sender_name, emote.body), None)
                        }
                        MessageType::Image(img) => {
                            let cache_key = format!("media:{unique_key}");
                            let caption = if img.body.is_empty() {
                                "[图片]".to_owned()
                            } else {
                                img.body.clone()
                            };
                            if let Some(cached) = lookup_image(&cache_key) {
                                (1, caption, Some(cached))
                            } else if options.auto_load_images {
                                pending_media.push(PendingMedia::MessageImage {
                                    unique_key: unique_key.clone(),
                                    cache_key,
                                    source: img.source.clone(),
                                });
                                (1, caption, None)
                            } else {
                                (0, format!("[图片] {caption}"), None)
                            }
                        }
                        MessageType::File(file) => (0, format!("文件：{}", file.body), None),
                        MessageType::Audio(audio) => (0, format!("语音/音频：{}", audio.body), None),
                        MessageType::Video(video) => (0, format!("视频：{}", video.body), None),
                        _ => (0, message.body().to_owned(), None),
                    };

                    Some(MessageSnapshot {
                        unique_key,
                        event_id,
                        sender_id,
                        sender_name,
                        avatar_letter,
                        sender_rgb,
                        avatar,
                        body,
                        timestamp,
                        is_own,
                        is_grouped,
                        is_editable,
                        kind,
                        media,
                        reply_sender,
                        reply_preview,
                        reactions,
                        send_state,
                        is_edited,
                    })
                }
                MsgLikeKind::Sticker(sticker) => {
                    let cache_key = format!("media:{unique_key}");
                    let (kind, body, media) = if let Some(cached) = lookup_image(&cache_key) {
                        (1, sticker.content().body.clone(), Some(cached))
                    } else if options.auto_load_images {
                        pending_media.push(PendingMedia::MessageImage {
                            unique_key: unique_key.clone(),
                            cache_key,
                            source: sticker.content().source.clone().into(),
                        });
                        (1, sticker.content().body.clone(), None)
                    } else {
                        (
                            0,
                            format!("[贴纸] {}", sticker.content().body),
                            None,
                        )
                    };
                    Some(MessageSnapshot {
                        unique_key,
                        event_id,
                        sender_id,
                        sender_name,
                        avatar_letter,
                        sender_rgb,
                        avatar,
                        body,
                        timestamp,
                        is_own,
                        is_grouped,
                        is_editable: false,
                        kind,
                        media,
                        reply_sender,
                        reply_preview,
                        reactions,
                        send_state,
                        is_edited: false,
                    })
                }
                MsgLikeKind::Redacted => Some(MessageSnapshot {
                    unique_key,
                    event_id,
                    sender_id,
                    sender_name,
                    avatar_letter,
                    sender_rgb,
                    avatar,
                    body: String::new(),
                    timestamp,
                    is_own,
                    is_grouped,
                    is_editable: false,
                    kind: 4,
                    media: None,
                    reply_sender: String::new(),
                    reply_preview: String::new(),
                    reactions: Vec::new(),
                    send_state,
                    is_edited: false,
                }),
                MsgLikeKind::UnableToDecrypt(_) => Some(MessageSnapshot {
                    unique_key,
                    event_id,
                    sender_id,
                    sender_name,
                    avatar_letter,
                    sender_rgb,
                    avatar,
                    body: String::new(),
                    timestamp,
                    is_own,
                    is_grouped,
                    is_editable: false,
                    kind: 3,
                    media: None,
                    reply_sender: String::new(),
                    reply_preview: String::new(),
                    reactions,
                    send_state,
                    is_edited: false,
                }),
                MsgLikeKind::Poll(_) => Some(MessageSnapshot {
                    unique_key,
                    event_id,
                    sender_id,
                    sender_name,
                    avatar_letter,
                    sender_rgb,
                    avatar,
                    body: "[投票消息]".to_owned(),
                    timestamp,
                    is_own,
                    is_grouped,
                    is_editable: false,
                    kind: 0,
                    media: None,
                    reply_sender,
                    reply_preview,
                    reactions,
                    send_state,
                    is_edited: false,
                }),
                MsgLikeKind::LiveLocation(_) => Some(MessageSnapshot {
                    unique_key,
                    event_id,
                    sender_id,
                    sender_name,
                    avatar_letter,
                    sender_rgb,
                    avatar,
                    body: "[实时位置共享]".to_owned(),
                    timestamp,
                    is_own,
                    is_grouped,
                    is_editable: false,
                    kind: 0,
                    media: None,
                    reply_sender,
                    reply_preview,
                    reactions,
                    send_state,
                    is_edited: false,
                }),
                MsgLikeKind::Other(_) => None,
            }
        }
        TimelineItemContent::MembershipChange(change) => {
            if !options.show_state_events {
                return None;
            }
            *prev_sender = None;
            let verb = format_membership_verb(change.change());
            let target = change.user_id();
            let text = if target.as_str() == sender_id {
                format!("{sender_name} {verb}")
            } else {
                format!("{sender_name} 使 {target} {verb}")
            };
            Some(make_state_item(unique_key, text, timestamp))
        }
        TimelineItemContent::ProfileChange(_) => {
            if !options.show_state_events {
                return None;
            }
            *prev_sender = None;
            Some(make_state_item(
                unique_key,
                format!("{sender_name} 更新了个人资料"),
                timestamp,
            ))
        }
        TimelineItemContent::OtherState(other) => {
            if !options.show_state_events {
                return None;
            }
            *prev_sender = None;
            let label = match other.content() {
                AnyOtherStateEventContentChange::RoomName(change) => match change {
                    StateEventContentChange::Original { content, .. } if !content.name.is_empty() => {
                        format!("{sender_name} 将房间名称修改为「{}」", content.name)
                    }
                    _ => format!("{sender_name} 修改了房间名称"),
                },
                AnyOtherStateEventContentChange::RoomTopic(_) => {
                    format!("{sender_name} 更新了房间话题")
                }
                AnyOtherStateEventContentChange::RoomEncryption(_) => {
                    format!("{sender_name} 在此房间启用了端到端加密")
                }
                _ => return None,
            };
            Some(make_state_item(unique_key, label, timestamp))
        }
        _ => None,
    }
}

fn format_membership_verb(change: Option<MembershipChange>) -> &'static str {
    match change {
        Some(MembershipChange::Joined) => "加入了房间",
        Some(MembershipChange::Left) => "离开了房间",
        Some(MembershipChange::Banned) => "已被封禁",
        Some(MembershipChange::Unbanned) => "已解除封禁",
        Some(MembershipChange::Kicked) => "已被移出房间",
        Some(MembershipChange::Invited) => "收到了房间邀请",
        Some(MembershipChange::KickedAndBanned) => "已被移出并封禁",
        Some(MembershipChange::InvitationAccepted) => "接受了房间邀请",
        Some(MembershipChange::InvitationRejected) => "拒绝了房间邀请",
        Some(MembershipChange::InvitationRevoked) => "的邀请已被撤回",
        Some(MembershipChange::Knocked) => "申请加入房间",
        Some(MembershipChange::KnockAccepted) => "的加入申请已通过",
        _ => "更新了成员状态",
    }
}

fn make_state_item(unique_key: String, body: String, timestamp: String) -> MessageSnapshot {
    let mut item = make_virtual_item(unique_key, 5, body);
    item.timestamp = timestamp;
    item
}

fn is_consecutive_same_sender(
    prev: &Option<(String, i64)>,
    sender_id: &str,
    millis: i64,
) -> bool {
    const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;
    match prev {
        Some((prev_id, prev_ts)) => {
            prev_id == sender_id && (millis - prev_ts).abs() <= GROUP_WINDOW_MS
        }
        None => false,
    }
}

fn extract_profile(
    fallback_id: &str,
    profile: &TimelineDetails<matrix_sdk_ui::timeline::Profile>,
) -> (String, Option<OwnedMxcUri>) {
    match profile {
        TimelineDetails::Ready(p) => {
            let name = p
                .display_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| fallback_id.to_owned());
            (name, p.avatar_url.clone())
        }
        _ => (fallback_id.to_owned(), None),
    }
}

fn extract_reply(reply: Option<&InReplyToDetails>) -> (String, String) {
    let Some(reply) = reply else {
        return (String::new(), String::new());
    };
    match &reply.event {
        TimelineDetails::Ready(embedded) => extract_embedded_preview(embedded),
        _ => ("引用消息".to_owned(), "正在加载原消息...".to_owned()),
    }
}

fn extract_embedded_preview(embedded: &EmbeddedEvent) -> (String, String) {
    let sender = match &embedded.sender_profile {
        TimelineDetails::Ready(p) => p
            .display_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| embedded.sender.to_string()),
        _ => embedded.sender.to_string(),
    };

    let preview = match &embedded.content {
        TimelineItemContent::MsgLike(msg) => match &msg.kind {
            MsgLikeKind::Message(m) => m.body().to_owned(),
            MsgLikeKind::Redacted => "已撤回的消息".to_owned(),
            MsgLikeKind::UnableToDecrypt(_) => "加密消息".to_owned(),
            MsgLikeKind::Sticker(s) => s.content().body.clone(),
            _ => "[消息]".to_owned(),
        },
        _ => "[动态]".to_owned(),
    };
    (sender, collapse_single_line(&preview))
}

fn extract_reactions(
    event: &EventTimelineItem,
    own_user_id: Option<&str>,
) -> Vec<ReactionSnapshot> {
    let reactions = event.reactions();
    let mut out = Vec::new();
    for (key, senders) in reactions.iter() {
        let count = senders.len();
        if count > 0 {
            let is_own = own_user_id
                .is_some_and(|me| senders.keys().any(|uid| uid.as_str() == me));
            out.push(ReactionSnapshot {
                key: key.clone(),
                count: i32::try_from(count).unwrap_or(99),
                is_own,
            });
        }
    }
    out
}
