//! Rust-owned HTTP + WebSocket transport speaking `anvil-protocol` `/v1/*` directly.
//!
//! Uses `reqwest` (`rustls-tls`) and `tokio-tungstenite` (`rustls-tls-webpki-roots`) so
//! both Android and iOS share 100% pure-Rust networking with zero OpenSSL or Swift URLSession glue.

use std::time::Duration;

use anvil_protocol::{
    ApnsStatusDto, ChatTimelinePage, ClaimedDeviceTokenDto, ClientIdentity, ClientRequest,
    ClientRequestFrame, ClientResponsePayload, ClientSurface, ClusterStatus, DaemonHealthDto,
    DaemonWireFrame, DevicePushRegistrationDto, EventCursor, ExecutionInboxDto, PROTOCOL_VERSION,
    PendingReplyItem, SubscriptionTopic, WireErrorCode,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

use crate::types::{MobileClientError, MobileCredentials};

pub type ChatWsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Deserialize)]
struct PendingListResp {
    #[serde(default)]
    items: Vec<PendingReplyItem>,
}

pub fn build_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

pub fn normalize_base_url(raw: &str) -> Result<String, MobileClientError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(MobileClientError::InvalidInput {
            message: "daemon URL cannot be empty".to_string(),
        });
    }
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(MobileClientError::InvalidInput {
            message: "daemon URL must start with http:// or https://".to_string(),
        });
    }
    Ok(trimmed.to_string())
}

pub use anvil_client::to_ws_base_url;

pub async fn pair_with_code_http(
    http: &reqwest::Client,
    base_url: &str,
    code: &str,
    device_label: &str,
) -> Result<MobileCredentials, MobileClientError> {
    let base = normalize_base_url(base_url)?;
    let trimmed_code = code.trim().to_ascii_uppercase();
    if trimmed_code.is_empty() {
        return Err(MobileClientError::InvalidInput {
            message: "pairing code cannot be empty".to_string(),
        });
    }
    let label = if device_label.trim().is_empty() {
        "iPhone".to_string()
    } else {
        device_label.trim().to_string()
    };

    let url = format!("{base}/v1/pair/claim");
    let resp = http
        .post(&url)
        .json(&serde_json::json!({
            "code": trimmed_code,
            "label": label,
            "surface": ClientSurface::Mobile,
        }))
        .send()
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("failed contacting {url}: {e}"),
        })?;

    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        let body = resp.text().await.unwrap_or_default();
        return Err(MobileClientError::Unauthorized {
            message: extract_error_text(&body, "pairing code rejected or expired"),
        });
    }
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(MobileClientError::Network {
            message: extract_error_text(&body, &format!("pairing failed with HTTP {status}")),
        });
    }

    let claimed: ClaimedDeviceTokenDto = resp.json().await.map_err(|e| {
        MobileClientError::Protocol {
            message: format!("invalid pairing response: {e}"),
        }
    })?;

    Ok(MobileCredentials {
        base_url: base,
        bearer_token: claimed.token,
        device_id: claimed.device.device_id,
        device_label: claimed.device.label,
    })
}

pub async fn fetch_health(
    http: &reqwest::Client,
    base_url: &str,
) -> Result<DaemonHealthDto, MobileClientError> {
    let url = format!("{base_url}/v1/health");
    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("GET /v1/health failed: {e}"),
        })?;
    if !resp.status().is_success() {
        return Err(MobileClientError::Network {
            message: format!("GET /v1/health returned HTTP {}", resp.status()),
        });
    }
    resp.json::<DaemonHealthDto>()
        .await
        .map_err(|e| MobileClientError::Protocol {
            message: format!("invalid /v1/health JSON: {e}"),
        })
}

pub async fn fetch_cluster(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<ClusterStatus, MobileClientError> {
    let url = format!("{base_url}/v1/cluster");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("GET /v1/cluster failed: {e}"),
        })?;
    check_auth_status(resp.status(), "/v1/cluster")?;
    resp.json::<ClusterStatus>()
        .await
        .map_err(|e| MobileClientError::Protocol {
            message: format!("invalid /v1/cluster JSON: {e}"),
        })
}

pub async fn fetch_timeline(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    destination: &str,
    before_seq: Option<u64>,
    limit: usize,
) -> Result<ChatTimelinePage, MobileClientError> {
    let mut url = format!("{base_url}/v1/chat/timeline?destination={destination}&limit={limit}");
    if let Some(before) = before_seq {
        url.push_str(&format!("&before_seq={before}"));
    }
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("GET /v1/chat/timeline failed: {e}"),
        })?;
    check_auth_status(resp.status(), "/v1/chat/timeline")?;
    resp.json::<ChatTimelinePage>()
        .await
        .map_err(|e| MobileClientError::Protocol {
            message: format!("invalid /v1/chat/timeline JSON: {e}"),
        })
}

pub async fn fetch_pending(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    destination: &str,
) -> Result<Vec<PendingReplyItem>, MobileClientError> {
    let url = format!("{base_url}/v1/chat/pending?destination={destination}");
    let resp = apply_bearer(http.get(&url), token)
        .send()
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("GET /v1/chat/pending failed: {e}"),
        })?;
    check_auth_status(resp.status(), "/v1/chat/pending")?;
    let parsed: PendingListResp = resp.json().await.map_err(|e| MobileClientError::Protocol {
        message: format!("invalid /v1/chat/pending JSON: {e}"),
    })?;
    Ok(parsed.items)
}

pub async fn fetch_execution_inbox(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<ExecutionInboxDto, MobileClientError> {
    match rpc_call(http, base_url, token, ClientRequest::GetExecutionInbox, None).await? {
        DaemonWireFrame::Response {
            ok: true,
            payload: Some(ClientResponsePayload::ExecutionInbox(inbox)),
            ..
        } => Ok(inbox),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => Err(MobileClientError::Protocol {
            message: err.message,
        }),
        other => Err(MobileClientError::Protocol {
            message: format!("unexpected GetExecutionInbox reply: {other:?}"),
        }),
    }
}

pub async fn fetch_push_status(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<(ApnsStatusDto, Option<DevicePushRegistrationDto>), MobileClientError> {
    match rpc_call(http, base_url, token, ClientRequest::GetPushStatus, None).await? {
        DaemonWireFrame::Response {
            ok: true,
            payload:
                Some(ClientResponsePayload::PushStatus {
                    apns,
                    current_device,
                }),
            ..
        } => Ok((apns, current_device)),
        DaemonWireFrame::Response {
            error: Some(err), ..
        } => Err(MobileClientError::Protocol {
            message: err.message,
        }),
        other => Err(MobileClientError::Protocol {
            message: format!("unexpected GetPushStatus reply: {other:?}"),
        }),
    }
}

pub async fn rpc_call(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    request: ClientRequest,
    idempotency_key: Option<String>,
) -> Result<DaemonWireFrame, MobileClientError> {
    let url = format!("{base_url}/v1/rpc");
    let frame = ClientRequestFrame {
        request_id: format!("mob-{}", &Uuid::new_v4().simple().to_string()[..12]),
        idempotency_key,
        request,
    };
    let req_timeout = anvil_client::request_http_timeout(&frame.request);
    let effective_timeout = req_timeout.unwrap_or(Duration::from_secs(20));
    let mut req = apply_bearer(http.post(&url), token).json(&frame);
    if let Some(timeout) = req_timeout {
        req = req.timeout(timeout);
    }
    let resp = req.send().await.map_err(|e| MobileClientError::Network {
        message: format!(
            "POST /v1/rpc failed: {}",
            anvil_client::format_http_error(&e, Some(effective_timeout))
        ),
    })?;
    check_auth_status(resp.status(), "/v1/rpc")?;
    resp.json::<DaemonWireFrame>()
        .await
        .map_err(|e| MobileClientError::Protocol {
            message: format!("invalid /v1/rpc JSON: {e}"),
        })
}

pub async fn connect_ws_chat_stream(
    base_url: &str,
    token: &str,
    device_label: Option<&str>,
    destination: &str,
    since: EventCursor,
) -> Result<ChatWsStream, MobileClientError> {
    let ws_base = to_ws_base_url(base_url);
    let ws_url = if token.trim().is_empty() {
        format!("{ws_base}/v1/ws")
    } else {
        format!("{ws_base}/v1/ws?token={}", token.trim())
    };

    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("WebSocket connect failed: {e}"),
        })?;

    let hello = ClientRequestFrame {
        request_id: "hello-1".to_string(),
        idempotency_key: None,
        request: ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: ClientIdentity {
                client_id: format!("mob-{}", &Uuid::new_v4().simple().to_string()[..10]),
                surface: ClientSurface::Mobile,
                label: device_label.map(ToString::to_string),
            },
            token: if token.trim().is_empty() {
                None
            } else {
                Some(token.trim().to_string())
            },
        },
    };
    let hello_json = serde_json::to_string(&hello).map_err(|e| MobileClientError::Protocol {
        message: e.to_string(),
    })?;
    ws_stream
        .send(WsMessage::Text(hello_json.into()))
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("WS Hello send failed: {e}"),
        })?;

    match ws_stream.next().await {
        Some(Ok(WsMessage::Text(raw))) => {
            let parsed: DaemonWireFrame =
                serde_json::from_str(&raw).map_err(|e| MobileClientError::Protocol {
                    message: format!("invalid HelloAck frame: {e}"),
                })?;
            match parsed {
                DaemonWireFrame::HelloAck { .. } => {}
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(err),
                    ..
                } if err.code == WireErrorCode::Unauthorized => {
                    return Err(MobileClientError::Unauthorized {
                        message: err.message,
                    });
                }
                DaemonWireFrame::Response {
                    ok: false,
                    error: Some(err),
                    ..
                } => {
                    return Err(MobileClientError::Protocol {
                        message: err.message,
                    });
                }
                other => {
                    return Err(MobileClientError::Protocol {
                        message: format!("unexpected WS handshake frame: {other:?}"),
                    });
                }
            }
        }
        Some(Ok(WsMessage::Close(_))) | None => {
            return Err(MobileClientError::Network {
                message: "daemon closed WebSocket during handshake".to_string(),
            });
        }
        Some(Err(e)) => {
            return Err(MobileClientError::Network {
                message: format!("WS handshake read failed: {e}"),
            });
        }
        _ => {}
    }

    let sub = ClientRequestFrame {
        request_id: "sub-1".to_string(),
        idempotency_key: None,
        request: ClientRequest::Subscribe {
            topics: vec![
                SubscriptionTopic::Chat,
                SubscriptionTopic::Projects,
                SubscriptionTopic::Cluster,
            ],
            since: Some(since),
            destination: Some(destination.to_string()),
        },
    };
    let sub_json = serde_json::to_string(&sub).map_err(|e| MobileClientError::Protocol {
        message: e.to_string(),
    })?;
    ws_stream
        .send(WsMessage::Text(sub_json.into()))
        .await
        .map_err(|e| MobileClientError::Network {
            message: format!("WS Subscribe send failed: {e}"),
        })?;

    Ok(ws_stream)
}

fn apply_bearer(req: reqwest::RequestBuilder, token: &str) -> reqwest::RequestBuilder {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        req
    } else {
        req.bearer_auth(trimmed)
    }
}

fn check_auth_status(status: reqwest::StatusCode, path: &str) -> Result<(), MobileClientError> {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(MobileClientError::Unauthorized {
            message: format!("{path} rejected bearer token (401 Unauthorized)"),
        });
    }
    if !status.is_success() {
        return Err(MobileClientError::Network {
            message: format!("{path} returned HTTP {status}"),
        });
    }
    Ok(())
}

fn extract_error_text(body: &str, fallback: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(ToString::to_string))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}
