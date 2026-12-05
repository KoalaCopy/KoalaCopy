//! File-backed transactions during one app session; no transfer history is
//! reused by the next launch. Presets stay in the separate, stable store.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use koalacopy_core::StateStore;
use koalacopy_vfs::{acquire_runtime_lease, reject_link_components, RuntimeLease};
use tempfile::TempDir;

pub(crate) struct SessionStorage {
    directory: TempDir,
    db_path: PathBuf,
    presets_path: PathBuf,
    // Keep the stable lock until session files have been removed. Random
    // session paths must never allow two runtimes to operate on the same media.
    _runtime_lease: RuntimeLease,
}

impl SessionStorage {
    pub(crate) fn open(app_data: &Path) -> Result<Self, String> {
        reject_link_components(app_data).map_err(|e| e.to_string())?;
        let presets_path = app_data.join("koalacopy_state.db");
        reject_link_components(&presets_path).map_err(|e| e.to_string())?;
        reject_link_components(&presets_path.with_extension("runtime.lock"))
            .map_err(|e| e.to_string())?;
        let lease = acquire_runtime_lease(&presets_path)
            .map_err(|e| format!("无法取得会话独占访问权，可能已有 KoalaCopy 实例在运行：{e}"))?;
        {
            let presets =
                StateStore::open(&presets_path).map_err(|e| format!("无法打开预设库：{e}"))?;
            presets
                .clear_transfer_history()
                .map_err(|e| format!("无法清理旧传输记录：{e}"))?;
        }

        let sessions = app_data.join("transfer-sessions");
        reject_link_components(&sessions).map_err(|e| e.to_string())?;
        fs::create_dir_all(&sessions).map_err(|e| e.to_string())?;
        let sessions = sessions.canonicalize().map_err(|e| e.to_string())?;
        // A force quit can skip destructors. Remove only our own prior session
        // directories, under the global lease, before creating a fresh store.
        for entry in fs::read_dir(&sessions).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.file_name().to_string_lossy().starts_with("session-") {
                continue;
            }
            let path = entry.path();
            reject_link_components(&path).map_err(|e| e.to_string())?;
            if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                continue;
            }
            let resolved = path.canonicalize().map_err(|e| e.to_string())?;
            if resolved.parent() != Some(sessions.as_path()) {
                return Err("会话清理路径超出应用会话目录。".into());
            }
            fs::remove_dir_all(&resolved).map_err(|e| format!("无法清理上次会话临时记录：{e}"))?;
        }
        let directory = tempfile::Builder::new()
            .prefix("session-")
            .tempdir_in(&sessions)
            .map_err(|e| format!("无法创建会话临时目录：{e}"))?;
        let db_path = directory.path().join("transfers.db");
        StateStore::open(&db_path).map_err(|e| format!("无法创建会话任务库：{e}"))?;
        Ok(Self {
            directory,
            db_path,
            presets_path,
            _runtime_lease: lease,
        })
    }

    pub(crate) fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub(crate) fn presets_path(&self) -> &Path {
        &self.presets_path
    }

    fn close(self) -> Result<(), String> {
        self.directory
            .close()
            .map_err(|e| format!("无法删除会话临时记录：{e}"))
    }
}

/// The runtime removes its own session reference before calling this function,
/// so only already accepted native operations can still hold a guard. Wait for
/// their SQLite handles to close before deleting the directory on Windows.
pub(crate) async fn close_when_idle(session: Arc<SessionStorage>) -> Result<(), String> {
    while Arc::strong_count(&session) > 1 {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let session =
        Arc::try_unwrap(session).map_err(|_| "会话任务仍在结束，无法清理临时记录。".to_string())?;
    tokio::task::spawn_blocking(move || session.close())
        .await
        .map_err(|e| format!("会话清理未完成：{e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use koalacopy_core::{
        run_offload_job, DestinationSpec, EnqueueQueueJob, NoopFaultInjector, OffloadJobConfig,
        QueueState, WorkflowPreset,
    };
    use koalacopy_hash::HashAlgorithm;

    #[tokio::test]
    async fn closing_and_reopening_discards_history_but_keeps_presets_and_outputs() {
        let root = tempfile::tempdir().unwrap();
        let app_data = root.path().join("app-data");
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        let payload = vec![0x42; 8192];
        fs::write(source.join("clip.bin"), &payload).unwrap();
        let session = Arc::new(SessionStorage::open(&app_data).unwrap());
        let old_path = session.db_path().to_path_buf();
        let store = StateStore::open(&old_path).unwrap();
        assert!(store.is_durable());
        let config = OffloadJobConfig {
            source_path: source.clone(),
            destinations: vec![DestinationSpec {
                label: "Backup".into(),
                base_path: root.path().join("target"),
            }],
            naming_template: "Roll".into(),
            generate_asc_mhl: false,
            export_html_report: false,
            export_csv_report: false,
            mobile_memory_profile: true,
            ..OffloadJobConfig::default()
        };
        store
            .enqueue_queue_jobs(vec![EnqueueQueueJob {
                id: "session-job".into(),
                config,
                depends_on_id: None,
                cascade_source_index: None,
                ui_payload: serde_json::Value::Null,
            }])
            .unwrap();
        let claimed = store.claim_queue_job("session-job", None).unwrap();
        let (report, _) =
            run_offload_job(&claimed.config, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        store
            .finish_queue_attempt(
                "session-job",
                &claimed.attempt_id,
                QueueState::Completed,
                Some(&report),
                None,
            )
            .unwrap();
        assert!(
            report
                .safety_decision
                .as_ref()
                .unwrap()
                .local_evidence_persisted
        );
        assert_eq!(store.list_recent_reports(25).unwrap().len(), 1);
        assert_eq!(store.list_queue_attempts("session-job").unwrap().len(), 1);
        assert!(!store
            .list_file_evidence(&claimed.attempt_id)
            .unwrap()
            .is_empty());
        assert!(!store
            .load_checkpoints_for_source(&source.to_string_lossy())
            .unwrap()
            .is_empty());
        let export = root.path().join("exported-report.json");
        fs::write(&export, report.render_json_string().unwrap()).unwrap();
        let preset = WorkflowPreset {
            id: "saved-preset".into(),
            name: "Camera".into(),
            naming_template: "Roll".into(),
            algorithms: vec![HashAlgorithm::Xxh3],
            verify_mode: "full_readback".into(),
            generate_asc_mhl: true,
            generate_html_report: true,
            webhook_url: None,
        };
        let presets = StateStore::open(session.presets_path()).unwrap();
        presets.save_preset(&preset).unwrap();
        // A stale transfer record must be cleared at the next session launch.
        presets.record_job_report(&report).unwrap();
        drop(presets);
        drop(store);
        close_when_idle(session).await.unwrap();
        assert!(!old_path.parent().unwrap().exists());

        let next = Arc::new(SessionStorage::open(&app_data).unwrap());
        assert_ne!(next.db_path(), old_path);
        let store = StateStore::open(next.db_path()).unwrap();
        assert!(store.list_queue_jobs().unwrap().is_empty());
        assert!(store.list_recent_reports(25).unwrap().is_empty());
        assert!(matches!(
            store.list_queue_attempts("session-job"),
            Err(koalacopy_core::StoreError::NotFound(_))
        ));
        assert!(store
            .list_file_evidence(&claimed.attempt_id)
            .unwrap()
            .is_empty());
        assert!(store
            .load_checkpoints_for_source(&source.to_string_lossy())
            .unwrap()
            .is_empty());
        let presets = StateStore::open(next.presets_path()).unwrap();
        assert!(presets.list_recent_reports(25).unwrap().is_empty());
        assert_eq!(
            serde_json::to_value(presets.list_presets().unwrap()).unwrap(),
            serde_json::json!([preset])
        );
        assert_eq!(
            fs::read(root.path().join("target/Roll/clip.bin")).unwrap(),
            payload
        );
        assert!(export.is_file());
        drop(presets);
        drop(store);
        close_when_idle(next).await.unwrap();
    }

    #[test]
    fn new_session_cleans_abandoned_history_but_another_runtime_cannot_clean_live_history() {
        let root = tempfile::tempdir().unwrap();
        let sessions = root.path().join("transfer-sessions");
        let abandoned = sessions.join("session-abandoned");
        fs::create_dir_all(&abandoned).unwrap();
        fs::write(abandoned.join("transfers.db"), "old history").unwrap();
        let unrelated = sessions.join("unrelated");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("keep.txt"), "keep").unwrap();
        let first = SessionStorage::open(root.path()).unwrap();
        assert!(!abandoned.exists());
        assert!(unrelated.join("keep.txt").is_file());
        assert!(SessionStorage::open(root.path()).is_err());
        assert!(first.db_path().is_file());
        first.close().unwrap();
    }

    #[tokio::test]
    async fn shutdown_blocks_new_commands_and_waits_for_open_store_guards() {
        use std::collections::HashMap;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        };
        let root = tempfile::tempdir().unwrap();
        let session = Arc::new(SessionStorage::open(root.path()).unwrap());
        let directory = session.db_path().parent().unwrap().to_path_buf();
        let runtime = crate::AppRuntimeState {
            session: Mutex::new(Some(session)),
            active_jobs: Mutex::new(HashMap::new()),
            startup_error: None,
            closing: AtomicBool::new(false),
            exit_ready: AtomicBool::new(false),
        };
        let operation = runtime.session_store().unwrap();
        let store = StateStore::open(operation.db_path()).unwrap();
        runtime.closing.store(true, Ordering::Release);
        let closing_session = runtime.session.lock().unwrap().take().unwrap();
        assert!(runtime.session_store().is_err());
        let mut closing = tokio::spawn(close_when_idle(closing_session));
        assert!(
            tokio::time::timeout(Duration::from_millis(80), &mut closing)
                .await
                .is_err()
        );
        assert!(directory.is_dir());
        drop(store);
        drop(operation);
        tokio::time::timeout(Duration::from_secs(5), closing)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!directory.exists());
    }
}
