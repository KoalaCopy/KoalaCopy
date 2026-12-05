use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    Prechecking,
    Copying,
    Verifying,
    FinalSourceRecheck,
    GeneratingMhlAndReports,
    Completed,
    PartialSuccess,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DestinationTelemetry {
    pub label: String,
    pub resolved_path: String,
    pub bytes_written: u64,
    pub bytes_verified: u64,
    #[serde(default)]
    pub write_mbps: f64,
    #[serde(default)]
    pub readback_mbps: f64,
    pub completed_files: usize,
    #[serde(default)]
    pub verification_status: koalacopy_report::VerificationStatus,
    #[serde(default)]
    pub outcome: koalacopy_report::TransferOutcome,
    #[serde(default)]
    pub error: Option<String>,
}

/// Lightweight 10Hz snapshot streamed to Tauri WebUI via `tauri::ipc::Channel` or CLI progress bar.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    pub job_id: String,
    pub phase: JobPhase,
    pub current_file: String,
    pub total_files: usize,
    pub completed_files: usize,
    pub total_bytes: u64,
    pub source_bytes_read: u64,
    /// Actual source read I/O, including retries and bounded prefetch. Does not
    /// include the separate final source recheck or imply logical completion.
    #[serde(default)]
    pub source_io_bytes_read: u64,
    #[serde(default)]
    pub source_read_mbps: f64,
    #[serde(default)]
    pub final_source_recheck_bytes: u64,
    #[serde(default)]
    pub final_source_recheck_mbps: f64,
    /// Elapsed wall-clock seconds since job started.
    pub elapsed_secs: f64,
    /// Compatibility alias for source_read_mbps, never target or verify speed.
    pub throughput_mbps: f64,
    /// Estimate for final source recheck only, never the whole remaining job.
    /// Copy/read-back phases interleave per file and prefetch may lead logical
    /// progress, so their remaining wall time cannot be inferred from I/O rates.
    pub eta_seconds: Option<u64>,
    pub retries_triggered: usize,
    pub safe_to_format: bool,
    #[serde(default)]
    pub safe_format_reasons: Vec<String>,
    pub destinations: Vec<DestinationTelemetry>,
}

#[derive(Debug)]
pub struct PerDestCounters {
    pub label: String,
    pub resolved_path: String,
    pub bytes_written: AtomicU64,
    pub bytes_verified: AtomicU64,
    pub completed_files: AtomicUsize,
    pub verification_status: RwLock<koalacopy_report::VerificationStatus>,
    pub outcome: RwLock<koalacopy_report::TransferOutcome>,
    pub error: RwLock<Option<String>>,
}

#[derive(Debug)]
struct SpeedSample {
    at: Instant,
    bytes: u64,
}

/// One independent I/O counter. Samples are bounded and coalesced even when a
/// caller requests snapshots more frequently than the UI emission interval.
#[derive(Debug)]
struct SlidingSpeedMeter {
    samples: VecDeque<SpeedSample>,
    smoothed_mbps: f64,
    last_value: u64,
    last_change: Instant,
}

impl SlidingSpeedMeter {
    fn new(now: Instant, bytes: u64) -> Self {
        let mut samples = VecDeque::with_capacity(32);
        samples.push_back(SpeedSample { at: now, bytes });
        Self {
            samples,
            smoothed_mbps: 0.0,
            last_value: bytes,
            last_change: now,
        }
    }

    fn update(&mut self, now: Instant, bytes: u64) -> f64 {
        const WINDOW: Duration = Duration::from_secs(2);
        const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
        // Logical target counters may roll back on retry. Discard the old
        // baseline instead of turning a reset into negative speed or a spike.
        if bytes < self.last_value {
            *self = Self::new(now, bytes);
            return 0.0;
        }
        if bytes != self.last_value {
            self.last_value = bytes;
            self.last_change = now;
        } else if now.saturating_duration_since(self.last_change) >= WINDOW {
            *self = Self::new(now, bytes);
            return 0.0;
        }
        if self
            .samples
            .back()
            .is_some_and(|last| now.saturating_duration_since(last.at) < MIN_SAMPLE_INTERVAL)
        {
            return self.smoothed_mbps;
        }
        self.samples.push_back(SpeedSample { at: now, bytes });

        while self.samples.len() > 2 {
            if let Some(front) = self.samples.front() {
                if now.saturating_duration_since(front.at) > WINDOW {
                    self.samples.pop_front();
                } else {
                    break;
                }
            }
        }

        let Some(oldest) = self.samples.front() else {
            return self.smoothed_mbps;
        };

        let dt = now.saturating_duration_since(oldest.at).as_secs_f64();
        if dt < 0.1 {
            return self.smoothed_mbps;
        }

        let instant_mbps = (bytes.saturating_sub(oldest.bytes) as f64 / 1_000_000.0) / dt;
        if self.smoothed_mbps <= 0.01 {
            self.smoothed_mbps = instant_mbps;
        } else {
            // Responsive EWMA (alpha = 0.4) avoids jitter while reacting immediately to real speed changes
            self.smoothed_mbps = 0.40 * instant_mbps + 0.60 * self.smoothed_mbps;
        }

        self.smoothed_mbps
    }
}

#[derive(Debug)]
struct TransferSpeedMeters {
    phase: JobPhase,
    source: SlidingSpeedMeter,
    final_source: SlidingSpeedMeter,
    destinations: Vec<(SlidingSpeedMeter, SlidingSpeedMeter)>,
}

impl TransferSpeedMeters {
    fn new(
        now: Instant,
        phase: JobPhase,
        source: u64,
        final_source: u64,
        destinations: &[(u64, u64)],
    ) -> Self {
        Self {
            phase,
            source: SlidingSpeedMeter::new(now, source),
            final_source: SlidingSpeedMeter::new(now, final_source),
            destinations: destinations
                .iter()
                .map(|&(written, verified)| {
                    (
                        SlidingSpeedMeter::new(now, written),
                        SlidingSpeedMeter::new(now, verified),
                    )
                })
                .collect(),
        }
    }
}

fn stopped_destination(outcome: koalacopy_report::TransferOutcome) -> bool {
    matches!(
        outcome,
        koalacopy_report::TransferOutcome::Failed
            | koalacopy_report::TransferOutcome::Cancelled
            | koalacopy_report::TransferOutcome::Interrupted
    )
}

fn remaining_eta(remaining: u64, speed: f64) -> Option<u64> {
    if remaining == 0 || !speed.is_finite() || speed <= 0.1 {
        return None;
    }
    Some(((remaining as f64 / 1_000_000.0 / speed).ceil() as u64).max(1))
}

fn phase_eta(
    phase: JobPhase,
    total: u64,
    final_done: u64,
    final_speed: f64,
    destinations: &[DestinationTelemetry],
) -> Option<u64> {
    // An unresolved failed target must not disappear from the completion estimate.
    if destinations
        .iter()
        .any(|d| stopped_destination(d.outcome) || d.error.is_some())
    {
        return None;
    }
    match phase {
        JobPhase::FinalSourceRecheck => {
            remaining_eta(total.saturating_sub(final_done), final_speed)
        }
        _ => None,
    }
}

/// Lock-free atomic telemetry accumulator updated on the hot I/O path with zero mutex contention.
#[derive(Debug)]
pub struct JobControlAndTelemetry {
    pub job_id: String,
    pub total_files: usize,
    pub total_bytes: u64,
    pub cancel_requested: AtomicBool,
    pub source_bytes_read: AtomicU64,
    pub source_io_bytes_read: AtomicU64,
    pub final_source_recheck_bytes: AtomicU64,
    pub completed_files: AtomicUsize,
    pub retries_triggered: AtomicUsize,
    pub safe_to_format: AtomicBool,
    pub safe_format_reasons: RwLock<Vec<String>>,
    pub phase: RwLock<JobPhase>,
    pub current_file: RwLock<String>,
    pub dest_counters: Vec<PerDestCounters>,
    started_instant: Instant,
    speed_meters: Mutex<TransferSpeedMeters>,
}

impl JobControlAndTelemetry {
    pub fn new(
        job_id: String,
        total_files: usize,
        total_bytes: u64,
        destinations: Vec<(String, String)>,
    ) -> Arc<Self> {
        let dest_counters: Vec<_> = destinations
            .into_iter()
            .map(|(label, resolved_path)| PerDestCounters {
                label,
                resolved_path,
                bytes_written: AtomicU64::new(0),
                bytes_verified: AtomicU64::new(0),
                completed_files: AtomicUsize::new(0),
                verification_status: RwLock::new(koalacopy_report::VerificationStatus::NotVerified),
                outcome: RwLock::new(koalacopy_report::TransferOutcome::Pending),
                error: RwLock::new(None),
            })
            .collect();

        let now = Instant::now();
        let speed_meters = TransferSpeedMeters::new(
            now,
            JobPhase::Prechecking,
            0,
            0,
            &vec![(0, 0); dest_counters.len()],
        );
        Arc::new(Self {
            job_id,
            total_files,
            total_bytes,
            cancel_requested: AtomicBool::new(false),
            source_bytes_read: AtomicU64::new(0),
            source_io_bytes_read: AtomicU64::new(0),
            final_source_recheck_bytes: AtomicU64::new(0),
            completed_files: AtomicUsize::new(0),
            retries_triggered: AtomicUsize::new(0),
            safe_to_format: AtomicBool::new(false),
            safe_format_reasons: RwLock::new(vec!["任务尚未完成验证".into()]),
            phase: RwLock::new(JobPhase::Prechecking),
            current_file: RwLock::new(String::new()),
            dest_counters,
            started_instant: now,
            speed_meters: Mutex::new(speed_meters),
        })
    }

    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_requested.load(Ordering::Relaxed)
    }

    pub fn set_phase(&self, phase: JobPhase) {
        if let Ok(mut guard) = self.phase.write() {
            if *guard == phase {
                return;
            }
            // Reset at the actual transition, before the next operation reads
            // bytes. A later snapshot must not attribute the old phase's work.
            if let Ok(mut meters) = self.speed_meters.lock() {
                *meters = TransferSpeedMeters::new(
                    Instant::now(),
                    phase,
                    self.source_io_bytes_read.load(Ordering::Relaxed),
                    self.final_source_recheck_bytes.load(Ordering::Relaxed),
                    &self
                        .dest_counters
                        .iter()
                        .map(|d| {
                            (
                                d.bytes_written.load(Ordering::Relaxed),
                                d.bytes_verified.load(Ordering::Relaxed),
                            )
                        })
                        .collect::<Vec<_>>(),
                );
            }
            *guard = phase;
        }
    }

    pub fn set_current_file(&self, rel_path: &str) {
        if let Ok(mut guard) = self.current_file.write() {
            *guard = rel_path.to_string();
        }
    }

    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.snapshot_at(Instant::now())
    }

    fn snapshot_at(&self, now: Instant) -> TelemetrySnapshot {
        let elapsed_secs = now
            .saturating_duration_since(self.started_instant)
            .as_secs_f64();
        let src_read = self.source_bytes_read.load(Ordering::Relaxed);
        let source_io_bytes_read = self.source_io_bytes_read.load(Ordering::Relaxed);
        let final_source_recheck_bytes = self.final_source_recheck_bytes.load(Ordering::Relaxed);
        let phase = self
            .phase
            .read()
            .map(|g| *g)
            .unwrap_or(JobPhase::Prechecking);

        let mut destinations: Vec<DestinationTelemetry> = self
            .dest_counters
            .iter()
            .map(|d| DestinationTelemetry {
                label: d.label.clone(),
                resolved_path: d.resolved_path.clone(),
                bytes_written: d.bytes_written.load(Ordering::Relaxed),
                bytes_verified: d.bytes_verified.load(Ordering::Relaxed),
                write_mbps: 0.0,
                readback_mbps: 0.0,
                completed_files: d.completed_files.load(Ordering::Relaxed),
                verification_status: d.verification_status.read().map(|s| *s).unwrap_or_default(),
                outcome: d.outcome.read().map(|value| *value).unwrap_or_default(),
                error: d
                    .error
                    .read()
                    .map(|value| value.clone())
                    .unwrap_or_default(),
            })
            .collect();

        let (mut source_read_mbps, mut final_source_recheck_mbps) = (0.0, 0.0);
        if let Ok(mut meters) = self.speed_meters.lock() {
            // Defensive reset if a caller modified the public phase lock.
            if meters.phase != phase {
                *meters = TransferSpeedMeters::new(
                    now,
                    phase,
                    source_io_bytes_read,
                    final_source_recheck_bytes,
                    &destinations
                        .iter()
                        .map(|d| (d.bytes_written, d.bytes_verified))
                        .collect::<Vec<_>>(),
                );
            }
            if matches!(phase, JobPhase::Copying | JobPhase::Verifying) {
                source_read_mbps = meters.source.update(now, source_io_bytes_read);
                for (destination, (write, readback)) in
                    destinations.iter_mut().zip(&mut meters.destinations)
                {
                    if stopped_destination(destination.outcome) || destination.error.is_some() {
                        continue;
                    }
                    destination.write_mbps = write.update(now, destination.bytes_written);
                    destination.readback_mbps = readback.update(now, destination.bytes_verified);
                }
            } else if phase == JobPhase::FinalSourceRecheck {
                final_source_recheck_mbps =
                    meters.final_source.update(now, final_source_recheck_bytes);
            }
        }
        let throughput_mbps = source_read_mbps;
        let eta_seconds = phase_eta(
            phase,
            self.total_bytes,
            final_source_recheck_bytes,
            final_source_recheck_mbps,
            &destinations,
        );
        let current_file = self
            .current_file
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        TelemetrySnapshot {
            job_id: self.job_id.clone(),
            phase,
            current_file,
            total_files: self.total_files,
            completed_files: self.completed_files.load(Ordering::Relaxed),
            total_bytes: self.total_bytes,
            source_bytes_read: src_read,
            source_io_bytes_read,
            source_read_mbps,
            final_source_recheck_bytes,
            final_source_recheck_mbps,
            elapsed_secs,
            throughput_mbps,
            eta_seconds,
            retries_triggered: self.retries_triggered.load(Ordering::Relaxed),
            safe_to_format: self.safe_to_format.load(Ordering::Relaxed),
            safe_format_reasons: self
                .safe_format_reasons
                .read()
                .map(|r| r.clone())
                .unwrap_or_default(),
            destinations,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koalacopy_report::TransferOutcome;

    fn control() -> Arc<JobControlAndTelemetry> {
        JobControlAndTelemetry::new(
            "rates".into(),
            4,
            400_000_000,
            vec![("A".into(), "A:/".into()), ("B".into(), "B:/".into())],
        )
    }

    fn phase_start(control: &JobControlAndTelemetry, phase: JobPhase) -> Instant {
        control.set_phase(phase);
        control
            .speed_meters
            .lock()
            .unwrap()
            .source
            .samples
            .front()
            .unwrap()
            .at
    }

    #[test]
    fn independent_rates_use_actual_source_io_and_each_destination_counter() {
        let c = control();
        let now = phase_start(&c, JobPhase::Copying);
        c.source_io_bytes_read.store(200_000_000, Ordering::Relaxed);
        c.source_bytes_read.store(25_000_000, Ordering::Relaxed);
        c.dest_counters[0]
            .bytes_written
            .store(100_000_000, Ordering::Relaxed);
        c.dest_counters[1]
            .bytes_written
            .store(50_000_000, Ordering::Relaxed);
        let snap = c.snapshot_at(now + Duration::from_secs(1));
        assert_eq!(snap.source_read_mbps, 200.0);
        assert_eq!(snap.throughput_mbps, snap.source_read_mbps);
        assert_eq!(snap.source_io_bytes_read, 200_000_000);
        assert_eq!(snap.source_bytes_read, 25_000_000);
        assert_eq!(snap.destinations[0].write_mbps, 100.0);
        assert_eq!(snap.destinations[1].write_mbps, 50.0);
        assert_eq!(snap.destinations[0].readback_mbps, 0.0);
        assert_eq!(snap.eta_seconds, None);
    }

    #[test]
    fn phase_transition_separates_source_read_from_target_readback() {
        let c = control();
        let now = phase_start(&c, JobPhase::Copying);
        c.source_io_bytes_read.store(200_000_000, Ordering::Relaxed);
        assert_eq!(
            c.snapshot_at(now + Duration::from_secs(1)).source_read_mbps,
            200.0
        );
        let verify_start = phase_start(&c, JobPhase::Verifying);
        c.dest_counters[0]
            .bytes_verified
            .store(100_000_000, Ordering::Relaxed);
        c.dest_counters[1]
            .bytes_verified
            .store(20_000_000, Ordering::Relaxed);
        let snap = c.snapshot_at(verify_start + Duration::from_secs(1));
        assert_eq!(snap.source_read_mbps, 0.0);
        assert_eq!(snap.throughput_mbps, 0.0);
        assert_eq!(snap.destinations[0].readback_mbps, 100.0);
        assert_eq!(snap.destinations[1].readback_mbps, 20.0);
        assert_eq!(snap.eta_seconds, None);
    }

    #[test]
    fn final_source_recheck_has_independent_progress_speed_and_no_false_zero_eta() {
        let c = control();
        c.source_bytes_read.store(c.total_bytes, Ordering::Relaxed);
        c.source_io_bytes_read
            .store(c.total_bytes, Ordering::Relaxed);
        for destination in &c.dest_counters {
            destination
                .bytes_written
                .store(c.total_bytes, Ordering::Relaxed);
            destination
                .bytes_verified
                .store(c.total_bytes, Ordering::Relaxed);
        }
        let now = phase_start(&c, JobPhase::FinalSourceRecheck);
        c.final_source_recheck_bytes
            .store(100_000_000, Ordering::Relaxed);
        let snap = c.snapshot_at(now + Duration::from_secs(1));
        assert_eq!(snap.phase, JobPhase::FinalSourceRecheck);
        assert_eq!(snap.final_source_recheck_bytes, 100_000_000);
        assert_eq!(snap.final_source_recheck_mbps, 100.0);
        assert_eq!(snap.source_read_mbps, 0.0);
        assert_eq!(snap.eta_seconds, Some(3));
        assert!(snap
            .destinations
            .iter()
            .all(|d| d.write_mbps == 0.0 && d.readback_mbps == 0.0));
        c.final_source_recheck_bytes
            .store(c.total_bytes, Ordering::Relaxed);
        assert_eq!(
            c.snapshot_at(now + Duration::from_secs(2)).eta_seconds,
            None
        );
        c.set_phase(JobPhase::GeneratingMhlAndReports);
        assert_eq!(c.snapshot().eta_seconds, None);
        assert!(!c.snapshot().safe_to_format);
    }

    #[test]
    fn failed_destination_remains_visible_and_prevents_a_completion_eta() {
        let c = control();
        let now = phase_start(&c, JobPhase::Verifying);
        c.dest_counters[0]
            .bytes_verified
            .store(100_000_000, Ordering::Relaxed);
        c.dest_counters[1]
            .bytes_written
            .store(42, Ordering::Relaxed);
        *c.dest_counters[1].outcome.write().unwrap() = TransferOutcome::Failed;
        *c.dest_counters[1].error.write().unwrap() = Some("disconnected".into());
        let snap = c.snapshot_at(now + Duration::from_secs(1));
        assert_eq!(snap.destinations.len(), 2);
        assert_eq!(snap.destinations[1].bytes_written, 42);
        assert_eq!(snap.destinations[1].outcome, TransferOutcome::Failed);
        assert_eq!(snap.destinations[1].error.as_deref(), Some("disconnected"));
        assert_eq!(snap.destinations[1].write_mbps, 0.0);
        assert_eq!(snap.destinations[0].readback_mbps, 100.0);
        assert_eq!(snap.eta_seconds, None);
    }

    #[test]
    fn speed_meter_handles_retry_reset_idle_and_frequent_snapshots() {
        let now = Instant::now();
        let mut meter = SlidingSpeedMeter::new(now, 0);
        assert_eq!(
            meter.update(now + Duration::from_secs(1), 100_000_000),
            100.0
        );
        assert_eq!(
            meter.update(now + Duration::from_millis(1500), 10_000_000),
            0.0
        );
        assert_eq!(
            meter.update(now + Duration::from_millis(2500), 20_000_000),
            10.0
        );
        assert_eq!(meter.update(now + Duration::from_secs(5), 20_000_000), 0.0);
        let mut frequent = SlidingSpeedMeter::new(now, 0);
        for tick in 1..=10_000 {
            frequent.update(now + Duration::from_millis(tick), tick * 1000);
        }
        assert!(frequent.samples.len() <= 22);
        assert!(frequent.smoothed_mbps.is_finite());
        assert_eq!(remaining_eta(1, 1000.0), Some(1));
        assert_eq!(remaining_eta(0, 1000.0), None);
        assert_eq!(remaining_eta(10, 0.0), None);
    }

    #[test]
    fn old_snapshot_json_defaults_new_counters_without_inventing_io_evidence() {
        let c = control();
        let mut json = serde_json::to_value(c.snapshot()).unwrap();
        for key in [
            "source_io_bytes_read",
            "source_read_mbps",
            "final_source_recheck_bytes",
            "final_source_recheck_mbps",
        ] {
            json.as_object_mut().unwrap().remove(key);
        }
        json["throughput_mbps"] = serde_json::json!(123.0);
        for destination in json["destinations"].as_array_mut().unwrap() {
            destination.as_object_mut().unwrap().remove("write_mbps");
            destination.as_object_mut().unwrap().remove("readback_mbps");
        }
        let old: TelemetrySnapshot = serde_json::from_value(json).unwrap();
        assert_eq!(old.throughput_mbps, 123.0);
        assert_eq!(old.source_read_mbps, 0.0);
        assert_eq!(old.source_io_bytes_read, 0);
        assert_eq!(old.final_source_recheck_bytes, 0);
        assert_eq!(old.destinations[0].write_mbps, 0.0);
        assert_eq!(old.destinations[0].readback_mbps, 0.0);
    }
}
