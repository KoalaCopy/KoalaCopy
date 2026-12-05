use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum NotifyError {
    #[error("HTTP webhook request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("webhook endpoint returned error status {0}")]
    NonSuccessStatus(u16),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookProvider {
    /// Auto-detects Feishu/Lark, DingTalk, WeCom, Bark, or falls back to generic JSON payload.
    Auto,
    Feishu,
    DingTalk,
    WeCom,
    Bark,
    GenericJson,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WebhookConfig {
    pub url: String,
    pub provider: WebhookProvider,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OffloadNotificationPayload {
    pub job_id: String,
    pub project_name: String,
    pub roll_name: String,
    pub succeeded: bool,
    pub safe_to_format: bool,
    pub total_files: usize,
    pub total_size_human: String,
    pub average_speed_mbps: f64,
    pub destinations_count: usize,
    pub error_summary: Option<String>,
}

/// Dispatches an unattended offload completion/error notification to IM bots or webhooks.
pub async fn send_webhook_notification(
    cfg: &WebhookConfig,
    event: &OffloadNotificationPayload,
) -> Result<(), NotifyError> {
    let provider = match cfg.provider {
        WebhookProvider::Auto => detect_provider(&cfg.url),
        ref explicit => explicit.clone(),
    };

    let status_icon = if event.succeeded { "[PASS]" } else { "[ERROR]" };
    let summary_text = format!(
        "{icon} 考拉拷卡 KoalaCopy 通知 | {proj} ({roll})\n状态: {state}\n数据量: {size} ({files} 个文件) -> {dests} 个目标盘\n平均速率: {speed:.1} MB/s{err}",
        icon = status_icon,
        proj = event.project_name,
        roll = event.roll_name,
        state = if event.safe_to_format {
            "全部物理校验通过 · 可安全退卡"
        } else if event.succeeded {
            "传输完成"
        } else {
            "校验异常 · 严禁格式化源卡!"
        },
        size = event.total_size_human,
        files = event.total_files,
        dests = event.destinations_count,
        speed = event.average_speed_mbps,
        err = event
            .error_summary
            .as_ref()
            .map(|e| format!("\n错误详情: {e}"))
            .unwrap_or_default()
    );

    let body = match provider {
        WebhookProvider::Feishu => json!({
            "msg_type": "text",
            "content": { "text": summary_text }
        }),
        WebhookProvider::DingTalk | WebhookProvider::WeCom => json!({
            "msgtype": "text",
            "text": { "content": summary_text }
        }),
        WebhookProvider::Bark => json!({
            "title": format!("考拉拷卡 KoalaCopy · {} {}", event.project_name, event.roll_name),
            "body": summary_text,
            "group": "koalacopy"
        }),
        WebhookProvider::GenericJson | WebhookProvider::Auto => serde_json::to_value(event)
            .unwrap_or_else(|_| json!({ "text": summary_text })),
    };

    let client = reqwest::Client::new();
    let resp = client.post(&cfg.url).json(&body).send().await?;
    if !resp.status().is_success() {
        return Err(NotifyError::NonSuccessStatus(resp.status().as_u16()));
    }
    Ok(())
}

fn detect_provider(url: &str) -> WebhookProvider {
    let lower = url.to_ascii_lowercase();
    if lower.contains("feishu.cn") || lower.contains("larksuite.com") {
        WebhookProvider::Feishu
    } else if lower.contains("dingtalk.com") {
        WebhookProvider::DingTalk
    } else if lower.contains("weixin.qq.com") {
        WebhookProvider::WeCom
    } else if lower.contains("api.day.app") {
        WebhookProvider::Bark
    } else {
        WebhookProvider::GenericJson
    }
}
