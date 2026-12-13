use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use futures_util::StreamExt;
use matrix_sdk::{
    ComposerDraft, ComposerDraftType, Room,
    room::knock_requests::KnockRequest,
    ruma::{OwnedEventId, OwnedRoomId, OwnedTransactionId, OwnedUserId},
};
use matrix_sdk_ui::timeline::{
    RoomExt, SendTarget, TimelineEventFocusThreadMode, TimelineEventItemId, TimelineFocus,
    TimelineReadReceiptTracking,
};
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use crate::{
    bridge::{
        EditRevisionSnapshot, KnockRequestSnapshot, PinnedMessageSnapshot, QrLoginUiSnapshot,
        ThreadSummarySnapshot,
    },
    config::StoredSession,
    format::{
        collapse_single_line, format_byte_size, format_room_timestamp_with_clock,
        guess_mime_from_path, resolve_server_target,
    },
    matrix::{
        auth,
        engine::{MatrixEngine, format_login_error, pick_local_image_via_system_dialog},
        media::default_download_path,
        qr::render_qr_code_to_image,
        room_ops, search_and_discovery, security, spaces,
        timeline_mapper::{TimelineRenderOptions, map_timeline_items, summarize_content},
        verification::{VerificationStage, spawn_qr_watcher},
    },
};

impl MatrixEngine {
    /// SSO 浏览器回调登录（`sso-login` feature）。
    pub(super) async fn cmd_login_sso(&mut self, homeserver: String) {
        let target = match resolve_server_target(&homeserver, "") {
            Ok(t) => t,
            Err(msg) => {
                self.ui.set_login_loading(false, msg);
                return;
            }
        };
        self.ui.set_login_loading(true, String::new());
        let Some(client) = self.prepare_fresh_login_client(&target).await else {
            return;
        };
        let device_name = current_device_display_name();
        if let Err(err) = auth::login_via_sso(&client, &device_name).await {
            error!(?err, "SSO login failed");
            self.ui
                .set_login_loading(false, "SSO 登录失败或已取消，请确认服务器已开启 SSO。".to_owned());
            return;
        }
        self.finish_interactive_login(client, homeserver).await;
    }

    /// OAuth 2.0 / OIDC 浏览器回调登录。
    pub(super) async fn cmd_login_oauth(&mut self, homeserver: String) {
        let target = match resolve_server_target(&homeserver, "") {
            Ok(t) => t,
            Err(msg) => {
                self.ui.set_login_loading(false, msg);
                return;
            }
        };
        self.ui.set_login_loading(true, String::new());
        let Some(client) = self.prepare_fresh_login_client(&target).await else {
            return;
        };
        if let Err(err) = auth::login_via_oauth(&client).await {
            error!(?err, "OAuth 2.0 login failed");
            self.ui.set_login_loading(
                false,
                "OAuth 2.0 登录失败，请确认服务器支持 Matrix 2.0 OIDC 认证。".to_owned(),
            );
            return;
        }
        self.finish_interactive_login(client, homeserver).await;
    }

    /// MSC4108 桌面端生成二维码、手机扫码并输入 2 位核对码登录（后台非阻塞执行）。
    pub(super) async fn cmd_login_qr_code(&mut self, homeserver: String) {
        if let Some(prev) = self.qr_login_task.take() {
            prev.abort();
        }
        *self.qr_check_code_sender.lock().await = None;

        let target = match resolve_server_target(&homeserver, "") {
            Ok(t) => t,
            Err(msg) => {
                self.ui.set_login_loading(false, msg);
                return;
            }
        };
        self.ui.set_qr_login_state(QrLoginUiSnapshot {
            visible: true,
            busy: true,
            status_text: "正在连接服务器并准备扫码登录...".to_owned(),
            check_code: String::new(),
            needs_check_code: false,
            qr_image: None,
            error_text: String::new(),
        });
        let Some(client) = self.prepare_fresh_login_client(&target).await else {
            self.ui.set_qr_login_state(QrLoginUiSnapshot::default());
            return;
        };

        let ui = self.ui.clone();
        let check_code_slot = self.qr_check_code_sender.clone();
        let done_tx = self.qr_login_done_tx.clone();
        self.qr_login_task = Some(tokio::spawn(async move {
            match auth::login_via_generated_qr_code(&client, &ui, check_code_slot.clone()).await {
                Ok(()) => {
                    let _ = done_tx.send((client, homeserver));
                }
                Err(err) => {
                    warn!(?err, "QR code login failed");
                    *check_code_slot.lock().await = None;
                    ui.set_qr_login_state(QrLoginUiSnapshot {
                        visible: true,
                        busy: false,
                        status_text: String::new(),
                        check_code: String::new(),
                        needs_check_code: false,
                        qr_image: None,
                        error_text: "扫码登录失败，请确认服务器支持 MSC4108 / OAuth 2.0 扫码认证。"
                            .to_owned(),
                    });
                }
            }
        }));
    }

    pub(super) async fn cmd_submit_qr_login_check_code(&self, raw: String) {
        let trimmed = raw.trim();
        let Ok(code) = trimmed.parse::<u8>() else {
            self.ui.set_qr_login_state(QrLoginUiSnapshot {
                visible: true,
                busy: false,
                status_text: "请输入手机端显示的 2 位数字核对码（00~99）：".to_owned(),
                check_code: String::new(),
                needs_check_code: true,
                qr_image: None,
                error_text: "核对码必须是 00~99 之间的数字。".to_owned(),
            });
            return;
        };
        if code > 99 {
            self.ui.set_qr_login_state(QrLoginUiSnapshot {
                visible: true,
                busy: false,
                status_text: "请输入手机端显示的 2 位数字核对码（00~99）：".to_owned(),
                check_code: String::new(),
                needs_check_code: true,
                qr_image: None,
                error_text: "核对码必须是 00~99 之间的 2 位数字。".to_owned(),
            });
            return;
        }
        let sender = self.qr_check_code_sender.lock().await.take();
        let Some(sender) = sender else {
            self.ui.set_notice("当前没有等待输入核对码的扫码登录会话。");
            return;
        };
        if let Err(err) = sender.send(code).await {
            warn!(?err, "failed to submit QR login check code");
            self.ui.set_qr_login_state(QrLoginUiSnapshot {
                visible: true,
                busy: false,
                status_text: String::new(),
                check_code: String::new(),
                needs_check_code: false,
                qr_image: None,
                error_text: "核对码提交失败，登录会话可能已过期，请重新扫码。".to_owned(),
            });
        }
    }

    pub(super) fn cmd_cancel_qr_login(&mut self) {
        if let Some(task) = self.qr_login_task.take() {
            task.abort();
        }
        if let Ok(mut guard) = self.qr_check_code_sender.try_lock() {
            *guard = None;
        }
        self.ui.set_qr_login_state(QrLoginUiSnapshot::default());
    }

    async fn prepare_fresh_login_client(&mut self, server_target: &str) -> Option<matrix_sdk::Client> {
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
                return None;
            }
        };
        self.store_protection = protection;

        match self
            .build_client(server_target, Some(store_passphrase.as_str()))
            .await
        {
            Ok(c) => Some(c),
            Err(err) => {
                error!(?err, target = %server_target, "failed to discover/connect matrix server");
                self.ui.set_login_loading(
                    false,
                    "无法连接到服务器，请检查服务器地址、代理与网络连接。".to_owned(),
                );
                None
            }
        }
    }

    pub(super) async fn finish_interactive_login(
        &mut self,
        client: matrix_sdk::Client,
        raw_homeserver: String,
    ) {
        let final_homeserver = client.homeserver().to_string();
        if let Some(auth_session) = client.session() {
            let stored = StoredSession::from_auth_session(final_homeserver, auth_session);
            if let Err(err) = self.paths.save_session_secure(&stored).await {
                warn!(?err, "failed to persist interactive login session");
            }
        }
        self.prefs.last_homeserver = raw_homeserver.trim().to_owned();
        if let Some(uid) = client.user_id() {
            self.prefs.last_username = uid.to_string();
        }
        let _ = self.paths.save_preferences(&self.prefs);

        if let Err(err) = self.activate_client(client).await {
            error!(?err, "failed to activate client after interactive login");
            self.ui
                .set_login_loading(false, "登录成功，但连接服务器失败，请稍后重试。".to_owned());
        }
    }

    /// 跳转到指定房间与历史事件上下文（用于全文搜索结果点击、置顶消息跳转、引用跳转）。
    pub(super) async fn cmd_jump_to_event(&mut self, room_id_str: &str, event_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        if self.active_room_id.as_ref() != Some(&room_id) {
            self.cmd_select_room(room_id_str).await;
        }
        let Some(room) = client.get_room(&room_id) else {
            return;
        };
        let mut builder = room
            .timeline_builder()
            .with_focus(TimelineFocus::Event {
                target: event_id,
                num_context_events: 20,
                thread_mode: TimelineEventFocusThreadMode::Automatic {
                    hide_threaded_events: false,
                },
            })
            .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents);
        if let Some(hook) = &self.utd_hook {
            builder = builder.with_unable_to_decrypt_hook(hook.clone());
        }
        match builder.build().await {
            Ok(tl) => {
                self.mount_room_timeline(room, client, Arc::new(tl), true)
                    .await;
                self.ui.set_focused_event_mode(true);
            }
            Err(err) => {
                warn!(?err, "failed to open event-focused timeline");
                self.ui.set_notice("无法定位到该历史消息，可能已被删除或超出权限。");
            }
        }
    }

    /// 从历史聚焦模式返回实时时间线。
    pub(super) async fn cmd_return_to_live_timeline(&mut self) {
        if let Some(room_id) = self.active_room_id.clone() {
            self.cmd_select_room(room_id.as_str()).await;
        }
    }

    /// 持久化当前房间的输入框草稿到 SDK 本地 SQLite StateStore。
    pub(super) async fn cmd_save_draft(&self, room_id_str: &str, text: String) {
        let Some(client) = &self.client else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Some(room) = client.get_room(&room_id) else {
            return;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            let _ = room.clear_composer_draft(None).await;
        } else {
            let draft = ComposerDraft {
                plain_text: text,
                html_text: None,
                draft_type: ComposerDraftType::NewMessage,
                attachments: Vec::new(),
            };
            let _ = room.save_composer_draft(draft, None).await;
        }
    }

    /// 点击下载并自动解密时间线中的任意文件 / 音频 / 视频 / 图片到用户下载目录。
    pub(super) async fn cmd_download_attachment(&self, event_id: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let maybe_att = {
            let guard = self.downloadable_attachments.read().await;
            guard.get(event_id).cloned()
        };
        let Some(att) = maybe_att else {
            self.ui.set_notice("未找到该附件的下载地址，请重新加载消息。");
            return;
        };
        let dest = default_download_path(&att.filename);
        let media = self.media.clone();
        let ui = self.ui.clone();
        ui.set_notice(format!("正在下载并解密「{}」...", att.filename));
        tokio::spawn(async move {
            match media
                .download_media_to_path(&client, att.source, &dest)
                .await
            {
                Ok(bytes) => {
                    ui.set_notice(format!(
                        "已保存至 {}（{}）",
                        dest.display(),
                        format_byte_size(bytes as u64)
                    ));
                }
                Err(err) => {
                    warn!(?err, "failed to download attachment");
                    ui.set_notice("下载附件失败，请检查网络连接或稍后重试。");
                }
            }
        });
    }

    /// 重试发送队列中失败的消息或附件。
    pub(super) async fn cmd_retry_send_message(&self, txn_id_str: &str, event_id_str: &str) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Some(item_id) = parse_timeline_item_id(txn_id_str, event_id_str) else {
            return;
        };
        if let Err(err) = timeline.retry_send(&item_id, SendTarget::Event).await {
            warn!(?err, "failed to retry sending message");
            self.ui.set_notice("重试发送失败，请检查网络状态。");
        }
    }

    /// 取消并丢弃发送队列中失败或卡住的消息。
    pub(super) async fn cmd_abort_send_message(&self, txn_id_str: &str, event_id_str: &str) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Some(item_id) = parse_timeline_item_id(txn_id_str, event_id_str) else {
            return;
        };
        if let Err(err) = timeline.abort_send(&item_id, SendTarget::Event).await {
            warn!(?err, "failed to abort queued message");
            self.ui.set_notice("取消发送失败。");
        }
    }

    /// 针对无法解密的消息手动触发重新解密尝试。
    pub(super) async fn cmd_retry_decryption(&self, session_id: &str) {
        let Some(timeline) = self.active_timeline.clone() else {
            return;
        };
        let trimmed = session_id.trim().to_owned();
        let ui = self.ui.clone();
        if trimmed.is_empty() {
            ui.set_notice("缺少加密会话 ID，建议尝试输入恢复密钥同步历史密钥。");
            return;
        }
        ui.set_notice("正在尝试重新解密该消息...");
        tokio::spawn(async move {
            timeline.retry_decryption([trimmed]).await;
        });
    }

    /// 复制房间 `matrix.to` 永久分享链接。
    pub(super) async fn cmd_copy_room_permalink(&self, room_id_str: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let Ok(room_id) = OwnedRoomId::try_from(room_id_str) else {
            return;
        };
        let Some(room) = client.get_room(&room_id) else {
            return;
        };
        match room.matrix_to_permalink().await {
            Ok(uri) => self.cmd_copy_text(uri.to_string()),
            Err(err) => {
                warn!(?err, "failed to generate room permalink");
                self.ui.set_notice("生成房间链接失败。");
            }
        }
    }

    /// 复制单条消息的 `matrix.to` 永久链接。
    pub(super) async fn cmd_copy_event_permalink(&self, event_id_str: &str) {
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        match room.matrix_to_event_permalink(event_id).await {
            Ok(uri) => self.cmd_copy_text(uri.to_string()),
            Err(err) => {
                warn!(?err, "failed to generate event permalink");
                self.ui.set_notice("生成消息链接失败。");
            }
        }
    }

    /// 置顶或取消置顶一条消息。
    pub(super) async fn cmd_toggle_pin_message(&self, event_id_str: &str) {
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        let already_pinned = room
            .pinned_event_ids()
            .is_some_and(|ids| ids.contains(&event_id));
        let res = if already_pinned {
            room.unpin_event(&event_id).await
        } else {
            room.pin_event(&event_id).await
        };
        match res {
            Ok(_) => {
                self.ui.set_notice(if already_pinned {
                    "已取消置顶该消息。"
                } else {
                    "已置顶该消息。"
                });
            }
            Err(err) => {
                warn!(?err, "failed to toggle pinned event");
                self.ui.set_notice("更新置顶状态失败，可能缺少房间管理员权限。");
            }
        }
    }

    /// 通过 `TimelineFocus::PinnedEvents` 加载当前房间的全部置顶消息。
    pub(super) async fn cmd_load_pinned_messages(&self) {
        let Some(room) = self.active_room() else {
            return;
        };
        let ui = self.ui.clone();
        let use_24h = self.prefs.use_24h_time;
        ui.set_pinned_messages(true, Vec::new());
        tokio::spawn(async move {
            let Ok(tl) = room
                .timeline_builder()
                .with_focus(TimelineFocus::PinnedEvents)
                .build()
                .await
            else {
                ui.set_pinned_messages(false, Vec::new());
                return;
            };
            let items = tl.items().await;
            let mut out = Vec::new();
            for item in items {
                let Some(ev) = item.as_event() else {
                    continue;
                };
                let Some(ev_id) = ev.event_id() else {
                    continue;
                };
                let sender_name = match ev.sender_profile() {
                    matrix_sdk_ui::timeline::TimelineDetails::Ready(p) => p
                        .display_name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| ev.sender().to_string()),
                    _ => ev.sender().to_string(),
                };
                let body = summarize_content(ev.content()).unwrap_or_else(|| "[消息]".to_owned());
                let ts = format_room_timestamp_with_clock(i64::from(ev.timestamp().get()), use_24h);
                out.push(PinnedMessageSnapshot {
                    event_id: ev_id.to_string(),
                    sender_name,
                    body,
                    timestamp: ts,
                });
            }
            ui.set_pinned_messages(false, out);
        });
    }

    /// 查看某条消息的完整编辑修订历史（`timeline.edit_revisions`）。
    pub(super) async fn cmd_load_edit_history(&self, event_id_str: &str) {
        let Some(timeline) = self.active_timeline.clone() else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        let ui = self.ui.clone();
        let use_24h = self.prefs.use_24h_time;
        tokio::spawn(async move {
            match timeline.edit_revisions(&event_id).await {
                Ok(revs) => {
                    let total = revs.len();
                    let items: Vec<EditRevisionSnapshot> = revs
                        .into_iter()
                        .enumerate()
                        .map(|(idx, rev)| {
                            let label = if idx == 0 {
                                "原始版本".to_owned()
                            } else if idx + 1 == total {
                                format!("最新版本（第 {idx} 次编辑）")
                            } else {
                                format!("第 {idx} 次编辑")
                            };
                            let ts = rev
                                .timestamp
                                .map(|ts| {
                                    format_room_timestamp_with_clock(i64::from(ts.get()), use_24h)
                                })
                                .unwrap_or_default();
                            let body = summarize_content(&rev.content)
                                .unwrap_or_else(|| "[内容不可展示]".to_owned());
                            EditRevisionSnapshot {
                                version_label: label,
                                timestamp: ts,
                                body,
                            }
                        })
                        .collect();
                    ui.set_edit_history(items);
                }
                Err(err) => {
                    warn!(?err, "failed to load edit revisions");
                    ui.set_notice("加载消息编辑历史失败。");
                }
            }
        });
    }

    /// 发起互动投票。
    pub(super) async fn cmd_create_poll(
        &self,
        question: String,
        options: Vec<String>,
        disclosed: bool,
    ) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        if let Err(err) = room_ops::send_poll_start(timeline, question, options, disclosed).await {
            warn!(?err, "failed to start poll");
            self.ui.set_notice(format!("发起投票失败：{err}"));
        }
    }

    /// 投出投票选项。
    pub(super) async fn cmd_vote_poll(&self, event_id_str: &str, answer_id: String) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        if let Err(err) = room_ops::send_poll_vote(timeline, event_id, answer_id).await {
            warn!(?err, "failed to vote poll");
            self.ui.set_notice("投票提交失败，请稍后重试。");
        }
    }

    /// 结束投票。
    pub(super) async fn cmd_end_poll(&self, event_id_str: &str) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Ok(event_id) = OwnedEventId::try_from(event_id_str) else {
            return;
        };
        if let Err(err) =
            room_ops::send_poll_end(timeline, event_id, "投票已结束。".to_owned()).await
        {
            warn!(?err, "failed to end poll");
            self.ui.set_notice("结束投票失败。");
        }
    }

    /// 发送地理位置消息。
    pub(super) async fn cmd_send_location(&self, label: String, lat_str: String, lon_str: String) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        let Ok(lat) = lat_str.trim().parse::<f64>() else {
            self.ui.set_notice("请输入有效的纬度数字（如 31.2304）。");
            return;
        };
        let Ok(lon) = lon_str.trim().parse::<f64>() else {
            self.ui.set_notice("请输入有效的经度数字（如 121.4737）。");
            return;
        };
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            self.ui.set_notice("经纬度超出合法范围。");
            return;
        }
        if let Err(err) = room_ops::send_location_message(timeline, label, lat, lon).await {
            warn!(?err, "failed to send location");
            self.ui.set_notice("发送位置失败，请稍后重试。");
        }
    }

    /// 探测 MatrixRTC 并在系统浏览器打开当前房间的 Element Call 音视频通话。
    pub(super) async fn cmd_open_room_call(&self) {
        let Some(client) = &self.client else {
            return;
        };
        let Some(room) = self.active_room() else {
            return;
        };
        match room_ops::discover_room_call_url(client, &room).await {
            Ok(url) => {
                if let Err(err) = auth::open_url_in_browser(&url) {
                    warn!(?err, "failed to open Element Call in browser");
                    self.cmd_copy_text(url);
                    self.ui.set_notice("已将通话链接复制到剪贴板，请在浏览器打开。");
                }
            }
            Err(err) => {
                warn!(?err, "failed to discover RTC call URL");
                self.ui.set_notice("无法创建通话链接。");
            }
        }
    }

    /// 加载当前房间可用的自定义表情/贴纸包（MSC2545）。
    pub(super) async fn cmd_load_room_stickers(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(room) = self.active_room() else {
            return;
        };
        let Some(space_service) = self.space_service.clone() else {
            return;
        };
        let media = self.media.clone();
        let ui = self.ui.clone();
        tokio::spawn(async move {
            let mut stickers =
                room_ops::load_room_stickers(&client, &room, &space_service, &media).await;
            // 同步补拉前 24 张缩略图以便立即展示
            for s in stickers.iter_mut().take(24) {
                if s.preview.is_none() {
                    let mxc = matrix_sdk::ruma::OwnedMxcUri::from(s.mxc_uri.as_str());
                    s.preview = media.fetch_avatar(&client, &mxc).await;
                }
            }
            ui.set_room_stickers(stickers);
        });
    }

    /// 发送贴纸消息。
    pub(super) async fn cmd_send_sticker(&self, mxc_uri: String, body: String) {
        let Some(timeline) = &self.active_timeline else {
            return;
        };
        if let Err(err) = room_ops::send_sticker_by_mxc(timeline, &mxc_uri, body).await {
            warn!(?err, "failed to send sticker");
            self.ui.set_notice("发送贴纸失败。");
        }
    }

    /// 加载当前房间的话题串列表（`ThreadListService`）。
    pub(super) async fn cmd_load_room_threads(&self) {
        let Some(room) = self.active_room() else {
            return;
        };
        let ui = self.ui.clone();
        let use_24h = self.prefs.use_24h_time;
        ui.set_room_threads(true, Vec::new());
        tokio::spawn(async move {
            let service = room.thread_list_service();
            let _ = service.paginate().await;
            let items = service.items();
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let root_id = item.root_event.event_id.clone();
                let sender_name = match &item.root_event.sender_profile {
                    matrix_sdk_ui::timeline::TimelineDetails::Ready(p) => p
                        .display_name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| item.root_event.sender.to_string()),
                    _ => item.root_event.sender.to_string(),
                };
                let root_body = item
                    .root_event
                    .content
                    .as_ref()
                    .and_then(summarize_content)
                    .unwrap_or_else(|| "[话题根消息]".to_owned());
                let (latest_preview, latest_ts) = match &item.latest_event {
                    Some(ev) => (
                        ev.content
                            .as_ref()
                            .and_then(summarize_content)
                            .unwrap_or_else(|| "[回复]".to_owned()),
                        format_room_timestamp_with_clock(i64::from(ev.timestamp.get()), use_24h),
                    ),
                    None => (
                        String::new(),
                        format_room_timestamp_with_clock(
                            i64::from(item.root_event.timestamp.get()),
                            use_24h,
                        ),
                    ),
                };
                let is_subscribed = room
                    .load_or_fetch_thread_subscription(&root_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some();
                out.push(ThreadSummarySnapshot {
                    root_event_id: root_id.to_string(),
                    sender_name,
                    root_body,
                    reply_count: i32::try_from(item.num_replies).unwrap_or(999),
                    latest_preview,
                    latest_timestamp: latest_ts,
                    is_subscribed,
                });
            }
            ui.set_room_threads(false, out);
        });
    }

    /// 打开某个话题串的独立时间线（`TimelineFocus::Thread`）。
    pub(super) async fn cmd_open_thread(&mut self, root_event_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(root_id) = OwnedEventId::try_from(root_event_id_str) else {
            return;
        };

        if let Some(h) = self.thread_task.take() {
            h.abort();
        }
        let tl = match room
            .timeline_builder()
            .with_focus(TimelineFocus::Thread {
                thread_id: root_id.clone(),
            })
            .build()
            .await
        {
            Ok(tl) => Arc::new(tl),
            Err(err) => {
                warn!(?err, "failed to open thread timeline");
                self.ui.set_notice("无法打开该话题串。");
                return;
            }
        };
        self.active_thread_timeline = Some(tl.clone());
        let is_subscribed = room
            .load_or_fetch_thread_subscription(&root_id)
            .await
            .ok()
            .flatten()
            .is_some();

        let (initial_items, stream) = tl.subscribe().await;
        let ui = self.ui.clone();
        let media = self.media.clone();
        let opts = TimelineRenderOptions::from(&self.prefs);
        let root_str = root_id.to_string();

        self.thread_task = Some(tokio::spawn(async move {
            let mut items: Vec<_> = initial_items.into_iter().collect();
            let push_thread = |items: &[_]| {
                let own_uid = client.user_id().map(ToString::to_string);
                let empty_pins = HashSet::new();
                let empty_profiles = HashMap::new();
                let mapped = map_timeline_items(
                    items,
                    own_uid.as_deref(),
                    &empty_pins,
                    &empty_profiles,
                    opts,
                    |_| None,
                );
                ui.set_active_thread(root_str.clone(), mapped.messages, is_subscribed);
            };
            push_thread(&items);
            let _ = tl.paginate_backwards(30).await;
            let mut stream = std::pin::pin!(stream);
            while let Some(diffs) = stream.next().await {
                for diff in diffs {
                    crate::matrix::engine::apply_vec_diff(&mut items, diff);
                }
                push_thread(&items);
            }
            let _ = media;
        }));
    }

    pub(super) fn cmd_close_thread(&mut self) {
        if let Some(h) = self.thread_task.take() {
            h.abort();
        }
        self.active_thread_timeline = None;
    }

    pub(super) async fn cmd_send_thread_reply(&self, text: String) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let Some(tl) = &self.active_thread_timeline else {
            return;
        };
        let content = if self.prefs.send_markdown {
            matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_markdown(trimmed)
        } else {
            matrix_sdk::ruma::events::room::message::RoomMessageEventContent::text_plain(trimmed)
        };
        if let Err(err) = tl.send(content.into()).await {
            warn!(?err, "failed to send thread reply");
            self.ui.set_notice("话题回复发送失败。");
        }
    }

    pub(super) async fn cmd_toggle_thread_subscription(
        &self,
        root_event_id_str: &str,
        subscribe: bool,
    ) {
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(root_id) = OwnedEventId::try_from(root_event_id_str) else {
            return;
        };
        let res = if subscribe {
            room.subscribe_thread(root_id, None).await
        } else {
            room.unsubscribe_thread(root_id).await
        };
        match res {
            Ok(()) => {
                self.ui.set_notice(if subscribe {
                    "已订阅该话题串通知。"
                } else {
                    "已取消订阅该话题串。"
                });
            }
            Err(err) => {
                warn!(?err, "failed to toggle thread subscription");
                self.ui.set_notice("更新话题订阅状态失败（服务器可能暂不支持 MSC4306）。");
            }
        }
    }

    /// 浏览指定空间下的子房间（包含未加入子房间）。
    pub(super) async fn cmd_browse_space_rooms(&self, space_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(space_service) = self.space_service.clone() else {
            return;
        };
        let Ok(space_id) = OwnedRoomId::try_from(space_id_str) else {
            return;
        };
        let space_name = client
            .get_room(&space_id)
            .and_then(|r| r.cached_display_name().map(|d| collapse_single_line(&d.to_string())))
            .unwrap_or_else(|| space_id.to_string());
        let ui = self.ui.clone();
        ui.set_space_children_dialog(space_name.clone(), space_id.to_string(), true, Vec::new());
        tokio::spawn(async move {
            match spaces::load_space_children(&client, &space_service, &space_id).await {
                Ok(children) => {
                    ui.set_space_children_dialog(space_name, space_id.to_string(), false, children);
                }
                Err(err) => {
                    warn!(?err, "failed to load space children");
                    ui.set_space_children_dialog(
                        space_name,
                        space_id.to_string(),
                        false,
                        Vec::new(),
                    );
                }
            }
        });
    }

    pub(super) async fn cmd_leave_space(&self, space_id_str: &str) {
        let Some(space_service) = &self.space_service else {
            return;
        };
        let Ok(space_id) = OwnedRoomId::try_from(space_id_str) else {
            return;
        };
        match spaces::leave_space(space_service, &space_id).await {
            Ok(()) => {
                self.space_tx.send_replace(String::new());
                self.ui.set_notice("已退出该空间。");
            }
            Err(err) => {
                warn!(?err, "failed to leave space");
                self.ui.set_notice("退出空间失败，请稍后重试。");
            }
        }
    }

    // ==================== 房间收藏 / 低优先级 / 标记未读 / 通知模式 / 资料与隐私 ====================

    pub(super) async fn cmd_toggle_room_favourite(&self, room_id_str: &str) {
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        let next = !room.is_favourite();
        if let Err(err) = room.set_is_favourite(next, None).await {
            warn!(?err, "failed to toggle room favourite");
            self.ui.set_notice("更新收藏状态失败。");
        } else {
            self.ui.set_notice(if next { "已收藏该会话。" } else { "已取消收藏。" });
        }
    }

    pub(super) async fn cmd_toggle_room_low_priority(&self, room_id_str: &str) {
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        let next = !room.is_low_priority();
        if let Err(err) = room.set_is_low_priority(next, None).await {
            warn!(?err, "failed to toggle room low priority");
            self.ui.set_notice("更新低优先级状态失败。");
        } else {
            self.ui.set_notice(if next {
                "已移至「低优先级」分组。"
            } else {
                "已移出低优先级分组。"
            });
        }
    }

    pub(super) async fn cmd_toggle_room_marked_unread(&self, room_id_str: &str) {
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        let next = !room.is_marked_unread();
        if let Err(err) = room.set_unread_flag(next).await {
            warn!(?err, "failed to toggle unread flag");
            self.ui.set_notice("更新未读标记失败。");
        } else {
            self.ui.set_notice(if next {
                "已手动标记为未读。"
            } else {
                "已清除手动未读标记。"
            });
        }
    }

    pub(super) async fn cmd_set_room_notification_mode(&self, room_id_str: &str, mode: i32) {
        let Some(client) = &self.client else {
            return;
        };
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        if let Err(err) = room_ops::set_room_notification_mode(client, &room, mode).await {
            warn!(?err, "failed to set room notification mode");
            self.ui.set_notice("更新房间通知模式失败。");
            return;
        }
        let label = match mode {
            1 => "已设为「仅提及与关键词提醒」。",
            2 => "已将此房间设为「静音」。",
            _ => "已设为「全部消息提醒」。",
        };
        self.ui.set_notice(label);
    }

    pub(super) async fn cmd_update_room_profile(
        &self,
        room_id_str: &str,
        name: String,
        topic: String,
    ) {
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        let trimmed_name = name.trim();
        if !trimmed_name.is_empty()
            && let Err(err) = room.set_name(trimmed_name.to_owned()).await
        {
            warn!(?err, "failed to update room name");
            self.ui.set_notice("修改房间名称失败，可能缺少权限。");
            return;
        }
        if let Err(err) = room.set_room_topic(topic.trim()).await {
            warn!(?err, "failed to update room topic");
            self.ui.set_notice("修改房间话题失败，可能缺少权限。");
            return;
        }
        self.ui.set_notice("房间资料已更新。");
    }

    pub(super) async fn cmd_pick_and_upload_room_avatar(&self, room_id_str: &str) {
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        let picked = tokio::task::spawn_blocking(pick_local_image_via_system_dialog)
            .await
            .ok()
            .flatten();
        let Some(path_str) = picked else {
            return;
        };
        let path = PathBuf::from(path_str.trim());
        let mime = guess_mime_from_path(&path);
        if mime.type_() != mime::IMAGE {
            self.ui.set_notice("请选择有效的图片文件作为房间头像。");
            return;
        }
        let Ok(bytes) = tokio::fs::read(&path).await else {
            self.ui.set_notice("无法读取所选图片文件。");
            return;
        };
        match room.upload_avatar(&mime, bytes, None).await {
            Ok(_) => self.ui.set_notice("房间头像已更新。"),
            Err(err) => {
                warn!(?err, "failed to upload room avatar");
                self.ui.set_notice("上传房间头像失败，可能缺少权限。");
            }
        }
    }

    pub(super) async fn cmd_update_room_privacy(
        &self,
        room_id_str: &str,
        join_rule: i32,
        history_visibility: i32,
    ) {
        let Some(room) = self.get_room_by_str(room_id_str) else {
            return;
        };
        if let Err(err) = room_ops::set_room_join_rule(&room, join_rule).await {
            warn!(?err, "failed to update room join rule");
            self.ui.set_notice("修改房间加入规则失败，可能缺少管理员权限。");
            return;
        }
        if let Err(err) = room_ops::set_room_history_visibility(&room, history_visibility).await {
            warn!(?err, "failed to update room history visibility");
            self.ui.set_notice("修改历史消息可见性失败，可能缺少管理员权限。");
            return;
        }
        self.ui.set_notice("房间隐私与加入规则已更新。");
    }

    // ==================== 成员管理、屏蔽用户与敲门审批 ====================

    pub(super) async fn cmd_kick_member(&mut self, user_id_str: &str) {
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(uid) = OwnedUserId::try_from(user_id_str) else {
            return;
        };
        match room.kick_user(&uid, None).await {
            Ok(()) => {
                self.ui.set_notice(format!("已将 {uid} 移出房间。"));
                if let Some(client) = self.client.clone() {
                    self.spawn_members_loader(room, client);
                }
            }
            Err(err) => {
                warn!(?err, "failed to kick member");
                self.ui.set_notice("移出成员失败，可能权限不足。");
            }
        }
    }

    pub(super) async fn cmd_ban_member(&mut self, user_id_str: &str) {
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(uid) = OwnedUserId::try_from(user_id_str) else {
            return;
        };
        match room.ban_user(&uid, None).await {
            Ok(()) => {
                self.ui.set_notice(format!("已封禁 {uid}。"));
                if let Some(client) = self.client.clone() {
                    self.spawn_members_loader(room, client);
                }
            }
            Err(err) => {
                warn!(?err, "failed to ban member");
                self.ui.set_notice("封禁成员失败，可能权限不足。");
            }
        }
    }

    pub(super) async fn cmd_set_member_role(&mut self, user_id_str: &str, power_level: i64) {
        let Some(room) = self.active_room() else {
            return;
        };
        let Ok(uid) = OwnedUserId::try_from(user_id_str) else {
            return;
        };
        match room_ops::set_member_power_level(&room, &uid, power_level).await {
            Ok(()) => {
                self.ui.set_notice(format!("已调整 {uid} 的权限级别为 {power_level}。"));
                if let Some(client) = self.client.clone() {
                    self.spawn_members_loader(room, client);
                }
            }
            Err(err) => {
                warn!(?err, "failed to update member power level");
                self.ui.set_notice("修改成员权限失败，可能权限不足。");
            }
        }
    }

    pub(super) async fn cmd_ignore_user(&mut self, user_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Ok(uid) = OwnedUserId::try_from(user_id_str) else {
            return;
        };
        match client.account().ignore_user(&uid).await {
            Ok(()) => {
                self.ui.set_notice(format!("已屏蔽用户 {uid}。"));
                self.cmd_refresh_settings_info().await;
                if let Some(room) = self.active_room() {
                    self.spawn_members_loader(room, client);
                }
            }
            Err(err) => {
                warn!(?err, "failed to ignore user");
                self.ui.set_notice("屏蔽用户失败。");
            }
        }
    }

    pub(super) async fn cmd_unignore_user(&mut self, user_id_str: &str) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Ok(uid) = OwnedUserId::try_from(user_id_str) else {
            return;
        };
        match client.account().unignore_user(&uid).await {
            Ok(()) => {
                self.ui.set_notice(format!("已取消屏蔽 {uid}。"));
                self.cmd_refresh_settings_info().await;
                if let Some(room) = self.active_room() {
                    self.spawn_members_loader(room, client);
                }
            }
            Err(err) => {
                warn!(?err, "failed to unignore user");
                self.ui.set_notice("取消屏蔽失败。");
            }
        }
    }

    pub(super) async fn cmd_accept_knock_request(&self, user_id_str: &str) {
        let maybe_req = {
            let guard = self.active_knock_requests.read().await;
            guard.get(user_id_str).cloned()
        };
        let Some(req) = maybe_req else {
            return;
        };
        match req.accept().await {
            Ok(()) => self.ui.set_notice(format!("已批准 {user_id_str} 加入房间。")),
            Err(err) => {
                warn!(?err, "failed to accept knock request");
                self.ui.set_notice("批准入群申请失败。");
            }
        }
    }

    pub(super) async fn cmd_decline_knock_request(&self, user_id_str: &str, ban: bool) {
        let maybe_req = {
            let guard = self.active_knock_requests.read().await;
            guard.get(user_id_str).cloned()
        };
        let Some(req) = maybe_req else {
            return;
        };
        let res = if ban {
            req.decline_and_ban(None).await
        } else {
            req.decline(None).await
        };
        match res {
            Ok(()) => self.ui.set_notice(if ban {
                format!("已拒绝并封禁 {user_id_str}。")
            } else {
                format!("已拒绝 {user_id_str} 的加入申请。")
            }),
            Err(err) => {
                warn!(?err, "failed to decline knock request");
                self.ui.set_notice("处理入群申请失败。");
            }
        }
    }

    // ==================== 全局搜索、房间目录、用户搜索、房间预览与敲门 ====================

    pub(super) async fn cmd_global_search_messages(&self, query: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(service) = self.search_service.clone() else {
            return;
        };
        let trimmed = query.trim().to_owned();
        if trimmed.is_empty() {
            self.ui
                .set_global_search_results(false, Vec::new(), true, String::new());
            return;
        }
        let ui = self.ui.clone();
        let use_24h = self.prefs.use_24h_time;
        ui.set_global_search_results(true, Vec::new(), false, String::new());
        tokio::spawn(async move {
            match search_and_discovery::run_global_message_search(
                &client, &service, trimmed, use_24h,
            )
            .await
            {
                Ok((items, end)) => ui.set_global_search_results(false, items, end, String::new()),
                Err(err) => {
                    warn!(?err, "global local search failed");
                    ui.set_global_search_results(false, Vec::new(), true, err.to_string());
                }
            }
        });
    }

    pub(super) async fn cmd_global_search_load_more(&self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(service) = self.search_service.clone() else {
            return;
        };
        let ui = self.ui.clone();
        let use_24h = self.prefs.use_24h_time;
        tokio::spawn(async move {
            match search_and_discovery::paginate_global_message_search(&client, &service, use_24h)
                .await
            {
                Ok((items, end)) => ui.set_global_search_results(false, items, end, String::new()),
                Err(err) => {
                    warn!(?err, "global search pagination failed");
                    ui.set_notice("加载更多搜索结果失败。");
                }
            }
        });
    }

    pub(super) async fn cmd_search_public_rooms(&self, query: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ui = self.ui.clone();
        ui.set_directory_rooms(true, Vec::new(), String::new());
        tokio::spawn(async move {
            match search_and_discovery::search_public_room_directory(&client, &query).await {
                Ok(rooms) => ui.set_directory_rooms(false, rooms, String::new()),
                Err(err) => {
                    warn!(?err, "public room directory search failed");
                    ui.set_directory_rooms(
                        false,
                        Vec::new(),
                        "查询公开房间目录失败，服务器可能未开放目录。".to_owned(),
                    );
                }
            }
        });
    }

    pub(super) async fn cmd_search_users(&self, query: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ui = self.ui.clone();
        tokio::spawn(async move {
            match search_and_discovery::search_directory_users(&client, &query, 10).await {
                Ok(users) => ui.set_user_search_results(users),
                Err(err) => debug!(?err, "user directory search failed"),
            }
        });
    }

    pub(super) async fn cmd_preview_room(&self, addr: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let ui = self.ui.clone();
        ui.set_join_dialog_state(None, true, String::new());
        tokio::spawn(async move {
            match search_and_discovery::fetch_room_preview(&client, &addr).await {
                Ok(preview) => {
                    ui.set_room_preview(Some(preview));
                    ui.set_join_dialog_state(None, false, String::new());
                }
                Err(err) => {
                    warn!(?err, "room preview failed");
                    ui.set_room_preview(None);
                    ui.set_join_dialog_state(
                        None,
                        false,
                        "无法获取该房间预览信息，请检查地址或权限。".to_owned(),
                    );
                }
            }
        });
    }

    pub(super) async fn cmd_knock_room(&mut self, addr: String, reason: String) {
        let Some(client) = &self.client else {
            return;
        };
        self.ui.set_join_dialog_state(None, true, String::new());
        match search_and_discovery::knock_room(client, &addr, Some(reason)).await {
            Ok(_) => {
                self.ui
                    .set_join_dialog_state(Some(false), false, String::new());
                self.ui.set_notice("已提交入群申请，等待房间管理员审批。");
            }
            Err(err) => {
                warn!(?err, "knock room failed");
                self.ui.set_join_dialog_state(
                    None,
                    false,
                    "申请加入失败，请确认房间支持敲门申请。".to_owned(),
                );
            }
        }
    }

    // ==================== 通知关键词 ====================

    pub(super) async fn cmd_add_notification_keyword(&self, keyword: String) {
        let Some(client) = &self.client else {
            return;
        };
        if let Err(err) = room_ops::add_notification_keyword(client, &keyword).await {
            warn!(?err, "failed to add notification keyword");
            self.ui.set_notice("添加提醒关键词失败。");
            return;
        }
        let keywords = room_ops::get_notification_keywords(client).await;
        self.ui.set_notification_keywords(keywords);
        self.ui.set_notice(format!("已添加关键词提醒：「{}」", keyword.trim()));
    }

    pub(super) async fn cmd_remove_notification_keyword(&self, keyword: String) {
        let Some(client) = &self.client else {
            return;
        };
        if let Err(err) = room_ops::remove_notification_keyword(client, &keyword).await {
            warn!(?err, "failed to remove notification keyword");
            self.ui.set_notice("移除提醒关键词失败。");
            return;
        }
        let keywords = room_ops::get_notification_keywords(client).await;
        self.ui.set_notification_keywords(keywords);
    }

    // ==================== E2EE 高级管理：设备改名/删除、密钥导出导入、恢复重置/修复/停用、QR验证 ====================

    pub(super) async fn cmd_rename_device(&self, device_id: String, new_name: String) {
        let Some(client) = &self.client else {
            return;
        };
        match security::rename_device(client, &device_id, &new_name).await {
            Ok(()) => {
                self.ui.set_notice("设备名称已更新。");
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to rename device");
                self.ui.set_notice("修改设备名称失败。");
            }
        }
    }

    pub(super) async fn cmd_delete_device(&self, device_id: String, password: String) {
        let Some(client) = &self.client else {
            return;
        };
        let pwd = if password.trim().is_empty() {
            None
        } else {
            Some(password.as_str())
        };
        match security::delete_device(client, &device_id, pwd).await {
            Ok(()) => {
                self.ui.set_notice("已移除该登录设备。");
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to delete device");
                self.ui.set_notice(format!("移除设备失败：{err}"));
            }
        }
    }

    pub(super) async fn cmd_reset_e2ee_recovery_key(&self) {
        let Some(client) = &self.client else {
            return;
        };
        self.ui.set_generated_recovery_key(
            true,
            String::new(),
            "正在重置恢复密钥...".to_owned(),
            false,
        );
        match security::reset_recovery_key(client).await {
            Ok(new_key) => {
                self.ui.set_generated_recovery_key(
                    false,
                    new_key,
                    "已重置恢复密钥，请立即复制保存新密钥。".to_owned(),
                    false,
                );
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to reset recovery key");
                self.ui.set_generated_recovery_key(
                    false,
                    String::new(),
                    "重置恢复密钥失败，请稍后重试。".to_owned(),
                    true,
                );
            }
        }
    }

    pub(super) async fn cmd_disable_e2ee_recovery(&self) {
        let Some(client) = &self.client else {
            return;
        };
        match security::disable_recovery(client).await {
            Ok(()) => {
                self.ui.set_recovery_dialog_state(
                    false,
                    "已停用云端密钥恢复与备份。".to_owned(),
                    false,
                );
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to disable recovery");
                self.ui
                    .set_recovery_dialog_state(false, "停用恢复失败，请稍后重试。".to_owned(), true);
            }
        }
    }

    pub(super) async fn cmd_fix_e2ee_backup(&self, recovery_key: String) {
        let Some(client) = &self.client else {
            return;
        };
        self.ui
            .set_recovery_dialog_state(true, "正在修复密钥备份...".to_owned(), false);
        match security::recover_and_fix_backup(client, &recovery_key).await {
            Ok(()) => {
                self.ui.set_recovery_dialog_state(
                    false,
                    "密钥备份已修复并恢复同步。".to_owned(),
                    false,
                );
                self.cmd_refresh_settings_info().await;
            }
            Err(err) => {
                warn!(?err, "failed to fix E2EE backup");
                self.ui.set_recovery_dialog_state(
                    false,
                    "修复备份失败，请确认恢复密钥正确。".to_owned(),
                    true,
                );
            }
        }
    }

    pub(super) async fn cmd_export_room_keys(&self, passphrase: String) {
        let Some(client) = &self.client else {
            return;
        };
        let dest = default_download_path("komirachat-room-keys.txt");
        match security::export_room_keys_to_file(client, dest.clone(), &passphrase).await {
            Ok(()) => {
                self.ui
                    .set_notice(format!("房间密钥已加密导出至 {}", dest.display()));
            }
            Err(err) => {
                warn!(?err, "failed to export room keys");
                self.ui.set_notice(format!("导出密钥失败：{err}"));
            }
        }
    }

    pub(super) async fn cmd_import_room_keys(&self, passphrase: String) {
        let Some(client) = &self.client else {
            return;
        };
        let picked = tokio::task::spawn_blocking(crate::matrix::engine::pick_local_file_via_system_dialog)
            .await
            .ok()
            .flatten();
        let Some(path_str) = picked else {
            return;
        };
        match security::import_room_keys_from_file(client, PathBuf::from(path_str), &passphrase)
            .await
        {
            Ok((imported, total)) => {
                self.ui
                    .set_notice(format!("成功导入 {imported}/{total} 条房间密钥，历史加密消息将自动解密。"));
            }
            Err(err) => {
                warn!(?err, "failed to import room keys");
                self.ui.set_notice("导入密钥失败，请检查文件格式与密码是否正确。");
            }
        }
    }

    /// 在活跃设备验证请求中生成二维码供对方扫码验证。
    pub(super) async fn cmd_start_qr_verification(&mut self) {
        let Some(req) = self
            .active_verification
            .as_ref()
            .and_then(|v| v.request.clone())
        else {
            return;
        };
        match req.generate_qr_code().await {
            Ok(Some(qr)) => {
                let flow_id = req.flow_id().to_owned();
                let qr_img = qr
                    .to_qr_code()
                    .ok()
                    .map(|c| render_qr_code_to_image(&c, 220));
                let watcher =
                    spawn_qr_watcher(flow_id.clone(), qr.clone(), self.verification_evt_tx.clone());
                if let Some(active) = &mut self.active_verification {
                    if let Some(prev) = active.qr_watcher.replace(watcher) {
                        prev.abort();
                    }
                    active.qr = Some(qr);
                    active.qr_image = qr_img;
                    active.qr_scanned = false;
                    active.stage = VerificationStage::Ready;
                    active.status_text =
                        "请使用对方设备扫描下方二维码，或点击「使用表情核对」。".to_owned();
                }
                self.sync_verification_ui();
            }
            Ok(None) => {
                self.ui.set_notice("当前验证会话暂不支持二维码方式，请使用表情核对。");
            }
            Err(err) => {
                warn!(?err, "failed to generate verification QR code");
                self.ui.set_notice("生成验证二维码失败，请改用表情核对。");
            }
        }
    }

    /// 确认对方已成功扫描我们的验证二维码。
    pub(super) async fn cmd_confirm_qr_verification(&mut self) {
        let Some(qr) = self
            .active_verification
            .as_ref()
            .and_then(|v| v.qr.clone())
        else {
            return;
        };
        if let Err(err) = qr.confirm().await {
            warn!(?err, "failed to confirm QR verification");
            if let Some(active) = &mut self.active_verification {
                active.error_text = "确认二维码验证失败，请重试。".to_owned();
            }
            self.sync_verification_ui();
        }
    }

    // ==================== 房间辅助订阅（敲门申请 + 成员身份安全变更） ====================

    pub(super) fn spawn_room_extra_watchers(&mut self, room: Room) {
        // 1. 订阅敲门入群申请
        let ui_knock = self.ui.clone();
        let knock_store: Arc<RwLock<HashMap<String, KnockRequest>>> =
            self.active_knock_requests.clone();
        let room_knock = room.clone();
        self.knock_task = Some(tokio::spawn(async move {
            let Ok((stream, _handle)) = room_knock.subscribe_to_knock_requests().await else {
                return;
            };
            let mut stream = std::pin::pin!(stream);
            while let Some(reqs) = stream.next().await {
                let mut map = HashMap::with_capacity(reqs.len());
                let mut snaps = Vec::with_capacity(reqs.len());
                for r in reqs {
                    let uid = r.member_info.user_id.to_string();
                    let display_name = r
                        .member_info
                        .display_name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| uid.clone());
                    let reason = r.member_info.reason.clone().unwrap_or_default();
                    snaps.push(KnockRequestSnapshot {
                        event_id: r.event_id.to_string(),
                        user_id: uid.clone(),
                        display_name,
                        reason,
                    });
                    map.insert(uid, r);
                }
                {
                    let mut guard = knock_store.write().await;
                    *guard = map;
                }
                ui_knock.set_knock_requests(snaps);
            }
        }));

        // 2. 订阅成员加密身份变更安全提醒
        let ui_id = self.ui.clone();
        self.identity_task = Some(tokio::spawn(async move {
            let Ok(stream) = room.subscribe_to_identity_status_changes().await else {
                return;
            };
            let mut stream = std::pin::pin!(stream);
            while let Some(changes) = stream.next().await {
                if let Some(first) = changes.first() {
                    info!(
                        user = %first.user_id,
                        state = ?first.changed_to,
                        "detected member E2EE identity status change"
                    );
                    ui_id.set_notice(format!(
                        "安全提醒：成员 {} 的加密身份状态发生了变更（{:?}），建议重新核验。",
                        first.user_id, first.changed_to
                    ));
                }
            }
        }));
    }

    pub(super) fn active_room(&self) -> Option<Room> {
        let client = self.client.as_ref()?;
        let room_id = self.active_room_id.as_ref()?;
        client.get_room(room_id)
    }

    pub(super) fn get_room_by_str(&self, room_id_str: &str) -> Option<Room> {
        let client = self.client.as_ref()?;
        let room_id = OwnedRoomId::try_from(room_id_str).ok()?;
        client.get_room(&room_id)
    }

    /// 供 `engine.rs` 复用：格式化密码登录错误。
    #[allow(dead_code)]
    pub(super) fn map_login_err(err: &matrix_sdk::Error) -> String {
        format_login_error(err)
    }
}

fn parse_timeline_item_id(txn_id_str: &str, event_id_str: &str) -> Option<TimelineEventItemId> {
    if !txn_id_str.trim().is_empty() {
        return Some(TimelineEventItemId::TransactionId(OwnedTransactionId::from(
            txn_id_str.trim(),
        )));
    }
    if let Ok(ev_id) = OwnedEventId::try_from(event_id_str.trim()) {
        return Some(TimelineEventItemId::EventId(ev_id));
    }
    None
}

pub fn current_device_display_name() -> String {
    let platform = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    format!("KomiraChat v{} ({platform})", env!("CARGO_PKG_VERSION"))
}
