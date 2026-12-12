use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result};
use eyeball_im::VectorDiff;
use futures_util::StreamExt;
use matrix_sdk::{
    AuthSession, Client, Room, RoomMemberships, RoomState,
    attachment::{AttachmentConfig, AttachmentInfo, BaseImageInfo},
    encryption::{
        BackupDownloadStrategy, EncryptionSettings, VerificationState,
        backups::BackupState,
        recovery::RecoveryState,
        verification::{SasState, Verification, VerificationRequest, VerificationRequestState},
    },
    event_handler::EventHandlerHandle,
    room::{RoomMemberRole, edit::EditedContent},
    ruma::{
        OwnedDeviceId, OwnedEventId, OwnedRoomId, OwnedUserId, RoomOrAliasId, UInt,
        api::client::{
            receipt::create_receipt::v3::ReceiptType,
            room::create_room::v3::Request as CreateRoomRequest,
        },
        events::room::message::{
            RoomMessageEventContent, RoomMessageEventContentWithoutRelation,
            TextMessageEventContent,
        },
    },
};
use matrix_sdk_ui::{
    Timeline,
    room_list_service::{RoomListDynamicEntriesController, RoomListItem, filters},
    sync_service::{State as SyncState, SyncService},
    timeline::{RoomExt, TimelineEventItemId, TimelineItem},
};
use tokio::{
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tracing::{debug, error, info, warn};

use crate::{
    bridge::{
        AppCommand, MemberSnapshot, PreferencesPatch, RoomFilterTab, RoomSnapshot,
        SettingsSecurityInfo, SettingsStorageInfo, SyncStatusKind, UiBridge,
        VerificationUiSnapshot,
    },
    config::{AppPaths, AppPreferences, StoredSession, normalize_history_page_size},
    format::{
        avatar_initial, collapse_single_line, color_rgb_for_id, format_byte_size,
        format_device_fingerprint, format_room_timestamp_with_clock, guess_mime_from_path,
        resolve_server_target,
    },
    keyring::StoreProtectionStatus,
    matrix::{
        media::MediaCache,
        timeline_mapper::{
            PendingMedia, TimelineRenderOptions, format_latest_event_preview, map_timeline_items,
        },
        verification::{
            ActiveVerification, VerificationEvent, VerificationStage, build_own_device_snapshots,
            format_cancel_info, register_verification_handlers, spawn_request_watcher,
            spawn_sas_watcher, supported_verification_methods,
        },
    },
};

pub struct MatrixEngine {
    paths: AppPaths,
    prefs: AppPreferences,
    ui: UiBridge,
    media: MediaCache,
    render_options_tx: watch::Sender<TimelineRenderOptions>,
    read_receipts_enabled: Arc<AtomicBool>,
    store_protection: StoreProtectionStatus,

    client: Option<Client>,
    sync_service: Option<Arc<SyncService>>,
    room_entries_controller: Option<RoomListDynamicEntriesController>,
    sync_state_task: Option<JoinHandle<()>>,
    room_list_task: Option<JoinHandle<()>>,
    verification_state_task: Option<JoinHandle<()>>,
    verification_handlers: Vec<EventHandlerHandle>,
    verification_evt_tx: mpsc::UnboundedSender<VerificationEvent>,
    verification_evt_rx: mpsc::UnboundedReceiver<VerificationEvent>,
    active_verification: Option<ActiveVerification>,

    active_room_id: Option<OwnedRoomId>,
    active_timeline: Option<Arc<Timeline>>,
    timeline_task: Option<JoinHandle<()>>,
    typing_task: Option<JoinHandle<()>>,
    members_task: Option<JoinHandle<()>>,

    last_typing_sent: Option<Instant>,
    search_query: String,
    filter_tab: RoomFilterTab,
}

impl MatrixEngine {
    pub fn new(paths: AppPaths, prefs: AppPreferences, ui: UiBridge) -> Self {
        let initial_render_opts = TimelineRenderOptions::from(&prefs);
        let (render_options_tx, _) = watch::channel(initial_render_opts);
        let read_receipts_enabled = Arc::new(AtomicBool::new(prefs.send_read_receipts));
        let (verification_evt_tx, verification_evt_rx) = mpsc::unbounded_channel();

        Self {
            paths,
            prefs,
            ui,
            media: MediaCache::default(),
            render_options_tx,
            read_receipts_enabled,
            store_protection: StoreProtectionStatus::LegacyUnencrypted,
            client: None,
            sync_service: None,
            room_entries_controller: None,
            sync_state_task: None,
            room_list_task: None,
            verification_state_task: None,
            verification_handlers: Vec::new(),
            verification_evt_tx,
            verification_evt_rx,
            active_verification: None,
            active_room_id: None,
            active_timeline: None,
            timeline_task: None,
            typing_task: None,
            members_task: None,
            last_typing_sent: None,
            search_query: String::new(),
            filter_tab: RoomFilterTab::All,
        }
    }

    pub async fn run(mut self, mut rx: mpsc::UnboundedReceiver<AppCommand>) {
        loop {
            tokio::select! {
                maybe_cmd = rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    self.handle_command(cmd).await;
                }
                maybe_evt = self.verification_evt_rx.recv() => {
                    if let Some(evt) = maybe_evt {
                        self.handle_verification_event(evt).await;
                    }
                }
            }
        }
        self.shutdown_session().await;
    }

    async fn handle_command(&mut self, cmd: AppCommand) {
        match cmd {
            AppCommand::RestoreSession => self.cmd_restore_session().await,
            AppCommand::Login {
                homeserver,
                username,
                password,
            } => self.cmd_login(homeserver, username, password).await,
            AppCommand::Logout => self.cmd_logout().await,
            AppCommand::SelectRoom(room_id) => self.cmd_select_room(&room_id).await,
            AppCommand::SetRoomSearch(query) => {
                self.search_query = query;
                self.apply_room_list_filter();
            }
            AppCommand::SetRoomFilter(tab) => {
                self.filter_tab = tab;
                self.apply_room_list_filter();
            }
            AppCommand::SendMessage {
                text,
                reply_to_event_id,
            } => self.cmd_send_message(text, reply_to_event_id).await,
            AppCommand::EditMessage { event_id, new_text } => {
                self.cmd_edit_message(&event_id, new_text).await;
            }
            AppCommand::SendAttachment { file_path, caption } => {
                self.cmd_send_attachment(file_path, caption).await;
            }
            AppCommand::BrowseAttachmentFile => self.cmd_browse_attachment_file(),
            AppCommand::LoadMoreHistory => self.cmd_load_more_history().await,
            AppCommand::MarkRoomRead => self.cmd_mark_room_read().await,
            AppCommand::NotifyTyping(typing) => self.cmd_notify_typing(typing).await,
            AppCommand::ToggleReaction { event_id, emoji } => {
                self.cmd_toggle_reaction(&event_id, &emoji).await;
            }
            AppCommand::RedactMessage { event_id } => self.cmd_redact_message(&event_id).await,
            AppCommand::CopyText(text) => self.cmd_copy_text(text),
            AppCommand::AcceptInvite(room_id) => self.cmd_accept_invite(&room_id).await,
            AppCommand::RejectInvite(room_id) => self.cmd_leave_or_reject(&room_id, true).await,
            AppCommand::LeaveRoom(room_id) => self.cmd_leave_or_reject(&room_id, false).await,
            AppCommand::JoinRoom(addr) => self.cmd_join_room(&addr).await,
            AppCommand::CreateRoom {
                name,
                topic,
                encrypted,
            } => self.cmd_create_room(name, topic, encrypted).await,
            AppCommand::CreateDirectChat { user_id, encrypted } => {
                self.cmd_create_direct_chat(&user_id, encrypted).await;
            }
            AppCommand::InviteUser { room_id, user_id } => {
                self.cmd_invite_user(&room_id, &user_id).await;
            }
            AppCommand::RecoverE2eeKey(key) => self.cmd_recover_e2ee(&key).await,
            AppCommand::EnableE2eeRecovery => self.cmd_enable_e2ee_recovery().await,
            AppCommand::StartSelfVerification => self.cmd_start_self_verification().await,
            AppCommand::StartDeviceVerification(device_id) => {
                self.cmd_start_device_verification(&device_id).await;
            }
            AppCommand::StartUserVerification(user_id) => {
                self.cmd_start_user_verification(&user_id).await;
            }
            AppCommand::AcceptVerification => self.cmd_accept_verification().await,
            AppCommand::StartSasVerification => self.cmd_start_sas_verification().await,
            AppCommand::ConfirmVerification => self.cmd_confirm_verification().await,
            AppCommand::MismatchVerification => self.cmd_mismatch_verification().await,
            AppCommand::CancelVerification => self.cmd_cancel_verification().await,
            AppCommand::CloseVerificationDialog => self.cmd_close_verification_dialog(),
            AppCommand::ReopenVerificationDialog => self.cmd_reopen_verification_dialog(),
            AppCommand::UpdatePreferences(patch) => self.cmd_update_preferences(patch),
            AppCommand::ResetPreferences => self.cmd_reset_preferences(),
            AppCommand::RefreshSettingsInfo => self.cmd_refresh_settings_info().await,
            AppCommand::UpdateDisplayName(name) => self.cmd_update_display_name(name).await,
            AppCommand::PickAndUploadAvatar => self.cmd_pick_and_upload_avatar().await,
            AppCommand::RemoveAvatar => self.cmd_remove_avatar().await,
            AppCommand::ClearMediaCache => self.cmd_clear_media_cache().await,
        }
    }

    async fn cmd_restore_session(&mut self) {
        self.ui.set_restoring(true);
        let loaded = match self.paths.load_session_secure().await {
            Ok(Some(s)) => s,
            Ok(None) => {
                self.ui.set_restoring(false);
                return;
            }
            Err(err) => {
                warn!(?err, "failed to load stored session");
                self.ui.set_restoring(false);
                return;
            }
        };

        self.store_protection = loaded.protection;
        info!(
            homeserver = %loaded.stored.homeserver,
            protection = ?loaded.protection,
            "restoring saved Matrix session"
        );
        match self
            .build_client(
                &loaded.stored.homeserver,
                loaded.store_passphrase.as_deref().map(String::as_str),
            )
            .await
        {
            Ok(client) => {
                if let Err(err) = client.restore_session(loaded.stored.session).await {
                    error!(?err, "failed to restore matrix session");
                    self.ui.set_restoring(false);
                    self.ui
                        .set_login_loading(false, "无法恢复上次登录状态，请重新登录。".to_owned());
                    return;
                }
                if let Err(err) = self.activate_client(client).await {
                    error!(?err, "failed to start sync service after restore");
                    self.ui.set_restoring(false);
                    self.ui
                        .set_login_loading(false, "连接服务器失败，请稍后重试。".to_owned());
                }
            }
            Err(err) => {
                error!(?err, "failed to build matrix client during restore");
                self.ui.set_restoring(false);
                self.ui
                    .set_login_loading(false, "无法连接到服务器，请检查网络或重新登录。".to_owned());
            }
        }
    }

    async fn cmd_login(&mut self, homeserver: String, username: String, password: String) {
        let server_target = match resolve_server_target(&homeserver, &username) {
            Ok(target) => target,
            Err(msg) => {
                self.ui.set_login_loading(false, msg);
                return;
            }
        };

        let trimmed_user = username.trim().to_owned();
        self.ui.set_login_loading(true, String::new());

        if let Err(err) = self.paths.clear_session_and_store().await {
            warn!(?err, "failed to clean previous store before fresh login");
        }

        let (store_passphrase, protection) = match self.paths.prepare_fresh_store_passphrase().await
        {
            Ok(pair) => pair,
            Err(err) => {
                error!(?err, "failed to initialize encrypted store passphrase");
                self.ui
                    .set_login_loading(false, "无法初始化本地安全存储，请稍后重试。".to_owned());
                return;
            }
        };
        self.store_protection = protection;

        let client = match self
            .build_client(&server_target, Some(store_passphrase.as_str()))
            .await
        {
            Ok(c) => c,
            Err(err) => {
                error!(?err, target = %server_target, "failed to discover/connect matrix server");
                self.ui.set_login_loading(
                    false,
                    "无法连接到服务器，请检查服务器地址和网络连接。".to_owned(),
                );
                return;
            }
        };

        let resolved_homeserver = client.homeserver().to_string();
        info!(
            input = %server_target,
            resolved = %resolved_homeserver,
            "discovered Matrix homeserver"
        );

        let platform = match std::env::consts::OS {
            "macos" => "macOS",
            "windows" => "Windows",
            "linux" => "Linux",
            other => other,
        };
        let device_name = format!("KomiraChat v{} ({platform})", env!("CARGO_PKG_VERSION"));
        let login_res = client
            .matrix_auth()
            .login_username(&trimmed_user, &password)
            .initial_device_display_name(&device_name)
            .await;

        if let Err(err) = login_res {
            error!(?err, homeserver = %resolved_homeserver, "matrix password login failed");
            self.ui
                .set_login_loading(false, format_login_error(&err));
            return;
        }

        let final_homeserver = client.homeserver().to_string();
        if let Some(AuthSession::Matrix(matrix_session)) = client.session() {
            let stored = StoredSession {
                homeserver: final_homeserver,
                session: matrix_session,
            };
            if let Err(err) = self.paths.save_session_secure(&stored).await {
                warn!(?err, "failed to persist matrix session");
            }
        }

        self.prefs.last_homeserver = homeserver.trim().to_owned();
        self.prefs.last_username = trimmed_user;
        let _ = self.paths.save_preferences(&self.prefs);

        if let Err(err) = self.activate_client(client).await {
            error!(?err, "failed to activate client after login");
            self.ui
                .set_login_loading(false, "登录成功，但连接服务器失败，请稍后重试。".to_owned());
        }
    }

    async fn cmd_logout(&mut self) {
        if let Some(client) = &self.client
            && let Err(err) = client.matrix_auth().logout().await
        {
            warn!(?err, "remote logout returned an error, continuing local cleanup");
        }
        self.shutdown_session().await;
        if let Err(err) = self.paths.clear_session_and_store().await {
            warn!(?err, "failed to clear local session store");
        }
        self.ui.set_logged_out();
    }

    async fn build_client(
        &self,
        server_name_or_url: &str,
        passphrase: Option<&str>,
    ) -> Result<Client> {
        let encryption_settings = EncryptionSettings {
            auto_enable_cross_signing: true,
            auto_enable_backups: true,
            backup_download_strategy: BackupDownloadStrategy::OneShot,
        };
        let client = Client::builder()
            .server_name_or_homeserver_url(server_name_or_url)
            .respect_login_well_known(true)
            .with_encryption_settings(encryption_settings)
            .sqlite_store(&self.paths.store_dir, passphrase)
            .build()
            .await
            .context("failed to build matrix Client")?;
        Ok(client)
    }

    async fn activate_client(&mut self, client: Client) -> Result<()> {
        self.shutdown_session().await;

        let user_id = client
            .user_id()
            .map(ToString::to_string)
            .unwrap_or_else(|| "已登录用户".to_owned());
        let display_name = client
            .account()
            .get_display_name()
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| user_id.clone());
        let letter = avatar_initial(&display_name);
        let user_rgb = color_rgb_for_id(&user_id);

        self.ui.set_logged_in(user_id, display_name, letter, user_rgb);
        self.ui
            .set_sync_status(SyncStatusKind::Syncing, "连接中");

        // 后台异步加载当前登录用户自己的头像
        {
            let avatar_client = client.clone();
            let avatar_media = self.media.clone();
            let avatar_ui = self.ui.clone();
            tokio::spawn(async move {
                if let Ok(Some(mxc)) = avatar_client.account().get_avatar_url().await
                    && let Some(img) = avatar_media.fetch_avatar(&avatar_client, &mxc).await
                {
                    avatar_ui.set_current_user_avatar(img);
                }
            });
        }

        let sync_service = Arc::new(
            SyncService::builder(client.clone())
                .with_offline_mode()
                .build()
                .await
                .context("failed to build SyncService")?,
        );

        let room_list_service = sync_service.room_list_service();
        let all_rooms = room_list_service
            .all_rooms()
            .await
            .context("failed to open all_rooms list")?;

        let mut state_sub = sync_service.state();
        let ui_state = self.ui.clone();
        self.sync_state_task = Some(tokio::spawn(async move {
            while let Some(state) = state_sub.next().await {
                match state {
                    SyncState::Idle => {
                        ui_state.set_sync_status(SyncStatusKind::Syncing, "连接中");
                    }
                    SyncState::Running => {
                        ui_state.set_sync_status(SyncStatusKind::Connected, "在线");
                    }
                    SyncState::Offline => {
                        ui_state.set_sync_status(SyncStatusKind::Offline, "正在重连");
                    }
                    SyncState::Terminated => {
                        ui_state.set_sync_status(SyncStatusKind::Offline, "已断开");
                    }
                    SyncState::Error(err) => {
                        error!(?err, "sync service encountered an error");
                        ui_state.set_sync_status(SyncStatusKind::Error, "连接异常");
                    }
                }
            }
        }));

        let (ctrl_tx, ctrl_rx) = tokio::sync::oneshot::channel();
        let ui_rooms = self.ui.clone();
        let media_rooms = self.media.clone();
        let client_rooms = client.clone();
        let mut rooms_opts_rx = self.render_options_tx.subscribe();
        self.room_list_task = Some(tokio::spawn(async move {
            let (rooms_stream, entries_controller) = all_rooms.entries_with_dynamic_adapters(250);
            let _ = ctrl_tx.send(entries_controller);

            let mut entries: Vec<RoomListItem> = Vec::new();
            let mut stream = std::pin::pin!(rooms_stream);
            let mut avatar_tasks_started: HashSet<String> = HashSet::new();
            let mut use_24h_time = rooms_opts_rx.borrow().use_24h_time;

            loop {
                tokio::select! {
                    maybe_diffs = stream.next() => {
                        let Some(diffs) = maybe_diffs else {
                            break;
                        };
                        for diff in diffs {
                            apply_vec_diff(&mut entries, diff);
                        }
                    }
                    changed = rooms_opts_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let next_24h = rooms_opts_rx.borrow_and_update().use_24h_time;
                        if next_24h == use_24h_time {
                            continue;
                        }
                        use_24h_time = next_24h;
                    }
                }

                // 统计全局未读与邀请房间数量（独立于当前筛选 tab）
                let all_client_rooms = client_rooms.rooms();
                let mut unread_rooms: i32 = 0;
                let mut invite_rooms: i32 = 0;
                for r in &all_client_rooms {
                    match r.state() {
                        RoomState::Invited => invite_rooms += 1,
                        RoomState::Joined
                            if r.num_unread_messages() > 0 || r.num_unread_notifications() > 0 =>
                        {
                            unread_rooms += 1;
                        }
                        _ => {}
                    }
                }
                ui_rooms.set_room_counts(unread_rooms, invite_rooms);

                let mut snapshots = Vec::with_capacity(entries.len());
                let mut missing_avatars = Vec::new();

                for item in &entries {
                    let room: &Room = item;
                    let snap = build_room_snapshot(room, &media_rooms, use_24h_time).await;
                    if snap.avatar.is_none()
                        && let Some(mxc) = room.avatar_url()
                    {
                        let key = format!("{}:{mxc}", room.room_id());
                        if avatar_tasks_started.insert(key) {
                            missing_avatars.push((room.room_id().to_string(), mxc));
                        }
                    }
                    snapshots.push(snap);
                }

                ui_rooms.set_rooms(snapshots);

                // 精准局部更新单个房间头像，彻底避免并发覆盖筛选后的房间列表
                if !missing_avatars.is_empty() {
                    let media_clone = media_rooms.clone();
                    let client_clone = client_rooms.clone();
                    let ui_clone = ui_rooms.clone();
                    tokio::spawn(async move {
                        for (room_id, mxc) in missing_avatars {
                            if let Some(img) = media_clone.fetch_avatar(&client_clone, &mxc).await {
                                ui_clone.patch_room_avatar(room_id, img);
                            }
                        }
                    });
                }
            }
        }));

        let entries_controller = ctrl_rx
            .await
            .context("room list task exited before returning dynamic controller")?;
        self.room_entries_controller = Some(entries_controller);
        self.apply_room_list_filter();

        // 注册设备与用户交互验证事件监听（to-device + 房间内验证请求）
        self.verification_handlers =
            register_verification_handlers(&client, self.verification_evt_tx.clone());

        // 实时监听本机验证、密钥恢复与云端备份状态变更，自动刷新顶部提示与设置页
        {
            let client_verif = client.clone();
            let ui_verif = self.ui.clone();
            let protection = self.store_protection;
            self.verification_state_task = Some(tokio::spawn(async move {
                let encryption = client_verif.encryption();
                let mut verif_sub = encryption.verification_state();
                let mut recovery_stream = std::pin::pin!(encryption.recovery().state_stream());
                let mut backup_stream = std::pin::pin!(encryption.backups().state_stream());

                let initial_verif = verif_sub.get();
                ui_verif.set_current_device_unverified(matches!(
                    initial_verif,
                    VerificationState::Unverified
                ));
                push_security_snapshot(&client_verif, &ui_verif, protection).await;

                loop {
                    tokio::select! {
                        maybe_state = verif_sub.next() => {
                            let Some(state) = maybe_state else { break; };
                            ui_verif.set_current_device_unverified(matches!(
                                state,
                                VerificationState::Unverified
                            ));
                            push_security_snapshot(&client_verif, &ui_verif, protection).await;
                        }
                        maybe_rec = recovery_stream.next() => {
                            if maybe_rec.is_none() {
                                break;
                            }
                            push_security_snapshot(&client_verif, &ui_verif, protection).await;
                        }
                        maybe_bak = backup_stream.next() => {
                            if maybe_bak.is_none() {
                                break;
                            }
                            push_security_snapshot(&client_verif, &ui_verif, protection).await;
                        }
                    }
                }
            }));
        }

        sync_service.start().await;

        self.client = Some(client);
        self.sync_service = Some(sync_service);
        Ok(())
    }

    fn apply_room_list_filter(&self) {
        let Some(controller) = &self.room_entries_controller else {
            return;
        };

        let mut active_filters: Vec<filters::BoxedFilterFn> =
            vec![Box::new(filters::new_filter_non_left())];

        match self.filter_tab {
            RoomFilterTab::All => {}
            RoomFilterTab::Unread => {
                active_filters.push(Box::new(|room: &RoomListItem| {
                    room.num_unread_messages() > 0 || room.num_unread_notifications() > 0
                }));
            }
            RoomFilterTab::Invites => {
                active_filters.push(Box::new(filters::new_filter_invite()));
            }
        }

        let trimmed_query = self.search_query.trim();
        if !trimmed_query.is_empty() {
            active_filters.push(Box::new(filters::new_filter_fuzzy_match_room_name(
                trimmed_query,
            )));
        }

        controller.set_filter(Box::new(filters::new_filter_all(active_filters)));
    }

    async fn cmd_select_room(&mut self, room_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Some(room) = client.get_room(&room_id) else {
            return;
        };

        self.abort_active_room_tasks();
        self.active_room_id = Some(room_id.clone());
        self.active_timeline = None;
        self.last_typing_sent = None;

        if let Some(sync_service) = &self.sync_service {
            sync_service
                .room_list_service()
                .set_room_subscriptions(&[room_id.as_ref()])
                .await;
        }

        let snap = build_room_snapshot(&room, &self.media, self.prefs.use_24h_time).await;
        let is_invited = snap.is_invited;
        self.ui.set_active_room(Some(snap));

        if is_invited {
            self.ui.set_messages(Vec::new(), false);
            return;
        }

        // 异步加载房间成员列表
        self.spawn_members_loader(room.clone(), client.clone());

        // 订阅对方正在输入状态通知
        self.spawn_typing_watcher(room.clone());

        let timeline = match room.timeline().await {
            Ok(tl) => Arc::new(tl),
            Err(err) => {
                error!(?err, %room_id, "failed to create room timeline");
                self.ui.set_notice("加载消息失败，请稍后重试。");
                return;
            }
        };

        self.active_timeline = Some(timeline.clone());
        let (initial_items, timeline_stream) = timeline.subscribe().await;

        let ui = self.ui.clone();
        let media = self.media.clone();
        let client_clone = client.clone();
        let mut opts_rx = self.render_options_tx.subscribe();
        let read_receipts = self.read_receipts_enabled.clone();
        let initial_page_size = self.prefs.history_page_size;

        self.timeline_task = Some(tokio::spawn(async move {
            let mut items: Vec<Arc<TimelineItem>> = initial_items.into_iter().collect();
            let mut render_opts = *opts_rx.borrow();
            let mut initial_backfill_pending = items.is_empty();
            render_and_fetch_media(&items, &ui, &media, &client_clone, render_opts, true).await;

            // 进入房间后按用户隐私偏好决定是否自动标记已读
            if read_receipts.load(Ordering::Relaxed)
                && let Err(err) = timeline.mark_as_read(ReceiptType::Read).await
            {
                debug!(?err, "failed to mark room as read on open");
            }

            if items.len() < 15 {
                initial_backfill_pending = true;
                ui.set_history_state(true, None);
                match timeline.paginate_backwards(initial_page_size).await {
                    Ok(hit_start) => ui.set_history_state(false, Some(hit_start)),
                    Err(err) => {
                        warn!(?err, "initial back pagination failed");
                        ui.set_history_state(false, None);
                    }
                }
            }

            let mut stream = std::pin::pin!(timeline_stream);
            loop {
                tokio::select! {
                    maybe_diffs = stream.next() => {
                        let Some(diffs) = maybe_diffs else {
                            break;
                        };
                        let mut appended_tail = false;
                        for diff in diffs {
                            if matches!(
                                diff,
                                VectorDiff::PushBack { .. } | VectorDiff::Append { .. }
                            ) {
                                appended_tail = true;
                            }
                            apply_vec_diff(&mut items, diff);
                        }
                        let should_scroll = appended_tail || initial_backfill_pending;
                        if !items.is_empty() {
                            initial_backfill_pending = false;
                        }
                        render_and_fetch_media(&items, &ui, &media, &client_clone, render_opts, should_scroll).await;

                        if appended_tail && read_receipts.load(Ordering::Relaxed) {
                            let _ = timeline.mark_as_read(ReceiptType::Read).await;
                        }
                    }
                    changed = opts_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        render_opts = *opts_rx.borrow_and_update();
                        render_and_fetch_media(&items, &ui, &media, &client_clone, render_opts, false).await;
                    }
                }
            }
        }));
    }

    fn spawn_members_loader(&mut self, room: Room, client: Client) {
        let ui = self.ui.clone();
        let media = self.media.clone();
        self.members_task = Some(tokio::spawn(async move {
            let mut members = match room.members(RoomMemberships::JOIN).await {
                Ok(m) => m,
                Err(err) => {
                    debug!(?err, "failed to load room members");
                    return;
                }
            };

            let total_count = i32::try_from(members.len()).unwrap_or(999);
            members.sort_by(|a, b| {
                let rank = |role: RoomMemberRole| match role {
                    RoomMemberRole::Creator => 0u8,
                    RoomMemberRole::Administrator => 1u8,
                    RoomMemberRole::Moderator => 2u8,
                    RoomMemberRole::User => 3u8,
                };
                let ra = rank(a.suggested_role_for_power_level());
                let rb = rank(b.suggested_role_for_power_level());
                let na = a.display_name().unwrap_or(a.user_id().as_str());
                let nb = b.display_name().unwrap_or(b.user_id().as_str());
                ra.cmp(&rb).then_with(|| na.to_lowercase().cmp(&nb.to_lowercase()))
            });

            let own_uid = client.user_id().map(ToOwned::to_owned);
            let mut snapshots = Vec::with_capacity(members.len().min(80));
            for member in members.into_iter().take(80) {
                let uid = member.user_id().to_string();
                let is_self = own_uid.as_deref() == Some(member.user_id());
                let is_verified = client
                    .encryption()
                    .get_user_identity(member.user_id())
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|identity| identity.is_verified());
                let display_name = member
                    .display_name()
                    .filter(|s| !s.trim().is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| uid.clone());
                let avatar_letter = avatar_initial(&display_name);
                let avatar_rgb = color_rgb_for_id(&uid);
                let avatar = match member.avatar_url() {
                    Some(mxc) => {
                        let owned = mxc.to_owned();
                        if let Some(cached) = media.get(&format!("avatar:{owned}")).await {
                            Some(cached)
                        } else {
                            media.fetch_avatar(&client, &owned).await
                        }
                    }
                    None => None,
                };
                let role_label = match member.suggested_role_for_power_level() {
                    RoomMemberRole::Creator => "创建者".to_owned(),
                    RoomMemberRole::Administrator => "管理员".to_owned(),
                    RoomMemberRole::Moderator => "版主".to_owned(),
                    RoomMemberRole::User => String::new(),
                };
                snapshots.push(MemberSnapshot {
                    user_id: uid,
                    display_name,
                    avatar_letter,
                    avatar_rgb,
                    avatar,
                    role_label,
                    is_self,
                    is_verified,
                });
            }

            ui.set_room_members(snapshots, total_count);
        }));
    }

    fn spawn_typing_watcher(&mut self, room: Room) {
        let ui = self.ui.clone();
        self.typing_task = Some(tokio::spawn(async move {
            let (_guard, mut rx) = room.subscribe_to_typing_notifications();
            while let Ok(user_ids) = rx.recv().await {
                if user_ids.is_empty() {
                    ui.set_typing_text(String::new());
                    continue;
                }
                let mut names = Vec::with_capacity(user_ids.len().min(3));
                for uid in user_ids.iter().take(3) {
                    let display = match room.get_member_no_sync(uid).await {
                        Ok(Some(m)) => m
                            .display_name()
                            .filter(|s| !s.trim().is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| uid.localpart().to_owned()),
                        _ => uid.localpart().to_owned(),
                    };
                    names.push(display);
                }
                let text = if user_ids.len() > 3 {
                    format!("{} 等 {} 人正在输入...", names.join("、"), user_ids.len())
                } else {
                    format!("{} 正在输入...", names.join("、"))
                };
                ui.set_typing_text(text);
            }
        }));
    }

    async fn cmd_send_message(&mut self, text: String, reply_to_event_id: Option<String>) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(timeline) = self.active_timeline.clone() else {
            return;
        };

        // 发送消息后关闭正在输入状态
        self.cmd_notify_typing(false).await;

        let use_markdown = self.prefs.send_markdown;
        let result = if let Some(reply_id_str) = reply_to_event_id.filter(|s| !s.is_empty()) {
            match OwnedEventId::try_from(reply_id_str.as_str()) {
                Ok(event_id) => {
                    let content = if use_markdown {
                        RoomMessageEventContentWithoutRelation::text_markdown(trimmed)
                    } else {
                        RoomMessageEventContentWithoutRelation::text_plain(trimmed)
                    };
                    timeline.send_reply(content, event_id).await.map(|_| ())
                }
                Err(_) => {
                    let content = if use_markdown {
                        RoomMessageEventContent::text_markdown(trimmed)
                    } else {
                        RoomMessageEventContent::text_plain(trimmed)
                    };
                    timeline.send(content.into()).await.map(|_| ())
                }
            }
        } else {
            let content = if use_markdown {
                RoomMessageEventContent::text_markdown(trimmed)
            } else {
                RoomMessageEventContent::text_plain(trimmed)
            };
            timeline.send(content.into()).await.map(|_| ())
        };

        if let Err(err) = result {
            error!(?err, "failed to send message");
            self.ui.set_notice("消息发送失败，请稍后重试。");
        }
    }

    async fn cmd_edit_message(&mut self, event_id_str: &str, new_text: String) {
        let trimmed = new_text.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        let item_id = TimelineEventItemId::EventId(event_id);
        let msg_content = if self.prefs.send_markdown {
            RoomMessageEventContentWithoutRelation::text_markdown(trimmed)
        } else {
            RoomMessageEventContentWithoutRelation::text_plain(trimmed)
        };
        let content = EditedContent::RoomMessage(msg_content);
        if let Err(err) = timeline.edit(&item_id, content).await {
            warn!(?err, "failed to edit message");
            self.ui.set_notice("消息编辑失败，请稍后重试。");
        }
    }

    async fn cmd_send_attachment(&mut self, file_path: String, caption: String) {
        let Some(client) = &self.client else {
            return;
        };
        let Some(room_id) = &self.active_room_id else {
            return;
        };
        let Some(room) = client.get_room(room_id) else {
            return;
        };

        let trimmed_path = file_path.trim().trim_matches('"').trim_matches('\'');
        if trimmed_path.is_empty() {
            self.ui
                .set_attachment_dialog_state(None, false, "请选择要发送的文件。".to_owned());
            return;
        }

        let path = PathBuf::from(trimmed_path);
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("attachment")
            .to_owned();

        self.ui
            .set_attachment_dialog_state(None, true, String::new());

        let bytes = match tokio::fs::read(&path).await {
            Ok(data) => data,
            Err(err) => {
                warn!(?err, path = %path.display(), "failed to read attachment file");
                self.ui.set_attachment_dialog_state(
                    None,
                    false,
                    "无法读取该文件，请确认文件存在且有访问权限。".to_owned(),
                );
                return;
            }
        };

        let content_type = guess_mime_from_path(&path);
        let file_size = UInt::try_from(bytes.len()).ok();
        let mut config = AttachmentConfig::new();

        if content_type.type_() == mime::IMAGE {
            let probe = bytes.clone();
            let dims = tokio::task::spawn_blocking(move || {
                image::load_from_memory(&probe)
                    .ok()
                    .map(|img| (img.width(), img.height()))
            })
            .await
            .ok()
            .flatten();

            let mut info = BaseImageInfo {
                size: file_size,
                ..Default::default()
            };
            if let Some((w, h)) = dims {
                info.width = Some(UInt::from(w));
                info.height = Some(UInt::from(h));
            }
            config = config.info(AttachmentInfo::Image(info));
        }

        let trimmed_caption = caption.trim();
        if !trimmed_caption.is_empty() {
            config = config.caption(Some(TextMessageEventContent::plain(trimmed_caption)));
        }

        match room
            .send_attachment(&filename, &content_type, bytes, config)
            .await
        {
            Ok(_) => {
                self.ui
                    .set_attachment_dialog_state(Some(false), false, String::new());
                self.ui.set_attachment_dialog_path(String::new());
            }
            Err(err) => {
                warn!(?err, "failed to send attachment");
                self.ui.set_attachment_dialog_state(
                    None,
                    false,
                    "文件发送失败，请稍后重试。".to_owned(),
                );
            }
        }
    }

    fn cmd_browse_attachment_file(&self) {
        let ui = self.ui.clone();
        tokio::task::spawn_blocking(move || {
            let picked = pick_local_file_via_system_dialog();
            if let Some(path) = picked {
                ui.set_attachment_dialog_path(path);
            } else {
                ui.set_attachment_dialog_state(
                    None,
                    false,
                    "无法打开系统文件选择窗口，请手动输入文件路径。".to_owned(),
                );
            }
        });
    }

    async fn cmd_load_more_history(&mut self) {
        let Some(timeline) = self.active_timeline.clone() else {
            return;
        };
        let ui = self.ui.clone();
        let page_size = self.prefs.history_page_size;
        ui.set_history_state(true, None);
        tokio::spawn(async move {
            match timeline.paginate_backwards(page_size).await {
                Ok(hit_start) => ui.set_history_state(false, Some(hit_start)),
                Err(err) => {
                    warn!(?err, "back pagination failed");
                    ui.set_history_state(false, None);
                    ui.set_notice("加载历史消息失败，请稍后重试。");
                }
            }
        });
    }

    async fn cmd_mark_room_read(&mut self) {
        if !self.prefs.send_read_receipts {
            return;
        }
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        if let Err(err) = timeline.mark_as_read(ReceiptType::Read).await {
            debug!(?err, "failed to send read receipt");
        }
    }

    async fn cmd_notify_typing(&mut self, typing: bool) {
        if typing && !self.prefs.send_typing_notices {
            return;
        }
        let Some(client) = &self.client else {
            return;
        };
        let Some(room_id) = &self.active_room_id else {
            return;
        };
        let Some(room) = client.get_room(room_id) else {
            return;
        };

        if typing {
            let now = Instant::now();
            if let Some(last) = self.last_typing_sent
                && now.duration_since(last).as_secs() < 4
            {
                return;
            }
            self.last_typing_sent = Some(now);
        } else {
            if self.last_typing_sent.is_none() {
                return;
            }
            self.last_typing_sent = None;
        }

        tokio::spawn(async move {
            let _ = room.typing_notice(typing).await;
        });
    }

    async fn cmd_toggle_reaction(&mut self, event_id_str: &str, emoji: &str) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        let item_id = TimelineEventItemId::EventId(event_id);
        if let Err(err) = timeline.toggle_reaction(&item_id, emoji).await {
            warn!(?err, "failed to toggle reaction");
            self.ui.set_notice("无法添加表情回应，请稍后重试。");
        }
    }

    async fn cmd_redact_message(&mut self, event_id_str: &str) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        let item_id = TimelineEventItemId::EventId(event_id);
        if let Err(err) = timeline.redact(&item_id, None).await {
            warn!(?err, "failed to redact message");
            self.ui.set_notice("消息撤回失败，请稍后重试。");
        }
    }

    fn cmd_copy_text(&self, text: String) {
        let ui = self.ui.clone();
        tokio::task::spawn_blocking(move || {
            if copy_to_system_clipboard(&text) {
                ui.set_notice("已复制到剪贴板。");
            } else {
                ui.set_notice("复制失败，当前系统暂不支持剪贴板写入。");
            }
        });
    }

    async fn cmd_accept_invite(&mut self, room_id_str: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Some(room) = client.get_room(&room_id) else {
            return;
        };

        if let Err(err) = room.join().await {
            warn!(?err, "failed to accept room invite");
            self.ui.set_notice("无法加入该房间，请稍后重试。");
            return;
        }
        self.cmd_select_room(room_id_str).await;
    }

    async fn cmd_leave_or_reject(&mut self, room_id_str: &str, is_invite: bool) {
        let Some(client) = &self.client else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Some(room) = client.get_room(&room_id) else {
            return;
        };

        if let Err(err) = room.leave().await {
            warn!(?err, is_invite, "failed to leave room");
            let label = if is_invite { "拒绝邀请" } else { "离开房间" };
            self.ui.set_notice(format!("{label}失败，请稍后重试。"));
            return;
        }

        if self.active_room_id.as_ref() == Some(&room_id) {
            self.abort_active_room_tasks();
            self.active_room_id = None;
            self.active_timeline = None;
            self.ui.set_active_room(None);
        }
    }

    async fn cmd_join_room(&mut self, addr: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let trimmed = addr.trim();
        let Ok(room_or_alias) = <&RoomOrAliasId>::try_from(trimmed) else {
            self.ui.set_join_dialog_state(
                None,
                false,
                "请输入有效的房间地址（如 #general:example.com）。".to_owned(),
            );
            return;
        };

        self.ui.set_join_dialog_state(None, true, String::new());
        match client.join_room_by_id_or_alias(room_or_alias, &[]).await {
            Ok(room) => {
                let id = room.room_id().to_string();
                self.ui.set_join_dialog_state(Some(false), false, String::new());
                self.cmd_select_room(&id).await;
            }
            Err(err) => {
                warn!(?err, "failed to join room");
                self.ui.set_join_dialog_state(
                    None,
                    false,
                    "加入房间失败，请检查房间地址或权限。".to_owned(),
                );
            }
        }
    }

    async fn cmd_create_room(&mut self, name: String, topic: String, encrypted: bool) {
        let Some(client) = &self.client else {
            return;
        };
        let trimmed_name = name.trim().to_owned();
        if trimmed_name.is_empty() {
            self.ui
                .set_create_dialog_state(None, false, "请输入房间名称。".to_owned());
            return;
        }

        self.ui.set_create_dialog_state(None, true, String::new());
        let mut req = CreateRoomRequest::new();
        req.name = Some(trimmed_name);
        if !topic.trim().is_empty() {
            req.topic = Some(topic.trim().to_owned());
        }

        match client.create_room(req).await {
            Ok(room) => {
                if encrypted && let Err(err) = room.enable_encryption().await {
                    warn!(?err, "room created, but enabling encryption failed");
                }
                let id = room.room_id().to_string();
                self.ui
                    .set_create_dialog_state(Some(false), false, String::new());
                self.cmd_select_room(&id).await;
            }
            Err(err) => {
                warn!(?err, "failed to create room");
                self.ui.set_create_dialog_state(
                    None,
                    false,
                    "创建房间失败，请稍后重试。".to_owned(),
                );
            }
        }
    }

    async fn cmd_create_direct_chat(&mut self, user_id_str: &str, encrypted: bool) {
        let Some(client) = &self.client else {
            return;
        };
        let trimmed = user_id_str.trim();
        let Ok(user_id) = OwnedUserId::try_from(trimmed) else {
            self.ui.set_create_dialog_state(
                None,
                false,
                "请输入有效的用户 ID（如 @alice:example.com）。".to_owned(),
            );
            return;
        };

        self.ui.set_create_dialog_state(None, true, String::new());
        let mut req = CreateRoomRequest::new();
        req.is_direct = true;
        req.invite = vec![user_id];

        match client.create_room(req).await {
            Ok(room) => {
                if encrypted && let Err(err) = room.enable_encryption().await {
                    warn!(?err, "DM created, but enabling encryption failed");
                }
                let id = room.room_id().to_string();
                self.ui
                    .set_create_dialog_state(Some(false), false, String::new());
                self.cmd_select_room(&id).await;
            }
            Err(err) => {
                warn!(?err, "failed to create direct chat");
                self.ui.set_create_dialog_state(
                    None,
                    false,
                    "发起私聊失败，请检查用户 ID 或稍后重试。".to_owned(),
                );
            }
        }
    }

    async fn cmd_invite_user(&mut self, room_id_str: &str, user_id_str: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Some(room) = client.get_room(&room_id) else {
            return;
        };
        let trimmed = user_id_str.trim();
        let Ok(user_id) = OwnedUserId::try_from(trimmed) else {
            self.ui.set_invite_dialog_state(
                None,
                false,
                "请输入有效的用户 ID（如 @bob:example.com）。".to_owned(),
            );
            return;
        };

        self.ui.set_invite_dialog_state(None, true, String::new());
        match room.invite_user_by_id(&user_id).await {
            Ok(()) => {
                self.ui
                    .set_invite_dialog_state(Some(false), false, String::new());
                self.ui.set_notice(format!("已向 {trimmed} 发送邀请。"));
            }
            Err(err) => {
                warn!(?err, "failed to invite user");
                self.ui.set_invite_dialog_state(
                    None,
                    false,
                    "邀请发送失败，请检查用户 ID 或房间权限。".to_owned(),
                );
            }
        }
    }

    async fn cmd_recover_e2ee(&mut self, key: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let trimmed = key.trim();
        if trimmed.is_empty() {
            self.ui
                .set_recovery_dialog_state(false, "请输入恢复密钥。".to_owned(), true);
            return;
        }

        self.ui
            .set_recovery_dialog_state(true, "正在恢复密钥...".to_owned(), false);

        match client.encryption().recovery().recover(trimmed).await {
            Ok(()) => {
                self.ui.set_recovery_dialog_state(
                    false,
                    "密钥已恢复，历史加密消息将自动同步。".to_owned(),
                    false,
                );
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to recover E2EE key");
                self.ui.set_recovery_dialog_state(
                    false,
                    "恢复密钥无效或恢复失败，请检查后重试。".to_owned(),
                    true,
                );
            }
        }
    }

    async fn cmd_enable_e2ee_recovery(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.ui.set_generated_recovery_key(
            true,
            String::new(),
            "正在生成新的恢复密钥...".to_owned(),
            false,
        );

        match client.encryption().recovery().enable().await {
            Ok(recovery_key) => {
                self.ui.set_generated_recovery_key(
                    false,
                    recovery_key,
                    "已生成新的恢复密钥。请立即复制并妥善保存，关闭后将不再显示。".to_owned(),
                    false,
                );
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to enable E2EE recovery");
                self.ui.set_generated_recovery_key(
                    false,
                    String::new(),
                    "生成恢复密钥失败，请稍后重试。".to_owned(),
                    true,
                );
            }
        }
    }

    async fn cmd_start_self_verification(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(own_uid) = client.user_id().map(ToOwned::to_owned) else {
            return;
        };

        // 已有未结束的活跃验证时直接恢复弹窗显示
        if let Some(active) = &mut self.active_verification
            && !active.is_terminal()
        {
            active.show_dialog = true;
            self.sync_verification_ui();
            return;
        }

        let encryption = client.encryption();
        let mut identity = match encryption.get_user_identity(&own_uid).await {
            Ok(id) => id,
            Err(err) => {
                warn!(?err, "failed to load own user identity");
                None
            }
        };
        if identity.is_none() {
            match encryption.request_user_identity(&own_uid).await {
                Ok(id) => identity = id,
                Err(err) => {
                    warn!(?err, "failed to request own user identity from server");
                }
            }
        }

        let Some(identity) = identity else {
            self.ui.set_notice(
                "尚未开启安全备份。请先在「设置 - 隐私与安全」中生成恢复密钥，或在已登录的其他设备上完成设置。",
            );
            return;
        };

        if matches!(encryption.has_devices_to_verify_against().await, Ok(false)) {
            self.ui.set_notice(
                "当前账户没有其他可验证的设备。你可以在其他设备上登录，或使用恢复密钥完成验证。",
            );
            return;
        }

        match identity
            .request_verification_with_methods(supported_verification_methods())
            .await
        {
            Ok(req) => {
                info!(flow_id = %req.flow_id(), "started self verification request");
                self.begin_tracking_request(req, true).await;
            }
            Err(err) => {
                warn!(?err, "failed to start self verification");
                self.ui.set_notice("发起设备验证失败，请稍后重试。");
            }
        }
    }

    async fn cmd_start_device_verification(&mut self, device_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(own_uid) = client.user_id().map(ToOwned::to_owned) else {
            return;
        };
        let trimmed_id = device_id_str.trim();
        if trimmed_id.is_empty() {
            return;
        }
        let device_id = OwnedDeviceId::from(trimmed_id);

        if client.device_id().is_some_and(|d| d == device_id.as_str()) {
            self.cmd_start_self_verification().await;
            return;
        }

        let device = match client.encryption().get_device(&own_uid, &device_id).await {
            Ok(Some(dev)) => dev,
            Ok(None) => {
                self.ui
                    .set_notice("无法验证该设备，请确认设备在线并支持加密。");
                return;
            }
            Err(err) => {
                warn!(?err, %device_id, "failed to query device for verification");
                self.ui.set_notice("获取设备信息失败，请稍后重试。");
                return;
            }
        };

        match device
            .request_verification_with_methods(supported_verification_methods())
            .await
        {
            Ok(req) => {
                info!(%device_id, flow_id = %req.flow_id(), "started device verification request");
                self.begin_tracking_request(req, true).await;
                if let Some(active) = &mut self.active_verification {
                    active.other_device_id = device_id.to_string();
                    active.other_device_name = device
                        .display_name()
                        .unwrap_or(device_id.as_str())
                        .to_owned();
                    active.status_text = format!(
                        "已向「{}」发送验证请求，请在该设备上确认。",
                        active.other_device_name
                    );
                }
                self.sync_verification_ui();
            }
            Err(err) => {
                warn!(?err, %device_id, "failed to request device verification");
                self.ui.set_notice("发起设备验证失败，请稍后重试。");
            }
        }
    }

    async fn cmd_start_user_verification(&mut self, user_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Ok(user_id) = OwnedUserId::try_from(user_id_str.trim()) else {
            return;
        };
        if client.user_id().is_some_and(|u| u == user_id) {
            self.cmd_start_self_verification().await;
            return;
        }

        let encryption = client.encryption();
        let mut identity = encryption
            .get_user_identity(&user_id)
            .await
            .ok()
            .flatten();
        if identity.is_none() {
            identity = encryption
                .request_user_identity(&user_id)
                .await
                .ok()
                .flatten();
        }

        let Some(identity) = identity else {
            self.ui.set_notice(format!(
                "用户 {user_id} 暂未开启安全验证。"
            ));
            return;
        };

        match identity
            .request_verification_with_methods(supported_verification_methods())
            .await
        {
            Ok(req) => {
                info!(%user_id, flow_id = %req.flow_id(), "started peer user verification");
                self.begin_tracking_request(req, true).await;
            }
            Err(err) => {
                warn!(?err, %user_id, "failed to request user verification");
                self.ui
                    .set_notice("发起用户验证失败，请稍后重试。");
            }
        }
    }

    async fn cmd_accept_verification(&mut self) {
        let Some(req) = self
            .active_verification
            .as_ref()
            .and_then(|v| v.request.clone())
        else {
            return;
        };
        if let Some(active) = &mut self.active_verification {
            active.busy = true;
            active.error_text.clear();
            active.status_text = "正在接受验证请求...".to_owned();
        }
        self.sync_verification_ui();

        if let Err(err) = req
            .accept_with_methods(supported_verification_methods())
            .await
        {
            warn!(?err, "failed to accept verification request");
            if let Some(active) = &mut self.active_verification {
                active.busy = false;
                active.error_text = "接受验证请求失败，请稍后重试。".to_owned();
            }
            self.sync_verification_ui();
        }
    }

    async fn cmd_start_sas_verification(&mut self) {
        let Some(req) = self
            .active_verification
            .as_ref()
            .and_then(|v| v.request.clone())
        else {
            return;
        };
        if let Some(active) = &mut self.active_verification {
            active.busy = true;
            active.auto_sas_triggered = true;
            active.error_text.clear();
            active.status_text = "正在准备核对信息...".to_owned();
        }
        self.sync_verification_ui();

        match req.start_sas().await {
            Ok(Some(sas)) => {
                let flow_id = req.flow_id().to_owned();
                self.attach_sas_verification(&flow_id, sas).await;
            }
            Ok(None) => {
                if let Some(active) = &mut self.active_verification {
                    active.busy = false;
                    active.error_text = "对方设备不支持当前验证方式。".to_owned();
                }
                self.sync_verification_ui();
            }
            Err(err) => {
                warn!(?err, "failed to start SAS verification");
                if let Some(active) = &mut self.active_verification {
                    active.busy = false;
                    active.error_text = "无法开始核对，请稍后重试。".to_owned();
                }
                self.sync_verification_ui();
            }
        }
    }

    async fn cmd_confirm_verification(&mut self) {
        let Some(sas) = self
            .active_verification
            .as_ref()
            .and_then(|v| v.sas.clone())
        else {
            return;
        };
        if let Some(active) = &mut self.active_verification {
            active.busy = true;
            active.error_text.clear();
            active.status_text = "正在确认验证结果...".to_owned();
        }
        self.sync_verification_ui();

        if let Err(err) = sas.confirm().await {
            warn!(?err, "failed to confirm SAS verification");
            if let Some(active) = &mut self.active_verification {
                active.busy = false;
                active.error_text = "确认失败，请稍后重试。".to_owned();
            }
            self.sync_verification_ui();
        }
    }

    async fn cmd_mismatch_verification(&mut self) {
        let Some(sas) = self
            .active_verification
            .as_ref()
            .and_then(|v| v.sas.clone())
        else {
            return;
        };
        if let Some(active) = &mut self.active_verification {
            active.busy = true;
            active.error_text.clear();
        }
        self.sync_verification_ui();

        if let Err(err) = sas.mismatch().await {
            warn!(?err, "failed to send SAS mismatch");
            if let Some(active) = &mut self.active_verification {
                active.busy = false;
                active.error_text = "操作失败，请稍后重试。".to_owned();
            }
            self.sync_verification_ui();
        }
    }

    async fn cmd_cancel_verification(&mut self) {
        let sas = self
            .active_verification
            .as_ref()
            .and_then(|v| v.sas.clone());
        let req = self
            .active_verification
            .as_ref()
            .and_then(|v| v.request.clone());

        if let Some(sas) = sas {
            if let Err(err) = sas.cancel().await {
                debug!(?err, "failed to cancel SAS verification");
            }
        } else if let Some(req) = req
            && let Err(err) = req.cancel().await
        {
            debug!(?err, "failed to cancel verification request");
        }

        self.active_verification = None;
        self.ui.set_verification_state(VerificationUiSnapshot::default());
    }

    fn cmd_close_verification_dialog(&mut self) {
        if let Some(active) = &mut self.active_verification {
            if active.is_terminal() {
                self.active_verification = None;
                self.ui
                    .set_verification_state(VerificationUiSnapshot::default());
            } else {
                active.show_dialog = false;
                self.sync_verification_ui();
            }
        } else {
            self.ui
                .set_verification_state(VerificationUiSnapshot::default());
        }
    }

    fn cmd_reopen_verification_dialog(&mut self) {
        if let Some(active) = &mut self.active_verification {
            active.show_dialog = true;
            self.sync_verification_ui();
        }
    }

    async fn begin_tracking_request(&mut self, req: VerificationRequest, show_dialog: bool) {
        let watcher = spawn_request_watcher(req.clone(), self.verification_evt_tx.clone());
        let initial_state = req.state();
        let flow_id = req.flow_id().to_owned();

        let mut active = ActiveVerification::from_request(req, show_dialog);
        active.request_watcher = Some(watcher);
        self.active_verification = Some(active);
        self.sync_verification_ui();

        if let VerificationRequestState::Transitioned {
            verification: Verification::SasV1(sas),
        } = initial_state
        {
            self.attach_sas_verification(&flow_id, sas).await;
        }
    }

    async fn attach_sas_verification(
        &mut self,
        flow_id: &str,
        sas: matrix_sdk::encryption::verification::SasVerification,
    ) {
        let should_auto_accept =
            !sas.we_started() && matches!(sas.state(), SasState::Started { .. });
        let watcher = spawn_sas_watcher(
            flow_id.to_owned(),
            sas.clone(),
            self.verification_evt_tx.clone(),
        );

        let initial_state = sas.state();
        if let Some(active) = &mut self.active_verification
            && active.flow_id == flow_id
        {
            if let Some(prev) = active.sas_watcher.replace(watcher) {
                prev.abort();
            }
            active.sas = Some(sas.clone());
            active.apply_sas_state(initial_state);
        } else {
            let mut active = ActiveVerification::from_sas(flow_id.to_owned(), sas.clone(), true);
            active.sas_watcher = Some(watcher);
            self.active_verification = Some(active);
        }
        self.sync_verification_ui();

        if should_auto_accept && let Err(err) = sas.accept().await {
            warn!(?err, flow_id, "failed to auto-accept incoming SAS start");
            if let Some(active) = &mut self.active_verification
                && active.flow_id == flow_id
            {
                active.error_text = "验证过程出现异常，请重试。".to_owned();
            }
            self.sync_verification_ui();
        }
    }

    async fn handle_verification_event(&mut self, evt: VerificationEvent) {
        match evt {
            VerificationEvent::IncomingRequest(req) => {
                let flow_id = req.flow_id().to_owned();
                if let Some(existing) = &self.active_verification
                    && existing.flow_id == flow_id
                    && !existing.is_terminal()
                {
                    return;
                }
                self.begin_tracking_request(req, true).await;
            }
            VerificationEvent::IncomingSas { flow_id, sas } => {
                if let Some(existing) = &self.active_verification
                    && existing.flow_id == flow_id
                    && existing.sas.is_some()
                {
                    return;
                }
                self.attach_sas_verification(&flow_id, sas).await;
            }
            VerificationEvent::RequestStateChanged { flow_id, state } => {
                let is_same = self
                    .active_verification
                    .as_ref()
                    .is_some_and(|v| v.flow_id == flow_id);
                if !is_same {
                    return;
                }

                let mut should_auto_start_sas = false;
                let mut transitioned_sas = None;
                let mut finished_ok = false;

                if let Some(active) = &mut self.active_verification {
                    active.busy = false;
                    match state {
                        VerificationRequestState::Created { .. } => {
                            active.stage = VerificationStage::WaitingForAccept;
                        }
                        VerificationRequestState::Requested {
                            other_device_data, ..
                        } => {
                            active.stage = VerificationStage::IncomingRequest;
                            active.other_device_id = other_device_data.device_id().to_string();
                            active.other_device_name = other_device_data
                                .display_name()
                                .unwrap_or(other_device_data.device_id().as_str())
                                .to_owned();
                        }
                        VerificationRequestState::Ready {
                            other_device_data, ..
                        } => {
                            active.stage = VerificationStage::Ready;
                            active.other_device_id = other_device_data.device_id().to_string();
                            active.other_device_name = other_device_data
                                .display_name()
                                .unwrap_or(other_device_data.device_id().as_str())
                                .to_owned();
                            active.status_text = format!(
                                "「{}」已接受请求，正在准备核对...",
                                active.other_device_name
                            );
                            if active.we_started && !active.auto_sas_triggered {
                                active.auto_sas_triggered = true;
                                should_auto_start_sas = true;
                            }
                        }
                        VerificationRequestState::Transitioned { verification } => {
                            active.stage = VerificationStage::StartingSas;
                            active.status_text = "正在准备核对...".to_owned();
                            if let Verification::SasV1(sas) = verification {
                                transitioned_sas = Some(sas);
                            }
                        }
                        VerificationRequestState::Done => {
                            active.stage = VerificationStage::Done;
                            active.status_text = if active.is_self_verification {
                                "验证完成，当前设备已受信任。".to_owned()
                            } else {
                                format!("验证完成，已信任用户 {}。", active.other_user_id)
                            };
                            finished_ok = true;
                        }
                        VerificationRequestState::Cancelled(info) => {
                            active.stage = VerificationStage::Cancelled;
                            active.status_text = format_cancel_info(&info);
                        }
                    }
                }

                self.sync_verification_ui();

                if let Some(sas) = transitioned_sas {
                    self.attach_sas_verification(&flow_id, sas).await;
                } else if should_auto_start_sas {
                    self.cmd_start_sas_verification().await;
                }

                if finished_ok {
                    self.on_verification_succeeded().await;
                }
            }
            VerificationEvent::SasStateChanged { flow_id, state } => {
                let is_same = self
                    .active_verification
                    .as_ref()
                    .is_some_and(|v| v.flow_id == flow_id);
                if !is_same {
                    return;
                }

                let finished_ok = matches!(state, SasState::Done { .. });
                let sas_to_accept = if matches!(state, SasState::Started { .. }) {
                    self.active_verification
                        .as_ref()
                        .and_then(|v| v.sas.clone())
                        .filter(|s| !s.we_started())
                } else {
                    None
                };

                if let Some(active) = &mut self.active_verification {
                    active.apply_sas_state(state);
                }
                self.sync_verification_ui();

                if let Some(sas) = sas_to_accept
                    && let Err(err) = sas.accept().await
                {
                    warn!(?err, flow_id, "failed to accept SAS verification");
                }

                if finished_ok {
                    self.on_verification_succeeded().await;
                }
            }
        }
    }

    async fn on_verification_succeeded(&mut self) {
        self.cmd_refresh_settings_info().await;
        if let Some(client) = self.client.clone()
            && let Some(room_id) = &self.active_room_id
            && let Some(room) = client.get_room(room_id)
        {
            self.spawn_members_loader(room, client);
        }
    }

    fn sync_verification_ui(&self) {
        if let Some(active) = &self.active_verification {
            self.ui.set_verification_state(active.to_ui_snapshot());
        } else {
            self.ui
                .set_verification_state(VerificationUiSnapshot::default());
        }
    }

    fn cmd_update_preferences(&mut self, patch: PreferencesPatch) {
        if let Some(v) = patch.dark_mode {
            self.prefs.dark_mode = v;
        }
        if let Some(v) = patch.layout_mode {
            self.prefs.layout_mode = v;
        }
        if let Some(v) = patch.font_scale {
            self.prefs.font_scale = v;
        }
        if let Some(v) = patch.use_24h_time {
            self.prefs.use_24h_time = v;
        }
        if let Some(v) = patch.show_state_events {
            self.prefs.show_state_events = v;
        }
        if let Some(v) = patch.group_consecutive_messages {
            self.prefs.group_consecutive_messages = v;
        }
        if let Some(v) = patch.default_show_room_info {
            self.prefs.default_show_room_info = v;
        }
        if let Some(v) = patch.send_typing_notices {
            self.prefs.send_typing_notices = v;
        }
        if let Some(v) = patch.send_read_receipts {
            self.prefs.send_read_receipts = v;
        }
        if let Some(v) = patch.send_markdown {
            self.prefs.send_markdown = v;
        }
        if let Some(v) = patch.auto_load_images {
            self.prefs.auto_load_images = v;
        }
        if let Some(v) = patch.history_page_size {
            self.prefs.history_page_size = normalize_history_page_size(v);
        }
        if let Some(v) = patch.default_encrypted_rooms {
            self.prefs.default_encrypted_rooms = v;
        }

        self.sync_runtime_preferences();
    }

    fn cmd_reset_preferences(&mut self) {
        self.prefs.reset_user_settings();
        self.sync_runtime_preferences();
        self.ui.apply_preferences(self.prefs.clone());
        self.ui.set_notice("已恢复默认设置。");
    }

    fn sync_runtime_preferences(&self) {
        self.read_receipts_enabled
            .store(self.prefs.send_read_receipts, Ordering::Relaxed);
        let next_opts = TimelineRenderOptions::from(&self.prefs);
        if *self.render_options_tx.borrow() != next_opts {
            self.render_options_tx.send_replace(next_opts);
        }
        if let Err(err) = self.paths.save_preferences(&self.prefs) {
            warn!(?err, "failed to persist user preferences");
        }
    }

    async fn cmd_refresh_settings_info(&self) {
        let (cache_count, cache_bytes) = self.media.stats().await;
        let store_bytes = self.paths.measure_store_bytes().await;
        self.ui.set_settings_storage_info(SettingsStorageInfo {
            config_path: self.paths.prefs_file.display().to_string(),
            data_path: self.paths.data_dir.display().to_string(),
            store_size_text: format_byte_size(store_bytes),
            media_cache_text: format!("{cache_count} 项 · {}", format_byte_size(cache_bytes)),
        });

        let Some(client) = self.client.clone() else {
            return;
        };

        push_security_snapshot(&client, &self.ui, self.store_protection).await;

        let ui_devices = self.ui.clone();
        tokio::spawn(async move {
            let devices = build_own_device_snapshots(&client).await;
            ui_devices.set_own_devices(devices);
        });
    }

    async fn cmd_update_display_name(&self, new_name: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let trimmed = new_name.trim().to_owned();
        if trimmed.is_empty() {
            self.ui
                .set_profile_action_state(false, "请输入昵称。".to_owned(), true);
            return;
        }

        self.ui
            .set_profile_action_state(true, "正在保存...".to_owned(), false);

        match client.account().set_display_name(Some(&trimmed)).await {
            Ok(()) => {
                let letter = avatar_initial(&trimmed);
                self.ui.update_current_user_display_name(trimmed, letter);
                self.ui
                    .set_profile_action_state(false, "昵称已更新。".to_owned(), false);
            }
            Err(err) => {
                warn!(?err, "failed to update display name");
                self.ui
                    .set_profile_action_state(false, "保存失败，请稍后重试。".to_owned(), true);
            }
        }
    }

    async fn cmd_pick_and_upload_avatar(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };

        self.ui
            .set_profile_action_state(true, "正在选择图片...".to_owned(), false);

        let picked = tokio::task::spawn_blocking(pick_local_image_via_system_dialog)
            .await
            .ok()
            .flatten();

        let Some(path_str) = picked else {
            self.ui.set_profile_action_state(false, String::new(), false);
            return;
        };

        let path = PathBuf::from(path_str.trim());
        let content_type = guess_mime_from_path(&path);
        if content_type.type_() != mime::IMAGE {
            self.ui.set_profile_action_state(
                false,
                "请选择 PNG、JPEG、WebP 或 GIF 格式的图片。".to_owned(),
                true,
            );
            return;
        }

        let bytes = match tokio::fs::read(&path).await {
            Ok(data) => data,
            Err(err) => {
                warn!(?err, path = %path.display(), "failed to read avatar image");
                self.ui
                    .set_profile_action_state(false, "无法读取该图片，请重试。".to_owned(), true);
                return;
            }
        };

        self.ui
            .set_profile_action_state(true, "正在上传头像...".to_owned(), false);

        let preview_bytes = bytes.clone();
        match client.account().upload_avatar(&content_type, bytes).await {
            Ok(_) => {
                if let Some(decoded) = self.media.decode_avatar_bytes(preview_bytes).await {
                    self.ui.set_current_user_avatar(decoded);
                }
                self.ui
                    .set_profile_action_state(false, "头像已更新。".to_owned(), false);
            }
            Err(err) => {
                warn!(?err, "failed to upload avatar");
                self.ui
                    .set_profile_action_state(false, "头像上传失败，请稍后重试。".to_owned(), true);
            }
        }
    }

    async fn cmd_remove_avatar(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.ui
            .set_profile_action_state(true, "正在移除...".to_owned(), false);
        match client.account().set_avatar_url(None).await {
            Ok(()) => {
                self.ui.clear_current_user_avatar();
                self.ui
                    .set_profile_action_state(false, "已移除头像。".to_owned(), false);
            }
            Err(err) => {
                warn!(?err, "failed to remove avatar");
                self.ui
                    .set_profile_action_state(false, "移除头像失败，请稍后重试。".to_owned(), true);
            }
        }
    }

    async fn cmd_clear_media_cache(&self) {
        self.media.clear().await;
        self.cmd_refresh_settings_info().await;
        self.ui.set_notice("已清空图片缓存。");
    }

    fn abort_active_room_tasks(&mut self) {
        if let Some(handle) = self.timeline_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.typing_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.members_task.take() {
            handle.abort();
        }
    }

    async fn shutdown_session(&mut self) {
        self.abort_active_room_tasks();
        if let Some(handle) = self.room_list_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.sync_state_task.take() {
            handle.abort();
        }
        if let Some(handle) = self.verification_state_task.take() {
            handle.abort();
        }
        self.active_verification = None;
        if let Some(client) = &self.client {
            for handle in self.verification_handlers.drain(..) {
                client.remove_event_handler(handle);
            }
        } else {
            self.verification_handlers.clear();
        }
        if let Some(sync_service) = self.sync_service.take() {
            sync_service.stop().await;
        }
        self.room_entries_controller = None;
        self.active_timeline = None;
        self.active_room_id = None;
        self.client = None;
        self.media.clear().await;
    }
}

async fn push_security_snapshot(
    client: &Client,
    ui: &UiBridge,
    store_protection: StoreProtectionStatus,
) {
    let homeserver = client.homeserver().to_string();
    let device_id = client
        .device_id()
        .map(|id| id.to_string())
        .unwrap_or_else(|| "未知".to_owned());

    let encryption = client.encryption();
    let fingerprint = encryption
        .ed25519_key()
        .await
        .map(|k| format_device_fingerprint(&k))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "暂不可用".to_owned());

    let verif_state = encryption.verification_state().get();
    let (verification_label, verification_ok) = match verif_state {
        VerificationState::Verified => ("已验证".to_owned(), true),
        VerificationState::Unverified => ("未验证".to_owned(), false),
        VerificationState::Unknown => ("检测中".to_owned(), false),
    };
    ui.set_current_device_unverified(matches!(verif_state, VerificationState::Unverified));

    let (recovery_label, recovery_ok) = match encryption.recovery().state() {
        RecoveryState::Enabled => ("已开启".to_owned(), true),
        RecoveryState::Incomplete => ("待完善".to_owned(), false),
        RecoveryState::Disabled => ("未开启".to_owned(), false),
        RecoveryState::Unknown => ("同步中".to_owned(), false),
    };

    let (backup_label, backup_ok) = match encryption.backups().state() {
        BackupState::Enabled => ("正常".to_owned(), true),
        BackupState::Creating | BackupState::Enabling | BackupState::Resuming => {
            ("准备中".to_owned(), false)
        }
        BackupState::Downloading => ("同步中".to_owned(), true),
        BackupState::Disabling => ("关闭中".to_owned(), false),
        BackupState::Unknown => ("未开启".to_owned(), false),
    };

    ui.set_settings_security_info(SettingsSecurityInfo {
        homeserver,
        device_id,
        device_fingerprint: fingerprint,
        verification_label,
        verification_ok,
        recovery_label,
        recovery_ok,
        backup_label,
        backup_ok,
        store_protection_label: store_protection.label(),
        store_protection_ok: store_protection.is_ok(),
    });
}

async fn render_and_fetch_media(
    items: &[Arc<TimelineItem>],
    ui: &UiBridge,
    media: &MediaCache,
    client: &Client,
    options: TimelineRenderOptions,
    scroll_bottom: bool,
) {
    let mut cached_map = HashMap::new();
    for item in items {
        let unique_key = format!("{:?}", item.unique_id());
        if let Some(event) = item.as_event() {
            if let matrix_sdk_ui::timeline::TimelineDetails::Ready(p) = event.sender_profile()
                && let Some(mxc) = &p.avatar_url
            {
                let key = format!("avatar:{mxc}");
                if let Some(img) = media.get(&key).await {
                    cached_map.insert(key, img);
                }
            }
            let mkey = format!("media:{unique_key}");
            if let Some(img) = media.get(&mkey).await {
                cached_map.insert(mkey, img);
            }
        }
    }

    let own_uid = client.user_id().map(ToString::to_string);
    let mapped = map_timeline_items(items, own_uid.as_deref(), options, |key| {
        cached_map.get(key).cloned()
    });
    if mapped.hit_start {
        ui.set_history_state(false, Some(true));
    }
    ui.set_messages(mapped.messages, scroll_bottom);

    if mapped.pending_media.is_empty() {
        return;
    }

    let media_clone = media.clone();
    let client_clone = client.clone();
    let ui_clone = ui.clone();
    tokio::spawn(async move {
        let mut seen_avatars = HashSet::new();
        for task in mapped.pending_media {
            match task {
                PendingMedia::MessageImage {
                    unique_key,
                    cache_key,
                    source,
                } => {
                    if let Some(img) = media_clone
                        .fetch_media_image(&client_clone, cache_key, source)
                        .await
                    {
                        ui_clone.patch_message_media(unique_key, img);
                    }
                }
                PendingMedia::SenderAvatar { sender_id, mxc } => {
                    if seen_avatars.insert(sender_id.clone())
                        && let Some(img) = media_clone.fetch_avatar(&client_clone, &mxc).await
                    {
                        ui_clone.patch_message_avatar(sender_id, img);
                    }
                }
            }
        }
    });
}

async fn build_room_snapshot(
    room: &Room,
    media: &MediaCache,
    use_24h_time: bool,
) -> RoomSnapshot {
    let room_id = room.room_id().to_string();
    let name = room
        .cached_display_name()
        .map(|d| collapse_single_line(&d.to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| room_id.clone());
    let avatar_letter = avatar_initial(&name);
    let avatar_rgb = color_rgb_for_id(&room_id);
    let avatar = match room.avatar_url() {
        Some(mxc) => media.get(&format!("avatar:{mxc}")).await,
        None => None,
    };

    let last_timestamp = room
        .latest_event_timestamp()
        .map(|ts| format_room_timestamp_with_clock(i64::from(ts.get()), use_24h_time))
        .unwrap_or_default();

    let unread_raw = room
        .num_unread_notifications()
        .max(room.num_unread_messages());
    let unread_count = i32::try_from(unread_raw).unwrap_or(99);

    let is_encrypted = room.encryption_state().is_encrypted();
    let is_invited = room.state() == RoomState::Invited;
    let is_direct = room.is_direct().await.unwrap_or(false);
    let topic = room.topic().unwrap_or_default();
    let topic_single_line = collapse_single_line(&topic);
    let member_count = i32::try_from(room.joined_members_count()).unwrap_or(0);

    let latest_value = RoomExt::latest_event(room).await;
    let latest_preview = format_latest_event_preview(&latest_value, is_direct);

    let last_message = if is_invited {
        latest_preview.unwrap_or_else(|| "邀请你加入房间".to_owned())
    } else if let Some(preview) = latest_preview {
        preview
    } else if !topic_single_line.is_empty() {
        topic_single_line
    } else if is_encrypted {
        "加密会话".to_owned()
    } else {
        "暂无消息".to_owned()
    };

    RoomSnapshot {
        room_id,
        name,
        avatar_letter,
        avatar_rgb,
        avatar,
        last_message,
        last_timestamp,
        unread_count,
        is_encrypted,
        is_invited,
        is_direct,
        topic,
        member_count,
    }
}

fn format_login_error(err: &matrix_sdk::Error) -> String {
    let raw = err.to_string();
    if raw.contains("M_FORBIDDEN") || raw.contains("403") {
        "用户名或密码不正确。".to_owned()
    } else if raw.contains("M_LIMIT_EXCEEDED") || raw.contains("429") {
        "登录请求过于频繁，请稍后再试。".to_owned()
    } else if raw.contains("M_USER_DEACTIVATED") {
        "该账户已被停用。".to_owned()
    } else {
        "登录失败，请检查账户信息或网络连接。".to_owned()
    }
}

fn pick_local_file_via_system_dialog() -> Option<String> {
    use std::process::Command;

    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose file with prompt \"选择要发送的文件或图片\")",
            ])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.OpenFileDialog; \
            $d.Title = '选择要发送的文件或图片'; \
            if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
                Write-Output $d.FileName \
            }";
        if let Ok(output) = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", script])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }
        return None;
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Ok(output) = Command::new("zenity")
            .args(["--file-selection", "--title=选择要发送的文件或图片"])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }

        if let Ok(output) = Command::new("kdialog")
            .args(["--getopenfilename", "."])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }

        None
    }
}

fn pick_local_image_via_system_dialog() -> Option<String> {
    use std::process::Command;

    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = Command::new("osascript")
            .args([
                "-e",
                "POSIX path of (choose file of type {\"public.image\"} with prompt \"选择个人头像图片\")",
            ])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }
        return None;
    }

    #[cfg(target_os = "windows")]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
            $d = New-Object System.Windows.Forms.OpenFileDialog; \
            $d.Title = '选择个人头像图片'; \
            $d.Filter = '图片文件|*.png;*.jpg;*.jpeg;*.webp;*.gif'; \
            if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { \
                [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
                Write-Output $d.FileName \
            }";
        if let Ok(output) = Command::new("powershell")
            .args(["-NoProfile", "-STA", "-Command", script])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }
        return None;
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Ok(output) = Command::new("zenity")
            .args([
                "--file-selection",
                "--title=选择个人头像图片",
                "--file-filter=图片文件 | *.png *.jpg *.jpeg *.webp *.gif",
            ])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }

        if let Ok(output) = Command::new("kdialog")
            .args([
                "--getopenfilename",
                ".",
                "*.png *.jpg *.jpeg *.webp *.gif | 图片文件",
            ])
            .output()
            && output.status.success()
        {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !path.is_empty() {
                return Some(path);
            }
        }

        None
    }
}

fn copy_to_system_clipboard(text: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[cfg(target_os = "macos")]
    let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];

    #[cfg(target_os = "windows")]
    let candidates: &[(&str, &[&str])] = &[(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; Set-Clipboard -Value ([Console]::In.ReadToEnd())",
        ],
    )];

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];

    for (bin, args) in candidates {
        if let Ok(mut child) = Command::new(bin)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            && let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).is_ok()
        {
            drop(stdin);
            if let Ok(status) = child.wait()
                && status.success()
            {
                return true;
            }
        }
    }
    false
}

fn apply_vec_diff<T: Clone>(vec: &mut Vec<T>, diff: VectorDiff<T>) {
    match diff {
        VectorDiff::Append { values } => vec.extend(values),
        VectorDiff::Clear => vec.clear(),
        VectorDiff::PushFront { value } => vec.insert(0, value),
        VectorDiff::PushBack { value } => vec.push(value),
        VectorDiff::PopFront => {
            if !vec.is_empty() {
                vec.remove(0);
            }
        }
        VectorDiff::PopBack => {
            vec.pop();
        }
        VectorDiff::Insert { index, value } => {
            let idx = index.min(vec.len());
            vec.insert(idx, value);
        }
        VectorDiff::Set { index, value } => {
            if let Some(slot) = vec.get_mut(index) {
                *slot = value;
            }
        }
        VectorDiff::Remove { index } => {
            if index < vec.len() {
                vec.remove(index);
            }
        }
        VectorDiff::Truncate { length } => vec.truncate(length),
        VectorDiff::Reset { values } => {
            *vec = values.into_iter().collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use eyeball_im::{Vector, VectorDiff};

    use super::apply_vec_diff;

    #[test]
    fn vector_diff_applies_all_mutations() {
        let mut items = vec![1, 2, 3];
        apply_vec_diff(&mut items, VectorDiff::PushBack { value: 4 });
        assert_eq!(items, vec![1, 2, 3, 4]);

        apply_vec_diff(&mut items, VectorDiff::Set { index: 1, value: 20 });
        assert_eq!(items, vec![1, 20, 3, 4]);

        apply_vec_diff(&mut items, VectorDiff::Remove { index: 0 });
        assert_eq!(items, vec![20, 3, 4]);

        apply_vec_diff(&mut items, VectorDiff::Insert { index: 1, value: 99 });
        assert_eq!(items, vec![20, 99, 3, 4]);

        apply_vec_diff(
            &mut items,
            VectorDiff::Reset {
                values: Vector::from(vec![7, 8]),
            },
        );
        assert_eq!(items, vec![7, 8]);
    }
}
