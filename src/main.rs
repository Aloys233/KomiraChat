#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod config;
mod format;
mod keyring;
mod matrix;

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use anyhow::{Context, Result};
use slint::{ComponentHandle, SharedString};
use tokio::sync::mpsc;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::{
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
    AppWindow, DeviceItemData, LayoutMode, MemberItemData, MessageItemData, ReactionItemData,
    RoomItemData, SasEmojiItemData, Theme,
};

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> Result<()> {
    init_tracing();

    let paths = AppPaths::resolve()?;
    let prefs = paths.load_preferences();
    info!(
        version = APP_VERSION,
        data_dir = %paths.data_dir.display(),
        "starting KomiraChat"
    );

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

    let _ = cmd_tx.send(AppCommand::RestoreSession);

    app.run().context("Slint event loop exited with error")?;
    Ok(())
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
                        drafts.borrow_mut().insert(prev_id, current_draft);
                    }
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
}
