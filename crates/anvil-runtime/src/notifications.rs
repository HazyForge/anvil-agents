use anvil_protocol::{DaemonEventEnvelope, NotificationHookDto, NotificationHookTarget};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::warn;

/// Dispatch matching enabled notification hooks asynchronously (fire-and-forget; never blocks
/// the Outbound Chat Bus or daemon event loop).
pub fn dispatch_notification_hooks(
    hooks: Vec<NotificationHookDto>,
    envelope: DaemonEventEnvelope,
    kind: String,
    requires_reply: bool,
    project_id: Option<String>,
    content: String,
) {
    if hooks.is_empty() {
        return;
    }
    let payload = json!({
        "cursor": envelope.cursor,
        "origin_node": envelope.origin_node,
        "timestamp": envelope.timestamp,
        "kind": kind,
        "requires_reply": requires_reply,
        "project_id": project_id,
        "destination": envelope.destination,
        "content": content,
    });

    for hook in hooks {
        if !hook.enabled {
            continue;
        }
        if hook.requires_reply_only && !requires_reply {
            continue;
        }
        if !hook.kinds.is_empty() && !hook.kinds.iter().any(|k| k.eq_ignore_ascii_case(&kind)) {
            continue;
        }
        let body = payload.clone();
        tokio::spawn(async move {
            match hook.target {
                NotificationHookTarget::Webhook { url, bearer_token } => {
                    let client = reqwest::Client::new();
                    let mut req = client
                        .post(&url)
                        .timeout(std::time::Duration::from_secs(10))
                        .json(&body);
                    if let Some(tok) = bearer_token {
                        req = req.bearer_auth(tok);
                    }
                    if let Err(err) = req.send().await {
                        warn!(hook_id = %hook.hook_id, url = %url, "notification webhook failed: {err}");
                    }
                }
                NotificationHookTarget::Command { program, args } => {
                    let mut cmd = Command::new(&program);
                    cmd.args(&args)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null());
                    match cmd.spawn() {
                        Ok(mut child) => {
                            if let Some(mut stdin) = child.stdin.take()
                                && let Ok(bytes) = serde_json::to_vec(&body)
                            {
                                let _ = stdin.write_all(&bytes).await;
                            }
                            let _ = child.wait().await;
                        }
                        Err(err) => {
                            warn!(hook_id = %hook.hook_id, program = %program, "notification command failed: {err}");
                        }
                    }
                }
            }
        });
    }
}
