//! Session queue commands. UI state never writes authoritative execution outcomes.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use koalacopy_core::{ClaimedQueueJob, DurableQueueRecord, EnqueueQueueJob, QueueAttempt, StateStore};
use koalacopy_report::OffloadJobReport;
use serde::Serialize;
use tauri::State;

use crate::{AppRuntimeState, SessionStorage};

async fn in_store<T, F>(session: Arc<SessionStorage>, operation: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&StateStore) -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let store = StateStore::open(session.db_path()).map_err(|e| e.to_string())?;
        operation(&store)
    })
    .await
    .map_err(|e| format!("任务库操作未完成：{e}"))?
}

#[derive(Serialize)]
pub struct PersistentQueue {
    jobs: Vec<DurableQueueRecord>,
    paused: bool,
}

#[tauri::command]
pub async fn load_persistent_queue(
    state: State<'_, AppRuntimeState>,
) -> Result<PersistentQueue, String> {
    in_store(state.session_store()?, |store| {
        Ok(PersistentQueue {
            jobs: store.list_queue_jobs().map_err(|e| e.to_string())?,
            paused: true,
        })
    })
    .await
}

#[tauri::command]
pub async fn enqueue_persistent_jobs(
    state: State<'_, AppRuntimeState>,
    jobs: Vec<EnqueueQueueJob>,
) -> Result<Vec<DurableQueueRecord>, String> {
    in_store(state.session_store()?, move |store| {
        store.enqueue_queue_jobs(jobs).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn requeue_persistent_job(
    state: State<'_, AppRuntimeState>,
    id: String,
    target_indices: Option<Vec<usize>>,
) -> Result<DurableQueueRecord, String> {
    in_store(state.session_store()?, move |store| {
        store
            .requeue_queue_job(&id, target_indices)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn claim_persistent_job(
    state: State<'_, AppRuntimeState>,
    id: String,
    target_indices: Option<Vec<usize>>,
) -> Result<ClaimedQueueJob, String> {
    in_store(state.session_store()?, move |store| {
        store
            .claim_queue_job(&id, target_indices)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn abandon_persistent_job(
    state: State<'_, AppRuntimeState>,
    id: String,
) -> Result<DurableQueueRecord, String> {
    in_store(state.session_store()?, move |store| {
        store.abandon_queue_job(&id).map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn relocate_persistent_job(
    state: State<'_, AppRuntimeState>,
    id: String,
    source_path: Option<PathBuf>,
    destination_paths: Option<Vec<Option<PathBuf>>>,
) -> Result<DurableQueueRecord, String> {
    in_store(state.session_store()?, move |store| {
        store
            .relocate_queue_job(&id, source_path, destination_paths)
            .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn list_persistent_attempts(
    state: State<'_, AppRuntimeState>,
    id: String,
) -> Result<Vec<QueueAttempt>, String> {
    in_store(state.session_store()?, move |store| {
        let mut attempts = store.list_queue_attempts(&id).map_err(|e| e.to_string())?;
        for attempt in &mut attempts {
            if let Some(report) = &mut attempt.report {
                report.invalidate_safety_decision(
                    "会话记录只保留上次执行的证据；格式化前需要重新核验当前源和备份设备。",
                )
            }
        }
        Ok(attempts)
    })
    .await
}

#[tauri::command]
pub async fn get_persistent_job_report(
    state: State<'_, AppRuntimeState>,
    job_id: String,
) -> Result<Option<OffloadJobReport>, String> {
    in_store(state.session_store()?, move |store| {
        let mut report = store.get_job_report(&job_id).map_err(|e| e.to_string())?;
        if let Some(report) = &mut report {
            report.invalidate_safety_decision(
                "会话记录只保留上次执行的证据；格式化前需要重新核验当前源和备份设备。",
            );
        }
        Ok(report)
    })
    .await
}

fn validate_export_path(
    report: &OffloadJobReport,
    current: Option<&DurableQueueRecord>,
    output: &Path,
) -> Result<(), String> {
    if !output.is_absolute() {
        return Err("报告导出必须使用绝对文件路径。".into());
    }
    let parent = output.parent().ok_or("报告路径缺少父目录。")?;
    koalacopy_vfs::reject_link_components(output).map_err(|e| e.to_string())?;
    let key = |path: &Path| {
        let path = path.to_string_lossy().replace('\\', "/");
        let path = path
            .strip_prefix("//?/")
            .unwrap_or(&path)
            .trim_end_matches('/');
        if cfg!(windows) {
            path.to_lowercase()
        } else {
            path.to_string()
        }
    };
    let output_key = key(output);
    let source = Path::new(&report.source_path);
    let source_key = key(source);
    if output_key == source_key || output_key.starts_with(&(source_key + "/")) {
        return Err("不能将报告写入源素材范围。".into());
    }
    // Local results must remain exportable when the original card/target is offline.
    // Existing objects receive identity/alias checks; absent devices are never opened.
    if source.exists() {
        koalacopy_vfs::validate_destination_path(source, parent, output).map_err(|e| e.to_string())?;
    }
    koalacopy_vfs::reject_hardlinked_file(output).map_err(|e| e.to_string())?;
    let existing = if output.try_exists().map_err(|e| e.to_string())? {
        Some(
            koalacopy_vfs::capture_file_identity(output)
                .map_err(|e| e.to_string())?
                .stable_key(),
        )
    } else {
        None
    };
    let same_object = |encoded: &str| -> Result<bool, String> {
        let identity: koalacopy_vfs::FileIdentity =
            serde_json::from_str(encoded).map_err(|e| format!("已存身份无法核对：{e}"))?;
        Ok(existing.as_deref() == Some(identity.stable_key().as_str()))
    };
    for file in &report.files {
        for destination in &file.destinations {
            for identity in [
                &destination.source_identity,
                &destination.destination_identity,
            ]
            .into_iter()
            .flatten()
            {
                if same_object(identity)? {
                    return Err("报告路径指向已记录的源素材或备份对象。".into());
                }
            }
            let payload = Path::new(&destination.destination_path);
            if output_key == key(payload) {
                return Err("报告路径与备份素材相同。".into());
            }
            if payload.exists() {
                koalacopy_vfs::validate_destination_path(payload, parent, output)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    if let Some(current) = current {
        let mut relocated = report.clone();
        relocated.source_path = current.config.source_path.to_string_lossy().into_owned();
        if relocated.source_path != report.source_path {
            validate_export_path(&relocated, None, output)?;
        }
        if let Some(snapshot) = &current.source_snapshot {
            let root_identity: koalacopy_vfs::FileIdentity =
                serde_json::from_str(&snapshot.root.anchor_identity).map_err(|e| e.to_string())?;
            for ancestor in output.ancestors() {
                if ancestor.try_exists().map_err(|e| e.to_string())?
                    && koalacopy_vfs::capture_file_identity(ancestor)
                        .map_err(|e| e.to_string())?
                        .stable_key()
                        == root_identity.stable_key()
                {
                    return Err("不能将报告写入已重新定位的源素材范围。".into());
                }
            }
            for file in &snapshot.files {
                if same_object(&file.identity)? {
                    return Err("报告路径指向原始素材对象。".into());
                }
                for destination in &current.resolved_destinations {
                    let payload = Path::new(&destination.resolved_path).join(&file.rel_path);
                    if output_key == key(&payload) {
                        return Err("报告路径与当前备份素材相同。".into());
                    }
                }
            }
        }
    }
    Ok(())
}

static EXPORT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn write_export_file(
    report: &OffloadJobReport,
    current: Option<&DurableQueueRecord>,
    output: &Path,
    content: &[u8],
) -> Result<(), String> {
    validate_export_path(report, current, output)?;
    let expected = if output.try_exists().map_err(|e| e.to_string())? {
        Some(koalacopy_vfs::capture_file_identity(output).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let parent = output.parent().ok_or("报告路径缺少父目录。")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    koalacopy_vfs::reject_link_components(parent).map_err(|e| e.to_string())?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let temporary = parent.join(format!(
        ".koalacopy-report.{}.{}.{}.part",
        std::process::id(),
        nonce,
        EXPORT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    let written = file.write_all(content).and_then(|_| file.sync_all());
    drop(file);
    let result = (|| {
        written.map_err(|e| e.to_string())?;
        validate_export_path(report, current, output)?;
        // Never truncate a file after a path-only check. Publication verifies the
        // originally selected object, or refuses a newly created destination.
        match expected {
            Some(identity) => {
                koalacopy_vfs::commit_replace_if_unchanged(&temporary, output, &identity)
            }
            None => koalacopy_vfs::commit_new_file_no_replace(&temporary, output),
        }
        .map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[tauri::command]
pub async fn export_job_report(
    state: State<'_, AppRuntimeState>,
    job_id: String,
    format: String,
    output_path: PathBuf,
) -> Result<String, String> {
    in_store(state.session_store()?, move |store| {
        let mut report = store
            .get_job_report(&job_id)
            .map_err(|e| e.to_string())?
            .ok_or("未找到本地任务结果。")?;
        report.invalidate_safety_decision(
            "此导出为会话记录，不能证明当前设备与内容未变化；格式化前需要重新核验。",
        );
        let current = store
            .get_queue_job_for_attempt(&job_id)
            .map_err(|e| e.to_string())?;
        let content = match format.as_str() {
            "json" => report.render_json_string().map_err(|e| e.to_string())?,
            "html" => report.render_html_string(),
            "csv" => report.render_csv_string(),
            _ => return Err("报告格式必须是 json、html 或 csv。".into()),
        };
        write_export_file(&report, current.as_ref(), &output_path, content.as_bytes())?;
        Ok(output_path.to_string_lossy().into_owned())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(source: &Path, target: &Path) -> OffloadJobReport {
        serde_json::from_value(serde_json::json!({
            "job_id":"test-attempt", "project_name":"Project", "camera_and_roll":"A001",
            "operator_name":null, "detected_camera_format":null, "source_path":source,
            "verify_mode":"FullReadback", "algorithms":[], "started_at":"2026-12-05T00:00:00Z",
            "finished_at":"2026-12-05T00:00:01Z", "duration_secs":1.0, "total_files":1,
            "total_bytes":3, "average_speed_mbps":0.0, "safe_to_format":false,
            "outcome":"interrupted", "errors":["Target offline"], "destinations":[],
            "files":[{"rel_path":"clip.bin","size_bytes":3,"hashes":{},"retries":0,"verified":false,
                "error":null,"destinations":[{"destination_path":target}]}]
        }))
        .unwrap()
    }

    #[test]
    fn local_results_export_when_source_and_target_are_offline() {
        let root = tempfile::tempdir().unwrap();
        let r = report(
            &root.path().join("offline-source"),
            &root.path().join("offline-target/clip.bin"),
        );
        let output = root.path().join("results/report.json");
        write_export_file(
            &r,
            None,
            &output,
            r.render_json_string().unwrap().as_bytes(),
        )
        .unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
        assert_eq!(saved["outcome"], "interrupted");
        assert_eq!(saved["errors"][0], "Target offline");
        write_export_file(&r, None, &output, r.render_csv_string().as_bytes()).unwrap();
        assert!(std::fs::read_to_string(&output)
            .unwrap()
            .contains("job_outcome"));
    }

    #[test]
    fn local_report_export_cannot_overwrite_media_or_a_hardlink_alias() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let payload = source.join("clip.bin");
        std::fs::write(&payload, b"raw").unwrap();
        let target = root.path().join("backup.bin");
        std::fs::write(&target, b"raw").unwrap();
        let r = report(&source, &target);
        assert!(validate_export_path(&r, None, &payload).is_err());
        assert!(validate_export_path(&r, None, &target).is_err());
        let alias = root.path().join("report.json");
        std::fs::hard_link(&payload, &alias).unwrap();
        assert!(validate_export_path(&r, None, &alias).is_err());
        assert_eq!(std::fs::read(payload).unwrap(), b"raw");
    }

    #[test]
    fn historical_report_cannot_overwrite_a_relocated_source_object() {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("old-card-path");
        std::fs::create_dir(&original).unwrap();
        let source_file = original.join("clip.bin");
        std::fs::write(&source_file, b"raw").unwrap();
        let mut r = report(&original, &root.path().join("old-backup/clip.bin"));
        r.files[0].destinations[0].source_identity = Some(
            serde_json::to_string(&koalacopy_vfs::capture_file_identity(&source_file).unwrap())
                .unwrap(),
        );
        let relocated = root.path().join("new-card-path");
        std::fs::rename(original, &relocated).unwrap();
        let moved = relocated.join("clip.bin");
        assert!(validate_export_path(&r, None, &moved).is_err());
        assert_eq!(std::fs::read(moved).unwrap(), b"raw");
    }
}
