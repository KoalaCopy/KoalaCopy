pub mod camera;
mod camera_sources;
pub mod engine;
pub mod recovery;
pub mod safety;
pub(crate) mod source_prefetch;
pub mod store;
pub mod telemetry;
pub mod template;

pub use camera::{detect_camera_card, CameraSignature};
pub use camera_sources::{discover_camera_sources, CameraSourceCandidate};
pub use engine::{
    run_offload_job, run_offload_job_with_control, scan_job_source, ConflictPolicy,
    DestinationSpec, EngineError, FaultInjector, NoopFaultInjector, OffloadJobConfig, VerifyMode,
};
pub use recovery::{
    validate_destination_binding, ClaimedQueueJob, DurableQueueRecord, EnqueueQueueJob,
    PathBinding, QueueAttempt, QueueState, ResolvedDestination, SourceFileSnapshot, SourceSnapshot,
};
pub use safety::inspect_source_scope;
pub use store::{StateStore, StoreError, WorkflowPreset};
pub use telemetry::{DestinationTelemetry, JobControlAndTelemetry, JobPhase, TelemetrySnapshot};
pub use template::{resolve_naming_template, NamingContext};
