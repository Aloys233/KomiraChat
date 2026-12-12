use std::rc::Rc;

use slint::{
    Color, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel, Weak,
};

use crate::{
    AppWindow, DeviceItemData, LayoutMode, MemberItemData, MessageItemData, ReactionItemData,
    RoomItemData, SasEmojiItemData, Theme,
    config::{AppPreferences, PrefFontScale, PrefLayoutMode},
    format::fit_image_dimensions,
};
use slint::ComponentHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomFilterTab {
    All,
    Unread,
    Invites,
}

impl RoomFilterTab {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Unread,
            2 => Self::Invites,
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

/// 跨线程传递给 UI 的当前活跃设备验证弹窗与横幅快照。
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

/// 跨线程传递给设置页的本地存储与缓存统计快照。
#[derive(Debug, Clone)]
pub struct SettingsStorageInfo {
    pub config_path: String,
    pub data_path: String,
    pub store_size_text: String,
    pub media_cache_text: String,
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
    Logout,
    SelectRoom(String),
    SetRoomSearch(String),
    SetRoomFilter(RoomFilterTab),
    SendMessage {
        text: String,
        reply_to_event_id: Option<String>,
    },
    EditMessage {
        event_id: String,
        new_text: String,
    },
    SendAttachment {
        file_path: String,
        caption: String,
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
    RecoverE2eeKey(String),
    EnableE2eeRecovery,
    StartSelfVerification,
    StartDeviceVerification(String),
    StartUserVerification(String),
    AcceptVerification,
    StartSasVerification,
    ConfirmVerification,
    MismatchVerification,
    CancelVerification,
    CloseVerificationDialog,
    ReopenVerificationDialog,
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

/// 跨线程传递给 UI 的房间成员视图数据。
#[derive(Debug, Clone)]
pub struct MemberSnapshot {
    pub user_id: String,
    pub display_name: String,
    pub avatar_letter: String,
    pub avatar_rgb: (u8, u8, u8),
    pub avatar: Option<DecodedImage>,
    pub role_label: String,
    pub is_self: bool,
    pub is_verified: bool,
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
            is_self: self.is_self,
            is_verified: self.is_verified,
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
    pub topic: String,
    pub member_count: i32,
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
            topic: SharedString::from(&self.topic),
            member_count: self.member_count,
        }
    }
}

/// 跨线程传递给 UI 的时间线消息视图数据。
#[derive(Debug, Clone)]
pub struct MessageSnapshot {
    pub unique_key: String,
    pub event_id: String,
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
    pub reply_sender: String,
    pub reply_preview: String,
    pub reactions: Vec<ReactionSnapshot>,
    pub send_state: i32,
    pub is_edited: bool,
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

        MessageItemData {
            unique_key: SharedString::from(&self.unique_key),
            event_id: SharedString::from(&self.event_id),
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
            reply_sender: SharedString::from(&self.reply_sender),
            reply_preview: SharedString::from(&self.reply_preview),
            reactions,
            send_state: self.send_state,
            is_edited: self.is_edited,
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
            app.set_messages(Rc::new(VecModel::<MessageItemData>::default()).into());
            app.set_room_members(Rc::new(VecModel::<MemberItemData>::default()).into());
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

    pub fn set_rooms(&self, snapshots: Vec<RoomSnapshot>) {
        self.update(move |app| {
            let items: Vec<RoomItemData> = snapshots.iter().map(RoomSnapshot::to_slint).collect();
            let selected_id = app.get_selected_room_id().to_string();
            if !selected_id.is_empty()
                && let Some(active) = snapshots.iter().find(|r| r.room_id == selected_id)
            {
                apply_active_room_header(&app, active);
            }
            app.set_rooms(Rc::new(VecModel::from(items)).into());
        });
    }

    pub fn patch_room_avatar(&self, room_id: String, image: DecodedImage) {
        self.update(move |app| {
            let slint_img = image.to_slint_image();
            let model = app.get_rooms();
            let count = model.row_count();
            for row in 0..count {
                if let Some(mut item) = model.row_data(row)
                    && item.room_id.as_str() == room_id
                {
                    item.has_avatar = true;
                    item.avatar_image = slint_img.clone();
                    model.set_row_data(row, item);
                    break;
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
                app.set_typing_text(SharedString::default());
                app.set_messages(Rc::new(VecModel::<MessageItemData>::default()).into());
                app.set_room_members(Rc::new(VecModel::<MemberItemData>::default()).into());
                app.invoke_scroll_to_bottom();
            }
            None => {
                app.set_selected_room_id(SharedString::default());
                app.set_has_selected_room(false);
                app.set_typing_text(SharedString::default());
                app.set_messages(Rc::new(VecModel::<MessageItemData>::default()).into());
                app.set_room_members(Rc::new(VecModel::<MemberItemData>::default()).into());
            }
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
                if let Some(mut item) = model.row_data(row)
                    && item.sender_id.as_str() == sender_id
                {
                    item.has_avatar = true;
                    item.avatar_image = slint_img.clone();
                    model.set_row_data(row, item);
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
