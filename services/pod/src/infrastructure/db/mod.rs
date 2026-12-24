pub mod pod_repo;
pub mod otp_repo;
pub mod pickup_repo;
pub mod telemetry_repo;
pub mod outbox;

pub use pod_repo::PgPodRepository;
pub use otp_repo::PgOtpRepository;
pub use pickup_repo::PgPickupRepository;
pub use telemetry_repo::PgTelemetryRepository;

/// A broken uniqueness rule is the caller's conflict, not a server fault.
fn save_failure(e: sqlx::Error, proof_id: uuid::Uuid) -> anyhow::Error {
    if e.as_database_error().is_some_and(|d| d.is_unique_violation()) {
        crate::domain::repositories::ProofConflict(proof_id).into()
    } else {
        e.into()
    }
}
