use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use matrix_sdk::{
    Client, SessionChange,
    authentication::oauth::{
        ClientRegistrationData,
        qrcode::{GeneratedQrProgress, LoginProgress},
        registration::{ApplicationType, ClientMetadata, Localized, OAuthGrantType},
    },
    reqwest::Url,
    ruma::serde::Raw,
    utils::{
        UrlOrQuery,
        local_server::{LocalServerBuilder, LocalServerResponse},
    },
};
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::{
    bridge::{QrLoginUiSnapshot, UiBridge},
    config::{AppPaths, StoredSession},
    matrix::qr::encode_bytes_to_qr_image,
};

/// 跨平台打开系统默认浏览器访问指定 URL（用于 SSO、OAuth 2.0 回调登录与外部通话）。
pub fn open_url_in_browser(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(anyhow!("unsupported URL scheme"));
    }

    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open").arg(trimmed).status();

    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("cmd")
        .args(["/C", "start", "", trimmed])
        .status();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let status = std::process::Command::new("xdg-open").arg(trimmed).status();

    let status = status.context("failed to launch system browser")?;
    if !status.success() {
        return Err(anyhow!("system browser exited with non-zero status"));
    }
    Ok(())
}

/// 构造动态注册所需的 OAuth 2.0 Native 客户端元数据（遵循 MSC2966）。
pub fn build_oauth_registration_data(redirect_uri: Url) -> Result<ClientRegistrationData> {
    let client_uri = Url::parse("https://github.com/komirachat/komirachat")
        .context("failed to parse static client URI")?;
    let mut metadata = ClientMetadata::new(
        ApplicationType::Native,
        vec![OAuthGrantType::AuthorizationCode {
            redirect_uris: vec![redirect_uri],
        }],
        Localized::new(client_uri, []),
    );
    metadata.client_name = Some(Localized::new("KomiraChat".to_owned(), []));
    let raw = Raw::new(&metadata).context("failed to serialize OAuth client metadata")?;
    Ok(ClientRegistrationData::new(raw))
}

/// 使用 Matrix 原生 SSO 回调流（`sso-login` feature）完成浏览器登录。
pub async fn login_via_sso(client: &Client, device_name: &str) -> Result<()> {
    let _resp = client
        .matrix_auth()
        .login_sso(|sso_url| async move {
            info!("opening system browser for Matrix SSO login");
            if let Err(err) = open_url_in_browser(&sso_url) {
                warn!(?err, "failed to open browser automatically for SSO login");
            }
            Ok(())
        })
        .initial_device_display_name(device_name)
        .await
        .context("Matrix SSO login failed")?;
    Ok(())
}

/// 使用 Matrix 2.0 OAuth 2.0 / OIDC 授权码流 + 本地回调服务器完成登录。
pub async fn login_via_oauth(client: &Client) -> Result<()> {
    let (redirect_uri, server_handle) = LocalServerBuilder::new()
        .response(LocalServerResponse::Html(
            "<html><body style='font-family:sans-serif;text-align:center;padding:48px;'>\
             <h2>KomiraChat 登录授权已完成</h2>\
             <p>你可以关闭此浏览器标签页并返回 KomiraChat。</p>\
             </body></html>"
                .to_owned(),
        ))
        .spawn()
        .await
        .context("failed to spawn local OAuth callback server")?;

    let registration_data = build_oauth_registration_data(redirect_uri.clone())?;
    let auth_data = client
        .oauth()
        .login(redirect_uri, None, Some(registration_data), None)
        .build()
        .await
        .context("failed to build OAuth authorization URL")?;

    let login_url = auth_data.url.to_string();
    open_url_in_browser(&login_url).context("failed to open browser for OAuth login")?;

    let query = server_handle
        .await
        .ok_or_else(|| anyhow!("OAuth login callback was cancelled before completion"))?;

    client
        .oauth()
        .finish_login(UrlOrQuery::Query(query.0))
        .await
        .context("failed to complete OAuth token exchange")?;
    Ok(())
}

/// 启动 MSC4108 二维码免密登录（由当前桌面端生成二维码，已登录手机端扫码后在此输入手机显示的 2 位安全核对码）。
pub async fn login_via_generated_qr_code(
    client: &Client,
    ui: &UiBridge,
    check_code_slot: std::sync::Arc<
        tokio::sync::Mutex<Option<matrix_sdk::authentication::oauth::qrcode::CheckCodeSender>>,
    >,
) -> Result<()> {
    let redirect_uri = Url::parse("http://127.0.0.1/")
        .context("failed to parse fallback redirect URI for QR registration")?;
    let registration_data = build_oauth_registration_data(redirect_uri)?;

    let login = client
        .oauth()
        .login_with_qr_code(Some(&registration_data))
        .generate();

    let progress_stream = login.subscribe_to_progress();
    let ui_clone = ui.clone();
    let progress_task = tokio::spawn(async move {
        let mut progress_stream = std::pin::pin!(progress_stream);
        while let Some(progress) = progress_stream.next().await {
            match progress {
                LoginProgress::Starting => {
                    ui_clone.set_qr_login_state(QrLoginUiSnapshot {
                        visible: true,
                        busy: true,
                        status_text: "正在创建扫码登录会话...".to_owned(),
                        check_code: String::new(),
                        needs_check_code: false,
                        qr_image: None,
                        error_text: String::new(),
                    });
                }
                LoginProgress::EstablishingSecureChannel(qr_progress) => match qr_progress {
                    GeneratedQrProgress::QrReady(qr_data) => {
                        let bytes = qr_data.to_bytes();
                        let qr_img = encode_bytes_to_qr_image(&bytes, 240);
                        ui_clone.set_qr_login_state(QrLoginUiSnapshot {
                            visible: true,
                            busy: false,
                            status_text: "请使用已登录的手机端（如 Element X）扫描下方二维码："
                                .to_owned(),
                            check_code: String::new(),
                            needs_check_code: false,
                            qr_image: qr_img,
                            error_text: String::new(),
                        });
                    }
                    GeneratedQrProgress::QrScanned(sender) => {
                        *check_code_slot.lock().await = Some(sender);
                        ui_clone.set_qr_login_state(QrLoginUiSnapshot {
                            visible: true,
                            busy: false,
                            status_text: "手机已扫描二维码！请输入另一设备上显示的 2 位数字核对码："
                                .to_owned(),
                            check_code: String::new(),
                            needs_check_code: true,
                            qr_image: None,
                            error_text: String::new(),
                        });
                    }
                },
                LoginProgress::WaitingForToken { user_code } => {
                    ui_clone.set_qr_login_state(QrLoginUiSnapshot {
                        visible: true,
                        busy: true,
                        status_text: "核对码已提交，正在等待授权服务器签发登录令牌...".to_owned(),
                        check_code: user_code,
                        needs_check_code: false,
                        qr_image: None,
                        error_text: String::new(),
                    });
                }
                LoginProgress::SyncingSecrets => {
                    ui_clone.set_qr_login_state(QrLoginUiSnapshot {
                        visible: true,
                        busy: true,
                        status_text: "授权成功，正在安全同步端到端加密密钥...".to_owned(),
                        check_code: String::new(),
                        needs_check_code: false,
                        qr_image: None,
                        error_text: String::new(),
                    });
                }
                LoginProgress::Done => {
                    ui_clone.set_qr_login_state(QrLoginUiSnapshot {
                        visible: false,
                        busy: false,
                        status_text: "扫码登录成功！".to_owned(),
                        check_code: String::new(),
                        needs_check_code: false,
                        qr_image: None,
                        error_text: String::new(),
                    });
                    break;
                }
            }
        }
    });

    let res = login.await;
    progress_task.abort();
    res.map_err(|err| anyhow!("QR code login failed: {err}"))?;
    Ok(())
}

/// 监听 Token 自动刷新与失效事件，确保刷新后的最新 Access/Refresh Token 及时落盘。
pub fn spawn_session_change_watcher(
    client: Client,
    paths: AppPaths,
    ui: UiBridge,
) -> JoinHandle<()> {
    let mut rx = client.subscribe_to_session_changes();
    tokio::spawn(async move {
        while let Ok(change) = rx.recv().await {
            match change {
                SessionChange::TokensRefreshed => {
                    let homeserver = client.homeserver().to_string();
                    if let Some(auth_session) = client.session() {
                        let stored = StoredSession::from_auth_session(homeserver, auth_session);
                        if let Err(err) = paths.save_session_secure(&stored).await {
                            warn!(?err, "failed to persist refreshed session tokens");
                        } else {
                            info!("persisted refreshed Matrix/OAuth session tokens");
                        }
                    }
                }
                SessionChange::UnknownToken(info) => {
                    warn!(?info, "session access token is no longer valid");
                    ui.set_notice("登录凭证已过期或被吊销，请重新登录。");
                }
            }
        }
    })
}
