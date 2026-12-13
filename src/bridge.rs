use std::rc::Rc;

use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString,
    VecModel, Weak,
};

use crate::{
    AppWindow, DeviceItemData, DirectoryRoomItemData, EditRevisionItemData, KnockRequestItemData,
    LayoutMode, MemberItemData, MessageItemData, PinnedMessageItemData, PollOptionItemData,
    ReactionItemData, ReadReceiptItemData, RoomItemData, SasEmojiItemData, SearchResultItemData,
    SpaceChildRoomItemData, SpaceItemData, StickerItemData, Theme, ThreadSummaryItemData,
    UserSearchItemData,
    config::{AppPreferences, PrefFontScale, PrefLayoutMode},
    format::fit_image_dimensions,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomFilterTab {
    All,
    Unread,
    Invites,
    People,
    Rooms,
}

impl RoomFilterTab {
    /// 筛选 chip 索引：0 全部、1 未读、2 邀请、3 人员（私聊）、4 房间（群聊）。
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Unread,
            2 => Self::Invites,
            3 => Self::People,
            4 => Self::Rooms,
            _ => Self::All,
        }
    }
}

/// 局部更新应用偏好的补丁结构体。
#[derive(Debug, Clone, Default)]
pub struct PreferencesPatch {
    pub dark_mode: Option<bool>,
    pub layout_mode: Option<PrefLayoutMode>,
    pub font_scale: Option<PrefFontScale>,
    pub use_24h_time: Option<bool>,
    pub show_state_events: Option<bool>,
    pub group_consecutive_messages: Option<bool>,
    pub default_show_room_info: Option<bool>,
    pub send_typing_notices: Option<bool>,
    pub send_read_receipts: Option<bool>,
    pub send_markdown: Option<bool>,
    pub auto_load_images: Option<bool>,
    pub history_page_size: Option<u16>,
    pub default_encrypted_rooms: Option<bool>,
    pub close_to_tray: Option<bool>,
    pub launch_at_login: Option<bool>,
    pub silent_start: Option<bool>,
    pub enable_desktop_notifications: Option<bool>,
    pub proxy_url: Option<String>,
    pub strict_e2ee_decryption: Option<bool>,
    pub enable_threads: Option<bool>,
    pub auto_back_pagination: Option<bool>,
    pub media_cache_max_mb: Option<u32>,
    pub media_cache_expiry_days: Option<u32>,
}

/// 跨线程传递给设置页的安全与设备状态快照。
#[derive(Debug, Clone)]
pub struct SettingsSecurityInfo {
    pub homeserver: String,
    pub device_id: String,
    pub device_fingerprint: String,
    pub verification_label: String,
    pub verification_ok: bool,
    pub recovery_label: String,
    pub recovery_ok: bool,
    pub backup_label: String,
    pub backup_ok: bool,
    pub store_protection_label: String,
    pub store_protection_ok: bool,
}

/// 跨线程传递给 UI 的单个 SAS 校验表情。
#[derive(Debug, Clone)]
pub struct SasEmojiSnapshot {
    pub symbol: String,
    pub name_zh: String,
    pub name_en: String,
}

impl SasEmojiSnapshot {
    pub fn to_slint(&self) -> SasEmojiItemData {
        SasEmojiItemData {
            symbol: SharedString::from(&self.symbol),
            name_zh: SharedString::from(&self.name_zh),
            name_en: SharedString::from(&self.name_en),
        }
    }
}

/// 跨线程传递给 UI 的当前活跃设备验证弹窗与横幅快照（支持 SAS 与 QR 码）。
#[derive(Debug, Clone, Default)]
pub struct VerificationUiSnapshot {
    pub active: bool,
    pub show_dialog: bool,
    pub stage: i32,
    pub is_self_verification: bool,
    pub other_user_id: String,
    pub other_device_name: String,
    pub other_device_id: String,
    pub flow_id: String,
    pub status_text: String,
    pub error_text: String,
    pub busy: bool,
    pub emojis: Vec<SasEmojiSnapshot>,
    pub decimals_text: String,
    pub qr_image: Option<DecodedImage>,
    pub qr_scanned: bool,
}

/// 跨线程传递给登录页 QR 扫码登录弹窗的快照。
#[derive(Debug, Clone, Default)]
pub struct QrLoginUiSnapshot {
    pub visible: bool,
    pub busy: bool,
    pub status_text: String,
    pub check_code: String,
    pub needs_check_code: bool,
    pub qr_image: Option<DecodedImage>,
    pub error_text: String,
}

/// 跨线程传递给设置页「我的设备」列表的单台设备快照。
#[derive(Debug, Clone)]
pub struct DeviceSnapshot {
    pub device_id: String,
    pub display_name: String,
    pub fingerprint: String,
    pub is_current: bool,
    pub is_verified: bool,
    pub has_e2ee_keys: bool,
    pub status_label: String,
}

impl DeviceSnapshot {
    pub fn to_slint(&self) -> DeviceItemData {
        DeviceItemData {
            device_id: SharedString::from(&self.device_id),
            display_name: SharedString::from(&self.display_name),
            fingerprint: SharedString::from(&self.fingerprint),
            is_current: self.is_current,
            is_verified: self.is_verified,
            has_e2ee_keys: self.has_e2ee_keys,
            status_label: SharedString::from(&self.status_label),
        }
    }
}

/// 跨线程传递给设置页的本地存储与缓存统计快照（含精细分库体积）。
#[derive(Debug, Clone)]
pub struct SettingsStorageInfo {
    pub config_path: String,
    pub data_path: String,
    pub store_size_text: String,
    pub store_breakdown_text: String,
    pub media_cache_text: String,
}

/// 跨线程传递的投票选项快照。
#[derive(Debug, Clone)]
pub struct PollOptionSnapshot {
    pub id: String,
    pub text: String,
    pub votes: i32,
    pub percent: i32,
    pub is_selected: bool,
}

impl PollOptionSnapshot {
    pub fn to_slint(&self) -> PollOptionItemData {
        PollOptionItemData {
            id: SharedString::from(&self.id),
            text: SharedString::from(&self.text),
            votes: self.votes,
            percent: self.percent,
            is_selected: self.is_selected,
        }
    }
}

/// 空间子房间快照。
#[derive(Debug, Clone)]
pub struct SpaceChildRoomSnapshot {
    pub room_id: String,
    pub name: String,
    pub topic: String,
    pub canonical_alias: String,
    pub member_count: i32,
    pub is_joined: bool,
    pub is_space: bool,
    pub join_rule: String,
}

impl SpaceChildRoomSnapshot {
    pub fn to_slint(&self) -> SpaceChildRoomItemData {
        SpaceChildRoomItemData {
            room_id: SharedString::from(&self.room_id),
            name: SharedString::from(&self.name),
            topic: SharedString::from(&self.topic),
            canonical_alias: SharedString::from(&self.canonical_alias),
            member_count: self.member_count,
            is_joined: self.is_joined,
            is_space: self.is_space,
            join_rule: SharedString::from(&self.join_rule),
        }
    }
}

/// 全局搜索结果项快照。
#[derive(Debug, Clone)]
pub struct SearchResultSnapshot {
    pub room_id: String,
    pub room_name: String,
    pub event_id: String,
    pub sender_name: String,
    pub body: String,
    pub timestamp: String,
}

impl SearchResultSnapshot {
    pub fn to_slint(&self) -> SearchResultItemData {
        SearchResultItemData {
            room_id: SharedString::from(&self.room_id),
            room_name: SharedString::from(&self.room_name),
            event_id: SharedString::from(&self.event_id),
            sender_name: SharedString::from(&self.sender_name),
            body: SharedString::from(&self.body),
            timestamp: SharedString::from(&self.timestamp),
        }
    }
}

/// 公开房间目录搜索结果快照。
#[derive(Debug, Clone)]
pub struct DirectoryRoomSnapshot {
    pub room_id: String,
    pub name: String,
    pub alias: String,
    pub topic: String,
    pub member_count: i32,
    pub join_rule: String,
}

impl DirectoryRoomSnapshot {
    pub fn to_slint(&self) -> DirectoryRoomItemData {
        DirectoryRoomItemData {
            room_id: SharedString::from(&self.room_id),
            name: SharedString::from(&self.name),
            alias: SharedString::from(&self.alias),
            topic: SharedString::from(&self.topic),
            member_count: self.member_count,
            join_rule: SharedString::from(&self.join_rule),
        }
    }
}

/// 用户目录搜索候选项快照。
#[derive(Debug, Clone)]
pub struct UserSearchSnapshot {
    pub user_id: String,
    pub display_name: String,
}

impl UserSearchSnapshot {
    pub fn to_slint(&self) -> UserSearchItemData {
        UserSearchItemData {
            user_id: SharedString::from(&self.user_id),
            display_name: SharedString::from(&self.display_name),
        }
    }
}

/// 加入房间前预览快照。
#[derive(Debug, Clone, Default)]
pub struct RoomPreviewSnapshot {
    pub name: String,
    pub topic: String,
    pub member_count: i32,
    pub join_rule: String,
    pub can_knock: bool,
}

/// 置顶消息快照。
#[derive(Debug, Clone)]
pub struct PinnedMessageSnapshot {
    pub event_id: String,
    pub sender_name: String,
    pub body: String,
    pub timestamp: String,
}

impl PinnedMessageSnapshot {
    pub fn to_slint(&self) -> PinnedMessageItemData {
        PinnedMessageItemData {
            event_id: SharedString::from(&self.event_id),
            sender_name: SharedString::from(&self.sender_name),
            body: SharedString::from(&self.body),
            timestamp: SharedString::from(&self.timestamp),
        }
    }
}

/// 话题串摘要快照。
#[derive(Debug, Clone)]
pub struct ThreadSummarySnapshot {
    pub root_event_id: String,
    pub sender_name: String,
    pub root_body: String,
    pub reply_count: i32,
    pub latest_preview: String,
    pub latest_timestamp: String,
    pub is_subscribed: bool,
}

impl ThreadSummarySnapshot {
    pub fn to_slint(&self) -> ThreadSummaryItemData {
        ThreadSummaryItemData {
            root_event_id: SharedString::from(&self.root_event_id),
            sender_name: SharedString::from(&self.sender_name),
            root_body: SharedString::from(&self.root_body),
            reply_count: self.reply_count,
            latest_preview: SharedString::from(&self.latest_preview),
            latest_timestamp: SharedString::from(&self.latest_timestamp),
            is_subscribed: self.is_subscribed,
        }
    }
}

/// 敲门入群申请快照。
#[derive(Debug, Clone)]
pub struct KnockRequestSnapshot {
    pub event_id: String,
    pub user_id: String,
    pub display_name: String,
    pub reason: String,
}

impl KnockRequestSnapshot {
    pub fn to_slint(&self) -> KnockRequestItemData {
        KnockRequestItemData {
            event_id: SharedString::from(&self.event_id),
            user_id: SharedString::from(&self.user_id),
            display_name: SharedString::from(&self.display_name),
            reason: SharedString::from(&self.reason),
        }
    }
}

/// 消息编辑历史版本快照。
#[derive(Debug, Clone)]
pub struct EditRevisionSnapshot {
    pub version_label: String,
    pub timestamp: String,
    pub body: String,
}

impl EditRevisionSnapshot {
    pub fn to_slint(&self) -> EditRevisionItemData {
        EditRevisionItemData {
            version_label: SharedString::from(&self.version_label),
            timestamp: SharedString::from(&self.timestamp),
            body: SharedString::from(&self.body),
        }
    }
}

/// 自定义表情/贴纸包单项快照。
#[derive(Debug, Clone)]
pub struct StickerSnapshot {
    pub pack_name: String,
    pub shortcode: String,
    pub mxc_uri: String,
    pub body: String,
    pub is_sticker: bool,
    pub preview: Option<DecodedImage>,
}

impl StickerSnapshot {
    pub fn to_slint(&self) -> StickerItemData {
        StickerItemData {
            pack_name: SharedString::from(&self.pack_name),
            shortcode: SharedString::from(&self.shortcode),
            mxc_uri: SharedString::from(&self.mxc_uri),
            body: SharedString::from(&self.body),
            is_sticker: self.is_sticker,
            has_image: self.preview.is_some(),
            preview_image: self
                .preview
                .as_ref()
                .map(DecodedImage::to_slint_image)
                .unwrap_or_default(),
        }
    }
}

/// UI 发送到后台 Matrix 引擎的指令枚举。
#[derive(Debug, Clone)]
pub enum AppCommand {
    RestoreSession,
    Login {
        homeserver: String,
        username: String,
        password: String,
    },
    LoginSso {
        homeserver: String,
    },
    LoginOAuth {
        homeserver: String,
    },
    LoginQrCode {
        homeserver: String,
    },
    SubmitQrLoginCheckCode(String),
    CancelQrLogin,
    Logout,
    SelectRoom(String),
    JumpToEvent {
        room_id: String,
        event_id: String,
    },
    ReturnToLiveTimeline,
    SetRoomSearch(String),
    SetRoomFilter(RoomFilterTab),
    /// 切换左侧空间栏选中的空间；空字符串表示「全部聊天」主页。
    SelectSpace(String),
    BrowseSpaceRooms(String),
    LeaveSpace(String),
    SendMessage {
        text: String,
        reply_to_event_id: Option<String>,
    },
    SaveDraft {
        room_id: String,
        text: String,
    },
    EditMessage {
        event_id: String,
        new_text: String,
    },
    SendAttachment {
        file_path: String,
        caption: String,
    },
    DownloadAttachment {
        event_id: String,
    },
    RetrySendMessage {
        txn_id: String,
        event_id: String,
    },
    AbortSendMessage {
        txn_id: String,
        event_id: String,
    },
    RetryDecryption {
        session_id: String,
    },
    BrowseAttachmentFile,
    LoadMoreHistory,
    MarkRoomRead,
    NotifyTyping(bool),
    ToggleReaction {
        event_id: String,
        emoji: String,
    },
    RedactMessage {
        event_id: String,
    },
    CopyText(String),
    CopyRoomPermalink(String),
    CopyEventPermalink {
        event_id: String,
    },
    TogglePinMessage {
        event_id: String,
    },
    LoadPinnedMessages,
    LoadEditHistory {
        event_id: String,
    },
    // 投票
    CreatePoll {
        question: String,
        options: Vec<String>,
        disclosed: bool,
    },
    VotePoll {
        event_id: String,
        answer_id: String,
    },
    EndPoll {
        event_id: String,
    },
    // 位置与通话
    SendLocation {
        label: String,
        lat: String,
        lon: String,
    },
    OpenRoomCall,
    // 自定义表情包与常用表情
    LoadRoomStickers,
    SendSticker {
        mxc_uri: String,
        body: String,
    },
    // 话题串
    LoadRoomThreads,
    OpenThread {
        root_event_id: String,
    },
    CloseThread,
    SendThreadReply {
        text: String,
    },
    ToggleThreadSubscription {
        root_event_id: String,
        subscribe: bool,
    },
    // 房间快捷操作与管理
    ToggleRoomFavourite(String),
    ToggleRoomLowPriority(String),
    ToggleRoomMarkedUnread(String),
    SetRoomNotificationMode {
        room_id: String,
        mode: i32,
    },
    UpdateRoomProfile {
        room_id: String,
        name: String,
        topic: String,
    },
    PickAndUploadRoomAvatar(String),
    UpdateRoomPrivacy {
        room_id: String,
        join_rule: i32,
        history_visibility: i32,
    },
    KickMember {
        user_id: String,
    },
    BanMember {
        user_id: String,
    },
    SetMemberRole {
        user_id: String,
        power_level: i64,
    },
    IgnoreUser(String),
    UnignoreUser(String),
    // 敲门审批
    AcceptKnockRequest(String),
    DeclineKnockRequest {
        user_id: String,
        ban: bool,
    },
    // 全局搜索、目录发现、用户搜索、房间预览与敲门
    GlobalSearchMessages(String),
    GlobalSearchLoadMore,
    SearchPublicRooms(String),
    SearchUsers(String),
    PreviewRoom(String),
    KnockRoom {
        addr: String,
        reason: String,
    },
    // 通知关键词
    AddNotificationKeyword(String),
    RemoveNotificationKeyword(String),
    // 邀请与建房
    AcceptInvite(String),
    RejectInvite(String),
    LeaveRoom(String),
    JoinRoom(String),
    CreateRoom {
        name: String,
        topic: String,
        encrypted: bool,
    },
    CreateDirectChat {
        user_id: String,
        encrypted: bool,
    },
    InviteUser {
        room_id: String,
        user_id: String,
    },
    // E2EE 密钥、设备与验证管理
    RecoverE2eeKey(String),
    EnableE2eeRecovery,
    ResetE2eeRecoveryKey,
    DisableE2eeRecovery,
    FixE2eeBackup(String),
    ExportRoomKeys {
        passphrase: String,
    },
    ImportRoomKeys {
        passphrase: String,
    },
    RenameDevice {
        device_id: String,
        new_name: String,
    },
    DeleteDevice {
        device_id: String,
        password: String,
    },
    StartSelfVerification,
    StartDeviceVerification(String),
    StartUserVerification(String),
    AcceptVerification,
    StartSasVerification,
    StartQrVerification,
    ConfirmQrVerification,
    ConfirmVerification,
    MismatchVerification,
    CancelVerification,
    CloseVerificationDialog,
    ReopenVerificationDialog,
    // 偏好与资料
    UpdatePreferences(PreferencesPatch),
    ResetPreferences,
    RefreshSettingsInfo,
    UpdateDisplayName(String),
    PickAndUploadAvatar,
    RemoveAvatar,
    ClearMediaCache,
}

/// 可跨线程传递的已解码 RGBA 图片缓冲。
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl DecodedImage {
    pub fn to_slint_image(&self) -> Image {
        let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &self.rgba,
            self.width,
            self.height,
        );
        Image::from_rgba8(buffer)
    }
}

/// 跨线程传递给 UI 的单条表情回应数据。
#[derive(Debug, Clone)]
pub struct ReactionSnapshot {
    pub key: String,
    pub count: i32,
    pub is_own: bool,
}

impl ReactionSnapshot {
    pub fn to_slint(&self) -> ReactionItemData {
        ReactionItemData {
            key: SharedString::from(&self.key),
            count: self.count,
            is_own: self.is_own,
        }
    }
}

/// 跨线程传递给 UI 的单个已读回执头像数据（Element 风格微头像）。
#[derive(Debug, Clone)]
pub struct ReadReceiptSnapshot {
    pub user_id: String,
    pub display_name: String,
    pub avatar_letter: String,
    pub avatar_rgb: (u8, u8, u8),
    pub avatar: Option<DecodedImage>,
}

impl ReadReceiptSnapshot {
    pub fn to_slint(&self) -> ReadReceiptItemData {
        let (r, g, b) = self.avatar_rgb;
        ReadReceiptItemData {
            user_id: SharedString::from(&self.user_id),
            display_name: SharedString::from(&self.display_name),
            avatar_letter: SharedString::from(&self.avatar_letter),
            avatar_color: Color::from_rgb_u8(r, g, b),
            has_avatar: self.avatar.is_some(),
            avatar_image: self
                .avatar
                .as_ref()
                .map(DecodedImage::to_slint_image)
                .unwrap_or_default(),
        }
    }
}

/// 跨线程传递给 UI 的房间成员视图数据。
#[derive(Debug, Clone)]
pub struct MemberSnapshot {
    pub user_id: String,
    pub display_name: String,
    pub avatar_letter: String,
    pub avatar_rgb: (u8, u8, u8),
    pub avatar: Option<DecodedImage>,
    pub role_label: String,
    pub power_level: i32,
    pub is_self: bool,
    pub is_verified: bool,
    pub is_ignored: bool,
}

impl MemberSnapshot {
    pub fn to_slint(&self) -> MemberItemData {
        let (r, g, b) = self.avatar_rgb;
        MemberItemData {
            user_id: SharedString::from(&self.user_id),
            display_name: SharedString::from(&self.display_name),
            avatar_letter: SharedString::from(&self.avatar_letter),
            avatar_color: Color::from_rgb_u8(r, g, b),
            has_avatar: self.avatar.is_some(),
            avatar_image: self
                .avatar
                .as_ref()
                .map(DecodedImage::to_slint_image)
                .unwrap_or_default(),
            role_label: SharedString::from(&self.role_label),
            power_level: self.power_level,
            is_self: self.is_self,
            is_verified: self.is_verified,
            is_ignored: self.is_ignored,
        }
    }
}

/// 跨线程传递给 UI 的房间视图数据。
#[derive(Debug, Clone)]
pub struct RoomSnapshot {
    pub room_id: String,
    pub name: String,
    pub avatar_letter: String,
    pub avatar_rgb: (u8, u8, u8),
    pub avatar: Option<DecodedImage>,
    pub last_message: String,
    pub last_timestamp: String,
    pub unread_count: i32,
    pub is_encrypted: bool,
    pub is_invited: bool,
    pub is_direct: bool,
    pub is_favourite: bool,
    pub is_low_priority: bool,
    pub is_marked_unread: bool,
    pub notification_mode: i32,
    pub topic: String,
    pub member_count: i32,
    pub has_active_call: bool,
}

/// 跨线程传递给左侧空间栏的单个空间视图数据。
#[derive(Debug, Clone)]
pub struct SpaceSnapshot {
    pub space_id: String,
    pub name: String,
    pub avatar_letter: String,
    pub avatar_rgb: (u8, u8, u8),
    pub avatar: Option<DecodedImage>,
    pub unread_count: i32,
}

impl SpaceSnapshot {
    pub fn to_slint(&self) -> SpaceItemData {
        let (r, g, b) = self.avatar_rgb;
        SpaceItemData {
            space_id: SharedString::from(&self.space_id),
            name: SharedString::from(&self.name),
            avatar_letter: SharedString::from(&self.avatar_letter),
            avatar_color: Color::from_rgb_u8(r, g, b),
            has_avatar: self.avatar.is_some(),
            avatar_image: self
                .avatar
                .as_ref()
                .map(DecodedImage::to_slint_image)
                .unwrap_or_default(),
            unread_count: self.unread_count,
        }
    }
}

impl RoomSnapshot {
    pub fn to_slint(&self) -> RoomItemData {
        let (r, g, b) = self.avatar_rgb;
        RoomItemData {
            room_id: SharedString::from(&self.room_id),
            name: SharedString::from(&self.name),
            avatar_letter: SharedString::from(&self.avatar_letter),
            avatar_color: Color::from_rgb_u8(r, g, b),
            has_avatar: self.avatar.is_some(),
            avatar_image: self
                .avatar
                .as_ref()
                .map(DecodedImage::to_slint_image)
                .unwrap_or_default(),
            last_message: SharedString::from(&self.last_message),
            last_timestamp: SharedString::from(&self.last_timestamp),
            unread_count: self.unread_count,
            is_encrypted: self.is_encrypted,
            is_invited: self.is_invited,
            is_direct: self.is_direct,
            is_favourite: self.is_favourite,
            is_low_priority: self.is_low_priority,
            is_marked_unread: self.is_marked_unread,
            notification_mode: self.notification_mode,
            topic: SharedString::from(&self.topic),
            member_count: self.member_count,
            has_active_call: self.has_active_call,
        }
    }
}

/// 跨线程传递给 UI 的时间线消息视图数据。
#[derive(Debug, Clone)]
pub struct MessageSnapshot {
    pub unique_key: String,
    pub event_id: String,
    pub txn_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub avatar_letter: String,
    pub sender_rgb: (u8, u8, u8),
    pub avatar: Option<DecodedImage>,
    pub body: String,
    pub timestamp: String,
    pub is_own: bool,
    pub is_grouped: bool,
    pub is_editable: bool,
    pub kind: i32,
    pub media: Option<DecodedImage>,
    pub attachment_filename: String,
    pub attachment_size: String,
    pub reply_sender: String,
    pub reply_preview: String,
    pub reply_event_id: String,
    pub reactions: Vec<ReactionSnapshot>,
    pub send_state: i32,
    pub upload_progress: i32,
    pub is_edited: bool,
    pub is_pinned: bool,
    pub read_receipt_count: i32,
    pub read_receipt_summary: String,
    pub read_receipts: Vec<ReadReceiptSnapshot>,
    pub thread_reply_count: i32,
    pub poll_question: String,
    pub poll_ended: bool,
    pub poll_total_votes: i32,
    pub poll_options: Vec<PollOptionSnapshot>,
    pub utd_session_id: String,
    pub location_uri: String,
}

impl MessageSnapshot {
    pub fn to_slint(&self) -> MessageItemData {
        let (r, g, b) = self.sender_rgb;
        let (has_image, media_image, display_width, display_height) = match &self.media {
            Some(img) => {
                let (dw, dh) = fit_image_dimensions(img.width, img.height, 340, 260, 120, 80);
                (true, img.to_slint_image(), dw, dh)
            }
            None => (false, Image::default(), 0, 0),
        };

        let reactions: ModelRc<ReactionItemData> = Rc::new(VecModel::from(
            self.reactions
                .iter()
                .map(ReactionSnapshot::to_slint)
                .collect::<Vec<_>>(),
        ))
        .into();

        let poll_options: ModelRc<PollOptionItemData> = Rc::new(VecModel::from(
            self.poll_options
                .iter()
                .map(PollOptionSnapshot::to_slint)
                .collect::<Vec<_>>(),
        ))
        .into();

        let read_receipts: ModelRc<ReadReceiptItemData> = Rc::new(VecModel::from(
            self.read_receipts
                .iter()
                .map(ReadReceiptSnapshot::to_slint)
                .collect::<Vec<_>>(),
        ))
        .into();

        MessageItemData {
            unique_key: SharedString::from(&self.unique_key),
            event_id: SharedString::from(&self.event_id),
            txn_id: SharedString::from(&self.txn_id),
            sender_id: SharedString::from(&self.sender_id),
            sender_name: SharedString::from(&self.sender_name),
            avatar_letter: SharedString::from(&self.avatar_letter),
            sender_color: Color::from_rgb_u8(r, g, b),
            has_avatar: self.avatar.is_some(),
            avatar_image: self
                .avatar
                .as_ref()
                .map(DecodedImage::to_slint_image)
                .unwrap_or_default(),
            body: SharedString::from(&self.body),
            timestamp: SharedString::from(&self.timestamp),
            is_own: self.is_own,
            is_grouped: self.is_grouped,
            is_editable: self.is_editable,
            kind: self.kind,
            has_image,
            media_image,
            display_width,
            display_height,
            attachment_filename: SharedString::from(&self.attachment_filename),
            attachment_size: SharedString::from(&self.attachment_size),
            reply_sender: SharedString::from(&self.reply_sender),
            reply_preview: SharedString::from(&self.reply_preview),
            reply_event_id: SharedString::from(&self.reply_event_id),
            reactions,
            send_state: self.send_state,
            upload_progress: self.upload_progress,
            is_edited: self.is_edited,
            is_pinned: self.is_pinned,
            read_receipt_count: self.read_receipt_count,
            read_receipt_summary: SharedString::from(&self.read_receipt_summary),
            read_receipts,
            thread_reply_count: self.thread_reply_count,
            poll_question: SharedString::from(&self.poll_question),
            poll_ended: self.poll_ended,
            poll_total_votes: self.poll_total_votes,
            poll_options,
            utd_session_id: SharedString::from(&self.utd_session_id),
            location_uri: SharedString::from(&self.location_uri),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SyncStatusKind {
    Syncing = 0,
    Connected = 1,
    Offline = 2,
    Error = 3,
}

/// 封装从 Tokio 线程向 Slint 主线程安全推送状态更新的桥接器。
#[derive(Clone)]
pub struct UiBridge {
    weak: Weak<AppWindow>,
}

impl UiBridge {
    pub fn new(weak: Weak<AppWindow>) -> Self {
        Self { weak }
    }

    pub fn update(&self, f: impl FnOnce(AppWindow) + Send + 'static) {
        let weak = self.weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = weak.upgrade() {
                f(app);
            }
        });
    }

    pub fn set_restoring(&self, restoring: bool) {
        self.update(move |app| {
            app.set_is_restoring(restoring);
        });
    }

    pub fn set_login_loading(&self, loading: bool, error: String) {
        self.update(move |app| {
            app.set_login_loading(loading);
            app.set_login_error(SharedString::from(error));
        });
    }

    pub fn set_qr_login_state(&self, snap: QrLoginUiSnapshot) {
        self.update(move |app| {
            app.set_show_qr_login_dialog(snap.visible);
            app.set_qr_login_busy(snap.busy);
            app.set_qr_login_status(SharedString::from(snap.status_text));
            app.set_qr_login_check_code(SharedString::from(snap.check_code));
            app.set_qr_login_needs_check_code(snap.needs_check_code);
            app.set_qr_login_error(SharedString::from(snap.error_text));
            match snap.qr_image {
                Some(img) => {
                    app.set_qr_login_has_image(true);
                    app.set_qr_login_image(img.to_slint_image());
                }
                None => {
                    app.set_qr_login_has_image(false);
                    app.set_qr_login_image(Image::default());
                }
            }
        });
    }

    pub fn set_logged_in(
        &self,
        user_id: String,
        display_name: String,
        letter: String,
        rgb: (u8, u8, u8),
    ) {
        self.update(move |app| {
            let (r, g, b) = rgb;
            app.set_is_restoring(false);
            app.set_login_loading(false);
            app.set_login_error(SharedString::default());
            app.set_show_qr_login_dialog(false);
            app.set_current_user_id(SharedString::from(user_id));
            app.set_current_user_name(SharedString::from(display_name));
            app.set_current_user_letter(SharedString::from(letter));
            app.set_current_user_color(Color::from_rgb_u8(r, g, b));
            app.set_current_user_has_avatar(false);
            app.set_current_user_avatar(Image::default());
            app.set_logged_in(true);
        });
    }

    pub fn set_current_user_avatar(&self, image: DecodedImage) {
        self.update(move |app| {
            app.set_current_user_has_avatar(true);
            app.set_current_user_avatar(image.to_slint_image());
        });
    }

    pub fn clear_current_user_avatar(&self) {
        self.update(move |app| {
            app.set_current_user_has_avatar(false);
            app.set_current_user_avatar(Image::default());
        });
    }

    pub fn update_current_user_display_name(&self, display_name: String, letter: String) {
        self.update(move |app| {
            app.set_current_user_name(SharedString::from(&display_name));
            app.set_current_user_letter(SharedString::from(letter));
        });
    }

    pub fn apply_preferences(&self, prefs: AppPreferences) {
        self.update(move |app| {
            apply_preferences_to_window(&app, &prefs);
        });
    }

    pub fn set_settings_security_info(&self, info: SettingsSecurityInfo) {
        self.update(move |app| {
            app.set_settings_homeserver(SharedString::from(info.homeserver));
            app.set_settings_device_id(SharedString::from(info.device_id));
            app.set_settings_device_fingerprint(SharedString::from(info.device_fingerprint));
            app.set_settings_verification_label(SharedString::from(info.verification_label));
            app.set_settings_verification_ok(info.verification_ok);
            app.set_settings_recovery_label(SharedString::from(info.recovery_label));
            app.set_settings_recovery_ok(info.recovery_ok);
            app.set_settings_backup_label(SharedString::from(info.backup_label));
            app.set_settings_backup_ok(info.backup_ok);
            app.set_settings_store_protection_label(SharedString::from(
                info.store_protection_label,
            ));
            app.set_settings_store_protection_ok(info.store_protection_ok);
        });
    }

    pub fn set_own_devices(&self, devices: Vec<DeviceSnapshot>) {
        self.update(move |app| {
            let items: Vec<DeviceItemData> = devices.iter().map(DeviceSnapshot::to_slint).collect();
            app.set_settings_own_devices(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_ignored_users(&self, users: Vec<String>) {
        self.update(move |app| {
            let items: Vec<SharedString> = users.into_iter().map(SharedString::from).collect();
            app.set_settings_ignored_users(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_notification_keywords(&self, keywords: Vec<String>) {
        self.update(move |app| {
            let items: Vec<SharedString> = keywords.into_iter().map(SharedString::from).collect();
            app.set_settings_notification_keywords(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_recent_emojis(&self, emojis: Vec<String>) {
        self.update(move |app| {
            let items: Vec<SharedString> = emojis.into_iter().map(SharedString::from).collect();
            app.set_recent_emojis(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_room_stickers(&self, stickers: Vec<StickerSnapshot>) {
        self.update(move |app| {
            let items: Vec<StickerItemData> =
                stickers.iter().map(StickerSnapshot::to_slint).collect();
            app.set_room_stickers(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_current_device_unverified(&self, unverified: bool) {
        self.update(move |app| {
            app.set_current_device_unverified(unverified);
        });
    }

    pub fn set_verification_state(&self, snap: VerificationUiSnapshot) {
        self.update(move |app| {
            let emoji_items: Vec<SasEmojiItemData> =
                snap.emojis.iter().map(SasEmojiSnapshot::to_slint).collect();
            app.set_verification_active(snap.active);
            app.set_show_verification_dialog(snap.show_dialog);
            app.set_verification_stage(snap.stage);
            app.set_verification_is_self(snap.is_self_verification);
            app.set_verification_other_user_id(SharedString::from(snap.other_user_id));
            app.set_verification_other_device_name(SharedString::from(snap.other_device_name));
            app.set_verification_other_device_id(SharedString::from(snap.other_device_id));
            app.set_verification_flow_id(SharedString::from(snap.flow_id));
            app.set_verification_status_text(SharedString::from(snap.status_text));
            app.set_verification_error_text(SharedString::from(snap.error_text));
            app.set_verification_busy(snap.busy);
            app.set_verification_emojis(Rc::new(VecModel::from(emoji_items)).into());
            app.set_verification_decimals(SharedString::from(snap.decimals_text));
            app.set_verification_qr_scanned(snap.qr_scanned);
            match snap.qr_image {
                Some(img) => {
                    app.set_verification_has_qr(true);
                    app.set_verification_qr_image(img.to_slint_image());
                }
                None => {
                    app.set_verification_has_qr(false);
                    app.set_verification_qr_image(Image::default());
                }
            }
        });
    }

    pub fn set_generated_recovery_key(
        &self,
        busy: bool,
        key: String,
        status: String,
        is_error: bool,
    ) {
        self.update(move |app| {
            app.set_recovery_dialog_busy(busy);
            app.set_recovery_generated_key(SharedString::from(key));
            app.set_recovery_dialog_status(SharedString::from(status));
            app.set_recovery_dialog_error(is_error);
        });
    }

    pub fn set_settings_storage_info(&self, info: SettingsStorageInfo) {
        self.update(move |app| {
            app.set_settings_config_path(SharedString::from(info.config_path));
            app.set_settings_data_path(SharedString::from(info.data_path));
            app.set_settings_store_size(SharedString::from(info.store_size_text));
            app.set_settings_store_breakdown(SharedString::from(info.store_breakdown_text));
            app.set_settings_media_cache(SharedString::from(info.media_cache_text));
        });
    }

    pub fn set_profile_action_state(&self, busy: bool, status: String, is_error: bool) {
        self.update(move |app| {
            app.set_settings_profile_busy(busy);
            app.set_settings_profile_status(SharedString::from(status));
            app.set_settings_profile_error(is_error);
        });
    }

    pub fn set_logged_out(&self) {
        self.update(move |app| {
            app.set_logged_in(false);
            app.set_is_restoring(false);
            app.set_login_loading(false);
            app.set_has_selected_room(false);
            app.set_selected_room_id(SharedString::default());
            app.set_rooms(Rc::new(VecModel::<RoomItemData>::default()).into());
            app.set_invited_rooms(Rc::new(VecModel::<RoomItemData>::default()).into());
            app.set_favourite_rooms(Rc::new(VecModel::<RoomItemData>::default()).into());
            app.set_people_rooms(Rc::new(VecModel::<RoomItemData>::default()).into());
            app.set_group_rooms(Rc::new(VecModel::<RoomItemData>::default()).into());
            app.set_low_priority_rooms(Rc::new(VecModel::<RoomItemData>::default()).into());
            app.set_spaces(Rc::new(VecModel::<SpaceItemData>::default()).into());
            app.set_selected_space_id(SharedString::default());
            app.set_selected_space_name(SharedString::default());
            app.set_messages(Rc::new(VecModel::<MessageItemData>::default()).into());
            app.set_room_members(Rc::new(VecModel::<MemberItemData>::default()).into());
            app.set_knock_requests(Rc::new(VecModel::<KnockRequestItemData>::default()).into());
            app.set_typing_text(SharedString::default());
            app.set_banner_notice(SharedString::default());
            app.set_unread_rooms_count(0);
            app.set_invite_rooms_count(0);
            app.set_current_user_has_avatar(false);
            app.set_current_user_avatar(Image::default());
            app.set_show_settings_dialog(false);
            app.set_current_device_unverified(false);
            app.set_verification_active(false);
            app.set_show_verification_dialog(false);
            app.set_verification_stage(0);
            app.set_verification_emojis(Rc::new(VecModel::<SasEmojiItemData>::default()).into());
            app.set_settings_own_devices(Rc::new(VecModel::<DeviceItemData>::default()).into());
            app.set_recovery_generated_key(SharedString::default());
            app.set_focused_event_mode(false);
            app.set_show_thread_dialog(false);
        });
    }

    pub fn set_sync_status(&self, kind: SyncStatusKind, text: impl Into<String>) {
        let text = text.into();
        self.update(move |app| {
            app.set_sync_status_kind(kind as i32);
            app.set_sync_status_text(SharedString::from(text));
        });
    }

    pub fn set_notice(&self, text: impl Into<String>) {
        let text = text.into();
        self.update(move |app| {
            app.set_banner_notice(SharedString::from(text));
        });
    }

    pub fn set_room_counts(&self, unread_rooms: i32, invite_rooms: i32) {
        self.update(move |app| {
            app.set_unread_rooms_count(unread_rooms);
            app.set_invite_rooms_count(invite_rooms);
        });
    }

    pub fn set_spaces(&self, snapshots: Vec<SpaceSnapshot>) {
        self.update(move |app| {
            let items: Vec<SpaceItemData> =
                snapshots.iter().map(SpaceSnapshot::to_slint).collect();
            let selected = app.get_selected_space_id().to_string();
            if !selected.is_empty() {
                match snapshots.iter().find(|s| s.space_id == selected) {
                    Some(space) => app.set_selected_space_name(SharedString::from(&space.name)),
                    None => {
                        app.set_selected_space_id(SharedString::default());
                        app.set_selected_space_name(SharedString::default());
                    }
                }
            }
            app.set_spaces(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_space_children_dialog(
        &self,
        space_name: String,
        space_id: String,
        loading: bool,
        children: Vec<SpaceChildRoomSnapshot>,
    ) {
        self.update(move |app| {
            let items: Vec<SpaceChildRoomItemData> = children
                .iter()
                .map(SpaceChildRoomSnapshot::to_slint)
                .collect();
            app.set_space_browse_id(SharedString::from(space_id));
            app.set_space_browse_name(SharedString::from(space_name));
            app.set_space_browse_loading(loading);
            app.set_space_child_rooms(Rc::new(VecModel::from(items)).into());
            app.set_show_space_browse_dialog(true);
        });
    }

    pub fn set_rooms(&self, snapshots: Vec<RoomSnapshot>) {
        self.update(move |app| {
            let items: Vec<RoomItemData> = snapshots.iter().map(RoomSnapshot::to_slint).collect();
            let selected_id = app.get_selected_room_id().to_string();
            let mut invited = Vec::new();
            let mut favourite = Vec::new();
            let mut people = Vec::new();
            let mut groups = Vec::new();
            let mut low_priority = Vec::new();
            for (snap, item) in snapshots.iter().zip(items.iter().cloned()) {
                if snap.is_invited {
                    invited.push(item);
                } else if snap.is_favourite {
                    favourite.push(item);
                } else if snap.is_low_priority {
                    low_priority.push(item);
                } else if snap.is_direct {
                    people.push(item);
                } else {
                    groups.push(item);
                }
            }
            app.set_invited_rooms(Rc::new(VecModel::from(invited)).into());
            app.set_favourite_rooms(Rc::new(VecModel::from(favourite)).into());
            app.set_people_rooms(Rc::new(VecModel::from(people)).into());
            app.set_group_rooms(Rc::new(VecModel::from(groups)).into());
            app.set_low_priority_rooms(Rc::new(VecModel::from(low_priority)).into());
            if !selected_id.is_empty()
                && let Some(active) = snapshots.iter().find(|r| r.room_id == selected_id)
            {
                apply_active_room_header(&app, active);
            }
            app.set_rooms(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn patch_space_avatar(&self, space_id: String, image: DecodedImage) {
        self.update(move |app| {
            let slint_img = image.to_slint_image();
            let model = app.get_spaces();
            for row in 0..model.row_count() {
                if let Some(mut item) = model.row_data(row)
                    && item.space_id.as_str() == space_id
                {
                    item.has_avatar = true;
                    item.avatar_image = slint_img.clone();
                    model.set_row_data(row, item);
                    break;
                }
            }
        });
    }

    pub fn patch_room_avatar(&self, room_id: String, image: DecodedImage) {
        self.update(move |app| {
            let slint_img = image.to_slint_image();
            let models = [
                app.get_rooms(),
                app.get_invited_rooms(),
                app.get_favourite_rooms(),
                app.get_people_rooms(),
                app.get_group_rooms(),
                app.get_low_priority_rooms(),
            ];
            for model in &models {
                for row in 0..model.row_count() {
                    if let Some(mut item) = model.row_data(row)
                        && item.room_id.as_str() == room_id
                    {
                        item.has_avatar = true;
                        item.avatar_image = slint_img.clone();
                        model.set_row_data(row, item);
                        break;
                    }
                }
            }
            if app.get_selected_room_id().as_str() == room_id {
                app.set_active_room_has_avatar(true);
                app.set_active_room_avatar(slint_img);
            }
        });
    }

    pub fn set_active_room(&self, snapshot: Option<RoomSnapshot>) {
        self.update(move |app| match snapshot {
            Some(room) => {
                app.set_selected_room_id(SharedString::from(&room.room_id));
                app.set_has_selected_room(true);
                apply_active_room_header(&app, &room);
                app.set_loading_history(false);
                app.set_hit_timeline_start(false);
                app.set_focused_event_mode(false);
                app.set_typing_text(SharedString::default());
                app.set_messages(Rc::new(VecModel::<MessageItemData>::default()).into());
                app.set_room_members(Rc::new(VecModel::<MemberItemData>::default()).into());
                app.set_knock_requests(Rc::new(VecModel::<KnockRequestItemData>::default()).into());
                app.invoke_scroll_to_bottom();
            }
            None => {
                app.set_selected_room_id(SharedString::default());
                app.set_has_selected_room(false);
                app.set_focused_event_mode(false);
                app.set_typing_text(SharedString::default());
                app.set_messages(Rc::new(VecModel::<MessageItemData>::default()).into());
                app.set_room_members(Rc::new(VecModel::<MemberItemData>::default()).into());
                app.set_knock_requests(Rc::new(VecModel::<KnockRequestItemData>::default()).into());
            }
        });
    }

    pub fn set_draft_message(&self, text: String) {
        self.update(move |app| {
            app.set_draft_message(SharedString::from(text));
        });
    }

    pub fn set_focused_event_mode(&self, focused: bool) {
        self.update(move |app| {
            app.set_focused_event_mode(focused);
        });
    }

    pub fn set_room_members(&self, snapshots: Vec<MemberSnapshot>, total_count: i32) {
        self.update(move |app| {
            let items: Vec<MemberItemData> =
                snapshots.iter().map(MemberSnapshot::to_slint).collect();
            app.set_active_room_member_count(total_count);
            app.set_room_members(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_knock_requests(&self, requests: Vec<KnockRequestSnapshot>) {
        self.update(move |app| {
            let items: Vec<KnockRequestItemData> = requests
                .iter()
                .map(KnockRequestSnapshot::to_slint)
                .collect();
            app.set_knock_requests(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_typing_text(&self, text: String) {
        self.update(move |app| {
            app.set_typing_text(SharedString::from(text));
        });
    }

    pub fn set_messages(&self, snapshots: Vec<MessageSnapshot>, scroll_bottom: bool) {
        self.update(move |app| {
            let items: Vec<MessageItemData> =
                snapshots.iter().map(MessageSnapshot::to_slint).collect();
            app.set_messages(Rc::new(VecModel::from(items)).into());
            if scroll_bottom {
                app.invoke_sync_scroll_to_bottom();
            }
        });
    }

    pub fn patch_message_media(&self, unique_key: String, image: DecodedImage) {
        self.update(move |app| {
            let model = app.get_messages();
            let count = model.row_count();
            for row in 0..count {
                if let Some(mut item) = model.row_data(row)
                    && item.unique_key.as_str() == unique_key
                {
                    let (dw, dh) = fit_image_dimensions(image.width, image.height, 340, 260, 120, 80);
                    item.has_image = true;
                    item.media_image = image.to_slint_image();
                    item.display_width = dw;
                    item.display_height = dh;
                    model.set_row_data(row, item);
                    break;
                }
            }
        });
    }

    pub fn patch_message_avatar(&self, sender_id: String, image: DecodedImage) {
        self.update(move |app| {
            let model = app.get_messages();
            let slint_img = image.to_slint_image();
            let count = model.row_count();
            for row in 0..count {
                if let Some(mut item) = model.row_data(row) {
                    let mut sender_updated = false;
                    if item.sender_id.as_str() == sender_id {
                        item.has_avatar = true;
                        item.avatar_image = slint_img.clone();
                        sender_updated = true;
                    }

                    let receipt_count = item.read_receipts.row_count();
                    for r_idx in 0..receipt_count {
                        if let Some(mut receipt) = item.read_receipts.row_data(r_idx)
                            && receipt.user_id.as_str() == sender_id
                        {
                            receipt.has_avatar = true;
                            receipt.avatar_image = slint_img.clone();
                            item.read_receipts.set_row_data(r_idx, receipt);
                        }
                    }

                    if sender_updated {
                        model.set_row_data(row, item);
                    }
                }
            }
        });
    }

    pub fn set_history_state(&self, loading: bool, hit_start: Option<bool>) {
        self.update(move |app| {
            app.set_loading_history(loading);
            if let Some(hit) = hit_start {
                app.set_hit_timeline_start(hit);
            }
        });
    }

    pub fn set_global_search_results(
        &self,
        loading: bool,
        results: Vec<SearchResultSnapshot>,
        end_reached: bool,
        error: String,
    ) {
        self.update(move |app| {
            let items: Vec<SearchResultItemData> = results
                .iter()
                .map(SearchResultSnapshot::to_slint)
                .collect();
            app.set_global_search_loading(loading);
            app.set_global_search_results(Rc::new(VecModel::from(items)).into());
            app.set_global_search_end_reached(end_reached);
            app.set_global_search_error(SharedString::from(error));
        });
    }

    pub fn set_directory_rooms(&self, loading: bool, rooms: Vec<DirectoryRoomSnapshot>, error: String) {
        self.update(move |app| {
            let items: Vec<DirectoryRoomItemData> = rooms
                .iter()
                .map(DirectoryRoomSnapshot::to_slint)
                .collect();
            app.set_directory_loading(loading);
            app.set_directory_rooms(Rc::new(VecModel::from(items)).into());
            if !error.is_empty() {
                app.set_join_dialog_error(SharedString::from(error));
            }
        });
    }

    pub fn set_user_search_results(&self, users: Vec<UserSearchSnapshot>) {
        self.update(move |app| {
            let items: Vec<UserSearchItemData> =
                users.iter().map(UserSearchSnapshot::to_slint).collect();
            app.set_user_search_results(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn set_room_preview(&self, preview: Option<RoomPreviewSnapshot>) {
        self.update(move |app| match preview {
            Some(p) => {
                app.set_room_preview_ready(true);
                app.set_room_preview_name(SharedString::from(p.name));
                app.set_room_preview_topic(SharedString::from(p.topic));
                app.set_room_preview_members(p.member_count);
                app.set_room_preview_join_rule(SharedString::from(p.join_rule));
                app.set_room_preview_can_knock(p.can_knock);
            }
            None => {
                app.set_room_preview_ready(false);
                app.set_room_preview_name(SharedString::default());
                app.set_room_preview_topic(SharedString::default());
                app.set_room_preview_members(0);
                app.set_room_preview_join_rule(SharedString::default());
                app.set_room_preview_can_knock(false);
            }
        });
    }

    pub fn set_pinned_messages(&self, loading: bool, items: Vec<PinnedMessageSnapshot>) {
        self.update(move |app| {
            let mapped: Vec<PinnedMessageItemData> = items
                .iter()
                .map(PinnedMessageSnapshot::to_slint)
                .collect();
            app.set_pinned_loading(loading);
            app.set_pinned_messages(Rc::new(VecModel::from(mapped)).into());
            app.set_show_pinned_dialog(true);
        });
    }

    pub fn set_edit_history(&self, revisions: Vec<EditRevisionSnapshot>) {
        self.update(move |app| {
            let mapped: Vec<EditRevisionItemData> = revisions
                .iter()
                .map(EditRevisionSnapshot::to_slint)
                .collect();
            app.set_edit_history_items(Rc::new(VecModel::from(mapped)).into());
            app.set_show_edit_history_dialog(true);
        });
    }

    pub fn set_room_threads(&self, loading: bool, threads: Vec<ThreadSummarySnapshot>) {
        self.update(move |app| {
            let mapped: Vec<ThreadSummaryItemData> = threads
                .iter()
                .map(ThreadSummarySnapshot::to_slint)
                .collect();
            app.set_threads_loading(loading);
            app.set_room_threads(Rc::new(VecModel::from(mapped)).into());
            app.set_show_thread_dialog(true);
        });
    }

    pub fn set_active_thread(
        &self,
        root_event_id: String,
        messages: Vec<MessageSnapshot>,
        is_subscribed: bool,
    ) {
        self.update(move |app| {
            let mapped: Vec<MessageItemData> =
                messages.iter().map(MessageSnapshot::to_slint).collect();
            app.set_active_thread_root_id(SharedString::from(root_event_id));
            app.set_active_thread_subscribed(is_subscribed);
            app.set_thread_messages(Rc::new(VecModel::from(mapped)).into());
            app.set_show_thread_dialog(true);
        });
    }

    pub fn set_join_dialog_state(&self, open: Option<bool>, busy: bool, error: String) {
        self.update(move |app| {
            app.set_join_dialog_busy(busy);
            app.set_join_dialog_error(SharedString::from(error));
            if let Some(show) = open {
                app.set_show_join_dialog(show);
            }
        });
    }

    pub fn set_create_dialog_state(&self, open: Option<bool>, busy: bool, error: String) {
        self.update(move |app| {
            app.set_create_dialog_busy(busy);
            app.set_create_dialog_error(SharedString::from(error));
            if let Some(show) = open {
                app.set_show_create_dialog(show);
            }
        });
    }

    pub fn set_invite_dialog_state(&self, open: Option<bool>, busy: bool, error: String) {
        self.update(move |app| {
            app.set_invite_dialog_busy(busy);
            app.set_invite_dialog_error(SharedString::from(error));
            if let Some(show) = open {
                app.set_show_invite_dialog(show);
            }
        });
    }

    pub fn set_attachment_dialog_state(&self, open: Option<bool>, busy: bool, error: String) {
        self.update(move |app| {
            app.set_attachment_dialog_busy(busy);
            app.set_attachment_dialog_error(SharedString::from(error));
            if let Some(show) = open {
                app.set_show_attachment_dialog(show);
            }
        });
    }

    pub fn set_attachment_dialog_path(&self, path: String) {
        self.update(move |app| {
            app.set_attachment_dialog_path(SharedString::from(path));
        });
    }

    pub fn set_recovery_dialog_state(&self, busy: bool, status: String, is_error: bool) {
        self.update(move |app| {
            app.set_recovery_dialog_busy(busy);
            app.set_recovery_dialog_status(SharedString::from(status));
            app.set_recovery_dialog_error(is_error);
        });
    }
}

fn apply_active_room_header(app: &AppWindow, room: &RoomSnapshot) {
    let (r, g, b) = room.avatar_rgb;
    app.set_active_room_name(SharedString::from(&room.name));
    app.set_active_room_topic(SharedString::from(&room.topic));
    app.set_active_room_topic_summary(SharedString::from(
        crate::format::collapse_single_line(&room.topic),
    ));
    app.set_active_room_letter(SharedString::from(&room.avatar_letter));
    app.set_active_room_color(Color::from_rgb_u8(r, g, b));
    app.set_active_room_has_avatar(room.avatar.is_some());
    app.set_active_room_avatar(
        room.avatar
            .as_ref()
            .map(DecodedImage::to_slint_image)
            .unwrap_or_default(),
    );
    app.set_active_room_encrypted(room.is_encrypted);
    app.set_active_room_invited(room.is_invited);
    app.set_active_room_favourite(room.is_favourite);
    app.set_active_room_low_priority(room.is_low_priority);
    app.set_active_room_marked_unread(room.is_marked_unread);
    app.set_active_room_notification_mode(room.notification_mode);
    app.set_active_room_has_call(room.has_active_call);
    if room.member_count > 0 {
        app.set_active_room_member_count(room.member_count);
    }
}

pub fn apply_preferences_to_window(app: &AppWindow, prefs: &AppPreferences) {
    let theme = app.global::<Theme>();
    theme.set_dark_mode(prefs.dark_mode);
    theme.set_message_font_size(prefs.font_scale.message_font_size());
    app.set_layout_mode(pref_to_slint_layout(prefs.layout_mode));
    app.set_pref_font_scale(prefs.font_scale.as_index());
    app.set_pref_use_24h_time(prefs.use_24h_time);
    app.set_pref_show_state_events(prefs.show_state_events);
    app.set_pref_group_messages(prefs.group_consecutive_messages);
    app.set_pref_default_show_room_info(prefs.default_show_room_info);
    app.set_pref_send_typing(prefs.send_typing_notices);
    app.set_pref_send_read_receipts(prefs.send_read_receipts);
    app.set_pref_send_markdown(prefs.send_markdown);
    app.set_pref_auto_load_images(prefs.auto_load_images);
    app.set_pref_history_page_size(i32::from(prefs.history_page_size));
    app.set_pref_default_encrypted_rooms(prefs.default_encrypted_rooms);
    app.set_pref_close_to_tray(prefs.close_to_tray);
    app.set_pref_launch_at_login(prefs.launch_at_login);
    app.set_pref_silent_start(prefs.silent_start);
    app.set_pref_desktop_notifications(prefs.enable_desktop_notifications);
    app.set_pref_proxy_url(SharedString::from(&prefs.proxy_url));
    app.set_pref_strict_e2ee(prefs.strict_e2ee_decryption);
    app.set_pref_enable_threads(prefs.enable_threads);
    app.set_pref_auto_back_pagination(prefs.auto_back_pagination);
    app.set_pref_media_cache_max_mb(i32::try_from(prefs.media_cache_max_mb).unwrap_or(256));
    app.set_pref_media_cache_expiry_days(i32::try_from(prefs.media_cache_expiry_days).unwrap_or(30));
}

pub fn pref_to_slint_layout(mode: PrefLayoutMode) -> LayoutMode {
    match mode {
        PrefLayoutMode::Bubble => LayoutMode::Bubble,
        PrefLayoutMode::Compact => LayoutMode::Compact,
    }
}

pub fn slint_to_pref_layout(mode: LayoutMode) -> PrefLayoutMode {
    match mode {
        LayoutMode::Bubble => PrefLayoutMode::Bubble,
        LayoutMode::Compact => PrefLayoutMode::Compact,
    }
}
