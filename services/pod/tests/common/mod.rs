use async_trait::async_trait;
use uuid::Uuid;

/// driver-ops stand-in: the driver holds the job.
pub struct Holds;

#[async_trait]
impl logisticos_pod::domain::repositories::JobHolderSource for Holds {
    async fn holds(
        &self,
        _tenant_id: Uuid,
        _shipment_id: Uuid,
        _driver_id: Uuid,
        _leg: logisticos_pod::domain::repositories::JobLeg,
        _task_id: Option<Uuid>,
    ) -> anyhow::Result<bool> {
        Ok(true)
    }
}
