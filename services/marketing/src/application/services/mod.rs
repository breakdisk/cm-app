use std::sync::Arc;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use logisticos_errors::{AppError, AppResult};
use logisticos_events::topics;
use logisticos_types::TenantId;

use crate::domain::{
    entities::{Campaign, CampaignId, CampaignRecipient, Channel, JourneyEnrollment, MessageTemplate, TargetingRule, WeeklyStat},
    repositories::CampaignRepository,
};

/// Minimal Kafka publisher interface — keeps the service testable.
#[async_trait::async_trait]
pub trait EventPublisher: Send + Sync {
    async fn publish(&self, topic: &str, key: &str, payload: &[u8]) -> anyhow::Result<()>;
}

#[derive(Debug, Deserialize)]
pub struct CreateCampaignCommand {
    pub name:         String,
    pub description:  Option<String>,
    pub channel:      Channel,
    pub template:     MessageTemplate,
    pub targeting:    TargetingRule,
}

#[derive(Debug, Deserialize)]
pub struct ScheduleCampaignCommand {
    pub scheduled_at: DateTime<Utc>,
}

/// The key one run of a journey's send step is sent under. Reading the same due
/// enrollment again (a crash before the step advanced, or a second replica)
/// gives the same key. Enrolling the customer again, or looping back to the
/// step, gives a new one, because both set a new due time.
pub fn journey_send_key(enrollment: &JourneyEnrollment, step_order: i32) -> Uuid {
    let due = enrollment.next_action_at.map_or(0, |t| t.timestamp_micros());
    Uuid::new_v5(&enrollment.id, format!("{step_order}/{due}").as_bytes())
}

pub struct CampaignService {
    repo:      Arc<dyn CampaignRepository>,
    publisher: Arc<dyn EventPublisher>,
}

impl CampaignService {
    pub fn new(repo: Arc<dyn CampaignRepository>, publisher: Arc<dyn EventPublisher>) -> Self {
        Self { repo, publisher }
    }

    pub async fn create(
        &self,
        tenant_id: &TenantId,
        created_by: Uuid,
        cmd: CreateCampaignCommand,
    ) -> AppResult<Campaign> {
        let campaign = Campaign::new(
            tenant_id.clone(),
            cmd.name,
            cmd.description,
            cmd.channel,
            cmd.template,
            cmd.targeting,
            created_by,
        );
        self.repo.save(&campaign).await.map_err(AppError::internal)?;
        Ok(campaign)
    }

    pub async fn get(&self, id: Uuid) -> AppResult<Campaign> {
        self.repo
            .find_by_id(&CampaignId::from_uuid(id))
            .await
            .map_err(AppError::internal)?
            .ok_or_else(|| AppError::NotFound { resource: "Campaign", id: id.to_string() })
    }

    /// The campaign, refused if it belongs to another tenant.
    pub async fn get_owned(&self, tenant_id: &TenantId, id: Uuid) -> AppResult<Campaign> {
        let campaign = self.get(id).await?;
        if &campaign.tenant_id != tenant_id {
            return Err(AppError::Forbidden { resource: "campaign".to_owned() });
        }
        Ok(campaign)
    }

    pub async fn list(&self, tenant_id: &TenantId, limit: i64, offset: i64) -> AppResult<Vec<Campaign>> {
        self.repo
            .list(tenant_id, limit.clamp(1, 100), offset.max(0))
            .await
            .map_err(AppError::internal)
    }

    pub async fn list_by_status(
        &self,
        tenant_id: &TenantId,
        status:    &crate::domain::entities::CampaignStatus,
    ) -> AppResult<Vec<Campaign>> {
        self.repo
            .list_by_status(tenant_id, status)
            .await
            .map_err(AppError::internal)
    }

    pub async fn schedule(
        &self,
        tenant_id: &TenantId,
        id:        Uuid,
        cmd:       ScheduleCampaignCommand,
    ) -> AppResult<Campaign> {
        self.transition(tenant_id, id, |c| c.schedule(cmd.scheduled_at)).await
    }

    /// Change the status of the tenant's own campaign, refusing if another
    /// request changed it since it was read. A plain save would let two activations both send, or let a
    /// late schedule put a sent campaign back in the poller's queue.
    async fn transition(
        &self,
        tenant_id: &TenantId,
        id:        Uuid,
        change:    impl FnOnce(&mut Campaign) -> anyhow::Result<()> + Send,
    ) -> AppResult<Campaign> {
        let mut campaign = self.get_owned(tenant_id, id).await?;
        let before = campaign.status.clone();
        change(&mut campaign).map_err(|e| AppError::BusinessRule(e.to_string()))?;
        let saved = self.repo
            .save_if_status(&campaign, &before)
            .await
            .map_err(AppError::internal)?;
        if !saved {
            return Err(AppError::BusinessRule(
                "Campaign was changed by another request — reload it and try again".to_owned(),
            ));
        }
        Ok(campaign)
    }

    /// Overwrite the explicit recipient list on a campaign.
    ///
    /// Called by the CDP audience-resolution path (both HTTP and MCP) after
    /// `CdpClient::resolve_audience` returns a populated list.  The campaign
    /// must still be in Draft or Scheduled state; activating it is a separate
    /// call so that the caller retains full control over the sequence.
    pub async fn patch_recipients(
        &self,
        id:         Uuid,
        recipients: Vec<CampaignRecipient>,
    ) -> AppResult<()> {
        let campaign = self.get(id).await?;
        if !matches!(
            campaign.status,
            crate::domain::entities::CampaignStatus::Draft
                | crate::domain::entities::CampaignStatus::Scheduled
        ) {
            return Err(AppError::BusinessRule(format!(
                "Cannot patch recipients on a campaign with status {:?}",
                campaign.status
            )));
        }
        let count = recipients.len();
        self.repo
            .patch_recipients(&campaign.id, recipients)
            .await
            .map_err(AppError::internal)?;
        tracing::debug!(campaign_id = %id, recipient_count = count, "Campaign recipients patched from CDP");
        Ok(())
    }

    /// Activate campaign — queues notification sends via Kafka → engagement service.
    ///
    /// `variant_plan`, when present, splits the audience into per-variant slices and
    /// publishes one CAMPAIGN_TRIGGERED event per slice carrying that variant's own
    /// `template_id`, instead of a single event where every recipient gets the base
    /// campaign template — this is what makes A/B tests actually deliver different
    /// content per variant rather than just recording variant assignment for stats.
    pub async fn activate(
        &self,
        tenant_id: &TenantId,
        id: Uuid,
        variant_plan: Option<Vec<(String, Vec<CampaignRecipient>)>>,
    ) -> AppResult<Campaign> {
        // Claims the send: of two concurrent activations only one gets past here.
        let campaign = self.transition(tenant_id, id, Campaign::activate).await?;

        // Publish CAMPAIGN_TRIGGERED event(s) so the engagement service starts sending.
        // Embed recipients with full contact details so the engagement consumer can
        // fan-out without a CDP lookup.  Also include `name` and `created_by` so the
        // engagement service can upsert an engagement.campaigns row before fan-out.
        // Embed recipients at the top level so the engagement consumer can read
        // `data["recipients"]` without unwrapping a nested targeting object.
        // `targeting` is omitted from the payload — recipients is the canonical
        // fan-out list after CDP resolution has already run.
        let base_payload = serde_json::json!({
            "campaign_id":  campaign.id.inner(),
            "tenant_id":    campaign.tenant_id.inner(),
            "name":         campaign.name,
            "created_by":   campaign.created_by,
            "channel":      campaign.channel,
            "subject":      campaign.template.subject,
            "variables":    campaign.template.variables,
        });

        match variant_plan {
            Some(plan) => {
                for (template_id, recipients) in plan {
                    if recipients.is_empty() {
                        continue;
                    }
                    let mut payload = base_payload.clone();
                    // Engagement ignores a repeated `id`. Each slice goes to
                    // different people, so each is an event of its own.
                    payload["id"] = serde_json::json!(Uuid::new_v4());
                    payload["template_id"] = serde_json::Value::String(template_id);
                    payload["recipients"]  = serde_json::to_value(&recipients)
                        .map_err(|e| AppError::internal(anyhow::anyhow!("Failed to serialize recipients: {}", e)))?;
                    let payload_bytes = serde_json::to_vec(&payload)
                        .map_err(|e| AppError::internal(anyhow::anyhow!("Failed to serialize CAMPAIGN_TRIGGERED: {}", e)))?;
                    self.publisher
                        .publish(
                            topics::CAMPAIGN_TRIGGERED,
                            &campaign.id.inner().to_string(),
                            &payload_bytes,
                        )
                        .await
                        .map_err(AppError::internal)?;
                }
            }
            None => {
                let mut payload = base_payload;
                payload["id"] = serde_json::json!(Uuid::new_v4());
                payload["template_id"] = serde_json::Value::String(campaign.template.template_id.clone());
                payload["recipients"]  = serde_json::to_value(&campaign.targeting.recipients)
                    .map_err(|e| AppError::internal(anyhow::anyhow!("Failed to serialize recipients: {}", e)))?;
                let payload_bytes = serde_json::to_vec(&payload)
                    .map_err(|e| AppError::internal(anyhow::anyhow!("Failed to serialize CAMPAIGN_TRIGGERED: {}", e)))?;
                self.publisher
                    .publish(
                        topics::CAMPAIGN_TRIGGERED,
                        &campaign.id.inner().to_string(),
                        &payload_bytes,
                    )
                    .await
                    .map_err(AppError::internal)?;
            }
        }

        tracing::info!(
            campaign_id = %campaign.id.inner(),
            reach = campaign.targeting.estimated_reach,
            channel = ?campaign.channel,
            "Campaign activated"
        );

        Ok(campaign)
    }

    pub async fn cancel(&self, tenant_id: &TenantId, id: Uuid) -> AppResult<Campaign> {
        self.transition(tenant_id, id, Campaign::cancel).await
    }

    /// Mark a campaign as completed after the engagement service finishes fan-out.
    /// Called when a `CAMPAIGN_COMPLETED` Kafka event is received.
    pub async fn complete(
        &self,
        id:              Uuid,
        total_sent:      u64,
        total_delivered: u64,
        total_failed:    u64,
        total_skipped:   u64,
    ) -> AppResult<Campaign> {
        let mut campaign = self.get(id).await?;
        campaign.complete(total_sent, total_delivered, total_failed, total_skipped);
        self.repo.save(&campaign).await.map_err(AppError::internal)?;
        Ok(campaign)
    }

    /// Return daily send totals per channel for the last 7 days.
    /// Powers the campaign volume chart in the Merchant Portal.
    pub async fn weekly_stats(&self, tenant_id: &TenantId) -> AppResult<Vec<WeeklyStat>> {
        self.repo.weekly_stats(tenant_id).await.map_err(AppError::internal)
    }

    /// Publish a single-recipient CAMPAIGN_TRIGGERED for the internal
    /// `trigger_for_recipient` endpoint, at most once per `idempotency_key`.
    /// `Ok(false)` means the key was already used and nothing was sent.
    ///
    /// The payload arrives fully assembled except for its `id`.
    pub async fn trigger_once(
        &self,
        campaign:        &Campaign,
        idempotency_key: Option<Uuid>,
        mut payload:     serde_json::Value,
    ) -> anyhow::Result<bool> {
        if let Some(key) = idempotency_key {
            if !self.repo.claim_trigger(campaign, key).await? {
                return Ok(false);
            }
        }

        // Engagement ignores a repeated `id`. A keyed send keeps one id across
        // retries, in case a publish that reported failure did arrive; without a
        // key every call is a send of its own.
        let event_id = match idempotency_key {
            Some(key) => Uuid::new_v5(&campaign.id.inner(), key.as_bytes()),
            None => Uuid::new_v4(),
        };
        payload["id"] = serde_json::json!(event_id);

        let published = match serde_json::to_vec(&payload) {
            Ok(bytes) => {
                self.publisher
                    .publish(topics::CAMPAIGN_TRIGGERED, &campaign.id.inner().to_string(), &bytes)
                    .await
            }
            Err(e) => Err(e.into()),
        };
        if published.is_err() {
            if let Some(key) = idempotency_key {
                if let Err(e) = self.repo.release_trigger(campaign, key).await {
                    tracing::warn!(err = %e, campaign_id = %campaign.id.inner(), %key,
                        "Could not release the trigger key; a retry will be treated as a duplicate");
                }
            }
        }
        published.map(|()| true)
    }

    /// Activate all scheduled campaigns whose `scheduled_at` has elapsed.
    /// Called every 60 s by the background poller in bootstrap.
    pub async fn activate_due_campaigns(&self) -> anyhow::Result<usize> {
        let due = self.repo.find_campaigns_due(50).await?;
        let count = due.len();
        for campaign in due {
            let id = campaign.id.inner();
            if let Err(e) = self.activate(&campaign.tenant_id, id, None).await {
                tracing::warn!(campaign_id = %id, err = %e, "Failed to auto-activate due campaign");
            } else {
                tracing::info!(campaign_id = %id, "Scheduled campaign auto-activated");
            }
        }
        Ok(count)
    }
}
