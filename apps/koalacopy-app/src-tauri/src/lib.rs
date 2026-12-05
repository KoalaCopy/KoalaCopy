use std::collections::HashMap;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use koalacopy_core::{
    detect_camera_card, discover_camera_sources as discover_sources_on_volumes,
    resolve_naming_template, run_offload_job_with_control, CameraSourceCandidate,
    JobControlAndTelemetry, NamingContext, NoopFaultInjector, OffloadJobConfig, StateStore,
    TelemetrySnapshot, WorkflowPreset,
};
use koalacopy_mhl::{verify_directory_against_mhl, MhlInspection, MhlVerifyReport};
use koalacopy_notify::{
    send_webhook_notification, OffloadNotificationPayload, WebhookConfig, WebhookProvider,
};
use koalacopy_report::{format_bytes, OffloadJobReport};
use koalacopy_vfs::{list_mounted_volumes, scan_source_directory, VolumeInfo};
use serde::{Deserialize, Serialize};
use tauri::{ipc::Channel, AppHandle, Manager, State};
use tauri_plugin_koalacopy_host::PowerLockState;

mod disk_actions;
mod persistent_jobs;
mod session_store;

use session_store::SessionStorage;

pub struct AppRuntimeState {
    session: Mutex<Option<Arc<SessionStorage>>>,
    active_jobs: Mutex<HashMap<String, Arc<JobControlAndTelemetry>>>,
    startup_error: Option<String>,
    closing: AtomicBool,
    exit_ready: AtomicBool,
}

impl AppRuntimeState {
    fn session_store(&self) -> Result<Arc<SessionStorage>, String> {
        if let Some(error) = &self.startup_error {
            return Err(error.clone());
        }
        if self.closing.load(Ordering::Acquire) {
            return Err("软件正在关闭，本次会话已停止接收任务。".into());
        }
        self.session
            .lock()
            .map_err(|_| "无法读取会话任务库。")?
            .clone()
            .ok_or_else(|| "本次会话已结束。".into())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceInspection {
    pub path: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub detected_camera: Option<String>,
    pub upstream_mhl_generation: Option<u32>,
    pub source_scope_evidence: koalacopy_report::SourceScopeEvidence,
    pub mhl_inspection: Option<MhlInspection>,
    pub mhl_error: Option<String>,
}

#[tauri::command]
async fn list_volumes() -> Result<Vec<InspectedVolume>, String> {
    // OS marker lookups may touch slow external disks; keep them off the UI thread.
    tokio::task::spawn_blocking(|| {
        list_mounted_volumes()
            .into_iter()
            .map(|volume| {
                let device_topology = koalacopy_core::safety::device_evidence(
                    koalacopy_vfs::inspect_device_topology(Path::new(&volume.mount_point)),
                );
                InspectedVolume {
                    volume,
                    device_topology,
                }
            })
            .collect()
    })
    .await
    .map_err(|error| format!("Failed to list storage volumes: {error}"))
}

#[derive(Serialize)]
struct InspectedVolume {
    #[serde(flatten)]
    volume: VolumeInfo,
    device_topology: koalacopy_report::DeviceEvidence,
}

#[tauri::command]
async fn discover_camera_sources() -> Result<Vec<CameraSourceCandidate>, String> {
    tokio::task::spawn_blocking(|| discover_sources_on_volumes(&list_mounted_volumes()))
        .await
        .map_err(|error| format!("Failed to discover camera cards: {error}"))
}

#[tauri::command]
async fn inspect_source(path: String) -> Result<SourceInspection, String> {
    tokio::task::spawn_blocking(move || inspect_source_directory(path))
        .await
        .map_err(|error| format!("Failed to inspect source: {error}"))?
}

fn inspect_source_directory(path: String) -> Result<SourceInspection, String> {
    let p = Path::new(&path);
    let scope = koalacopy_core::inspect_source_scope(p, true).map_err(|e| e.to_string())?;
    let entries = scan_source_directory(p, true).map_err(|e| e.to_string())?;
    let detected_camera = detect_camera_card(&entries).map(|c| c.system_hint);
    Ok(SourceInspection {
        path,
        file_count: scope.inventory_files,
        total_bytes: scope.inventory_bytes,
        detected_camera,
        // Keep legacy response fields nullable; source selection does not read
        // or validate MHL manifests. The engine prechecks them when started.
        upstream_mhl_generation: None,
        source_scope_evidence: scope,
        mhl_inspection: None,
        mhl_error: None,
    })
}

#[cfg(test)]
mod source_inspection_tests {
    use super::inspect_source_directory;
    use std::fs;

    #[test]
    fn adding_source_returns_basic_metadata_without_reading_mhl() {
        let source = tempfile::tempdir().unwrap();
        fs::write(source.path().join("clip.bin"), [0x42; 128]).unwrap();
        let path = source.path().to_string_lossy().into_owned();
        let baseline = inspect_source_directory(path.clone()).unwrap();
        let history = source.path().join("ascmhl");
        fs::create_dir(&history).unwrap();
        let chain = history.join("ascmhl_chain.xml");
        fs::write(&chain, b"<malformed").unwrap();
        #[cfg(windows)]
        let _chain_lock = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&chain)
                .unwrap()
        };

        let info = inspect_source_directory(path).unwrap();
        assert_eq!(info.file_count, 1);
        assert_eq!(info.total_bytes, 128);
        assert_eq!(
            info.source_scope_evidence.scan_errors,
            baseline.source_scope_evidence.scan_errors
        );
        assert!(!info.source_scope_evidence.complete_inventory);
        assert!(info.mhl_inspection.is_none());
        assert!(info.mhl_error.is_none());
        assert!(info.upstream_mhl_generation.is_none());
        let response = serde_json::to_value(info).unwrap();
        assert!(response["mhl_inspection"].is_null());
        assert!(response["mhl_error"].is_null());
    }
}

#[tauri::command]
fn preview_resolved_template(template: String, context: NamingContext) -> String {
    resolve_naming_template(&template, &context)
}

#[tauri::command]
async fn start_offload_job(
    app: AppHandle,
    state: State<'_, AppRuntimeState>,
    config: OffloadJobConfig,
    webhook_url: Option<String>,
    on_telemetry: Channel<TelemetrySnapshot>,
) -> Result<OffloadJobReport, String> {
    let session = state.session_store()?;
    let job_id = config.job_id.clone();
    let worker_app = app.clone();
    let registered = Arc::new(AtomicBool::new(false));
    let worker_registered = Arc::clone(&registered);
    let worker_session = Arc::clone(&session);
    let worker = tokio::task::spawn_blocking(move || -> Result<OffloadJobReport, String> {
        let store = StateStore::open(worker_session.db_path()).map_err(|e| e.to_string())?;
        let runtime = worker_app.state::<AppRuntimeState>();
        let power_lock = worker_app.state::<PowerLockState>();
        let control;
        let record;
        {
            // Registration shares cancellation's lock; one claimed attempt runs once.
            let mut jobs = runtime
                .active_jobs
                .lock()
                .map_err(|_| "无法读取活动任务状态。")?;
            if runtime.closing.load(Ordering::Acquire) {
                return Err("软件正在关闭，传输未启动。".into());
            }
            if !jobs.is_empty() {
                return Err("已有任务正在执行，不能重复启动。".into());
            }
            record = match store.validate_claimed_config(&config) {
                Ok(record) => record,
                Err(error) => {
                    // Only the exact owned config may finalize a failed claim.
                    if let Some(id) = &config.queue_entry_id {
                        if let Ok(attempts) = store.list_queue_attempts(id) {
                            let matches = attempts.iter().any(|attempt| {
                                attempt.attempt_id == config.job_id
                                    && attempt.state == koalacopy_core::QueueState::Running
                                    && serde_json::to_value(&attempt.config).ok()
                                        == serde_json::to_value(&config).ok()
                            });
                            if matches {
                                return store
                                    .finish_queue_attempt(
                                        id,
                                        &config.job_id,
                                        koalacopy_core::QueueState::Failed,
                                        None,
                                        Some(&error.to_string()),
                                    )
                                    .map_err(|e| e.to_string())?
                                    .latest_report
                                    .ok_or_else(|| "任务结果未保存。".into());
                            }
                        }
                    }
                    return Err(error.to_string());
                }
            };
            let source_files = record
                .source_snapshot
                .as_ref()
                .map(|s| s.files.as_slice())
                .unwrap_or_default();
            control = JobControlAndTelemetry::new(
                config.job_id.clone(),
                source_files.len(),
                source_files.iter().map(|f| f.size_bytes).sum(),
                record
                    .resolved_destinations
                    .iter()
                    .map(|d| (d.label.clone(), d.resolved_path.clone()))
                    .collect(),
            );
            jobs.insert(config.job_id.clone(), Arc::clone(&control));
            worker_registered.store(true, Ordering::Release);
            power_lock.acquire();
        }
        let mut last_emit = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_offload_job_with_control(
                &config,
                Some(&store),
                &NoopFaultInjector,
                Some(Arc::clone(&control)),
                |snapshot| {
                    let terminal = matches!(
                        snapshot.phase,
                        koalacopy_core::JobPhase::Completed
                            | koalacopy_core::JobPhase::PartialSuccess
                            | koalacopy_core::JobPhase::Failed
                            | koalacopy_core::JobPhase::Cancelled
                    );
                    if terminal || last_emit.elapsed() >= Duration::from_millis(100) {
                        let _ = on_telemetry.send(snapshot);
                        last_emit = Instant::now();
                    }
                },
            )
        }));
        let (report, outcome, error) = match execution {
            Ok(Ok((report, _))) => {
                let outcome = koalacopy_core::QueueState::from_outcome(report.outcome)
                    .ok_or("核心返回了非终态结果。")?;
                let error = (!report.errors.is_empty()).then(|| report.errors.join("; "));
                (Some(report), outcome, error)
            }
            Ok(Err(error)) => {
                let report = store
                    .get_job_report(&config.job_id)
                    .map_err(|e| e.to_string())?;
                let outcome = report
                    .as_ref()
                    .and_then(|report| koalacopy_core::QueueState::from_outcome(report.outcome))
                    .unwrap_or(if matches!(error, koalacopy_core::EngineError::Cancelled) {
                        koalacopy_core::QueueState::Cancelled
                    } else {
                        koalacopy_core::QueueState::Failed
                    });
                (report, outcome, Some(error.to_string()))
            }
            Err(_) => (
                None,
                koalacopy_core::QueueState::Interrupted,
                Some("任务线程异常结束，已保留证据；继续前需要重新核验。".into()),
            ),
        };
        store
            .finish_queue_attempt(
                &record.id,
                &config.job_id,
                outcome,
                report.as_ref(),
                error.as_deref(),
            )
            .map_err(|e| format!("无法保存本次任务状态，请保留源素材并重新核对：{e}"))?
            .latest_report
            .ok_or_else(|| "任务结果未保存。".into())
    })
    .await;
    // Always release native activity, including after panic or persistence failure.
    {
        let mut jobs = state
            .active_jobs
            .lock()
            .map_err(|_| "无法释放活动任务状态。")?;
        if registered.load(Ordering::Acquire) && jobs.remove(&job_id).is_some() && jobs.is_empty() {
            app.state::<PowerLockState>().release();
        }
    }
    drop(session);
    let report = worker.map_err(|e| format!("任务线程异常结束，请在本次会话中重新核对：{e}"))??;
    if let Some(url) = webhook_url.filter(|value| !value.trim().is_empty()) {
        let succeeded = report.outcome == koalacopy_report::TransferOutcome::Completed;
        let error_summary =
            (!report.errors.is_empty() || !report.delivery_errors.is_empty()).then(|| {
                report
                    .errors
                    .iter()
                    .chain(&report.delivery_errors)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            });
        let _ = send_webhook_notification(
            &WebhookConfig {
                url,
                provider: WebhookProvider::Auto,
            },
            &OffloadNotificationPayload {
                job_id: report.job_id.clone(),
                project_name: report.project_name.clone(),
                roll_name: report.camera_and_roll.clone(),
                succeeded,
                safe_to_format: report.can_format_source(),
                total_files: report.total_files,
                total_size_human: format_bytes(report.total_bytes),
                average_speed_mbps: report.average_speed_mbps,
                destinations_count: report.destinations.len(),
                error_summary,
            },
        )
        .await;
    }
    Ok(report)
}

#[tauri::command]
fn cancel_offload_job(state: State<'_, AppRuntimeState>, job_id: String) -> Result<bool, String> {
    let session = state.session_store()?;
    let jobs = state
        .active_jobs
        .lock()
        .map_err(|_| "无法读取活动任务状态。")?;
    let store = StateStore::open(session.db_path()).map_err(|e| e.to_string())?;
    let Some(record) = store
        .get_queue_job_for_attempt(&job_id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    if !record.state.is_active() || record.active_attempt_id.as_deref() != Some(job_id.as_str()) {
        return Ok(false);
    }
    if let Some(control) = jobs.get(&job_id) {
        store
            .request_queue_cancel(&record.id, &job_id)
            .map_err(|e| e.to_string())?;
        control.request_cancel();
    } else {
        // A confirmed cancellation before launch prevents start from accepting the claim.
        store.finish_queue_attempt(&record.id, &job_id, koalacopy_core::QueueState::Cancelled, None,
            Some("No active worker remains; this attempt was cancelled. Persisted file evidence is preserved; unconfirmed files require rechecking.")).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

#[tauri::command]
async fn verify_mhl_folder(app: AppHandle, path: String) -> Result<MhlVerifyReport, String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppRuntimeState>();
        let jobs = state
            .active_jobs
            .lock()
            .map_err(|_| "无法读取传输状态。".to_string())?;
        let _session = state.session_store()?;
        if !jobs.is_empty() {
            return Err("已有传输正在读写，请完成后再独立复验。".into());
        }
        verify_directory_against_mhl(Path::new(&path)).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn list_presets(state: State<'_, AppRuntimeState>) -> Result<Vec<WorkflowPreset>, String> {
    let session = state.session_store()?;
    let store = StateStore::open(session.presets_path()).map_err(|e| e.to_string())?;
    store.list_presets().map_err(|e| e.to_string())
}

#[tauri::command]
fn save_preset(state: State<'_, AppRuntimeState>, preset: WorkflowPreset) -> Result<(), String> {
    let session = state.session_store()?;
    let store = StateStore::open(session.presets_path()).map_err(|e| e.to_string())?;
    store.save_preset(&preset).map_err(|e| e.to_string())
}

#[tauri::command]
fn list_recent_reports(state: State<'_, AppRuntimeState>) -> Result<Vec<OffloadJobReport>, String> {
    let session = state.session_store()?;
    let store = StateStore::open(session.db_path()).map_err(|e| e.to_string())?;
    store.list_recent_reports(25).map_err(|e| e.to_string())
}

#[tauri::command]
fn open_local_path(path: String) -> Result<(), String> {
    let target = Path::new(&path);
    if !target.exists() {
        return Err(format!("路径不存在: {path}"));
    }

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(target)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(target)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(target)
            .spawn()
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_koalacopy_host::init())
        .setup(|app| {
            let initialization = (|| -> Result<SessionStorage, String> {
                let app_data = app
                    .path()
                    .app_data_dir()
                    .map_err(|e| format!("无法定位应用数据目录：{e}"))?;
                SessionStorage::open(&app_data)
            })();
            let (session, startup_error) = match initialization {
                Ok(session) => (Some(Arc::new(session)), None),
                Err(error) => (None, Some(error)),
            };
            app.manage(AppRuntimeState {
                session: Mutex::new(session),
                active_jobs: Mutex::new(HashMap::new()),
                startup_error,
                closing: AtomicBool::new(false),
                exit_ready: AtomicBool::new(false),
            });
            if let Some(main_window) = app.get_webview_window("main") {
                if let Some(icon) = app.default_window_icon().cloned() {
                    let _ = main_window.set_icon(icon);
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_volumes,
            discover_camera_sources,
            inspect_source,
            preview_resolved_template,
            start_offload_job,
            cancel_offload_job,
            verify_mhl_folder,
            list_presets,
            save_preset,
            list_recent_reports,
            open_local_path,
            persistent_jobs::enqueue_persistent_jobs,
            persistent_jobs::requeue_persistent_job,
            persistent_jobs::load_persistent_queue,
            persistent_jobs::claim_persistent_job,
            persistent_jobs::abandon_persistent_job,
            persistent_jobs::relocate_persistent_job,
            persistent_jobs::list_persistent_attempts,
            persistent_jobs::get_persistent_job_report,
            persistent_jobs::export_job_report,
            disk_actions::list_disk_folders,
            disk_actions::rename_disk,
            disk_actions::eject_disk,
            disk_actions::verify_disk_mhl,
        ])
        .build(tauri::generate_context!())
        .expect("error while building koalacopy Tauri application")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                let state = app.state::<AppRuntimeState>();
                if state.exit_ready.load(Ordering::Acquire) {
                    return;
                }
                api.prevent_exit();
                if state.closing.swap(true, Ordering::AcqRel) {
                    return;
                }
                let session = state
                    .session
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    // Never block the window thread behind a native operation.
                    // Setting `closing` before locking also prevents late workers
                    // from registering after this cancellation sweep.
                    let cancel_app = app.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let state = cancel_app.state::<AppRuntimeState>();
                        let jobs = state
                            .active_jobs
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        for control in jobs.values() {
                            control.request_cancel();
                        }
                    })
                    .await;
                    if let Some(session) = session {
                        if let Err(error) = session_store::close_when_idle(session).await {
                            tracing::error!("{error}");
                        }
                    }
                    app.state::<AppRuntimeState>()
                        .exit_ready
                        .store(true, Ordering::Release);
                    app.exit(code.unwrap_or(0));
                });
            }
        });
}
