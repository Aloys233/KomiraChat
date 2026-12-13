use std::collections::HashMap;

use chrono::Utc;
use futures_util::StreamExt;
use matrix_sdk::{
    Client,
    encryption::verification::{
        CancelInfo, EmojiShortAuthString, QrVerification, QrVerificationState, SasState,
        SasVerification, Verification, VerificationRequest, VerificationRequestState,
    },
    event_handler::EventHandlerHandle,
    ruma::{
        MilliSecondsSinceUnixEpoch,
        events::{
            key::verification::{
                VerificationMethod, cancel::CancelCode,
                request::ToDeviceKeyVerificationRequestEvent,
                start::{OriginalSyncKeyVerificationStartEvent, ToDeviceKeyVerificationStartEvent},
            },
            room::message::{MessageType, OriginalSyncRoomMessageEvent},
        },
    },
};
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::{debug, info, warn};

use crate::{
    bridge::{DecodedImage, DeviceSnapshot, SasEmojiSnapshot, VerificationUiSnapshot},
    format::format_device_fingerprint,
    matrix::qr::render_qr_code_to_image,
};

/// 超过 10 分钟的历史验证请求直接忽略，避免同步历史房间消息时误弹出过期验证框。
const MAX_VERIFICATION_EVENT_AGE_MS: i64 = 10 * 60 * 1000;

/// 验证弹窗阶段码（与 Slint UI 的 `verification-stage` 严格一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationStage {
    Idle = 0,
    IncomingRequest = 1,
    WaitingForAccept = 2,
    Ready = 3,
    StartingSas = 4,
    ShowSas = 5,
    WaitingForConfirm = 6,
    Done = 7,
    Cancelled = 8,
}

/// 异步事件监听任务发回 `MatrixEngine` 主循环的内部验证事件。
#[derive(Debug)]
pub enum VerificationEvent {
    IncomingRequest(VerificationRequest),
    IncomingSas {
        flow_id: String,
        sas: SasVerification,
    },
    RequestStateChanged {
        flow_id: String,
        state: VerificationRequestState,
    },
    SasStateChanged {
        flow_id: String,
        state: SasState,
    },
    QrStateChanged {
        flow_id: String,
        state: QrVerificationState,
    },
}

/// 引擎中持有的当前活跃设备验证会话状态。
pub struct ActiveVerification {
    pub flow_id: String,
    pub request: Option<VerificationRequest>,
    pub sas: Option<SasVerification>,
    pub qr: Option<QrVerification>,
    pub qr_image: Option<DecodedImage>,
    pub qr_scanned: bool,
    pub is_self_verification: bool,
    pub we_started: bool,
    pub other_user_id: String,
    pub other_device_name: String,
    pub other_device_id: String,
    pub stage: VerificationStage,
    pub status_text: String,
    pub error_text: String,
    pub busy: bool,
    pub emojis: Vec<SasEmojiSnapshot>,
    pub decimals_text: String,
    pub show_dialog: bool,
    pub request_watcher: Option<JoinHandle<()>>,
    pub sas_watcher: Option<JoinHandle<()>>,
    pub qr_watcher: Option<JoinHandle<()>>,
    pub auto_sas_triggered: bool,
}

impl ActiveVerification {
    pub fn from_request(req: VerificationRequest, show_dialog: bool) -> Self {
        let flow_id = req.flow_id().to_owned();
        let is_self_verification = req.is_self_verification();
        let we_started = req.we_started();
        let other_user_id = req.other_user_id().to_string();
        let (stage, status_text, other_device_name, other_device_id) = match req.state() {
            VerificationRequestState::Created { .. } => (
                VerificationStage::WaitingForAccept,
                if is_self_verification {
                    "已发送验证请求，请在其他已登录设备上确认。".to_owned()
                } else {
                    format!("已向 {other_user_id} 发送验证请求，等待对方确认...")
                },
                String::new(),
                String::new(),
            ),
            VerificationRequestState::Requested {
                other_device_data, ..
            } => {
                let dname = other_device_data
                    .display_name()
                    .unwrap_or(other_device_data.device_id().as_str())
                    .to_owned();
                let did = other_device_data.device_id().to_string();
                let msg = if is_self_verification {
                    format!("设备「{dname}」请求验证当前设备。")
                } else {
                    format!("{other_user_id}（{dname}）请求验证你的身份。")
                };
                (VerificationStage::IncomingRequest, msg, dname, did)
            }
            VerificationRequestState::Ready {
                other_device_data, ..
            } => {
                let dname = other_device_data
                    .display_name()
                    .unwrap_or(other_device_data.device_id().as_str())
                    .to_owned();
                let did = other_device_data.device_id().to_string();
                (
                    VerificationStage::Ready,
                    "设备已就绪，点击「开始核对」继续。".to_owned(),
                    dname,
                    did,
                )
            }
            VerificationRequestState::Transitioned { .. } => (
                VerificationStage::StartingSas,
                "正在准备核对...".to_owned(),
                String::new(),
                String::new(),
            ),
            VerificationRequestState::Done => (
                VerificationStage::Done,
                "验证已完成。".to_owned(),
                String::new(),
                String::new(),
            ),
            VerificationRequestState::Cancelled(info) => (
                VerificationStage::Cancelled,
                format_cancel_info(&info),
                String::new(),
                String::new(),
            ),
        };

        Self {
            flow_id,
            request: Some(req),
            sas: None,
            qr: None,
            qr_image: None,
            qr_scanned: false,
            is_self_verification,
            we_started,
            other_user_id,
            other_device_name,
            other_device_id,
            stage,
            status_text,
            error_text: String::new(),
            busy: false,
            emojis: Vec::new(),
            decimals_text: String::new(),
            show_dialog,
            request_watcher: None,
            sas_watcher: None,
            qr_watcher: None,
            auto_sas_triggered: false,
        }
    }

    pub fn from_sas(flow_id: String, sas: SasVerification, show_dialog: bool) -> Self {
        let is_self_verification = sas.is_self_verification();
        let we_started = sas.we_started();
        let other_user_id = sas.other_user_id().to_string();
        let dev = sas.other_device();
        let other_device_id = dev.device_id().to_string();
        let other_device_name = dev
            .display_name()
            .unwrap_or(dev.device_id().as_str())
            .to_owned();

        let mut active = Self {
            flow_id,
            request: None,
            sas: Some(sas.clone()),
            qr: None,
            qr_image: None,
            qr_scanned: false,
            is_self_verification,
            we_started,
            other_user_id,
            other_device_name,
            other_device_id,
            stage: VerificationStage::StartingSas,
            status_text: "正在准备核对...".to_owned(),
            error_text: String::new(),
            busy: false,
            emojis: Vec::new(),
            decimals_text: String::new(),
            show_dialog,
            request_watcher: None,
            sas_watcher: None,
            qr_watcher: None,
            auto_sas_triggered: true,
        };
        active.apply_sas_state(sas.state());
        active
    }

    pub fn apply_qr_state(&mut self, state: QrVerificationState) {
        self.busy = false;
        match state {
            QrVerificationState::Started => {
                if let Some(qr) = &self.qr
                    && self.qr_image.is_none()
                    && let Ok(code) = qr.to_qr_code()
                {
                    self.qr_image = Some(render_qr_code_to_image(&code, 220));
                }
                self.qr_scanned = false;
                self.status_text = "用对方设备扫描下方二维码，或点击「使用表情核对」切换。".to_owned();
            }
            QrVerificationState::Scanned => {
                self.qr_scanned = true;
                self.status_text = "对方设备已扫描二维码，如对方显示已匹配请点击「确认扫码一致」。".to_owned();
            }
            QrVerificationState::Confirmed | QrVerificationState::Reciprocated => {
                self.status_text = "已确认扫码结果，等待对方完成最终签名...".to_owned();
            }
            QrVerificationState::Done { .. } => {
                self.stage = VerificationStage::Done;
                self.qr_scanned = false;
                self.status_text = if self.is_self_verification {
                    "二维码验证完成，当前设备已受信任。".to_owned()
                } else {
                    format!("二维码验证完成，已信任用户 {}。", self.other_user_id)
                };
            }
            QrVerificationState::Cancelled(info) => {
                self.stage = VerificationStage::Cancelled;
                self.qr_scanned = false;
                self.status_text = format_cancel_info(&info);
            }
        }
    }

    pub fn apply_sas_state(&mut self, state: SasState) {
        self.busy = false;
        if let Some(sas) = &self.sas {
            let dev = sas.other_device();
            if self.other_device_id.is_empty() {
                self.other_device_id = dev.device_id().to_string();
            }
            if self.other_device_name.is_empty() {
                self.other_device_name = dev
                    .display_name()
                    .unwrap_or(dev.device_id().as_str())
                    .to_owned();
            }
        }

        match state {
            SasState::Created { .. } | SasState::Started { .. } | SasState::Accepted { .. } => {
                self.stage = VerificationStage::StartingSas;
                self.status_text = "正在生成核对信息...".to_owned();
            }
            SasState::KeysExchanged { emojis, decimals } => {
                self.stage = VerificationStage::ShowSas;
                self.emojis = emojis.map(map_sas_emojis).unwrap_or_default();
                self.decimals_text = format_sas_decimals(decimals);
                self.status_text = if self.emojis.is_empty() {
                    "请确认以下数字与对方设备一致：".to_owned()
                } else {
                    "请确认以下表情或数字与对方设备一致：".to_owned()
                };
            }
            SasState::Confirmed => {
                self.stage = VerificationStage::WaitingForConfirm;
                self.status_text = "已确认，等待对方完成确认...".to_owned();
            }
            SasState::Done { .. } => {
                self.stage = VerificationStage::Done;
                self.status_text = if self.is_self_verification {
                    "验证完成，当前设备已受信任。".to_owned()
                } else {
                    format!("验证完成，已信任用户 {}。", self.other_user_id)
                };
            }
            SasState::Cancelled(info) => {
                self.stage = VerificationStage::Cancelled;
                self.status_text = format_cancel_info(&info);
            }
        }
    }

    pub fn to_ui_snapshot(&self) -> VerificationUiSnapshot {
        VerificationUiSnapshot {
            active: self.stage != VerificationStage::Idle,
            show_dialog: self.show_dialog,
            stage: self.stage as i32,
            is_self_verification: self.is_self_verification,
            other_user_id: self.other_user_id.clone(),
            other_device_name: self.other_device_name.clone(),
            other_device_id: self.other_device_id.clone(),
            flow_id: self.flow_id.clone(),
            status_text: self.status_text.clone(),
            error_text: self.error_text.clone(),
            busy: self.busy,
            emojis: self.emojis.clone(),
            decimals_text: self.decimals_text.clone(),
            qr_image: self.qr_image.clone(),
            qr_scanned: self.qr_scanned,
        }
    }

    pub fn abort_watchers(&mut self) {
        if let Some(handle) = self.request_watcher.take() {
            handle.abort();
        }
        if let Some(handle) = self.sas_watcher.take() {
            handle.abort();
        }
        if let Some(handle) = self.qr_watcher.take() {
            handle.abort();
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self.stage,
            VerificationStage::Idle | VerificationStage::Done | VerificationStage::Cancelled
        )
    }
}

impl Drop for ActiveVerification {
    fn drop(&mut self) {
        self.abort_watchers();
    }
}

/// 在已登录的 Matrix Client 上注册全套验证事件监听（to-device + 房间内验证请求与直接 SAS）。
pub fn register_verification_handlers(
    client: &Client,
    evt_tx: mpsc::UnboundedSender<VerificationEvent>,
) -> Vec<EventHandlerHandle> {
    let mut handles = Vec::with_capacity(4);

    // 1. To-Device 验证请求（跨设备自验证的核心入口）
    {
        let tx = evt_tx.clone();
        let h = client.add_event_handler(
            move |ev: ToDeviceKeyVerificationRequestEvent, client: Client| {
                let tx = tx.clone();
                async move {
                    if !is_event_recent(ev.content.timestamp) {
                        debug!(
                            flow_id = %ev.content.transaction_id,
                            "ignoring stale to-device verification request"
                        );
                        return;
                    }
                    if client.user_id().is_some_and(|u| u == ev.sender)
                        && client
                            .device_id()
                            .is_some_and(|d| d == ev.content.from_device)
                    {
                        return;
                    }
                    if let Some(req) = client
                        .encryption()
                        .get_verification_request(&ev.sender, &ev.content.transaction_id)
                        .await
                        && !req.is_done()
                        && !req.is_cancelled()
                        && !req.is_passive()
                    {
                        info!(
                            sender = %ev.sender,
                            flow_id = %req.flow_id(),
                            "received to-device verification request"
                        );
                        let _ = tx.send(VerificationEvent::IncomingRequest(req));
                    }
                }
            },
        );
        handles.push(h);
    }

    // 2. To-Device 直接发起的 SAS 验证（兼容不先发 request 的旧客户端）
    {
        let tx = evt_tx.clone();
        let h = client.add_event_handler(
            move |ev: ToDeviceKeyVerificationStartEvent, client: Client| {
                let tx = tx.clone();
                async move {
                    if client.user_id().is_some_and(|u| u == ev.sender)
                        && client
                            .device_id()
                            .is_some_and(|d| d == ev.content.from_device)
                    {
                        return;
                    }
                    let flow_id = ev.content.transaction_id.as_str();
                    if let Some(Verification::SasV1(sas)) =
                        client.encryption().get_verification(&ev.sender, flow_id).await
                        && !sas.is_done()
                        && !sas.is_cancelled()
                    {
                        let _ = tx.send(VerificationEvent::IncomingSas {
                            flow_id: flow_id.to_owned(),
                            sas,
                        });
                    }
                }
            },
        );
        handles.push(h);
    }

    // 3. 房间内验证请求（与其他用户在 DM 房间发起的验证）
    {
        let tx = evt_tx.clone();
        let h = client.add_event_handler(
            move |ev: OriginalSyncRoomMessageEvent, client: Client| {
                let tx = tx.clone();
                async move {
                    let MessageType::VerificationRequest(ref content) = ev.content.msgtype else {
                        return;
                    };
                    if !is_event_recent(ev.origin_server_ts) {
                        return;
                    }
                    let Some(own_uid) = client.user_id() else {
                        return;
                    };
                    // 仅响应发给自己的房间内验证请求，忽略群聊中他人之间的请求及本机发出的回显
                    if content.to != own_uid {
                        return;
                    }
                    if ev.sender == own_uid
                        && client.device_id().is_some_and(|d| d == content.from_device)
                    {
                        return;
                    }

                    if let Some(req) = client
                        .encryption()
                        .get_verification_request(&ev.sender, &ev.event_id)
                        .await
                        && !req.is_done()
                        && !req.is_cancelled()
                        && !req.is_passive()
                    {
                        info!(
                            sender = %ev.sender,
                            flow_id = %req.flow_id(),
                            "received in-room verification request"
                        );
                        let _ = tx.send(VerificationEvent::IncomingRequest(req));
                    }
                }
            },
        );
        handles.push(h);
    }

    // 4. 房间内直接 SAS start 事件
    {
        let tx = evt_tx;
        let h = client.add_event_handler(
            move |ev: OriginalSyncKeyVerificationStartEvent, client: Client| {
                let tx = tx.clone();
                async move {
                    if !is_event_recent(ev.origin_server_ts) {
                        return;
                    }
                    if client.user_id().is_some_and(|u| u == ev.sender)
                        && client
                            .device_id()
                            .is_some_and(|d| d == ev.content.from_device)
                    {
                        return;
                    }
                    let flow_id = ev.content.relates_to.event_id.as_str();
                    if let Some(Verification::SasV1(sas)) =
                        client.encryption().get_verification(&ev.sender, flow_id).await
                        && !sas.is_done()
                        && !sas.is_cancelled()
                    {
                        let _ = tx.send(VerificationEvent::IncomingSas {
                            flow_id: flow_id.to_owned(),
                            sas,
                        });
                    }
                }
            },
        );
        handles.push(h);
    }

    handles
}

/// 启动后台流，持续订阅 `VerificationRequest` 状态变化并推送给引擎。
pub fn spawn_request_watcher(
    request: VerificationRequest,
    evt_tx: mpsc::UnboundedSender<VerificationEvent>,
) -> JoinHandle<()> {
    let flow_id = request.flow_id().to_owned();
    tokio::spawn(async move {
        let mut stream = std::pin::pin!(request.changes());
        while let Some(state) = stream.next().await {
            let is_terminal = matches!(
                state,
                VerificationRequestState::Done | VerificationRequestState::Cancelled(_)
            );
            if evt_tx
                .send(VerificationEvent::RequestStateChanged {
                    flow_id: flow_id.clone(),
                    state,
                })
                .is_err()
            {
                break;
            }
            if is_terminal {
                break;
            }
        }
    })
}

/// 启动后台流，持续订阅 `SasVerification` 状态变化并推送给引擎。
pub fn spawn_sas_watcher(
    flow_id: String,
    sas: SasVerification,
    evt_tx: mpsc::UnboundedSender<VerificationEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = std::pin::pin!(sas.changes());
        while let Some(state) = stream.next().await {
            let is_terminal = matches!(state, SasState::Done { .. } | SasState::Cancelled(_));
            if evt_tx
                .send(VerificationEvent::SasStateChanged {
                    flow_id: flow_id.clone(),
                    state,
                })
                .is_err()
            {
                break;
            }
            if is_terminal {
                break;
            }
        }
    })
}

/// 拉取当前账号的已登录设备列表，合并服务器设备名与本地 E2EE 信任状态。
pub async fn build_own_device_snapshots(client: &Client) -> Vec<DeviceSnapshot> {
    let Some(own_uid) = client.user_id().map(ToOwned::to_owned) else {
        return Vec::new();
    };
    let own_device_id = client.device_id().map(ToString::to_string).unwrap_or_default();

    // 从服务器拉取最新设备列表（包含 display_name 及未支持 E2EE 的会话）
    let mut server_names: HashMap<String, String> = HashMap::new();
    match client.devices().await {
        Ok(resp) => {
            for dev in resp.devices {
                let id = dev.device_id.to_string();
                let name = dev
                    .display_name
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| id.clone());
                server_names.insert(id, name);
            }
        }
        Err(err) => {
            warn!(?err, "failed to fetch server device list, using local crypto devices only");
        }
    }

    let mut snapshots = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    if let Ok(crypto_devices) = client.encryption().get_user_devices(&own_uid).await {
        for dev in crypto_devices.devices() {
            if dev.is_deleted() {
                continue;
            }
            let id = dev.device_id().to_string();
            seen_ids.insert(id.clone());
            let is_current = id == own_device_id;
            let is_verified = dev.is_verified();
            let display_name = server_names
                .get(&id)
                .cloned()
                .or_else(|| {
                    dev.display_name()
                        .filter(|s| !s.trim().is_empty())
                        .map(ToOwned::to_owned)
                })
                .unwrap_or_else(|| id.clone());
            let fingerprint = dev
                .ed25519_key()
                .map(|k| format_device_fingerprint(&k.to_base64()))
                .unwrap_or_else(|| "无安全码".to_owned());
            let status_label = match (is_current, is_verified) {
                (true, true) => "当前设备 · 已验证".to_owned(),
                (true, false) => "当前设备 · 未验证".to_owned(),
                (false, true) => "已验证".to_owned(),
                (false, false) => "未验证".to_owned(),
            };
            snapshots.push(DeviceSnapshot {
                device_id: id,
                display_name,
                fingerprint,
                is_current,
                is_verified,
                has_e2ee_keys: true,
                status_label,
            });
        }
    }

    // 补充服务器上存在但尚无 E2EE 设备密钥的旧会话
    for (id, display_name) in server_names {
        if seen_ids.contains(&id) {
            continue;
        }
        let is_current = id == own_device_id;
        snapshots.push(DeviceSnapshot {
            device_id: id,
            display_name,
            fingerprint: "未开启加密".to_owned(),
            is_current,
            is_verified: false,
            has_e2ee_keys: false,
            status_label: if is_current {
                "当前设备 · 未加密".to_owned()
            } else {
                "不支持加密".to_owned()
            },
        });
    }

    snapshots.sort_by(|a, b| {
        b.is_current
            .cmp(&a.is_current)
            .then_with(|| b.has_e2ee_keys.cmp(&a.has_e2ee_keys))
            .then_with(|| a.is_verified.cmp(&b.is_verified))
            .then_with(|| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()))
    });
    snapshots
}

/// 启动后台流，持续订阅 `QrVerification` 状态变化并推送给引擎。
pub fn spawn_qr_watcher(
    flow_id: String,
    qr: QrVerification,
    evt_tx: mpsc::UnboundedSender<VerificationEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = std::pin::pin!(qr.changes());
        while let Some(state) = stream.next().await {
            let is_terminal = matches!(
                state,
                QrVerificationState::Done { .. } | QrVerificationState::Cancelled(_)
            );
            if evt_tx
                .send(VerificationEvent::QrStateChanged {
                    flow_id: flow_id.clone(),
                    state,
                })
                .is_err()
            {
                break;
            }
            if is_terminal {
                break;
            }
        }
    })
}

/// 返回本客户端支持的交互验证方式（SAS 表情/数字校验 + 展示二维码供对方扫描）。
pub fn supported_verification_methods() -> Vec<VerificationMethod> {
    vec![
        VerificationMethod::SasV1,
        VerificationMethod::QrCodeShowV1,
        VerificationMethod::ReciprocateV1,
    ]
}

pub fn map_sas_emojis(sas_emojis: EmojiShortAuthString) -> Vec<SasEmojiSnapshot> {
    sas_emojis
        .indices
        .into_iter()
        .zip(sas_emojis.emojis)
        .map(|(idx, emoji)| SasEmojiSnapshot {
            symbol: emoji.symbol.to_owned(),
            name_zh: translate_sas_emoji_index(idx).to_owned(),
            name_en: emoji.description.to_owned(),
        })
        .collect()
}

pub fn format_sas_decimals(decimals: (u16, u16, u16)) -> String {
    format!("{:04}  ·  {:04}  ·  {:04}", decimals.0, decimals.1, decimals.2)
}

pub fn format_cancel_info(info: &CancelInfo) -> String {
    match info.cancel_code() {
        CancelCode::Accepted => "该请求已在其他设备上处理。".to_owned(),
        CancelCode::MismatchedSas => "核对内容不一致，验证已取消。".to_owned(),
        CancelCode::KeyMismatch => "设备信息不匹配，验证已取消。".to_owned(),
        CancelCode::MismatchedCommitment => "安全校验未通过，验证已取消。".to_owned(),
        CancelCode::Timeout => "验证已超时，请重新发起。".to_owned(),
        CancelCode::User => {
            if info.cancelled_by_us() {
                "已取消验证。".to_owned()
            } else {
                "对方已取消验证。".to_owned()
            }
        }
        CancelCode::UnknownMethod => "对方设备不支持当前验证方式。".to_owned(),
        CancelCode::InvalidMessage | CancelCode::UnexpectedMessage => {
            "验证过程出现异常，已取消。".to_owned()
        }
        CancelCode::UserMismatch => "验证对象不匹配，已取消。".to_owned(),
        CancelCode::UnknownTransaction => "验证请求已失效。".to_owned(),
        _ => "验证已取消。".to_owned(),
    }
}

fn is_event_recent(ts: MilliSecondsSinceUnixEpoch) -> bool {
    let now_ms = Utc::now().timestamp_millis();
    let event_ms = i64::from(ts.get());
    is_timestamp_within_window(now_ms, event_ms, MAX_VERIFICATION_EVENT_AGE_MS)
}

fn is_timestamp_within_window(now_ms: i64, event_ms: i64, max_age_ms: i64) -> bool {
    let diff = now_ms.saturating_sub(event_ms);
    diff <= max_age_ms && diff >= -5 * 60 * 1000
}

/// Matrix 规范（SAS Method Emoji）固定 64 项 Emoji 的中文对照名称。
pub fn translate_sas_emoji_index(index: u8) -> &'static str {
    const TABLE: [&str; 64] = [
        "狗",       // 0: Dog
        "猫",       // 1: Cat
        "狮子",     // 2: Lion
        "马",       // 3: Horse
        "独角兽",   // 4: Unicorn
        "猪",       // 5: Pig
        "大象",     // 6: Elephant
        "兔子",     // 7: Rabbit
        "熊猫",     // 8: Panda
        "公鸡",     // 9: Rooster
        "企鹅",     // 10: Penguin
        "乌龟",     // 11: Turtle
        "鱼",       // 12: Fish
        "章鱼",     // 13: Octopus
        "蝴蝶",     // 14: Butterfly
        "花朵",     // 15: Flower
        "树",       // 16: Tree
        "仙人掌",   // 17: Cactus
        "蘑菇",     // 18: Mushroom
        "地球",     // 19: Globe
        "月亮",     // 20: Moon
        "云朵",     // 21: Cloud
        "火焰",     // 22: Fire
        "香蕉",     // 23: Banana
        "苹果",     // 24: Apple
        "草莓",     // 25: Strawberry
        "玉米",     // 26: Corn
        "披萨",     // 27: Pizza
        "蛋糕",     // 28: Cake
        "爱心",     // 29: Heart
        "笑脸",     // 30: Smiley
        "机器人",   // 31: Robot
        "帽子",     // 32: Hat
        "眼镜",     // 33: Glasses
        "扳手",     // 34: Spanner
        "圣诞老人", // 35: Santa
        "点赞",     // 36: Thumbs Up
        "雨伞",     // 37: Umbrella
        "沙漏",     // 38: Hourglass
        "闹钟",     // 39: Clock
        "礼物",     // 40: Gift
        "灯泡",     // 41: Light Bulb
        "书本",     // 42: Book
        "铅笔",     // 43: Pencil
        "回形针",   // 44: Paperclip
        "剪刀",     // 45: Scissors
        "锁",       // 46: Lock
        "钥匙",     // 47: Key
        "锤子",     // 48: Hammer
        "电话",     // 49: Telephone
        "旗帜",     // 50: Flag
        "火车",     // 51: Train
        "自行车",   // 52: Bicycle
        "飞机",     // 53: Aeroplane
        "火箭",     // 54: Rocket
        "奖杯",     // 55: Trophy
        "足球",     // 56: Ball
        "吉他",     // 57: Guitar
        "喇叭",     // 58: Trumpet
        "铃铛",     // 59: Bell
        "船锚",     // 60: Anchor
        "耳机",     // 61: Headphones
        "文件夹",   // 62: Folder
        "图钉",     // 63: Pin
    ];
    TABLE.get(usize::from(index)).copied().unwrap_or("未知")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sas_emoji_table_covers_all_64_indices() {
        for idx in 0..64u8 {
            let name = translate_sas_emoji_index(idx);
            assert!(!name.is_empty());
            assert_ne!(name, "未知");
        }
        assert_eq!(translate_sas_emoji_index(0), "狗");
        assert_eq!(translate_sas_emoji_index(63), "图钉");
        assert_eq!(translate_sas_emoji_index(64), "未知");
    }

    #[test]
    fn format_decimals_pads_to_four_digits() {
        assert_eq!(format_sas_decimals((42, 1234, 9999)), "0042  ·  1234  ·  9999");
    }

    #[test]
    fn timestamp_window_filters_stale_events() {
        let now = 1_700_000_000_000i64;
        assert!(is_timestamp_within_window(now, now - 60_000, MAX_VERIFICATION_EVENT_AGE_MS));
        assert!(!is_timestamp_within_window(
            now,
            now - MAX_VERIFICATION_EVENT_AGE_MS - 1,
            MAX_VERIFICATION_EVENT_AGE_MS
        ));
        assert!(is_timestamp_within_window(now, now + 60_000, MAX_VERIFICATION_EVENT_AGE_MS));
        assert!(!is_timestamp_within_window(
            now,
            now + 6 * 60 * 1000,
            MAX_VERIFICATION_EVENT_AGE_MS
        ));
    }
}
