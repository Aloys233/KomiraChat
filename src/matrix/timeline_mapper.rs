use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use matrix_sdk::ruma::{
    OwnedEventId, OwnedMxcUri,
    events::{
        StateEventContentChange,
        room::{MediaSource, message::MessageType},
    },
};
use matrix_sdk_ui::timeline::{
    AnyOtherStateEventContentChange, EmbeddedEvent, EncryptedMessage, EventSendState,
    EventTimelineItem, InReplyToDetails, LatestEventValue, MembershipChange, MsgLikeKind,
    TimelineDetails, TimelineItem, TimelineItemContent, TimelineItemKind, VirtualTimelineItem,
};

use crate::{
    bridge::{
        DecodedImage, MessageSnapshot, PollOptionSnapshot, ReactionSnapshot, ReadReceiptSnapshot,
    },
    config::AppPreferences,
    format::{
        avatar_initial, collapse_single_line, color_rgb_for_id, format_byte_size,
        format_date_divider, format_time_with_clock,
    },
};

/// Element 风格已读回执组单行最多展示的头像个数，超出部分折叠为 `+N`。
const MAX_VISIBLE_READ_RECEIPTS: usize = 4;

/// 房间成员的基础资料缓存（用于为已读回执补全真实昵称与头像）。
#[derive(Debug, Clone, Default)]
pub struct UserProfileInfo {
    pub display_name: Option<String>,
    pub avatar_url: Option<OwnedMxcUri>,
}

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

/// 可供用户点击下载解密保存的附件元数据。
#[derive(Debug, Clone)]
pub struct DownloadableAttachment {
    pub source: MediaSource,
    pub filename: String,
}

pub struct MappedTimeline {
    pub messages: Vec<MessageSnapshot>,
    pub pending_media: Vec<PendingMedia>,
    /// 处于 `TimelineDetails::Unavailable` 状态、需自动调用 `fetch_details_for_event` 补拉的事件 ID。
    pub pending_reply_details: Vec<OwnedEventId>,
    /// event_id -> 可下载附件来源与文件名。
    pub downloadable_attachments: HashMap<String, DownloadableAttachment>,
    pub hit_start: bool,
}

/// 将 `TimelineItem` 列表映射为 Slint 渲染模型，同时计算连续同人消息合并、未读分割线、已读回执、投票与附件元数据。
pub fn map_timeline_items<F>(
    items: &[Arc<TimelineItem>],
    own_user_id: Option<&str>,
    pinned_event_ids: &HashSet<String>,
    member_profiles: &HashMap<String, UserProfileInfo>,
    options: TimelineRenderOptions,
    lookup_image: F,
) -> MappedTimeline
where
    F: Fn(&str) -> Option<DecodedImage>,
{
    let mut messages = Vec::with_capacity(items.len());
    let mut pending_media = Vec::new();
    let mut pending_reply_details = Vec::new();
    let mut downloadable_attachments = HashMap::new();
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
                    VirtualTimelineItem::ReadMarker => {
                        messages.push(make_virtual_item(
                            unique_key,
                            6,
                            "以下为未读消息".to_owned(),
                        ));
                    }
                }
            }
            TimelineItemKind::Event(event) => {
                let Some(mapped) = map_event_item(
                    unique_key,
                    event,
                    own_user_id,
                    pinned_event_ids,
                    member_profiles,
                    options,
                    &mut prev_sender,
                    &lookup_image,
                    &mut pending_media,
                    &mut pending_reply_details,
                    &mut downloadable_attachments,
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
        pending_reply_details,
        downloadable_attachments,
        hit_start,
    }
}

/// 将房间的 `LatestEventValue` 格式化为列表中的单行最新消息预览。
pub fn format_latest_event_preview(latest: &LatestEventValue, is_direct: bool) -> Option<String> {
    match latest {
        LatestEventValue::None => None,
        LatestEventValue::RemoteInvite {
            inviter,
            inviter_profile,
            ..
        } => {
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

pub fn summarize_content(content: &TimelineItemContent) -> Option<String> {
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
                    MessageType::Location(l) => format!("[位置] {}", collapse_single_line(&l.body)),
                    _ => collapse_single_line(m.body()),
                };
                if raw.is_empty() { None } else { Some(raw) }
            }
            MsgLikeKind::Sticker(_) => Some("[贴纸]".to_owned()),
            MsgLikeKind::Redacted => Some("已撤回一条消息".to_owned()),
            MsgLikeKind::UnableToDecrypt(_) => Some("[加密消息]".to_owned()),
            MsgLikeKind::Poll(p) => Some(format!("[投票] {}", collapse_single_line(&p.results().question))),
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
        txn_id: String::new(),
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
        attachment_filename: String::new(),
        attachment_size: String::new(),
        reply_sender: String::new(),
        reply_preview: String::new(),
        reply_event_id: String::new(),
        reactions: Vec::new(),
        send_state: 0,
        upload_progress: -1,
        is_edited: false,
        is_pinned: false,
        read_receipt_count: 0,
        read_receipt_summary: String::new(),
        read_receipts: Vec::new(),
        thread_reply_count: 0,
        poll_question: String::new(),
        poll_ended: false,
        poll_total_votes: 0,
        poll_options: Vec::new(),
        utd_session_id: String::new(),
        location_uri: String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn map_event_item<F>(
    unique_key: String,
    event: &EventTimelineItem,
    own_user_id: Option<&str>,
    pinned_event_ids: &HashSet<String>,
    member_profiles: &HashMap<String, UserProfileInfo>,
    options: TimelineRenderOptions,
    prev_sender: &mut Option<(String, i64)>,
    lookup_image: &F,
    pending_media: &mut Vec<PendingMedia>,
    pending_reply_details: &mut Vec<OwnedEventId>,
    downloadable_attachments: &mut HashMap<String, DownloadableAttachment>,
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
    let txn_id = event
        .transaction_id()
        .map(ToString::to_string)
        .unwrap_or_default();
    let is_pinned = !event_id.is_empty() && pinned_event_ids.contains(&event_id);

    let (send_state, upload_progress) = match event.send_state() {
        Some(EventSendState::NotSentYet { progress }) => {
            let pct = progress
                .as_ref()
                .and_then(|p| {
                    let ratio = p
                        .progress
                        .current
                        .saturating_mul(100)
                        .checked_div(p.progress.total)?;
                    i32::try_from(ratio.min(100)).ok()
                })
                .unwrap_or(-1);
            (1, pct)
        }
        Some(EventSendState::SendingFailed { .. }) => (2, -1),
        _ => (0, -1),
    };

    let reactions = extract_reactions(event, own_user_id);
    let (read_receipt_count, read_receipt_summary, read_receipts) = extract_read_receipts(
        event,
        own_user_id,
        member_profiles,
        lookup_image,
        pending_media,
    );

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
            let (reply_sender, reply_preview, reply_event_id, needs_fetch) =
                extract_reply(msg_like.in_reply_to.as_ref());
            if needs_fetch && let Some(ev_id) = event.event_id() {
                pending_reply_details.push(ev_id.to_owned());
            }

            let thread_reply_count = msg_like
                .thread_summary
                .as_ref()
                .and_then(|s| i32::try_from(s.num_replies).ok())
                .unwrap_or(0);

            let is_grouped = options.group_consecutive_messages
                && is_consecutive_same_sender(prev_sender, &sender_id, millis);
            *prev_sender = Some((sender_id.clone(), millis));

            let mut base = MessageSnapshot {
                unique_key: unique_key.clone(),
                event_id: event_id.clone(),
                txn_id,
                sender_id,
                sender_name: sender_name.clone(),
                avatar_letter,
                sender_rgb,
                avatar,
                body: String::new(),
                timestamp,
                is_own,
                is_grouped,
                is_editable: false,
                kind: 0,
                media: None,
                attachment_filename: String::new(),
                attachment_size: String::new(),
                reply_sender,
                reply_preview,
                reply_event_id,
                reactions,
                send_state,
                upload_progress,
                is_edited: false,
                is_pinned,
                read_receipt_count,
                read_receipt_summary,
                read_receipts,
                thread_reply_count,
                poll_question: String::new(),
                poll_ended: false,
                poll_total_votes: 0,
                poll_options: Vec::new(),
                utd_session_id: String::new(),
                location_uri: String::new(),
            };

            match &msg_like.kind {
                MsgLikeKind::Message(message) => {
                    base.is_edited = message.is_edited();
                    let is_text_msg = matches!(message.msgtype(), MessageType::Text(_));
                    base.is_editable = is_own && is_text_msg && event.is_editable();

                    match message.msgtype() {
                        MessageType::Text(text) => {
                            base.kind = 0;
                            base.body = text.body.clone();
                        }
                        MessageType::Notice(notice) => {
                            base.kind = 0;
                            base.body = notice.body.clone();
                        }
                        MessageType::Emote(emote) => {
                            base.kind = 0;
                            base.body = format!("* {} {}", sender_name, emote.body);
                        }
                        MessageType::Image(img) => {
                            let cache_key = format!("media:{unique_key}");
                            let caption = if img.body.is_empty() {
                                "[图片]".to_owned()
                            } else {
                                img.body.clone()
                            };
                            if !event_id.is_empty() {
                                downloadable_attachments.insert(
                                    event_id.clone(),
                                    DownloadableAttachment {
                                        source: img.source.clone(),
                                        filename: img.filename().to_owned(),
                                    },
                                );
                            }
                            if let Some(cached) = lookup_image(&cache_key) {
                                base.kind = 1;
                                base.body = caption;
                                base.media = Some(cached);
                            } else if options.auto_load_images {
                                pending_media.push(PendingMedia::MessageImage {
                                    unique_key,
                                    cache_key,
                                    source: img.source.clone(),
                                });
                                base.kind = 1;
                                base.body = caption;
                            } else {
                                base.kind = 0;
                                base.body = format!("[图片] {caption}");
                            }
                        }
                        MessageType::File(file) => {
                            let filename = file.filename().to_owned();
                            let size_text = file
                                .info
                                .as_ref()
                                .and_then(|i| i.size)
                                .map(|s| format_byte_size(u64::from(s)))
                                .unwrap_or_else(|| "文件".to_owned());
                            if !event_id.is_empty() {
                                downloadable_attachments.insert(
                                    event_id.clone(),
                                    DownloadableAttachment {
                                        source: file.source.clone(),
                                        filename: filename.clone(),
                                    },
                                );
                            }
                            base.kind = 8;
                            base.body = format!("文件：{filename}");
                            base.attachment_filename = filename;
                            base.attachment_size = size_text;
                        }
                        MessageType::Audio(audio) => {
                            let filename = audio.filename().to_owned();
                            let size_text = audio
                                .info
                                .as_ref()
                                .and_then(|i| i.size)
                                .map(|s| format_byte_size(u64::from(s)))
                                .unwrap_or_else(|| "语音/音频".to_owned());
                            if !event_id.is_empty() {
                                downloadable_attachments.insert(
                                    event_id.clone(),
                                    DownloadableAttachment {
                                        source: audio.source.clone(),
                                        filename: filename.clone(),
                                    },
                                );
                            }
                            base.kind = 8;
                            base.body = format!("语音/音频：{filename}");
                            base.attachment_filename = filename;
                            base.attachment_size = size_text;
                        }
                        MessageType::Video(video) => {
                            let filename = video.filename().to_owned();
                            let size_text = video
                                .info
                                .as_ref()
                                .and_then(|i| i.size)
                                .map(|s| format_byte_size(u64::from(s)))
                                .unwrap_or_else(|| "视频".to_owned());
                            if !event_id.is_empty() {
                                downloadable_attachments.insert(
                                    event_id.clone(),
                                    DownloadableAttachment {
                                        source: video.source.clone(),
                                        filename: filename.clone(),
                                    },
                                );
                            }
                            base.kind = 8;
                            base.body = format!("视频：{filename}");
                            base.attachment_filename = filename;
                            base.attachment_size = size_text;
                        }
                        MessageType::Location(loc) => {
                            base.kind = 9;
                            base.body = loc.body.clone();
                            base.location_uri = loc.geo_uri.clone();
                        }
                        _ => {
                            base.kind = 0;
                            base.body = message.body().to_owned();
                        }
                    }
                    Some(base)
                }
                MsgLikeKind::Sticker(sticker) => {
                    let cache_key = format!("media:{unique_key}");
                    if let Some(cached) = lookup_image(&cache_key) {
                        base.kind = 1;
                        base.body = sticker.content().body.clone();
                        base.media = Some(cached);
                    } else if options.auto_load_images {
                        pending_media.push(PendingMedia::MessageImage {
                            unique_key,
                            cache_key,
                            source: sticker.content().source.clone().into(),
                        });
                        base.kind = 1;
                        base.body = sticker.content().body.clone();
                    } else {
                        base.kind = 0;
                        base.body = format!("[贴纸] {}", sticker.content().body);
                    }
                    Some(base)
                }
                MsgLikeKind::Redacted => {
                    base.kind = 4;
                    base.reactions.clear();
                    base.reply_sender.clear();
                    base.reply_preview.clear();
                    Some(base)
                }
                MsgLikeKind::UnableToDecrypt(utd) => {
                    base.kind = 3;
                    base.reply_sender.clear();
                    base.reply_preview.clear();
                    if let EncryptedMessage::MegolmV1AesSha2 { session_id, .. } = utd {
                        base.utd_session_id = session_id.clone();
                    }
                    Some(base)
                }
                MsgLikeKind::Poll(poll_state) => {
                    let res = poll_state.results();
                    let total_votes: usize = res.votes.values().map(Vec::len).sum();
                    let mut options_out = Vec::with_capacity(res.answers.len());
                    for ans in &res.answers {
                        let voters = res.votes.get(&ans.id);
                        let vote_count = voters.map_or(0, Vec::len);
                        let percent = vote_count
                            .saturating_mul(100)
                            .checked_div(total_votes)
                            .unwrap_or(0);
                        let is_selected = own_user_id.is_some_and(|me| {
                            voters.is_some_and(|vs| vs.iter().any(|u| u.as_str() == me))
                        });
                        options_out.push(PollOptionSnapshot {
                            id: ans.id.clone(),
                            text: ans.text.clone(),
                            votes: i32::try_from(vote_count).unwrap_or(999),
                            percent: i32::try_from(percent).unwrap_or(0),
                            is_selected,
                        });
                    }
                    base.kind = 7;
                    base.body = res.question.clone();
                    base.poll_question = res.question;
                    base.poll_ended = res.end_time.is_some();
                    base.poll_total_votes = i32::try_from(total_votes).unwrap_or(999);
                    base.poll_options = options_out;
                    Some(base)
                }
                MsgLikeKind::LiveLocation(live) => {
                    base.kind = 9;
                    let desc = live
                        .description()
                        .unwrap_or("实时位置共享")
                        .to_owned();
                    let uri = live
                        .latest_location()
                        .map(|l| l.geo_uri().to_owned())
                        .unwrap_or_default();
                    base.body = desc;
                    base.location_uri = uri;
                    Some(base)
                }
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
                    StateEventContentChange::Original { content, .. }
                        if !content.name.is_empty() =>
                    {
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
                AnyOtherStateEventContentChange::RoomPinnedEvents(_) => {
                    format!("{sender_name} 更新了房间置顶消息")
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

fn extract_reply(reply: Option<&InReplyToDetails>) -> (String, String, String, bool) {
    let Some(reply) = reply else {
        return (String::new(), String::new(), String::new(), false);
    };
    let ev_id = reply.event_id.to_string();
    match &reply.event {
        TimelineDetails::Ready(embedded) => {
            let (sender, preview) = extract_embedded_preview(embedded);
            (sender, preview, ev_id, false)
        }
        TimelineDetails::Unavailable => (
            "引用消息".to_owned(),
            "正在加载原消息...".to_owned(),
            ev_id,
            true,
        ),
        TimelineDetails::Pending => (
            "引用消息".to_owned(),
            "正在加载原消息...".to_owned(),
            ev_id,
            false,
        ),
        TimelineDetails::Error(_) => (
            "引用消息".to_owned(),
            "无法加载原消息".to_owned(),
            ev_id,
            false,
        ),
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
            MsgLikeKind::Poll(p) => format!("[投票] {}", p.results().question),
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

fn extract_read_receipts<F>(
    event: &EventTimelineItem,
    own_user_id: Option<&str>,
    member_profiles: &HashMap<String, UserProfileInfo>,
    lookup_image: &F,
    pending_media: &mut Vec<PendingMedia>,
) -> (i32, String, Vec<ReadReceiptSnapshot>)
where
    F: Fn(&str) -> Option<DecodedImage>,
{
    let mut readers: Vec<(&matrix_sdk::ruma::UserId, Option<u64>)> = event
        .read_receipts()
        .iter()
        .filter(|(uid, _)| own_user_id != Some(uid.as_str()))
        .map(|(uid, receipt)| (uid.as_ref(), receipt.ts.map(|t| u64::from(t.get()))))
        .collect();
    if readers.is_empty() {
        return (0, String::new(), Vec::new());
    }

    // 按已读时间倒序（最新已读排最前），无时间戳或时间戳相同时按 user_id 稳定排序避免 UI 抖动
    readers.sort_by(|(uid_a, ts_a), (uid_b, ts_b)| {
        ts_b.cmp(ts_a).then_with(|| uid_a.as_str().cmp(uid_b.as_str()))
    });

    let total = readers.len();
    let count = i32::try_from(total).unwrap_or(99);

    let names: Vec<String> = readers
        .iter()
        .take(5)
        .map(|(uid, _)| resolve_receipt_display_name(uid, member_profiles))
        .collect();
    let summary = format_read_receipt_summary(&names, total);

    let mut visible = Vec::with_capacity(total.min(MAX_VISIBLE_READ_RECEIPTS));
    for (uid, _) in readers.into_iter().take(MAX_VISIBLE_READ_RECEIPTS) {
        let uid_str = uid.as_str();
        let display_name = resolve_receipt_display_name(uid, member_profiles);
        let avatar_letter = avatar_initial(&display_name);
        let avatar_rgb = color_rgb_for_id(uid_str);
        let avatar = member_profiles
            .get(uid_str)
            .and_then(|p| p.avatar_url.as_ref())
            .and_then(|mxc| {
                let key = format!("avatar:{mxc}");
                if let Some(img) = lookup_image(&key) {
                    Some(img)
                } else {
                    pending_media.push(PendingMedia::SenderAvatar {
                        sender_id: uid_str.to_owned(),
                        mxc: mxc.clone(),
                    });
                    None
                }
            });

        visible.push(ReadReceiptSnapshot {
            user_id: uid_str.to_owned(),
            display_name,
            avatar_letter,
            avatar_rgb,
            avatar,
        });
    }

    (count, summary, visible)
}

fn resolve_receipt_display_name(
    uid: &matrix_sdk::ruma::UserId,
    member_profiles: &HashMap<String, UserProfileInfo>,
) -> String {
    member_profiles
        .get(uid.as_str())
        .and_then(|p| p.display_name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| uid.localpart())
        .to_owned()
}

fn format_read_receipt_summary(names: &[String], total: usize) -> String {
    if total == 0 || names.is_empty() {
        return String::new();
    }
    if total <= names.len() {
        format!("{} 已读", names.join("、"))
    } else {
        format!("{} 等 {} 人已读", names.join("、"), total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_read_receipt_summary_lists_up_to_five_names() {
        let one = vec!["Alice".to_owned()];
        assert_eq!(format_read_receipt_summary(&one, 1), "Alice 已读");

        let three = vec!["Alice".to_owned(), "Bob".to_owned(), "Charlie".to_owned()];
        assert_eq!(
            format_read_receipt_summary(&three, 3),
            "Alice、Bob、Charlie 已读"
        );

        let five = vec![
            "A".to_owned(),
            "B".to_owned(),
            "C".to_owned(),
            "D".to_owned(),
            "E".to_owned(),
        ];
        assert_eq!(
            format_read_receipt_summary(&five, 8),
            "A、B、C、D、E 等 8 人已读"
        );
    }

    #[test]
    fn resolve_receipt_display_name_prefers_profile_over_localpart() {
        let uid = matrix_sdk::ruma::user_id!("@telegram_12345:example.com");
        let mut profiles = HashMap::new();
        assert_eq!(
            resolve_receipt_display_name(uid, &profiles),
            "telegram_12345"
        );

        profiles.insert(
            uid.as_str().to_owned(),
            UserProfileInfo {
                display_name: Some("  猫娘小明 ".to_owned()),
                avatar_url: None,
            },
        );
        assert_eq!(resolve_receipt_display_name(uid, &profiles), "猫娘小明");
    }
}
