#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod bridge;
mod config;
mod format;
mod keyring;
mod matrix;
mod notifications;
mod tray;

use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Duration};

use anyhow::{Context, Result};
use slint::{CloseRequestResponse, ComponentHandle, SharedString, Timer, TimerMode};
use tokio::sync::mpsc;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::{
    tray::{InstanceGuard, InstanceRole},
    bridge::{
        AppCommand, PreferencesPatch, RoomFilterTab, UiBridge, apply_preferences_to_window,
        slint_to_pref_layout,
    },
    config::{AppPaths, PrefFontScale},
    matrix::engine::MatrixEngine,
};

#[allow(clippy::unwrap_used)]
mod generated_ui {
    slint::include_modules!();
}

pub use generated_ui::{
    AppTray, AppWindow, DeviceItemData, DirectoryRoomItemData, EditRevisionItemData,
    KnockRequestItemData, LayoutMode, MemberItemData, MessageItemData, PinnedMessageItemData,
    PollOptionItemData, ReactionItemData, ReadReceiptItemData, RoomItemData, SasEmojiItemData,
    SearchResultItemData, SpaceChildRoomItemData, SpaceItemData, StickerItemData, Theme,
    ThreadSummaryItemData, UserSearchItemData,
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> Result<()> {
    init_tracing();

    let paths = AppPaths::resolve()?;

    // 单实例：已有实例（可能驻留托盘）时，唤起其主窗口后直接退出
    let instance = match InstanceGuard::acquire(&paths.data_dir) {
        Ok(InstanceRole::Primary(guard)) => Some(guard),
        Ok(InstanceRole::Secondary) => {
            info!("another KomiraChat instance is running, asked it to show its window");
            return Ok(());
        }
        Err(err) => {
            tracing::warn!(?err, "single-instance guard unavailable, continuing");
            None
        }
    };

    let prefs = paths.load_preferences();
    if prefs.launch_at_login
        && let Err(err) = autostart::set_enabled(true)
    {
        // 刷新自启动条目以跟随可执行文件的新位置
        tracing::warn!(?err, "failed to refresh launch-at-login entry");
    }
    info!(
        version = APP_VERSION,
        data_dir = %paths.data_dir.display(),
        "starting KomiraChat"
    );

    // Wayland / X11 下任务栏与窗口标题栏通过 app-id 匹配 komirachat.desktop 来显示图标
    #[cfg(target_os = "linux")]
    if let Err(err) = slint::set_xdg_app_id("komirachat") {
        tracing::warn!(?err, "failed to set xdg app id");
    }

    let app = AppWindow::new().context("failed to initialize Slint AppWindow")?;
    app.set_app_version(SharedString::from(APP_VERSION));

    apply_preferences_to_window(&app, &prefs);
    app.set_show_room_info(prefs.default_show_room_info);
    app.set_login_homeserver(SharedString::from(&prefs.last_homeserver));
    app.set_login_username(SharedString::from(&prefs.last_username));

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<AppCommand>();
    let ui_bridge = UiBridge::new(app.as_weak());

    let engine_paths = paths.clone();
    let engine_prefs = prefs.clone();
    std::thread::Builder::new()
        .name("komira-tokio".to_owned())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("komira-worker")
                .build()
                .expect("failed to create tokio runtime");

            runtime.block_on(async move {
                let engine = MatrixEngine::new(engine_paths, engine_prefs, ui_bridge);
                engine.run(cmd_rx).await;
            });
        })
        .context("failed to spawn background Tokio runtime thread")?;

    bind_callbacks(&app, &cmd_tx);
    bind_window_lifecycle(&app);

    let tray = AppTray::new().context("failed to initialize system tray")?;
    tray.set_tray_image(tray::tray_icon_image());
    {
        let weak = app.as_weak();
        tray.on_show_requested(move || {
            if let Some(win) = weak.upgrade() {
                show_main_window(&win);
            }
        });
        tray.on_quit_requested(|| {
            let _ = slint::quit_event_loop();
        });
    }

    // 轮询其他实例发来的「显示主窗口」请求
    let wake_timer = Timer::default();
    if let Some(guard) = instance {
        let weak = app.as_weak();
        wake_timer.start(TimerMode::Repeated, Duration::from_millis(500), move || {
            if guard.take_show_request()
                && let Some(win) = weak.upgrade()
            {
                show_main_window(&win);
            }
        });
    }

    let _ = cmd_tx.send(AppCommand::RestoreSession);

    let silent = prefs.silent_start && tray::is_available();
    if !silent {
        app.show().context("failed to show main window")?;
    }
    tray.show().context("failed to show system tray icon")?;

    slint::run_event_loop_until_quit().context("Slint event loop exited with error")?;
    let _ = app.hide();
    Ok(())
}

fn show_main_window(win: &AppWindow) {
    if let Err(err) = win.show() {
        tracing::warn!(?err, "failed to show main window");
        return;
    }
    win.window().set_minimized(false);
}

/// 窗口关闭行为：启用「最小化到托盘」且托盘可用时仅隐藏窗口，否则退出程序。
fn bind_window_lifecycle(app: &AppWindow) {
    let weak = app.as_weak();
    app.window().on_close_requested(move || {
        let keep_running = weak
            .upgrade()
            .is_some_and(|win| win.get_pref_close_to_tray())
            && tray::is_available();
        if !keep_running {
            let _ = slint::quit_event_loop();
        }
        CloseRequestResponse::HideWindow
    });
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("komirachat=info,matrix_sdk=warn,matrix_sdk_ui=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
}

fn bind_callbacks(app: &AppWindow, cmd_tx: &mpsc::UnboundedSender<AppCommand>) {
    // 按房间保存未发送草稿，切换房间自动恢复
    let drafts: Rc<RefCell<HashMap<String, String>>> = Rc::new(RefCell::new(HashMap::new()));

    {
        let tx = cmd_tx.clone();
        app.on_login_submitted(move |homeserver, username, password| {
            let _ = tx.send(AppCommand::Login {
                homeserver: homeserver.to_string(),
                username: username.to_string(),
                password: password.to_string(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        let drafts = drafts.clone();
        app.on_logout_requested(move || {
            drafts.borrow_mut().clear();
            let _ = tx.send(AppCommand::Logout);
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = app.as_weak();
        let drafts = drafts.clone();
        app.on_room_selected(move |room_id| {
            let next_id = room_id.to_string();
            if let Some(win) = weak.upgrade() {
                let prev_id = win.get_selected_room_id().to_string();
                let current_draft = win.get_draft_message().to_string();
                let is_editing = !win.get_editing_event_id().is_empty();

                if !prev_id.is_empty() && !is_editing {
                    if current_draft.is_empty() {
                        drafts.borrow_mut().remove(&prev_id);
                    } else {
                        drafts.borrow_mut().insert(prev_id.clone(), current_draft.clone());
                    }
                    let _ = tx.send(AppCommand::SaveDraft {
                        room_id: prev_id,
                        text: current_draft,
                    });
                }

                let restored = drafts
                    .borrow()
                    .get(&next_id)
                    .cloned()
                    .unwrap_or_default();
                win.set_draft_message(SharedString::from(restored));
            }
            let _ = tx.send(AppCommand::SelectRoom(next_id));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_search_changed(move |query| {
            let _ = tx.send(AppCommand::SetRoomSearch(query.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_filter_tab_changed(move |idx| {
            let _ = tx.send(AppCommand::SetRoomFilter(RoomFilterTab::from_index(idx)));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_space_selected(move |space_id| {
            let _ = tx.send(AppCommand::SelectSpace(space_id.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        let weak = app.as_weak();
        let drafts = drafts.clone();
        app.on_send_message(move |text| {
            let text_str = text.to_string();
            if let Some(win) = weak.upgrade() {
                let edit_id = win.get_editing_event_id().to_string();
                if !edit_id.is_empty() {
                    win.set_editing_event_id(SharedString::default());
                    win.set_editing_original(SharedString::default());
                    let _ = tx.send(AppCommand::EditMessage {
                        event_id: edit_id,
                        new_text: text_str,
                    });
                    return;
                }

                let reply_id = win.get_reply_to_event_id().to_string();
                win.set_reply_to_event_id(SharedString::default());
                win.set_reply_to_sender(SharedString::default());
                win.set_reply_to_preview(SharedString::default());

                let room_id = win.get_selected_room_id().to_string();
                drafts.borrow_mut().remove(&room_id);

                let _ = tx.send(AppCommand::SendMessage {
                    text: text_str,
                    reply_to_event_id: if reply_id.is_empty() {
                        None
                    } else {
                        Some(reply_id)
                    },
                });
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_draft_edited(move |text| {
            let is_typing = !text.trim().is_empty();
            let _ = tx.send(AppCommand::NotifyTyping(is_typing));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_load_more_history(move || {
            let _ = tx.send(AppCommand::LoadMoreHistory);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_mark_room_read(move || {
            let _ = tx.send(AppCommand::MarkRoomRead);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_toggle_reaction(move |event_id, emoji| {
            let _ = tx.send(AppCommand::ToggleReaction {
                event_id: event_id.to_string(),
                emoji: emoji.to_string(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_redact_message(move |event_id| {
            let _ = tx.send(AppCommand::RedactMessage {
                event_id: event_id.to_string(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_copy_message(move |text| {
            let _ = tx.send(AppCommand::CopyText(text.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_accept_invite(move |room_id| {
            let _ = tx.send(AppCommand::AcceptInvite(room_id.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_reject_invite(move |room_id| {
            let _ = tx.send(AppCommand::RejectInvite(room_id.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_leave_room(move |room_id| {
            let _ = tx.send(AppCommand::LeaveRoom(room_id.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_join_room_submitted(move |addr| {
            let _ = tx.send(AppCommand::JoinRoom(addr.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_create_room_submitted(move |name, topic, encrypted| {
            let _ = tx.send(AppCommand::CreateRoom {
                name: name.to_string(),
                topic: topic.to_string(),
                encrypted,
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_create_direct_submitted(move |user_id, encrypted| {
            let _ = tx.send(AppCommand::CreateDirectChat {
                user_id: user_id.to_string(),
                encrypted,
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_invite_user_submitted(move |room_id, user_id| {
            let _ = tx.send(AppCommand::InviteUser {
                room_id: room_id.to_string(),
                user_id: user_id.to_string(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_send_attachment_submitted(move |path, caption| {
            let _ = tx.send(AppCommand::SendAttachment {
                file_path: path.to_string(),
                caption: caption.to_string(),
            });
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_browse_attachment_file(move || {
            let _ = tx.send(AppCommand::BrowseAttachmentFile);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_recovery_key_submitted(move |key| {
            let _ = tx.send(AppCommand::RecoverE2eeKey(key.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_enable_recovery_requested(move || {
            let _ = tx.send(AppCommand::EnableE2eeRecovery);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_start_self_verification(move || {
            let _ = tx.send(AppCommand::StartSelfVerification);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_start_device_verification(move |device_id| {
            let _ = tx.send(AppCommand::StartDeviceVerification(device_id.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_start_user_verification(move |user_id| {
            let _ = tx.send(AppCommand::StartUserVerification(user_id.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_accept_verification(move || {
            let _ = tx.send(AppCommand::AcceptVerification);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_start_sas_verification(move || {
            let _ = tx.send(AppCommand::StartSasVerification);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_confirm_verification(move || {
            let _ = tx.send(AppCommand::ConfirmVerification);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_mismatch_verification(move || {
            let _ = tx.send(AppCommand::MismatchVerification);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_cancel_verification(move || {
            let _ = tx.send(AppCommand::CancelVerification);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_close_verification_dialog(move || {
            let _ = tx.send(AppCommand::CloseVerificationDialog);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_reopen_verification_dialog(move || {
            let _ = tx.send(AppCommand::ReopenVerificationDialog);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_layout_mode_changed(move |mode| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                layout_mode: Some(slint_to_pref_layout(mode)),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_theme_toggled(move |dark| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                dark_mode: Some(dark),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_font_scale_changed(move |idx| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                font_scale: Some(PrefFontScale::from_index(idx)),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_use_24h_time_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                use_24h_time: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_show_state_events_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                show_state_events: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_group_messages_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                group_consecutive_messages: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_default_show_room_info_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                default_show_room_info: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_send_typing_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                send_typing_notices: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_send_read_receipts_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                send_read_receipts: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_send_markdown_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                send_markdown: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_auto_load_images_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                auto_load_images: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_history_page_size_changed(move |size| {
            if let Ok(page_size) = u16::try_from(size) {
                let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                    history_page_size: Some(page_size),
                    ..Default::default()
                }));
            }
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_default_encrypted_rooms_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                default_encrypted_rooms: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_close_to_tray_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                close_to_tray: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_launch_at_login_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                launch_at_login: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_silent_start_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                silent_start: Some(v),
                ..Default::default()
            }));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_refresh_settings_info(move || {
            let _ = tx.send(AppCommand::RefreshSettingsInfo);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_save_display_name(move |name| {
            let _ = tx.send(AppCommand::UpdateDisplayName(name.to_string()));
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_upload_avatar(move || {
            let _ = tx.send(AppCommand::PickAndUploadAvatar);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_remove_avatar(move || {
            let _ = tx.send(AppCommand::RemoveAvatar);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_clear_media_cache(move || {
            let _ = tx.send(AppCommand::ClearMediaCache);
        });
    }

    {
        let tx = cmd_tx.clone();
        app.on_reset_preferences(move || {
            let _ = tx.send(AppCommand::ResetPreferences);
        });
    }

    bind_extended_callbacks(app, cmd_tx);
}

fn bind_extended_callbacks(app: &AppWindow, cmd_tx: &mpsc::UnboundedSender<AppCommand>) {
    macro_rules! bind0 {
        ($method:ident, $cmd:expr) => {{
            let tx = cmd_tx.clone();
            app.$method(move || {
                let _ = tx.send($cmd);
            });
        }};
    }
    macro_rules! bind1s {
        ($method:ident, $ctor:expr) => {{
            let tx = cmd_tx.clone();
            app.$method(move |a| {
                let _ = tx.send(($ctor)(a.to_string()));
            });
        }};
    }

    bind1s!(on_login_sso_requested, |homeserver| AppCommand::LoginSso { homeserver });
    bind1s!(on_login_oauth_requested, |homeserver| AppCommand::LoginOAuth { homeserver });
    bind1s!(on_login_qr_requested, |homeserver| AppCommand::LoginQrCode { homeserver });
    bind1s!(on_submit_qr_login_check_code, AppCommand::SubmitQrLoginCheckCode);
    bind0!(on_cancel_qr_login, AppCommand::CancelQrLogin);

    {
        let tx = cmd_tx.clone();
        app.on_jump_to_event(move |room_id, event_id| {
            let _ = tx.send(AppCommand::JumpToEvent {
                room_id: room_id.to_string(),
                event_id: event_id.to_string(),
            });
        });
    }
    bind0!(on_return_to_live_timeline, AppCommand::ReturnToLiveTimeline);
    bind1s!(on_browse_space_rooms, AppCommand::BrowseSpaceRooms);
    bind1s!(on_leave_space, AppCommand::LeaveSpace);
    bind1s!(on_copy_room_permalink, AppCommand::CopyRoomPermalink);
    bind1s!(on_copy_event_permalink, |event_id| AppCommand::CopyEventPermalink { event_id });
    bind1s!(on_toggle_pin_message, |event_id| AppCommand::TogglePinMessage { event_id });
    bind0!(on_load_pinned_messages, AppCommand::LoadPinnedMessages);
    bind1s!(on_load_edit_history, |event_id| AppCommand::LoadEditHistory { event_id });

    {
        let tx = cmd_tx.clone();
        app.on_create_poll_submitted(move |q, o1, o2, o3, o4, disclosed| {
            let _ = tx.send(AppCommand::CreatePoll {
                question: q.to_string(),
                options: vec![
                    o1.to_string(),
                    o2.to_string(),
                    o3.to_string(),
                    o4.to_string(),
                ],
                disclosed,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_vote_poll(move |event_id, answer_id| {
            let _ = tx.send(AppCommand::VotePoll {
                event_id: event_id.to_string(),
                answer_id: answer_id.to_string(),
            });
        });
    }
    bind1s!(on_end_poll, |event_id| AppCommand::EndPoll { event_id });

    {
        let tx = cmd_tx.clone();
        app.on_send_location_submitted(move |label, lat, lon| {
            let _ = tx.send(AppCommand::SendLocation {
                label: label.to_string(),
                lat: lat.to_string(),
                lon: lon.to_string(),
            });
        });
    }
    bind0!(on_open_room_call, AppCommand::OpenRoomCall);
    bind0!(on_load_room_stickers, AppCommand::LoadRoomStickers);
    {
        let tx = cmd_tx.clone();
        app.on_send_sticker(move |mxc_uri, body| {
            let _ = tx.send(AppCommand::SendSticker {
                mxc_uri: mxc_uri.to_string(),
                body: body.to_string(),
            });
        });
    }
    bind0!(on_load_room_threads, AppCommand::LoadRoomThreads);
    bind1s!(on_open_thread, |root_event_id| AppCommand::OpenThread { root_event_id });
    bind0!(on_close_thread, AppCommand::CloseThread);
    bind1s!(on_send_thread_reply, |text| AppCommand::SendThreadReply { text });
    {
        let tx = cmd_tx.clone();
        app.on_toggle_thread_subscription(move |root_event_id, subscribe| {
            let _ = tx.send(AppCommand::ToggleThreadSubscription {
                root_event_id: root_event_id.to_string(),
                subscribe,
            });
        });
    }

    bind1s!(on_download_attachment, |event_id| AppCommand::DownloadAttachment { event_id });
    {
        let tx = cmd_tx.clone();
        app.on_retry_send_message(move |txn_id, event_id| {
            let _ = tx.send(AppCommand::RetrySendMessage {
                txn_id: txn_id.to_string(),
                event_id: event_id.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_abort_send_message(move |txn_id, event_id| {
            let _ = tx.send(AppCommand::AbortSendMessage {
                txn_id: txn_id.to_string(),
                event_id: event_id.to_string(),
            });
        });
    }
    bind1s!(on_retry_decryption, |session_id| AppCommand::RetryDecryption { session_id });

    bind1s!(on_toggle_room_favourite, AppCommand::ToggleRoomFavourite);
    bind1s!(on_toggle_room_low_priority, AppCommand::ToggleRoomLowPriority);
    bind1s!(on_toggle_room_marked_unread, AppCommand::ToggleRoomMarkedUnread);
    {
        let tx = cmd_tx.clone();
        app.on_set_room_notification_mode(move |room_id, mode| {
            let _ = tx.send(AppCommand::SetRoomNotificationMode {
                room_id: room_id.to_string(),
                mode,
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_update_room_profile(move |room_id, name, topic| {
            let _ = tx.send(AppCommand::UpdateRoomProfile {
                room_id: room_id.to_string(),
                name: name.to_string(),
                topic: topic.to_string(),
            });
        });
    }
    bind1s!(on_upload_room_avatar, AppCommand::PickAndUploadRoomAvatar);
    {
        let tx = cmd_tx.clone();
        app.on_update_room_privacy(move |room_id, join_rule, history_visibility| {
            let _ = tx.send(AppCommand::UpdateRoomPrivacy {
                room_id: room_id.to_string(),
                join_rule,
                history_visibility,
            });
        });
    }

    bind1s!(on_kick_member, |user_id| AppCommand::KickMember { user_id });
    bind1s!(on_ban_member, |user_id| AppCommand::BanMember { user_id });
    {
        let tx = cmd_tx.clone();
        app.on_set_member_role(move |user_id, level| {
            let _ = tx.send(AppCommand::SetMemberRole {
                user_id: user_id.to_string(),
                power_level: i64::from(level),
            });
        });
    }
    bind1s!(on_ignore_user, AppCommand::IgnoreUser);
    bind1s!(on_unignore_user, AppCommand::UnignoreUser);
    bind1s!(on_accept_knock, AppCommand::AcceptKnockRequest);
    {
        let tx = cmd_tx.clone();
        app.on_decline_knock(move |user_id, ban| {
            let _ = tx.send(AppCommand::DeclineKnockRequest {
                user_id: user_id.to_string(),
                ban,
            });
        });
    }

    bind1s!(on_global_search_submitted, AppCommand::GlobalSearchMessages);
    bind0!(on_global_search_load_more, AppCommand::GlobalSearchLoadMore);
    bind1s!(on_search_public_rooms, AppCommand::SearchPublicRooms);
    bind1s!(on_search_users, AppCommand::SearchUsers);
    bind1s!(on_preview_room, AppCommand::PreviewRoom);
    {
        let tx = cmd_tx.clone();
        app.on_knock_room(move |addr, reason| {
            let _ = tx.send(AppCommand::KnockRoom {
                addr: addr.to_string(),
                reason: reason.to_string(),
            });
        });
    }
    bind1s!(on_add_notification_keyword, AppCommand::AddNotificationKeyword);
    bind1s!(on_remove_notification_keyword, AppCommand::RemoveNotificationKeyword);

    bind0!(on_reset_recovery_key_requested, AppCommand::ResetE2eeRecoveryKey);
    bind0!(on_disable_recovery_requested, AppCommand::DisableE2eeRecovery);
    bind1s!(on_fix_backup_requested, AppCommand::FixE2eeBackup);
    bind1s!(on_export_room_keys_requested, |passphrase| AppCommand::ExportRoomKeys { passphrase });
    bind1s!(on_import_room_keys_requested, |passphrase| AppCommand::ImportRoomKeys { passphrase });
    {
        let tx = cmd_tx.clone();
        app.on_rename_device_requested(move |device_id, new_name| {
            let _ = tx.send(AppCommand::RenameDevice {
                device_id: device_id.to_string(),
                new_name: new_name.to_string(),
            });
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_delete_device_requested(move |device_id, password| {
            let _ = tx.send(AppCommand::DeleteDevice {
                device_id: device_id.to_string(),
                password: password.to_string(),
            });
        });
    }
    bind0!(on_start_qr_verification, AppCommand::StartQrVerification);
    bind0!(on_confirm_qr_verification, AppCommand::ConfirmQrVerification);

    {
        let tx = cmd_tx.clone();
        app.on_desktop_notifications_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                enable_desktop_notifications: Some(v),
                ..Default::default()
            }));
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_proxy_url_saved(move |url| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                proxy_url: Some(url.to_string()),
                ..Default::default()
            }));
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_strict_e2ee_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                strict_e2ee_decryption: Some(v),
                ..Default::default()
            }));
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_enable_threads_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                enable_threads: Some(v),
                ..Default::default()
            }));
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_auto_back_pagination_changed(move |v| {
            let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                auto_back_pagination: Some(v),
                ..Default::default()
            }));
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_media_cache_max_mb_changed(move |mb| {
            if let Ok(v) = u32::try_from(mb) {
                let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                    media_cache_max_mb: Some(v),
                    ..Default::default()
                }));
            }
        });
    }
    {
        let tx = cmd_tx.clone();
        app.on_media_cache_expiry_days_changed(move |days| {
            if let Ok(v) = u32::try_from(days) {
                let _ = tx.send(AppCommand::UpdatePreferences(PreferencesPatch {
                    media_cache_expiry_days: Some(v),
                    ..Default::default()
                }));
            }
        });
    }
}
