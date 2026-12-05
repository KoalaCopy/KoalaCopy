use std::fs;
use std::path::Path;

use chrono::{DateTime, Utc};
use koalacopy_hash::{HashAlgorithm, HashDigestMap};
use serde::{Deserialize, Serialize};
use thiserror::Error;

mod safety;
pub use safety::*;

#[derive(Debug, Error)]
pub enum ReportError {
    #[error("I/O error writing report: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Execution is independent of content verification and artifact delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOutcome {
    #[default]
    Pending,
    Completed,
    PartialSuccess,
    Failed,
    Cancelled,
    Interrupted,
}

impl TransferOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::PartialSuccess => "partial_success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    #[default]
    NotRequested,
    Pending,
    Completed,
    Failed,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequested => "not_requested",
            Self::Pending => "pending",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// Describes the evidence obtained, independently of whether a copy job finished.
/// Missing fields in historical reports must never imply a successful verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    NotVerified,
    StreamVerified,
    ReadbackVerified,
    #[default]
    HistoricalUnverified,
    Failed,
}

impl VerificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotVerified => "not_verified",
            Self::StreamVerified => "stream_verified",
            Self::ReadbackVerified => "readback_verified",
            Self::HistoricalUnverified => "historical_unverified",
            Self::Failed => "failed",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NotVerified => "Copied; not verified",
            Self::StreamVerified => "Stream hashes matched; destination not read back",
            Self::ReadbackVerified => "Destination read-back verified",
            Self::HistoricalUnverified => "Historical result; re-verification required",
            Self::Failed => "Verification failed",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FileDestinationEvidence {
    pub outcome: TransferOutcome,
    pub error_stage: Option<String>,
    pub destination_path: String,
    pub verification_status: VerificationStatus,
    pub verification_method: String,
    pub cache_bypassed: bool,
    pub cache_method: String,
    pub hashes: HashDigestMap,
    pub verified_at: Option<DateTime<Utc>>,
    pub attempt: u32,
    pub source_identity: Option<String>,
    pub source_scope: Option<String>,
    pub destination_identity: Option<String>,
    pub job_id: String,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DestinationSummary {
    #[serde(default)]
    pub outcome: TransferOutcome,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub delivery_status: DeliveryStatus,
    #[serde(default)]
    pub delivery_errors: Vec<String>,
    pub label: String,
    pub resolved_path: String,
    pub mhl_manifest_path: Option<String>,
    #[serde(default)]
    pub html_report_path: Option<String>,
    pub cache_bypassed: bool,
    pub status: String,
    #[serde(default)]
    pub verification_status: VerificationStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileTransferRecord {
    #[serde(default)]
    pub outcome: TransferOutcome,
    pub rel_path: String,
    pub size_bytes: u64,
    pub hashes: HashDigestMap,
    pub retries: u32,
    pub verified: bool,
    pub error: Option<String>,
    #[serde(default)]
    pub verification_status: VerificationStatus,
    #[serde(default)]
    pub destinations: Vec<FileDestinationEvidence>,
}

/// Execution diagnostics; counters may include speculative reads and retries.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CopyPerformance {
    pub source_read_ahead_enabled: bool,
    pub source_read_ahead_reason: String,
    pub source_read_ahead_fallback: Option<String>,
    pub buffer_budget_bytes: usize,
    /// Per-file read-ahead window, not the whole-job memory budget.
    pub lookahead_window_bytes: usize,
    pub max_open_source_files: usize,
    pub source_io_bytes_read: u64,
    pub file_processing_secs: f64,
    pub final_source_recheck_secs: f64,
    pub final_source_recheck_bytes: u64,
}

/// Complete job report. Timing diagnostics are never safe-format evidence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OffloadJobReport {
    #[serde(default)]
    pub performance: Option<CopyPerformance>,
    #[serde(default)]
    pub outcome: TransferOutcome,
    #[serde(default)]
    pub errors: Vec<String>,
    #[serde(default)]
    pub delivery_status: DeliveryStatus,
    #[serde(default)]
    pub delivery_errors: Vec<String>,
    pub job_id: String,
    pub project_name: String,
    pub camera_and_roll: String,
    pub operator_name: Option<String>,
    pub detected_camera_format: Option<String>,
    pub source_path: String,
    #[serde(default)]
    pub source_scope_evidence: Option<SourceScopeEvidence>,
    #[serde(default)]
    pub safety_decision: Option<SafetyDecision>,
    pub verify_mode: String,
    pub algorithms: Vec<HashAlgorithm>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub duration_secs: f64,
    pub total_files: usize,
    pub total_bytes: u64,
    pub average_speed_mbps: f64,
    pub safe_to_format: bool,
    #[serde(default)]
    pub verification_status: VerificationStatus,
    #[serde(default)]
    pub safe_format_reasons: Vec<String>,
    pub destinations: Vec<DestinationSummary>,
    pub files: Vec<FileTransferRecord>,
}

impl OffloadJobReport {
    /// A versioned point-in-time decision requires the complete cross-target proof.
    pub fn can_format_source(&self) -> bool {
        self.safe_to_format
            && self.safe_format_reasons.is_empty()
            && self
                .safety_decision
                .as_ref()
                .is_some_and(|d| d.eligible && d.reasons.is_empty())
            && self.safety_evidence_errors().is_empty()
    }

    pub fn format_eligibility_reasons(&self) -> Vec<String> {
        if self.can_format_source() {
            return Vec::new();
        }
        let mut reasons = self.safe_format_reasons.clone();
        if let Some(decision) = &self.safety_decision {
            reasons.extend(decision.reasons.clone());
        }
        reasons.extend(self.safety_evidence_errors());
        if reasons.is_empty() {
            reasons.push("当前结果未授权整卡格式化，请重新核验。".into());
        }
        let mut unique = std::collections::HashSet::new();
        reasons.retain(|reason| unique.insert(reason.clone()));
        reasons
    }

    pub fn export_json(&self, out_path: &Path) -> Result<(), ReportError> {
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_path, self.render_json_string()?)?;
        Ok(())
    }

    pub fn render_json_string(&self) -> Result<String, ReportError> {
        let mut exported = self.clone();
        exported.safe_to_format = self.can_format_source();
        exported.safe_format_reasons = self.format_eligibility_reasons();
        for destination in &mut exported.destinations {
            destination.status = destination.verification_status.as_str().to_string();
        }
        for file in &mut exported.files {
            file.verified = file.verification_status == VerificationStatus::ReadbackVerified;
        }
        Ok(serde_json::to_string_pretty(&exported)?)
    }

    pub fn export_csv(&self, out_path: &Path) -> Result<(), ReportError> {
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_path, self.render_csv_string())?;
        Ok(())
    }

    pub fn render_csv_string(&self) -> String {
        let mut header: Vec<String> = [
            "relative_path",
            "size_bytes",
            "verified",
            "retries",
            "job_id",
            "source_scope",
            "source_identity",
            "destination_path",
            "destination_identity",
            "verification_status",
            "verification_method",
            "cache_method",
            "cache_status",
            "verified_at",
            "attempt",
            "error",
            "job_outcome",
            "file_outcome",
            "destination_outcome",
            "error_stage",
            "delivery_status",
            "job_errors",
            "delivery_errors",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        for prefix in ["source", "destination"] {
            header.extend(
                self.algorithms
                    .iter()
                    .map(|a| format!("{prefix}_{}", a.as_mhl_tag())),
            );
        }
        header.extend(
            [
                "source_scope_kind",
                "safety_policy_version",
                "safety_evaluated_at",
                "independent_verified_copies",
                "required_copies",
                "safe_to_format",
                "safe_format_reasons",
                "source_scope_evidence",
                "safety_decision",
            ]
            .map(str::to_string),
        );
        let mut lines = vec![header.join(",")];
        for f in &self.files {
            let evidence_rows: Vec<Option<&FileDestinationEvidence>> = if f.destinations.is_empty()
            {
                vec![None]
            } else {
                f.destinations.iter().map(Some).collect()
            };
            for evidence in evidence_rows {
                let status = evidence.map_or(f.verification_status, |d| d.verification_status);
                let mut cols = vec![
                    f.rel_path.clone(),
                    f.size_bytes.to_string(),
                    (status == VerificationStatus::ReadbackVerified).to_string(),
                    f.retries.to_string(),
                    evidence
                        .map_or(self.job_id.as_str(), |d| d.job_id.as_str())
                        .to_string(),
                    evidence
                        .and_then(|d| d.source_scope.as_deref())
                        .unwrap_or(&self.source_path)
                        .to_string(),
                    evidence
                        .and_then(|d| d.source_identity.as_deref())
                        .unwrap_or_default()
                        .to_string(),
                    evidence
                        .map_or("", |d| d.destination_path.as_str())
                        .to_string(),
                    evidence
                        .and_then(|d| d.destination_identity.as_deref())
                        .unwrap_or_default()
                        .to_string(),
                    status.as_str().to_string(),
                    evidence
                        .map_or("unknown", |d| d.verification_method.as_str())
                        .to_string(),
                    evidence
                        .map(|d| d.cache_method.as_str())
                        .filter(|v| !v.is_empty())
                        .unwrap_or("unknown")
                        .to_string(),
                    cache_label(status, evidence.is_some_and(|d| d.cache_bypassed)).to_string(),
                    evidence
                        .and_then(|d| d.verified_at)
                        .map(|v| v.to_rfc3339())
                        .unwrap_or_default(),
                    evidence.map(|d| d.attempt.to_string()).unwrap_or_default(),
                    evidence
                        .and_then(|d| d.error.as_deref())
                        .or(f.error.as_deref())
                        .unwrap_or_default()
                        .to_string(),
                    self.outcome.as_str().to_string(),
                    f.outcome.as_str().to_string(),
                    evidence
                        .map_or(TransferOutcome::Pending, |d| d.outcome)
                        .as_str()
                        .to_string(),
                    evidence
                        .and_then(|d| d.error_stage.as_deref())
                        .unwrap_or_default()
                        .to_string(),
                    self.delivery_status.as_str().to_string(),
                    self.errors.join("; "),
                    self.delivery_errors.join("; "),
                ];
                cols.extend(
                    self.algorithms
                        .iter()
                        .map(|a| f.hashes.get(a).cloned().unwrap_or_default()),
                );
                cols.extend(self.algorithms.iter().map(|a| {
                    evidence
                        .and_then(|d| d.hashes.get(a))
                        .cloned()
                        .unwrap_or_default()
                }));
                cols.extend(self.safety_csv_values());
                lines.push(
                    cols.iter()
                        .map(|s| csv_escape(s))
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
        }
        if self.files.is_empty() {
            let mut cols = vec![String::new(); header.len()];
            cols[4] = self.job_id.clone();
            cols[5] = self.source_path.clone();
            cols[16] = self.outcome.as_str().into();
            cols[20] = self.delivery_status.as_str().into();
            cols[21] = self.errors.join("; ");
            cols[22] = self.delivery_errors.join("; ");
            let safety = self.safety_csv_values();
            let offset = cols.len() - safety.len();
            cols[offset..].clone_from_slice(&safety);
            lines.push(
                cols.iter()
                    .map(|s| csv_escape(s))
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        lines.join("\n")
    }

    fn safety_csv_values(&self) -> Vec<String> {
        let decision = self.safety_decision.as_ref();
        vec![
            self.source_scope_evidence
                .as_ref()
                .map(|s| s.kind.as_str())
                .unwrap_or("unknown")
                .into(),
            decision
                .map(|d| d.policy_version.to_string())
                .unwrap_or_default(),
            decision
                .and_then(|d| d.evaluated_at)
                .map(|t| t.to_rfc3339())
                .unwrap_or_default(),
            decision
                .map(|d| d.independent_verified_copies.to_string())
                .unwrap_or_default(),
            decision
                .map(|d| d.required_copies.to_string())
                .unwrap_or_else(|| "2".into()),
            self.can_format_source().to_string(),
            self.format_eligibility_reasons().join("; "),
            self.source_scope_evidence
                .as_ref()
                .map(|s| serde_json::to_string(s).unwrap_or_default())
                .unwrap_or_default(),
            decision
                .map(|d| serde_json::to_string(d).unwrap_or_default())
                .unwrap_or_default(),
        ]
    }

    /// Generates a standalone, zero-external-dependency HTML report styled for both
    /// dark on-set viewing and clean A4 PDF printing (`@media print`).
    pub fn export_html(&self, out_path: &Path) -> Result<(), ReportError> {
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_path, self.render_html_string())?;
        Ok(())
    }

    pub fn render_html_string(&self) -> String {
        let badge_color = if self.outcome == TransferOutcome::Completed {
            "#10b981"
        } else {
            "#ef4444"
        };
        let badge_text = self.outcome.as_str();
        let result_errors = self
            .errors
            .iter()
            .chain(&self.delivery_errors)
            .map(|error| format!("<li>{}</li>", html_escape(error)))
            .collect::<String>();
        let eligibility = if self.can_format_source() {
            format!("Whole-card conditions met at {}. This is a point-in-time result; changes or device loss require re-verification.", self.safety_decision.as_ref().and_then(|d| d.evaluated_at).map(|t| t.to_rfc3339()).unwrap_or_default())
        } else {
            self.format_eligibility_reasons().join(" ")
        };
        let scope_summary = self.source_scope_evidence.as_ref().map(|scope| format!(
            "{} · {} files / {} · inventory complete: {} · final source rechecked: {} · recorded exclusions: {}",
            scope.kind.as_str(), scope.inventory_files, format_bytes(scope.inventory_bytes), scope.complete_inventory,
            scope.final_source_rechecked, scope.excluded_paths.len(),
        )).unwrap_or_else(|| "Unknown source scope; historical data cannot prove whole-card coverage.".into());
        let safety_summary = self.safety_decision.as_ref().map(|decision| format!(
            "Policy v{} · independent verified copies: {} / {} · historical: {} · evidence persisted: {}",
            decision.policy_version, decision.independent_verified_copies, decision.required_copies.max(2),
            decision.historical, decision.local_evidence_persisted,
        )).unwrap_or_else(|| "No supported safety decision recorded.".into());
        let safety_details = serde_json::to_string_pretty(&(
            self.source_scope_evidence.as_ref(),
            self.safety_decision.as_ref(),
        ))
        .unwrap_or_default();

        let mut dest_rows = String::new();
        for d in &self.destinations {
            dest_rows.push_str(&format!(
                "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}<br>{}</td><td>{}<br>{}</td><td>{}</td></tr>",
                html_escape(&d.label),
                html_escape(&d.resolved_path),
                cache_label(d.verification_status, d.cache_bypassed),
                d.outcome.as_str(), d.verification_status.label(),
                d.delivery_status.as_str(), html_escape(&d.delivery_errors.join("; ")),
                html_escape(d.error.as_deref().unwrap_or_default()),
            ));
        }

        let alg_ths: String = self
            .algorithms
            .iter()
            .map(|a| format!("<th>{}</th>", a.display_name()))
            .collect();

        let mut file_rows = String::new();
        for f in &self.files {
            let hash_tds: String = self
                .algorithms
                .iter()
                .map(|a| {
                    let hex = f.hashes.get(a).map(|s| s.as_str()).unwrap_or("-");
                    format!("<td><code>{}</code></td>", html_escape(hex))
                })
                .collect();

            let status_cell = f.error.as_deref().unwrap_or(f.verification_status.label());

            file_rows.push_str(&format!(
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td>{}<td>{}<br>{}</td></tr>",
                html_escape(&f.rel_path),
                format_bytes(f.size_bytes),
                f.retries,
                hash_tds,
                f.outcome.as_str(),
                html_escape(status_cell),
            ));
        }

        let mut evidence_rows = String::new();
        for f in &self.files {
            for d in &f.destinations {
                let hashes = d
                    .hashes
                    .iter()
                    .map(|(a, hash)| format!("{}: {}", a.display_name(), hash))
                    .collect::<Vec<_>>()
                    .join("; ");
                evidence_rows.push_str(&format!(
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}<br>{}<br>{}<br>{}<br><code>{}</code></td><td>{}<br>Attempt {}</td><td><code>{}</code></td><td>{}: {}</td></tr>",
                    html_escape(&f.rel_path), html_escape(&d.destination_path),
                    d.outcome.as_str(), d.verification_status.label(), html_escape(&d.verification_method),
                    cache_label(d.verification_status, d.cache_bypassed),
                    html_escape(if d.cache_method.is_empty() { "unknown" } else { &d.cache_method }),
                    d.verified_at.map(|v| v.to_rfc3339()).unwrap_or_else(|| "No verification timestamp".to_string()),
                    d.attempt, html_escape(&hashes), html_escape(d.error_stage.as_deref().unwrap_or("")), html_escape(d.error.as_deref().unwrap_or("")),
                ));
            }
        }
        if evidence_rows.is_empty() {
            evidence_rows.push_str("<tr><td colspan=\"6\">No per-destination evidence recorded. Historical results require re-verification.</td></tr>");
        }

        format!(
            r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<title>考拉拷卡 KoalaCopy Offload Report - {project}</title>
<style>
  :root {{ --bg: #0b0f17; --card: #131a26; --text: #e5e7eb; --muted: #9ca3af; --border: #263042; }}
  @media print {{ :root {{ --bg: #ffffff; --card: #f9fafb; --text: #111827; --muted: #4b5563; --border: #d1d5db; }} }}
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; background: var(--bg); color: var(--text); margin: 0; padding: 32px; }}
  .container {{ max-width: 1120px; margin: 0 auto; }}
  .header {{ display: flex; justify-content: space-between; align-items: center; border-bottom: 1px solid var(--border); padding-bottom: 16px; margin-bottom: 24px; }}
  .badge {{ background: {badge_color}; color: #fff; font-weight: 700; padding: 8px 14px; border-radius: 6px; font-size: 13px; letter-spacing: 0.04em; }}
  .grid {{ display: grid; grid-template-columns: repeat(4, 1fr); gap: 14px; margin-bottom: 24px; }}
  .stat {{ background: var(--card); border: 1px solid var(--border); border-radius: 8px; padding: 14px; }}
  .stat-label {{ color: var(--muted); font-size: 12px; text-transform: uppercase; }}
  .stat-val {{ font-size: 18px; font-weight: 600; margin-top: 4px; }}
  h2 {{ font-size: 16px; margin: 24px 0 10px; }}
  table {{ width: 100%; border-collapse: collapse; background: var(--card); border: 1px solid var(--border); border-radius: 8px; overflow: hidden; font-size: 13px; }}
  th, td {{ text-align: left; padding: 10px 12px; border-bottom: 1px solid var(--border); }}
  th {{ color: var(--muted); font-weight: 600; font-size: 12px; text-transform: uppercase; }}
  code {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12px; }}
</style>
</head>
<body>
<div class="container">
  <div class="header">
    <div>
      <h1 style="margin:0;font-size:22px;">考拉拷卡 KoalaCopy · Offload &amp; Checksum Report</h1>
      <div style="color:var(--muted);font-size:13px;margin-top:4px;">Project: <strong>{project}</strong> · Roll: <strong>{roll}</strong> · Source: <code>{src}</code></div>
    </div>
    <div class="badge">{badge_text}</div>
  </div>
  <div class="grid">
    <div class="stat"><div class="stat-label">Total Payload</div><div class="stat-val">{total_size} ({total_files} files)</div></div>
    <div class="stat"><div class="stat-label">Avg Throughput</div><div class="stat-val">{speed:.1} MB/s ({dur:.1}s)</div></div>
    <div class="stat"><div class="stat-label">Verify Mode</div><div class="stat-val">{mode}</div></div>
    <div class="stat"><div class="stat-label">Recorded UTC</div><div class="stat-val">{finished}</div></div>
  </div>
  <p><strong>Source-card erase eligibility:</strong> {eligibility}</p>
  <p><strong>Source scope:</strong> {scope_summary}</p>
  <p><strong>Safety criteria:</strong> {safety_summary}</p>
  <details><summary>Scope, device independence and MHL evidence</summary><pre style="white-space:pre-wrap;overflow-wrap:anywhere">{safety_details}</pre></details>
  <p><strong>Verification:</strong> {verification} · <strong>Delivery:</strong> {delivery}</p>
  <ul>{result_errors}</ul>
  <h2>Destination Results ({dest_count})</h2>
  <table>
    <thead><tr><th>Target</th><th>Destination Path</th><th>Verification Engine</th><th>Media Result</th><th>Delivery</th><th>Error</th></tr></thead>
    <tbody>{dest_rows}</tbody>
  </table>
  <h2>Source File Hash Ledger</h2>
  <table>
    <thead><tr><th>Relative Path</th><th>Size</th><th>Retries</th>{alg_ths}<th>Result</th></tr></thead>
    <tbody>{file_rows}</tbody>
  </table>
  <h2>Per-destination Verification Evidence</h2>
  <table>
    <thead><tr><th>Source File</th><th>Destination File</th><th>Verification &amp; Cache Strategy</th><th>Verified UTC / Attempt</th><th>Destination Hashes</th><th>Error</th></tr></thead>
    <tbody>{evidence_rows}</tbody>
  </table>
</div>
</body>
</html>"#,
            project = html_escape(&self.project_name),
            roll = html_escape(&self.camera_and_roll),
            src = html_escape(&self.source_path),
            badge_color = badge_color,
            badge_text = badge_text,
            verification = self.verification_status.label(),
            delivery = self.delivery_status.as_str(),
            result_errors = result_errors,
            eligibility = html_escape(&eligibility),
            scope_summary = html_escape(&scope_summary),
            safety_summary = html_escape(&safety_summary),
            safety_details = html_escape(&safety_details),
            total_size = format_bytes(self.total_bytes),
            total_files = self.total_files,
            speed = self.average_speed_mbps,
            dur = self.duration_secs,
            mode = html_escape(&self.verify_mode),
            finished = self.finished_at.format("%Y-%m-%d %H:%M:%S UTC"),
            dest_count = self.destinations.len(),
            dest_rows = dest_rows,
            alg_ths = alg_ths,
            file_rows = file_rows,
            evidence_rows = evidence_rows,
        )
    }
}

pub fn cache_label(status: VerificationStatus, cache_bypassed: bool) -> &'static str {
    match status {
        VerificationStatus::ReadbackVerified if cache_bypassed => "Cache-bypass read-back",
        VerificationStatus::ReadbackVerified => "Buffered read-back fallback",
        VerificationStatus::NotVerified | VerificationStatus::StreamVerified => {
            "No destination read-back"
        }
        VerificationStatus::HistoricalUnverified => "Cache strategy unknown",
        VerificationStatus::Failed => "Verification did not complete",
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible_whole_card_report() -> OffloadJobReport {
        let mut result = report(VerificationStatus::ReadbackVerified);
        result.source_path = "/card".into();
        result.safe_to_format = true;
        result.safe_format_reasons.clear();
        let device = |id: &str| DeviceEvidence {
            classification: DeviceClassification::KnownLocal,
            physical_device_ids: vec![id.into()],
            volume_id: Some(format!("volume-{id}")),
            volume_root: Some(format!("/{id}")),
            file_system: Some("exFAT".into()),
            whole_device_volume: true,
            identity_method: "device-associated VPD".into(),
            partition_layout: Some(PartitionLayoutEvidence {
                status: PartitionLayoutStatus::Confirmed,
                method: PARTITION_LAYOUT_METHOD.into(),
                partition_style: Some("mbr".into()),
                partition_count: 1,
                partition_slots: 4,
                complete: true,
                single_data_partition: true,
                checked_twice: true,
                binding_verified: true,
                matched_partition_number: Some(1),
                volume_offset_bytes: Some(1048576),
                volume_length_bytes: Some(8388608),
                disk_size_bytes: Some(16777216),
                layout_fingerprint: Some("a".repeat(64)),
                partitions: vec![PartitionLayoutEntry {
                    partition_number: 1,
                    offset_bytes: 1048576,
                    size_bytes: 8388608,
                    kind: "basic_data".into(),
                    mbr_type: Some(7),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..DeviceEvidence::default()
        };
        result.source_scope_evidence = Some(SourceScopeEvidence {
            kind: SourceScopeKind::WholeVolume,
            root_path: result.source_path.clone(),
            volume_root: Some("/card".into()),
            complete_inventory: true,
            inventory_files: 1,
            inventory_bytes: 42,
            final_source_rechecked: true,
            manifest_digest: "source-manifest-digest".into(),
            source_device: device("card"),
            ..SourceScopeEvidence::default()
        });
        result.destinations[0].cache_bypassed = true;
        result.destinations.push(result.destinations[0].clone());
        result.destinations[1].resolved_path = "/backup2".into();
        let evidence = &mut result.files[0].destinations[0];
        evidence.source_scope = Some(result.source_path.clone());
        evidence.source_identity = Some("source-id".into());
        evidence.destination_identity = Some("backup-id".into());
        evidence.cache_bypassed = true;
        evidence.cache_method = "windows_no_buffering".into();
        let mut second = evidence.clone();
        second.destination_path = "/backup2/clip.mov".into();
        second.destination_identity = Some("backup2-id".into());
        result.files[0].destinations.push(second);
        result.safety_decision = Some(SafetyDecision {
            policy_version: SAFETY_POLICY_VERSION,
            job_id: result.job_id.clone(),
            evaluated_at: Some(result.finished_at),
            historical: false,
            required_copies: 2,
            independent_verified_copies: 2,
            local_evidence_persisted: true,
            source_mhl_status: MhlSafetyStatus::Absent,
            required_mhl: false,
            eligible: true,
            reasons: Vec::new(),
            destinations: (0..2)
                .map(|index| DestinationSafetyEvidence {
                    destination_index: index,
                    device: device(&format!("disk-{index}")),
                    complete_verified_copy: true,
                    independent_of_source: true,
                    counts_as_independent: true,
                    mhl_status: MhlSafetyStatus::NotRequested,
                    reasons: Vec::new(),
                })
                .collect(),
        });
        result
    }

    #[test]
    fn whole_card_decision_requires_complete_current_proof_and_exports_its_scope() {
        let result = eligible_whole_card_report();
        assert!(
            result.safety_evidence_errors().is_empty(),
            "{:?}",
            result.safety_evidence_errors()
        );
        assert!(result.can_format_source());
        let json: serde_json::Value =
            serde_json::from_str(&result.render_json_string().unwrap()).unwrap();
        assert_eq!(json["safe_to_format"], true);
        assert_eq!(json["source_scope_evidence"]["kind"], "whole_volume");
        assert!(result
            .render_csv_string()
            .contains("independent_verified_copies"));
        assert!(result.render_html_string().contains("point-in-time result"));
    }

    #[test]
    fn extra_completed_paths_do_not_raise_the_two_independent_copy_threshold() {
        let mut result = eligible_whole_card_report();
        let mut target = result.destinations[1].clone();
        target.resolved_path = "/backup2/another-copy".into();
        result.destinations.push(target);
        let mut evidence = result.files[0].destinations[1].clone();
        evidence.destination_path = "/backup2/another-copy/clip.mov".into();
        evidence.destination_identity = Some("another-file-on-disk-1".into());
        result.files[0].destinations.push(evidence);
        let decision = result.safety_decision.as_mut().unwrap();
        let mut proof = decision.destinations[1].clone();
        proof.destination_index = 2;
        proof.counts_as_independent = false;
        proof
            .reasons
            .push("This additional path shares a physical backup disk.".into());
        decision.destinations.push(proof);
        assert!(
            result.can_format_source(),
            "{:?}",
            result.safety_evidence_errors()
        );
        result.destinations[2].outcome = TransferOutcome::Failed;
        assert!(!result.can_format_source());
    }

    #[test]
    fn device_aliases_merge_transitively_before_counting_or_checking_source_independence() {
        let mut result = eligible_whole_card_report();
        let mut target = result.destinations[0].clone();
        target.resolved_path = "/alias-bridge".into();
        result.destinations.push(target);
        let mut evidence = result.files[0].destinations[0].clone();
        evidence.destination_path = "/alias-bridge/clip.mov".into();
        result.files[0].destinations.push(evidence);
        let decision = result.safety_decision.as_mut().unwrap();
        let mut bridge = decision.destinations[0].clone();
        bridge.destination_index = 2;
        bridge.counts_as_independent = false;
        bridge.device.physical_device_ids = vec!["disk-0".into(), "disk-1".into()];
        decision.destinations.push(bridge);
        // This bridge is not claimed as an extra copy. It still proves the two
        // earlier targets share one entity through different transport aliases.
        assert!(!result.can_format_source());
        assert!(result
            .safety_evidence_errors()
            .iter()
            .any(|error| error.contains("独立完整副本")));

        let decision = result.safety_decision.as_mut().unwrap();
        decision.destinations[2].device.physical_device_ids = vec!["card".into(), "disk-0".into()];
        assert!(result
            .safety_evidence_errors()
            .iter()
            .any(|error| error.contains("源外设备独立性")));
    }

    #[test]
    fn physical_group_alias_closure_is_order_independent_and_never_counts_keys() {
        let device = |ids: &[&str]| DeviceEvidence {
            physical_device_ids: ids.iter().map(|id| (*id).into()).collect(),
            ..Default::default()
        };
        let a = device(&["usb-enclosure:a", "ata-wwn:1"]);
        let b = device(&["ata-wwn:1", "nvme-subsystem:b"]);
        let c = device(&["nvme-subsystem:b"]);
        let d = device(&["usb-enclosure:d"]);
        for order in [[&a, &b, &c, &d], [&c, &a, &b, &d], [&b, &c, &a, &d]] {
            let groups = physical_device_components(&order);
            assert_eq!(groups[0], groups[1]);
            assert_eq!(groups[1], groups[2]);
            assert_ne!(groups[0], groups[3]);
        }
    }

    #[test]
    fn format_eligibility_requires_structured_current_partition_evidence() {
        for mutation in 0..8 {
            let mut result = eligible_whole_card_report();
            let source = &mut result.source_scope_evidence.as_mut().unwrap().source_device;
            if mutation == 0 {
                source.partition_layout = None;
            } else {
                let layout = source.partition_layout.as_mut().unwrap();
                match mutation {
                    1 => layout.status = PartitionLayoutStatus::PermissionDenied,
                    2 => layout.binding_verified = false,
                    3 => layout.checked_twice = false,
                    4 => layout.partitions[0].size_bytes += 512,
                    5 => layout.partitions.push(layout.partitions[0].clone()),
                    6 => layout.layout_fingerprint = None,
                    _ => layout.partitions[0].hidden = true,
                }
            }
            assert!(
                !result.can_format_source(),
                "mutation {mutation} must not trust whole_device_volume alone"
            );
        }
    }

    #[test]
    fn partial_scope_unknown_device_or_overlapping_disks_never_count_as_card_safety() {
        for mutation in 0..7 {
            let mut result = eligible_whole_card_report();
            match mutation {
                0 => {
                    result.source_scope_evidence.as_mut().unwrap().kind = SourceScopeKind::Directory
                }
                1 => {
                    result
                        .source_scope_evidence
                        .as_mut()
                        .unwrap()
                        .source_device
                        .whole_device_volume = false
                }
                2 => {
                    result
                        .source_scope_evidence
                        .as_mut()
                        .unwrap()
                        .source_device
                        .classification = DeviceClassification::Unknown
                }
                3 => {
                    result
                        .source_scope_evidence
                        .as_mut()
                        .unwrap()
                        .source_device
                        .is_system = true
                }
                4 => {
                    result.safety_decision.as_mut().unwrap().destinations[1]
                        .device
                        .physical_device_ids = vec!["disk-0".into()]
                }
                5 => {
                    result.safety_decision.as_mut().unwrap().destinations[1]
                        .device
                        .physical_device_ids = vec!["card".into()]
                }
                _ => {
                    result.safety_decision.as_mut().unwrap().destinations[1]
                        .device
                        .classification = DeviceClassification::Cloud
                }
            }
            assert!(!result.can_format_source(), "mutation {mutation}");
            assert!(!result.format_eligibility_reasons().is_empty());
        }
    }

    #[test]
    fn source_changes_stale_evidence_and_cache_fallback_revoke_eligibility() {
        for mutation in 0..11 {
            let mut result = eligible_whole_card_report();
            match mutation {
                0 => {
                    result
                        .source_scope_evidence
                        .as_mut()
                        .unwrap()
                        .final_source_rechecked = false
                }
                1 => result
                    .source_scope_evidence
                    .as_mut()
                    .unwrap()
                    .scan_errors
                    .push("unreadable folder".into()),
                2 => {
                    result
                        .source_scope_evidence
                        .as_mut()
                        .unwrap()
                        .inventory_files = 2
                }
                3 => result.files[0].destinations[1].job_id = "previous-attempt".into(),
                4 => result.files[0].destinations[1].cache_bypassed = false,
                5 => result.files[0].destinations[1].hashes.clear(),
                6 => result.files[0].destinations[1].outcome = TransferOutcome::Pending,
                7 => {
                    result
                        .safety_decision
                        .as_mut()
                        .unwrap()
                        .local_evidence_persisted = false
                }
                8 => result.safety_decision.as_mut().unwrap().policy_version = 99,
                9 => result.files[0].destinations[1].cache_method = "buffered_readback".into(),
                _ => {
                    result.files[0].destinations[1].verification_method =
                        "source_stream_hash".into()
                }
            }
            assert!(!result.can_format_source(), "mutation {mutation}");
        }
    }

    #[test]
    fn missing_or_invalid_required_mhl_blocks_safety_but_optional_html_failure_does_not() {
        let mut result = eligible_whole_card_report();
        result.delivery_status = DeliveryStatus::Failed;
        result
            .delivery_errors
            .push("HTML export unavailable".into());
        assert!(result.can_format_source());
        result.safety_decision.as_mut().unwrap().required_mhl = true;
        assert!(!result.can_format_source());
        for index in 0..2 {
            result.destinations[index].mhl_manifest_path =
                Some(format!("/backup{index}/ascmhl/generation.mhl"));
            result.safety_decision.as_mut().unwrap().destinations[index].mhl_status =
                MhlSafetyStatus::Valid;
        }
        assert!(result.can_format_source());
        result.safety_decision.as_mut().unwrap().source_mhl_status = MhlSafetyStatus::Unsupported;
        assert!(!result.can_format_source());
    }

    #[test]
    fn historical_reload_retain_evidence_but_cannot_reuse_live_format_eligibility() {
        let mut result = eligible_whole_card_report();
        result.invalidate_safety_decision("History requires re-verification.");
        assert!(!result.can_format_source());
        assert_eq!(
            result
                .safety_decision
                .as_ref()
                .unwrap()
                .independent_verified_copies,
            2
        );
        assert!(result.safety_decision.as_ref().unwrap().historical);
        let json: serde_json::Value =
            serde_json::from_str(&result.render_json_string().unwrap()).unwrap();
        assert_eq!(json["safe_to_format"], false);
    }

    fn report(status: VerificationStatus) -> OffloadJobReport {
        let now = Utc::now();
        let hashes = [(HashAlgorithm::Xxh3, "0123456789abcdef".to_string())]
            .into_iter()
            .collect();
        OffloadJobReport {
            performance: None,
            outcome: TransferOutcome::Completed,
            errors: Vec::new(),
            delivery_status: DeliveryStatus::NotRequested,
            delivery_errors: Vec::new(),
            job_id: "job-1".to_string(),
            project_name: "Project".to_string(),
            camera_and_roll: "A001".to_string(),
            operator_name: None,
            detected_camera_format: None,
            source_path: "/card/DCIM".to_string(),
            source_scope_evidence: None,
            safety_decision: None,
            verify_mode: "Requested mode".to_string(),
            algorithms: vec![HashAlgorithm::Xxh3],
            started_at: now,
            finished_at: now,
            duration_secs: 1.0,
            total_files: 1,
            total_bytes: 42,
            average_speed_mbps: 0.0,
            safe_to_format: false,
            verification_status: status,
            safe_format_reasons: vec![
                "Selected scope only; full card has not been inventoried.".to_string()
            ],
            destinations: vec![DestinationSummary {
                outcome: TransferOutcome::Completed,
                error: None,
                delivery_status: DeliveryStatus::NotRequested,
                delivery_errors: Vec::new(),
                label: "Backup".to_string(),
                resolved_path: "/backup".to_string(),
                mhl_manifest_path: None,
                html_report_path: None,
                cache_bypassed: false,
                status: "VERIFIED".to_string(),
                verification_status: status,
            }],
            files: vec![FileTransferRecord {
                outcome: TransferOutcome::Completed,
                rel_path: "clip.mov".to_string(),
                size_bytes: 42,
                hashes,
                retries: 0,
                verified: true,
                error: None,
                verification_status: status,
                destinations: vec![FileDestinationEvidence {
                    outcome: TransferOutcome::Completed,
                    destination_path: "/backup/clip.mov".to_string(),
                    verification_status: status,
                    verification_method: "destination_readback".to_string(),
                    cache_method: "buffered_readback".to_string(),
                    hashes: [(HashAlgorithm::Xxh3, "0123456789abcdef".to_string())]
                        .into_iter()
                        .collect(),
                    verified_at: Some(now),
                    attempt: 1,
                    job_id: "job-1".to_string(),
                    source_scope: Some("/card/DCIM".to_string()),
                    ..FileDestinationEvidence::default()
                }],
            }],
        }
    }

    #[test]
    fn legacy_success_is_not_current_verification_or_erasure_permission() {
        let mut old = serde_json::to_value(report(VerificationStatus::ReadbackVerified)).unwrap();
        let obj = old.as_object_mut().unwrap();
        obj.remove("verification_status");
        obj.remove("safe_format_reasons");
        obj.insert("safe_to_format".to_string(), true.into());
        let dest = obj["destinations"][0].as_object_mut().unwrap();
        dest.remove("verification_status");
        let file = obj["files"][0].as_object_mut().unwrap();
        file.remove("verification_status");
        file.remove("destinations");
        let restored: OffloadJobReport = serde_json::from_value(old).unwrap();
        assert_eq!(
            restored.verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert_eq!(
            restored.files[0].verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert_eq!(
            restored.destinations[0].verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert!(!restored.can_format_source());
        let html = restored.render_html_string();
        assert!(html.contains("Historical result; re-verification required"));
        assert!(!html.contains("SAFE TO FORMAT"));
        assert!(!html.contains("Physical"));
        assert!(!html.contains("Buffered read-back fallback"));
        let exported: serde_json::Value =
            serde_json::from_str(&restored.render_json_string().unwrap()).unwrap();
        assert_eq!(exported["safe_to_format"], false);
        assert_eq!(exported["files"][0]["verified"], false);
        assert_eq!(
            exported["destinations"][0]["status"],
            "historical_unverified"
        );
        assert!(!exported["safe_format_reasons"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn copy_and_stream_reports_do_not_claim_destination_readback() {
        for status in [
            VerificationStatus::NotVerified,
            VerificationStatus::StreamVerified,
        ] {
            let mut r = report(status);
            r.files[0].destinations[0].verification_method = "source_stream_hash".to_string();
            r.files[0].destinations[0].verified_at = None;
            r.files[0].destinations[0].hashes.clear();
            // Deliberately retain old `verified=true` and `status=VERIFIED`: neither is evidence.
            let html = r.render_html_string();
            assert!(html.contains(status.label()));
            assert!(html.contains("No destination read-back"));
            assert!(!html.contains("Buffered read-back fallback"));
            assert!(!html.contains("Destination read-back verified"));
            let csv = r.render_csv_string();
            assert!(csv
                .lines()
                .nth(1)
                .unwrap()
                .starts_with("clip.mov,42,false,"));
            assert!(!r.can_format_source());
        }
    }

    #[test]
    fn per_destination_rows_preserve_mixed_cache_evidence_and_hash_columns() {
        let mut r = report(VerificationStatus::ReadbackVerified);
        let mut second = r.files[0].destinations[0].clone();
        second.destination_path = "/second/clip.mov".to_string();
        second.cache_bypassed = true;
        second.cache_method = "windows_no_buffering".to_string();
        second.attempt = 2;
        r.files[0].destinations.push(second);
        let html = r.render_html_string();
        assert!(html.contains("Buffered read-back fallback"));
        assert!(html.contains("Cache-bypass read-back"));
        assert!(html.contains("/second/clip.mov"));
        assert!(html.contains("Attempt 2"));
        assert!(html.contains("windows_no_buffering"));
        assert!(!html.contains("SAFE TO FORMAT"));
        let csv = r.render_csv_string();
        assert_eq!(csv.lines().count(), 3);
        let header = csv.lines().next().unwrap();
        assert!(header.contains("source_xxh3"));
        assert!(header.contains("destination_xxh3"));
        assert!(csv.contains("/second/clip.mov"));
        assert!(csv.contains("readback_verified"));
        assert!(csv.contains("windows_no_buffering"));
        let value = serde_json::to_value(&r).unwrap();
        assert_eq!(value["files"][0]["destinations"][1]["attempt"], 2);
    }

    #[test]
    fn unsafe_names_and_errors_are_escaped_in_html_and_csv() {
        let mut r = report(VerificationStatus::Failed);
        r.files[0].rel_path = "<clip>,\"name\"\r.mov".to_string();
        r.files[0].destinations[0].error = Some("<script>alert(1)</script>".to_string());
        let html = r.render_html_string();
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(r
            .render_csv_string()
            .contains("\"<clip>,\"\"name\"\"\r.mov\""));
    }

    #[test]
    fn missing_destination_evidence_defaults_to_historical_unknown() {
        let d: FileDestinationEvidence = serde_json::from_str("{}").unwrap();
        assert_eq!(
            d.verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert!(d.verified_at.is_none());
        assert!(d.hashes.is_empty());
        assert!(!d.cache_bypassed);
        assert_eq!(d.outcome, TransferOutcome::Pending);
    }

    #[test]
    fn partial_results_keep_media_delivery_and_target_failure_distinct() {
        let mut r = report(VerificationStatus::ReadbackVerified);
        r.outcome = TransferOutcome::PartialSuccess;
        r.errors = vec!["Target B offline".into()];
        r.delivery_status = DeliveryStatus::Failed;
        r.delivery_errors = vec!["HTML export permission denied".into()];
        let mut failed = r.files[0].destinations[0].clone();
        failed.destination_path = "/offline/clip.mov".into();
        failed.outcome = TransferOutcome::Failed;
        failed.error_stage = Some("write".into());
        failed.error = Some("device disconnected".into());
        failed.verification_status = VerificationStatus::Failed;
        failed.verified_at = None;
        failed.hashes.clear();
        r.files[0].destinations.push(failed);
        let json: serde_json::Value =
            serde_json::from_str(&r.render_json_string().unwrap()).unwrap();
        assert_eq!(json["outcome"], "partial_success");
        assert_eq!(json["files"][0]["destinations"][0]["outcome"], "completed");
        assert_eq!(json["files"][0]["destinations"][1]["outcome"], "failed");
        let csv = r.render_csv_string();
        let columns: Vec<_> = csv.lines().next().unwrap().split(',').collect();
        let failed: Vec<_> = csv.lines().nth(2).unwrap().split(',').collect();
        for (name, expected) in [
            ("job_outcome", "partial_success"),
            ("destination_outcome", "failed"),
            ("error_stage", "write"),
            ("delivery_status", "failed"),
        ] {
            assert_eq!(
                failed[columns.iter().position(|value| *value == name).unwrap()],
                expected
            );
        }
        let html = r.render_html_string();
        assert!(html.contains("partial_success"));
        assert!(html.contains("write: device disconnected"));
        assert!(html.contains("HTML export permission denied"));
    }

    #[test]
    fn preflight_failure_exports_a_result_even_without_scanned_files() {
        let mut r = report(VerificationStatus::HistoricalUnverified);
        r.outcome = TransferOutcome::Failed;
        r.files.clear();
        r.errors.push("Source unavailable".into());
        let csv = r.render_csv_string();
        assert_eq!(csv.lines().count(), 2);
        assert!(csv.contains("Source unavailable"));
        assert!(r.render_html_string().contains("Source unavailable"));
    }

    #[test]
    fn complete_readback_evidence_does_not_prove_whole_card_erasure_safety() {
        let mut r = report(VerificationStatus::ReadbackVerified);
        r.safe_to_format = true;
        r.safe_format_reasons.clear();
        r.destinations[0].cache_bypassed = true;
        let evidence = &mut r.files[0].destinations[0];
        evidence.cache_bypassed = true;
        evidence.source_identity = Some("volume-a:file-1".to_string());
        evidence.destination_identity = Some("volume-b:file-2".to_string());
        assert!(!r.can_format_source());
        let exported: serde_json::Value =
            serde_json::from_str(&r.render_json_string().unwrap()).unwrap();
        assert_eq!(exported["safe_to_format"], false);
        assert!(!exported["safe_format_reasons"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
