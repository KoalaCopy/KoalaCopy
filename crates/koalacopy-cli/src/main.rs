use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use indicatif::{ProgressBar, ProgressStyle};
use koalacopy_core::{
    run_offload_job, ClaimedQueueJob, DestinationSpec, EnqueueQueueJob, NamingContext,
    NoopFaultInjector, OffloadJobConfig, QueueState, StateStore, VerifyMode,
};
use koalacopy_hash::HashAlgorithm;
use koalacopy_mhl::verify_directory_against_mhl;
use koalacopy_notify::{
    send_webhook_notification, OffloadNotificationPayload, WebhookConfig, WebhookProvider,
};
use koalacopy_report::{
    cache_label, format_bytes, DeliveryStatus, OffloadJobReport, TransferOutcome,
};
use koalacopy_vfs::{acquire_runtime_lease, list_mounted_volumes, RuntimeLease};

#[derive(Parser)]
#[command(
    name = "koalacopy",
    version,
    about = "Open-source cross-platform DIT media offload & ASC MHL verification CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Query mounted device topology only; does not enumerate or hash media files
    Topology {
        path: PathBuf,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Inspect source coverage, physical device evidence and strict MHL status without copying
    Inspect {
        path: PathBuf,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// List durable tasks and their latest local result; never starts work
    Jobs {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Explicitly resume a stored task using its original configuration and paths
    Resume {
        id: String,
        /// Repair only these destination numbers (1-based); other copies are read-only rechecked
        #[arg(long = "target")]
        targets: Vec<usize>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Relocate a source or destination to the same verified device/folder
    Relocate {
        id: String,
        #[arg(long)]
        src: Option<PathBuf>,
        /// Destination number (1-based); requires --dst
        #[arg(long, requires = "dst")]
        target: Option<usize>,
        #[arg(long, requires = "target")]
        dst: Option<PathBuf>,
    },
    /// Abandon recovery without deleting media or stored result history
    Abandon { id: String },
    /// Read a locally stored result without needing source or target devices
    Result {
        job_id: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Offload a camera card or media folder to 1..N destinations simultaneously with verification
    Offload {
        /// Source media card or directory path (opened strictly read-only)
        #[arg(short, long)]
        src: PathBuf,

        /// Destination base paths (specify multiple `--dst` flags for simultaneous 1-to-N backup)
        #[arg(short, long = "dst", required = true)]
        destinations: Vec<PathBuf>,

        /// Comma-separated hash algorithms: xxh3, xxh64, xxh128, md5, sha256
        #[arg(long, default_value = "xxh3")]
        hash: String,

        /// Subfolder naming template using tokens: {date}, {project}, {day}, {cam}, {roll}, {seq}
        #[arg(long, default_value = "{date}_{project}/{cam}_{roll}")]
        template: String,

        #[arg(long, default_value = "Project")]
        project: String,

        #[arg(long, default_value = "Day01")]
        day: String,

        #[arg(long, default_value = "CamA")]
        cam: String,

        #[arg(long, default_value = "A001")]
        roll: String,

        /// Generate ASC MHL v2.0 chain (`ascmhl/`) on each destination
        #[arg(long, default_value_t = true)]
        mhl: bool,

        /// Export standalone print-ready HTML & CSV reports on each destination
        #[arg(long, default_value_t = true)]
        report_html: bool,

        /// Optional webhook URL (Feishu / DingTalk / WeCom / Bark / Generic JSON) for unattended alert
        #[arg(long)]
        webhook: Option<String>,

        /// Print final report as machine-readable JSON
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Verify a media folder against its `ascmhl/` ledger using destination read-back hashes
    Verify {
        /// Target media folder containing `ascmhl/ascmhl_chain.xml`
        path: PathBuf,

        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// List mounted storage cards, drives, filesystems, and available capacities
    Volumes {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Topology { path, json } => {
            let topology = koalacopy_vfs::inspect_device_topology(&path);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "device_topology": topology,
                        "safe_to_format": false,
                        "media_contents_read": false,
                    }))?
                );
            } else {
                println!(
                    "DEVICE: {} | {}",
                    topology.classification, topology.identity_method
                );
                if let Some(reason) = topology.reason {
                    println!("DETAIL: {reason}");
                }
                println!(
                    "Topology inspection does not verify content or grant format eligibility."
                );
            }
        }
        Commands::Inspect { path, json } => {
            let scope = koalacopy_core::inspect_source_scope(&path, true)?;
            let (mhl, error) = match koalacopy_mhl::inspect_source_mhl(&path) {
                Ok(inspection) => (serde_json::to_value(inspection)?, None),
                Err(error) => (
                    serde_json::json!({"status": error.inspection_status()}),
                    Some(error.to_string()),
                ),
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "source_scope_evidence": scope, "mhl_inspection": mhl, "mhl_error": error,
                        "safe_to_format": false,
                    }))?
                );
            } else {
                println!(
                    "SOURCE COVERAGE: {} | {} files | {} | complete inventory: {}",
                    scope.kind.as_str(),
                    scope.inventory_files,
                    format_bytes(scope.inventory_bytes),
                    scope.complete_inventory
                );
                println!(
                    "PHYSICAL DEVICE: {:?} | {}",
                    scope.source_device.classification,
                    scope
                        .source_device
                        .reason
                        .as_deref()
                        .unwrap_or(&scope.source_device.identity_method)
                );
                println!("MHL: {}", mhl);
                for issue in &scope.scan_errors {
                    println!("SCOPE ERROR: {issue}");
                }
                if let Some(error) = &error {
                    println!("MHL ERROR: {error}");
                }
                println!("Inspection does not copy or verify backup devices and never grants format eligibility.");
            }
            anyhow::ensure!(
                scope.complete_inventory && error.is_none(),
                "Source inspection found unresolved scope or MHL issues"
            );
        }
        Commands::Jobs { json } => {
            let (store, _lease) = open_runtime_store()?;
            let jobs = store.list_queue_jobs()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&jobs)?);
            } else {
                for job in jobs {
                    println!(
                        "{}\t{}\t{}\t{}",
                        job.id,
                        job.state.as_str(),
                        job.attempt_count,
                        job.config.source_path.display()
                    );
                }
            }
        }
        Commands::Resume { id, targets, json } => {
            let (store, _lease) = open_runtime_store()?;
            let indices = repair_indices(&targets)?;
            let claimed = store.claim_queue_job(&id, indices)?;
            execute_claimed(&store, claimed, None, json).await?;
        }
        Commands::Relocate {
            id,
            src,
            target,
            dst,
        } => {
            let (store, _lease) = open_runtime_store()?;
            anyhow::ensure!(
                src.is_some() || dst.is_some(),
                "Specify --src or --target N --dst PATH"
            );
            let paths = if let (Some(target), Some(path)) = (target, dst) {
                let record = store.get_queue_job(&id)?;
                let index = target.checked_sub(1).context("Target numbers start at 1")?;
                anyhow::ensure!(
                    index < record.config.destinations.len(),
                    "Target number is out of range"
                );
                let mut paths = vec![None; record.config.destinations.len()];
                paths[index] = Some(path);
                Some(paths)
            } else {
                None
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&store.relocate_queue_job(&id, src, paths)?)?
            );
        }
        Commands::Abandon { id } => {
            let (store, _lease) = open_runtime_store()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&store.abandon_queue_job(&id)?)?
            );
        }
        Commands::Result { job_id, json } => {
            let (store, _lease) = open_runtime_store()?;
            let report = store
                .get_job_report(&job_id)?
                .context("No local report exists for this attempt")?;
            if json {
                println!("{}", report.render_json_string()?);
            } else {
                println!("{}", render_offload_summary(&report));
            }
        }
        Commands::Volumes { json } => {
            let vols = list_mounted_volumes();
            if json {
                println!("{}", serde_json::to_string_pretty(&vols)?);
            } else {
                println!(
                    "{:<24} {:<16} {:<10} {:<14} {:<14} {:<10}",
                    "MOUNT POINT", "NAME", "FS", "AVAILABLE", "TOTAL", "REMOVABLE"
                );
                for v in vols {
                    println!(
                        "{:<24} {:<16} {:<10} {:<14} {:<14} {:<10}",
                        v.mount_point,
                        if v.name.is_empty() { "-" } else { &v.name },
                        v.file_system,
                        format_bytes(v.available_bytes),
                        format_bytes(v.total_bytes),
                        v.is_removable
                    );
                }
            }
        }

        Commands::Verify { path, json } => {
            let report = match verify_directory_against_mhl(&path) {
                Ok(report) => report,
                Err(error) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "root_path": path, "status": error.inspection_status(),
                                "strict_validation_passed": false, "validation_policy_version": koalacopy_mhl::VALIDATION_POLICY_VERSION,
                                "error": error.to_string(),
                            }))?
                        );
                    }
                    return Err(error).with_context(|| {
                        format!("failed to verify ASC MHL chain in '{}'", path.display())
                    });
                }
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "ASC MHL Generation #{:04} ({}) | Checked {} files ({})",
                    report.generation_nr,
                    report.manifest_file,
                    report.checked_files,
                    format_bytes(report.verified_bytes)
                );
                if report.is_valid() {
                    println!(
                        "RESULT: PASS (strict chain validation and current read-back hashes match)"
                    );
                    println!("Scope: {} | chain generations: {} | cache bypass: {}. MHL verification alone does not establish independent backups or whole-card format eligibility.",
                        report.scope, report.chain_generations, report.cache_bypassed);
                } else {
                    eprintln!(
                        "RESULT: FAILED ({} mismatches detected!)",
                        report.mismatches.len()
                    );
                    for m in &report.mismatches {
                        eprintln!("  - {}: {}", m.rel_path, m.reason);
                    }
                }
            }
            if !report.is_valid() {
                std::process::exit(2);
            }
        }

        Commands::Offload {
            src,
            destinations,
            hash,
            template,
            project,
            day,
            cam,
            roll,
            mhl,
            report_html,
            webhook,
            json,
        } => {
            let algorithms: Vec<HashAlgorithm> = hash
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.parse::<HashAlgorithm>())
                .collect::<std::result::Result<Vec<_>, _>>()?;

            let dest_specs: Vec<DestinationSpec> = destinations
                .iter()
                .enumerate()
                .map(|(i, p)| DestinationSpec {
                    label: format!("Dest #{}", i + 1),
                    base_path: p.clone(),
                })
                .collect();

            // Policy v1 requires two independent physical copies. Every selected
            // target must still complete; extra paths do not raise the threshold.
            let min_copies = 2;
            let cfg = OffloadJobConfig {
                source_path: src,
                destinations: dest_specs,
                naming_template: template,
                naming_context: NamingContext {
                    project,
                    day,
                    cam,
                    roll,
                    ..NamingContext::default()
                },
                algorithms,
                verify_mode: VerifyMode::FullReadback,
                generate_asc_mhl: mhl,
                export_html_report: report_html,
                export_csv_report: report_html,
                min_verified_copies_for_safe_format: min_copies,
                ..OffloadJobConfig::default()
            };

            let (store, _lease) = open_runtime_store()?;
            let id = cfg.job_id.clone();
            store.enqueue_queue_jobs(vec![EnqueueQueueJob {
                id: id.clone(),
                config: cfg,
                depends_on_id: None,
                cascade_source_index: None,
                ui_payload: serde_json::Value::Null,
            }])?;
            let claimed = store.claim_queue_job(&id, None)?;
            execute_claimed(&store, claimed, webhook, json).await?;
        }
    }

    Ok(())
}

fn open_runtime_store() -> Result<(StateStore, RuntimeLease)> {
    let path = state_database_path(|key| std::env::var_os(key))?;
    let lease = acquire_runtime_lease(&path).with_context(|| {
        format!(
            "Another runtime may own '{}'; do not interrupt its transfer",
            path.display()
        )
    })?;
    let store = StateStore::open(&path)
        .with_context(|| format!("Cannot open durable state '{}'", path.display()))?;
    store.mark_startup_interrupted()?;
    Ok((store, lease))
}

fn repair_indices(targets: &[usize]) -> Result<Option<Vec<usize>>> {
    if targets.is_empty() {
        return Ok(None);
    }
    let mut seen = std::collections::HashSet::new();
    let mut indices = Vec::new();
    for number in targets {
        let index = number.checked_sub(1).context("Target numbers start at 1")?;
        anyhow::ensure!(seen.insert(index), "Target numbers must be distinct");
        indices.push(index);
    }
    Ok(Some(indices))
}

async fn execute_claimed(
    store: &StateStore,
    claimed: ClaimedQueueJob,
    webhook: Option<String>,
    json: bool,
) -> Result<()> {
    let cfg = claimed.config;
    let pb = if json {
        ProgressBar::hidden()
    } else {
        let bar = ProgressBar::new(100);
        bar.set_style(ProgressStyle::with_template("{spinner:.green} [{elapsed_precise}] [{bar:36.cyan/blue}] {bytes}/{total_bytes} ({msg})")?.progress_chars("=>-"));
        bar
    };
    let validation = store.validate_claimed_config(&cfg);
    let (report, state, error) = if let Err(error) = validation {
        (None, QueueState::Failed, Some(error.to_string()))
    } else {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_offload_job(&cfg, Some(store), &NoopFaultInjector, |snap| {
                pb.set_length(snap.total_bytes);
                pb.set_position(snap.source_bytes_read);
                pb.set_message(format!(
                    "{:?} · source {:.1} MB/s · {} · {}",
                    snap.phase,
                    if snap.phase == koalacopy_core::JobPhase::FinalSourceRecheck {
                        snap.final_source_recheck_mbps
                    } else {
                        snap.source_read_mbps
                    },
                    snap.destinations
                        .iter()
                        .enumerate()
                        .map(|(index, target)| format!(
                            "target {} write {:.1}/read-back {:.1} MB/s",
                            index + 1,
                            target.write_mbps,
                            target.readback_mbps
                        ))
                        .collect::<Vec<_>>()
                        .join(" · "),
                    snap.current_file
                ));
            })
        })) {
            Ok(Ok((report, _))) => {
                let state = QueueState::from_outcome(report.outcome)
                    .context("Engine returned a nonterminal result")?;
                let error = (!report.errors.is_empty()).then(|| report.errors.join("; "));
                (Some(report), state, error)
            }
            Ok(Err(error)) => {
                let report = store.get_job_report(&cfg.job_id)?;
                let state = report
                    .as_ref()
                    .and_then(|report| QueueState::from_outcome(report.outcome))
                    .unwrap_or(if matches!(error, koalacopy_core::EngineError::Cancelled) {
                        QueueState::Cancelled
                    } else {
                        QueueState::Failed
                    });
                (report, state, Some(error.to_string()))
            }
            Err(_) => (
                None,
                QueueState::Interrupted,
                Some("Worker panicked; persisted file evidence must be rechecked".into()),
            ),
        }
    };
    pb.finish_and_clear();
    let finished = store.finish_queue_attempt(
        &claimed.record.id,
        &cfg.job_id,
        state,
        report.as_ref(),
        error.as_deref(),
    )?;
    let report = finished
        .latest_report
        .context("Final local report is missing")?;
    if let Some(url) = webhook {
        let _ = send_webhook_notification(
            &WebhookConfig {
                url,
                provider: WebhookProvider::Auto,
            },
            &OffloadNotificationPayload {
                job_id: report.job_id.clone(),
                project_name: report.project_name.clone(),
                roll_name: report.camera_and_roll.clone(),
                succeeded: report.outcome == TransferOutcome::Completed,
                safe_to_format: report.can_format_source(),
                total_files: report.total_files,
                total_size_human: format_bytes(report.total_bytes),
                average_speed_mbps: report.average_speed_mbps,
                destinations_count: report.destinations.len(),
                error_summary: (!report.errors.is_empty() || !report.delivery_errors.is_empty())
                    .then(|| {
                        report
                            .errors
                            .iter()
                            .chain(&report.delivery_errors)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("; ")
                    }),
            },
        )
        .await;
    }
    if json {
        let mut value: serde_json::Value = serde_json::from_str(&report.render_json_string()?)?;
        value["queue_entry_id"] = claimed.record.id.clone().into();
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!(
            "QUEUE ENTRY: {}\n{}",
            claimed.record.id,
            render_offload_summary(&report)
        );
    }
    anyhow::ensure!(
        report.outcome == TransferOutcome::Completed,
        "Task {} ended {}; local report: {}",
        claimed.record.id,
        report.outcome.as_str(),
        report.job_id
    );
    anyhow::ensure!(
        report.delivery_status != DeliveryStatus::Failed,
        "Media complete, but artifact delivery failed; local result is saved"
    );
    Ok(())
}

fn render_offload_summary(report: &OffloadJobReport) -> String {
    let mut lines = vec![
        format!(
            "{}: {} files ({}) at {:.1} MB/s",
            report.outcome.as_str().to_uppercase(),
            report.total_files,
            format_bytes(report.total_bytes),
            report.average_speed_mbps
        ),
        format!("VERIFICATION: {}", report.verification_status.label()),
        format!("DELIVERY: {}", report.delivery_status.as_str()),
        format!("SELECTED SOURCE SCOPE: {}", report.source_path),
    ];
    if let Some(scope) = &report.source_scope_evidence {
        lines.push(format!("SOURCE COVERAGE: {} | inventory complete: {} | final source rechecked: {} | exclusions: {}",
            scope.kind.as_str(), scope.complete_inventory, scope.final_source_rechecked, scope.excluded_paths.len()));
    }
    if let Some(decision) = &report.safety_decision {
        lines.push(format!(
            "INDEPENDENT VERIFIED COPIES: {} / {} | policy v{} | historical: {}",
            decision.independent_verified_copies,
            decision.required_copies.max(2),
            decision.policy_version,
            decision.historical
        ));
        for target in &decision.destinations {
            lines.push(format!(
                "  Target {}: independent={} | counted={} | MHL={:?} | {}",
                target.destination_index + 1,
                target.independent_of_source,
                target.counts_as_independent,
                target.mhl_status,
                target.reasons.join("; ")
            ));
        }
    }
    for d in &report.destinations {
        lines.push(format!(
            "  -> [{} / {}] {} ({}) | {} | Delivery: {}",
            d.outcome.as_str(),
            d.verification_status.label(),
            d.label,
            d.resolved_path,
            cache_label(d.verification_status, d.cache_bypassed),
            d.delivery_status.as_str(),
        ));
        if let Some(error) = &d.error {
            lines.push(format!("     {error}"));
        }
        lines.extend(
            d.delivery_errors
                .iter()
                .map(|error| format!("     Delivery: {error}")),
        );
    }
    lines.extend(report.errors.iter().map(|error| format!("ERROR: {error}")));
    lines.extend(
        report
            .delivery_errors
            .iter()
            .map(|error| format!("DELIVERY ERROR: {error}")),
    );
    let cache_methods: std::collections::BTreeSet<&str> = report
        .files
        .iter()
        .flat_map(|file| &file.destinations)
        .filter(|evidence| {
            evidence.verification_status == koalacopy_report::VerificationStatus::ReadbackVerified
        })
        .map(|evidence| evidence.cache_method.as_str())
        .filter(|method| !method.is_empty())
        .collect();
    if !cache_methods.is_empty() {
        lines.push(format!(
            "RECORDED READ-BACK CACHE METHODS: {}",
            cache_methods.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    if report.can_format_source() {
        lines.push(format!("SOURCE-CARD ERASE ELIGIBILITY: conditions met at {}; changes or device loss require re-verification",
            report.safety_decision.as_ref().and_then(|d| d.evaluated_at).map(|t| t.to_rfc3339()).unwrap_or_default()));
    } else {
        lines.push("SOURCE-CARD ERASE ELIGIBILITY: not established".to_string());
        lines.extend(
            report
                .format_eligibility_reasons()
                .iter()
                .map(|r| format!("  - {r}")),
        );
    }
    lines.join("\n")
}

fn state_database_path(mut environment: impl FnMut(&str) -> Option<OsString>) -> Result<PathBuf> {
    if let Some(custom) = environment("KOALACOPY_STATE_DB") {
        anyhow::ensure!(
            !custom.is_empty(),
            "KOALACOPY_STATE_DB must name a database file"
        );
        let path = PathBuf::from(custom);
        anyhow::ensure!(
            path.file_name().is_some(),
            "KOALACOPY_STATE_DB must name a database file"
        );
        return std::path::absolute(path).context("failed to resolve KOALACOPY_STATE_DB");
    }
    #[cfg(windows)]
    let directory = environment("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("KoalaCopy"));
    #[cfg(target_os = "macos")]
    let directory = environment("HOME")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("Library/Application Support/KoalaCopy"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let directory = environment("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            environment("HOME")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join(".local/state"))
        })
        .map(|v| v.join("KoalaCopy"));
    let directory = directory.context("No persistent user state directory is available; set KOALACOPY_STATE_DB to a database file path")?;
    anyhow::ensure!(
        directory.is_absolute(),
        "The user state directory must be absolute; set KOALACOPY_STATE_DB to a database file path"
    );
    Ok(directory.join("koalacopy_cli_state.db"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use koalacopy_report::VerificationStatus;

    #[test]
    fn repair_selection_is_explicit_and_uses_one_based_target_numbers() {
        assert_eq!(repair_indices(&[]).unwrap(), None);
        assert_eq!(repair_indices(&[2, 3]).unwrap(), Some(vec![1, 2]));
        assert!(repair_indices(&[0]).is_err());
        assert!(repair_indices(&[2, 2]).is_err());
    }

    #[test]
    fn partial_cli_result_never_uses_a_completed_heading() {
        let mut report = historical_report();
        report.outcome = TransferOutcome::PartialSuccess;
        report.errors = vec!["Target B disconnected".into()];
        report.delivery_status = DeliveryStatus::Failed;
        let text = render_offload_summary(&report);
        assert!(text.starts_with("PARTIAL_SUCCESS:"));
        assert!(text.contains("DELIVERY: failed"));
        assert!(text.contains("Target B disconnected"));
    }

    fn historical_report() -> OffloadJobReport {
        serde_json::from_value(serde_json::json!({
            "job_id": "old-job", "project_name": "Project", "camera_and_roll": "A001",
            "operator_name": null, "detected_camera_format": null,
            "source_path": "/card/DCIM", "verify_mode": "FullReadback", "algorithms": [],
            "started_at": "2026-12-05T00:00:00Z", "finished_at": "2026-12-05T00:00:01Z",
            "duration_secs": 1.0, "total_files": 1, "total_bytes": 42, "average_speed_mbps": 0.0,
            "safe_to_format": true, "destinations": [{
                "label": "Backup", "resolved_path": "/backup", "mhl_manifest_path": null,
                "cache_bypassed": true, "status": "VERIFIED"
            }], "files": [{
                "rel_path": "clip.mov", "size_bytes": 42, "hashes": {}, "retries": 0,
                "verified": true, "error": null
            }]
        }))
        .unwrap()
    }

    #[test]
    fn cli_legacy_success_does_not_claim_erase_permission() {
        let summary = render_offload_summary(&historical_report());
        assert!(summary.contains("Historical result; re-verification required"));
        assert!(summary.contains("SOURCE-CARD ERASE ELIGIBILITY: not established"));
        assert!(!summary.contains("SAFE TO FORMAT"));
        assert!(!summary.contains("physically verified"));
        assert!(!summary.contains("Cache-bypass read-back"));
    }

    #[test]
    fn cli_readback_summary_reports_buffered_fallback_and_selected_scope() {
        let mut report = historical_report();
        report.safe_to_format = false;
        report.verification_status = VerificationStatus::ReadbackVerified;
        report.destinations[0].verification_status = VerificationStatus::ReadbackVerified;
        report.destinations[0].cache_bypassed = false;
        let summary = render_offload_summary(&report);
        assert!(summary.contains("Destination read-back verified"));
        assert!(summary.contains("Buffered read-back fallback"));
        assert!(summary.contains("SELECTED SOURCE SCOPE: /card/DCIM"));
        assert!(summary.contains("SOURCE-CARD ERASE ELIGIBILITY: not established"));
    }

    #[test]
    fn explicit_state_database_override_wins_and_is_resolved() {
        let path = state_database_path(|key| {
            (key == "KOALACOPY_STATE_DB").then(|| OsString::from("isolated-test/state.db"))
        })
        .unwrap();
        assert!(path.is_absolute());
        assert!(path.ends_with("isolated-test/state.db"));
    }

    #[test]
    fn unavailable_or_empty_state_location_is_an_explicit_error() {
        assert!(state_database_path(|_| None).is_err());
        let error = state_database_path(|key| (key == "KOALACOPY_STATE_DB").then(OsString::new))
            .unwrap_err();
        assert!(error.to_string().contains("KOALACOPY_STATE_DB"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_state_database_uses_persistent_local_app_data() {
        let path = state_database_path(|key| {
            (key == "LOCALAPPDATA").then(|| OsString::from(r"C:\Users\test\AppData\Local"))
        })
        .unwrap();
        assert_eq!(
            path,
            PathBuf::from(r"C:\Users\test\AppData\Local\KoalaCopy\koalacopy_cli_state.db")
        );
    }
}
