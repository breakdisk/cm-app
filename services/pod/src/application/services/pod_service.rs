use std::sync::Arc;
use logisticos_errors::{AppError, AppResult};
use logisticos_types::{Coordinates, DriverId, TenantId};
use logisticos_events::topics;
use uuid::Uuid;

use crate::{
    application::commands::{
        InitiatePodCommand, AttachSignatureCommand, AttachPhotoCommand,
        SubmitPodCommand, GenerateOtpCommand, VerifyOtpCommand, UploadUrlResponse,
        InitiatePickupCommand, SubmitPickupCommand,
    },
    domain::{
        entities::{ProofOfDelivery, PodPhoto, OtpCode, ProofOfPickup},
        events::{OutboxEvent, PodCaptured, PickupCaptured},
        repositories::{
            ProofConflict, PodRepository, OtpRepository, PickupRepository, TelemetryRepository, TelemetryEntry,
            ShipmentBillingContext, ShipmentBillingContextSource, JobHolderSource, JobLeg,
            BoxPriceAnswer, BoxPriceRequest, BoxPricing, PACKING_DELIVERY,
        },
        value_objects::{
            POD_GEOFENCE_METERS, OUT_OF_BOUNDS_HANDOVER_METERS,
            MAX_PHOTOS_PER_POD, MAX_PHOTO_SIZE_BYTES, JobHolderCheck,
            is_allowed_content_type, generate_otp, hash_otp, verify_otp,
            delivery_pin::{
                attempts_left, delivered_via, issue_decision, pin_requirement, DeliveryPinPolicy, IssueDecision,
                IssuedPin, live_pin_state, supersede_decision, PinRejection, SupersedeDecision, PinRequirement,
            },
        },
    },
    infrastructure::external::storage::StorageAdapter,
    infrastructure::external::sms::SmsAdapter,
};

/// Prefix of the refusal to pick up an unpaid box; the handler turns it into the
/// error code of the same name.
pub const BOX_NOT_PAID: &str = "BOX_NOT_PAID: ";

/// Prefix of the refusal of a packing delivery's cash; the handler answers 400.
pub const WRONG_PACKING_CASH: &str = "WRONG_PACKING_CASH: ";

/// `GET /v1/pod/pickup-payment`. `due_cents: null` = not known.
#[derive(Debug, serde::Serialize)]
pub struct PickupPayment {
    pub due_cents:   Option<i64>,
    pub currency:    String,
    pub paid_online: bool,
    pub required:    bool,
}

pub struct PodService {
    pod_repo:     Arc<dyn PodRepository>,
    otp_repo:     Arc<dyn OtpRepository>,
    pickup_repo:  Arc<dyn PickupRepository>,
    telemetry:    Arc<dyn TelemetryRepository>,
    /// Bucket for Proof-of-Delivery photos (`logisticos-pod-photos`).
    pod_storage:  Arc<dyn StorageAdapter>,
    /// Separate bucket for Proof-of-Pickup photos (`logisticos-pop-photos`).
    /// Keeps pickup evidence partitioned from delivery evidence in R2.
    pop_storage:  Arc<dyn StorageAdapter>,
    sms:          Arc<dyn SmsAdapter>,
    /// Resolves the shipment's billing track + declared value from order-intake
    /// at POP initiation. `None` when `ORDER_INTAKE_URL` is unset, in which case
    /// POP falls back to the client-supplied classification.
    shipment_ctx: Option<Arc<dyn ShipmentBillingContextSource>>,
    /// Delivery PIN policy — required, lifetime, attempts. `DELIVERY_PIN__*`.
    pin_policy:   DeliveryPinPolicy,
    /// `REQUIRE_BOX_PAYMENT`: refuse to complete the pickup of an unpaid box.
    require_box_payment: bool,
    /// Who holds a job, from driver-ops. `None` when its URL is unset.
    job_holder: Option<Arc<dyn JobHolderSource>>,
    holder_check: JobHolderCheck,
    /// order-intake's repricing. `None` when its URL is unset.
    box_pricing: Option<Arc<dyn BoxPricing>>,
}

impl PodService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pod_repo:    Arc<dyn PodRepository>,
        otp_repo:    Arc<dyn OtpRepository>,
        pickup_repo: Arc<dyn PickupRepository>,
        telemetry:   Arc<dyn TelemetryRepository>,
        pod_storage: Arc<dyn StorageAdapter>,
        pop_storage: Arc<dyn StorageAdapter>,
        sms:         Arc<dyn SmsAdapter>,
        shipment_ctx: Option<Arc<dyn ShipmentBillingContextSource>>,
        pin_policy:  DeliveryPinPolicy,
    ) -> Self {
        Self {
            pod_repo, otp_repo, pickup_repo, telemetry, pod_storage, pop_storage, sms, shipment_ctx, pin_policy, require_box_payment: false,
            job_holder: None, holder_check: JobHolderCheck::Enforce, box_pricing: None }
    }

    #[must_use]
    pub fn with_box_pricing(mut self, pricing: Option<Arc<dyn BoxPricing>>) -> Self {
        self.box_pricing = pricing;
        self
    }

    #[must_use]
    pub fn requiring_box_payment(mut self, required: bool) -> Self {
        self.require_box_payment = required;
        self
    }

    #[must_use]
    pub fn checking_job_holder(mut self, source: Option<Arc<dyn JobHolderSource>>, check: JobHolderCheck) -> Self {
        self.job_holder = source;
        self.holder_check = check;
        self
    }

    /// Only the driver who holds a job may file its proof or read what is due.
    /// `false`: not confirmed, let through by `JOB_HOLDER_CHECK=report`.
    async fn check_holder(
        &self,
        tenant_id:   Uuid,
        shipment_id: Uuid,
        driver_id:   Uuid,
        leg:         JobLeg,
        task_id:     Option<Uuid>,
    ) -> AppResult<bool> {
        let answer = match self.job_holder.as_ref() {
            Some(source) => source.holds(tenant_id, shipment_id, driver_id, leg, task_id).await,
            None => Err(anyhow::anyhow!("SERVICES__DRIVER_OPS_URL is not set")),
        };
        let refusal = match answer {
            Ok(true) => return Ok(true),
            Ok(false) => {
                tracing::warn!(%tenant_id, %shipment_id, %driver_id, leg = leg.as_str(), ?task_id, "driver does not hold this job");
                AppError::BusinessRule("This job is not assigned to you".into())
            }
            Err(e) => {
                tracing::warn!(error = %e, %tenant_id, %shipment_id, %driver_id, leg = leg.as_str(), ?task_id, "job holder could not be checked with driver-ops");
                AppError::ServiceUnavailable(
                    "Your job assignment could not be checked. Nothing was recorded; retry the request.".into(),
                )
            }
        };
        if self.holder_check == JobHolderCheck::Report {
            tracing::warn!(%shipment_id, %driver_id, would_refuse = %refusal, "JOB_HOLDER_CHECK=report: let through");
            return Ok(false);
        }
        Err(refusal)
    }

    /// Step 1: Driver initiates POD capture at delivery location.
    /// GPS coordinates are validated against the delivery address geofence.
    pub async fn initiate(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        cmd: InitiatePodCommand,
        delivery_lat: f64,
        delivery_lng: f64,
    ) -> AppResult<ProofOfDelivery> {
        // One *active* POD per shipment. The calling driver's own is returned, so
        // a replayed initiate creates no duplicate. An earlier driver's draft gives
        // way to the driver who holds the job now; a submitted one never does.
        check_text("recipient_name", &cmd.recipient_name, MAX_NAME_CHARS)?;

        // The booking decides whose shipment this is, never who wrote a row first.
        let booking = self.verified_booking(tenant_id.inner(), cmd.shipment_id).await?;

        let existing = self.pod_repo.find_by_shipment(tenant_id.inner(), cmd.shipment_id).await.map_err(AppError::Internal)?;
        // A lost answer must be repeatable, whatever has happened to the job since.
        if let Some(own) = existing.as_ref().filter(|p| p.driver_id == driver_id.inner()) {
            return Ok(own.clone());
        }
        let holds = self
            .check_holder(tenant_id.inner(), cmd.shipment_id, driver_id.inner(), JobLeg::Delivery, Some(cmd.task_id))
            .await?;
        let stranded = existing.as_ref().filter(|p| holds && p.status == crate::domain::entities::PodStatus::Draft).map(|p| p.id);
        if let Some(existing) = existing.filter(|_| stranded.is_none()) {
            return Err(AppError::BusinessRule(format!(
                "POD for shipment {} already initiated by another driver ({}). \
                 Ask ops to clear the stale draft before retrying.",
                cmd.shipment_id, existing.driver_id
            )));
        }

        // Geofence check — driver must be at the delivery address
        let driver_pos = Coordinates { lat: cmd.capture_lat, lng: cmd.capture_lng };
        let delivery_pos = Coordinates { lat: delivery_lat, lng: delivery_lng };
        let distance_m = driver_pos.distance_km(&delivery_pos) * 1000.0;
        let geofence_verified = distance_m <= POD_GEOFENCE_METERS;

        // OUT_OF_BOUNDS_HANDOVER — soft audit flag for distances > 50m.
        // Non-blocking: driver can still submit. Recorded on the entity and forwarded
        // in PodCaptured so payments billing can write it to workflow_metadata.
        let out_of_bounds_handover = distance_m > OUT_OF_BOUNDS_HANDOVER_METERS;

        tracing::info!(
            driver_id              = %driver_id,
            distance_m             = %distance_m,
            geofence_verified      = %geofence_verified,
            out_of_bounds_handover = %out_of_bounds_handover,
            "POD geofence check"
        );

        if out_of_bounds_handover {
            tracing::warn!(
                driver_id   = %driver_id,
                distance_m  = %distance_m,
                shipment_id = %cmd.shipment_id,
                "OUT_OF_BOUNDS_HANDOVER: driver is >{}m from delivery address; \
                 audit flag set on POD (non-blocking)",
                OUT_OF_BOUNDS_HANDOVER_METERS as u32
            );
        }

        let mut pod = ProofOfDelivery::new(
            tenant_id.inner(),
            cmd.shipment_id,
            cmd.task_id,
            driver_id.inner(),
            cmd.recipient_name,
            cmd.capture_lat,
            cmd.capture_lng,
            geofence_verified,
            out_of_bounds_handover,
            cmd.device_timestamp,
            cmd.requires_photo,
            cmd.requires_signature,
        );
        if let Some(due) = booking.due.filter(|_| booking.service_code == PACKING_DELIVERY) {
            pod.due_cents = Some(due.cents);
            pod.due_currency = Some(due.currency);
        }
        pod.service_code = Some(booking.service_code);

        match stranded {
            Some(draft) => {
                tracing::warn!(shipment_id = %pod.shipment_id, %driver_id, replaced = %draft, "unsubmitted POD of an earlier driver replaced");
                self.pod_repo.replace_draft(draft, &pod).await.map_err(save_error)?;
            }
            None => self.pod_repo.save(&pod).await.map_err(save_error)?,
        }
        Ok(pod)
    }

    /// Step 2a: Attach recipient signature to the POD.
    pub async fn attach_signature(&self, driver_id: &DriverId, tenant_id: &TenantId, cmd: AttachSignatureCommand) -> AppResult<()> {
        let mut pod = self.load_own_draft(driver_id, tenant_id, cmd.pod_id).await?;

        // Basic size check — signature data shouldn't exceed 500KB (compressed SVG/PNG)
        if cmd.signature_data.len() > 500 * 1024 {
            return Err(AppError::Validation("Signature data too large (max 500KB)".into()));
        }

        pod.attach_signature(cmd.signature_data);
        self.pod_repo.save(&pod).await.map_err(save_error)
    }

    /// Step 2b: Generate a pre-signed S3 upload URL for a delivery photo.
    /// Driver app uploads directly to S3; after upload, calls attach_photo.
    pub async fn get_upload_url(
        &self,
        pod_id: Uuid,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        content_type: &str,
    ) -> AppResult<UploadUrlResponse> {
        if !is_allowed_content_type(content_type) {
            return Err(AppError::Validation(format!(
                "Content type '{content_type}' not allowed. Use image/jpeg, image/png, or image/webp"
            )));
        }

        let pod = self.load_own_draft(driver_id, tenant_id, pod_id).await?;

        if pod.photos.len() >= MAX_PHOTOS_PER_POD {
            return Err(AppError::BusinessRule(format!(
                "Maximum of {MAX_PHOTOS_PER_POD} photos per POD"
            )));
        }

        let s3_key = format!(
            "{}{}.{}",
            pod.upload_key_prefix(),
            Uuid::new_v4(),
            if content_type.contains("png") { "png" } else if content_type.contains("webp") { "webp" } else { "jpg" }
        );

        let presigned = self.pod_storage
            .presign_upload(&s3_key, content_type, 900)
            .await
            .map_err(AppError::Internal)?;

        Ok(UploadUrlResponse {
            upload_url: presigned.url,
            s3_key,
            upload_headers: presigned.headers,
        })
    }

    /// A presigned PUT for a whole-home survey photo — condition evidence or
    /// an access constraint. Keyed under the tenant and shipment, which is
    /// what order-intake checks before it records the photo against the move.
    pub async fn survey_upload_url(&self, tenant_id: &TenantId, shipment_id: Uuid, content_type: &str) -> AppResult<UploadUrlResponse> {
        if !is_allowed_content_type(content_type) {
            return Err(AppError::Validation("A survey photo is a JPEG, PNG or WebP".into()));
        }
        let s3_key = survey_key(tenant_id.inner(), shipment_id, content_type);
        let presigned = self.pod_storage
            .presign_upload(&s3_key, content_type, 900)
            .await
            .map_err(AppError::Internal)?;
        Ok(UploadUrlResponse { upload_url: presigned.url, s3_key, upload_headers: presigned.headers })
    }

    /// Viewable URLs for survey photos, an hour each. Only `survey/` keys:
    /// this is not a way to read a POD's evidence.
    pub async fn survey_media_urls(&self, keys: &[String]) -> AppResult<std::collections::HashMap<String, String>> {
        let mut out = std::collections::HashMap::new();
        for key in keys.iter().filter(|k| is_survey_key(k)).take(100) {
            let url = self.pod_storage.presign_download(key, 3_600).await.map_err(AppError::Internal)?;
            out.insert(key.clone(), url);
        }
        Ok(out)
    }

    /// Step 2c: Register a completed photo upload (called after driver finishes S3 PUT).
    pub async fn attach_photo(&self, driver_id: &DriverId, tenant_id: &TenantId, cmd: AttachPhotoCommand) -> AppResult<()> {
        let mut pod = self.load_own_draft(driver_id, tenant_id, cmd.pod_id).await?;

        if cmd.size_bytes > MAX_PHOTO_SIZE_BYTES {
            return Err(AppError::Validation(format!(
                "Photo too large: {}MB max", MAX_PHOTO_SIZE_BYTES / 1_048_576
            )));
        }

        if !is_allowed_content_type(&cmd.content_type) {
            return Err(AppError::Validation("Invalid photo content type".into()));
        }

        // The view signs a link to whatever key is stored here.
        if !pod.owns_photo_key(&cmd.s3_key) {
            return Err(AppError::Validation("s3_key is not an upload of this POD".into()));
        }

        pod.attach_photo(PodPhoto {
            id: Uuid::new_v4(),
            s3_key: cmd.s3_key,
            content_type: cmd.content_type,
            size_bytes: cmd.size_bytes,
            uploaded_at: chrono::Utc::now(),
        });

        self.pod_repo.save(&pod).await.map_err(save_error)
    }

    /// Step 3: Submit the completed POD. Validates all required evidence is present,
    /// verifies OTP if provided, records COD collection, publishes event.
    pub async fn submit(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        cmd: SubmitPodCommand,
    ) -> AppResult<Uuid> {
        let mut pod = self.load_own_draft(driver_id, tenant_id, cmd.pod_id).await?;
        // The job may have gone to another driver since the draft was opened.
        self.check_holder(tenant_id.inner(), pod.shipment_id, driver_id.inner(), JobLeg::Delivery, Some(pod.task_id)).await?;
        check_text("recipient_name", &pod.recipient_name, MAX_NAME_CHARS)?;
        check_text("customer_email", cmd.customer_email.as_deref().unwrap_or(""), MAX_EMAIL_CHARS)?;
        check_text("customer_phone", &cmd.customer_phone, MAX_PHONE_CHARS)?;

        // Delivery PIN. Required unless DELIVERY_PIN__REQUIRED=false, and a PIN
        // that is supplied is always checked. Every POD is a delivery, so there
        // is no task type to exempt.
        //
        // A PIN is demanded only if it reached the recipient. Shipments booked
        // outside the customer app, with no SMS provider, never got one; those
        // deliveries are waived on photo evidence and tagged PIN_UNDELIVERED.
        // Packing is handed over for its exact fee: no PIN, but still a photo
        // or a signature.
        let packing = self.packing_due(tenant_id.inner(), &pod).await?;
        if let Some((due, currency)) = &packing {
            if cmd.cod_collected_cents.unwrap_or(0) != *due {
                return Err(AppError::Validation(format!(
                    "{WRONG_PACKING_CASH}Collect exactly {currency} {}.{:02} to complete this delivery",
                    due / 100,
                    due % 100,
                )));
            }
            let signed = pod.signature_data.as_deref().is_some_and(|s| !s.trim().is_empty());
            if !signed && !self.has_stored_photo(&pod).await? {
                return Err(AppError::BusinessRule("Take a photo or a signature to complete this delivery".into()));
            }
        }
        let pin_required = self.pin_policy.required && packing.is_none();
        let supplied_code = cmd
            .otp_code
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty() && packing.is_none());
        let live_pin = if supplied_code.is_none() && pin_required {
            self.otp_repo
                .find_active_by_shipment(pod.shipment_id, tenant_id.inner()).await
                .map_err(AppError::Internal)?
                .filter(OtpCode::is_valid)
                .map(|o| live_pin_state(o.delivered_via.as_deref()))
        } else {
            None
        };
        let mut pin_waived = false;
        let pin = match (
            pin_requirement(pin_required, supplied_code.is_some(), live_pin),
            supplied_code,
        ) {
            (PinRequirement::Check, Some(code)) => {
                Some(self.check_delivery_pin(tenant_id.inner(), pod.shipment_id, code).await?)
            }
            // Unreachable (Check means a code was supplied); refuse rather than skip.
            (PinRequirement::Check, None) | (PinRequirement::RefuseMissing, _) => {
                return Err(AppError::BusinessRule(PinRejection::Missing.message()));
            }
            (PinRequirement::RefuseNotIssued, _) => {
                return Err(AppError::BusinessRule(PinRejection::NotIssued.message()));
            }
            (PinRequirement::Waive, _) => {
                pod.waive_undelivered_pin().map_err(|e| AppError::BusinessRule(e.into()))?;
                // The waiver rests on the photo.
                if !self.has_stored_photo(&pod).await? {
                    return Err(AppError::BusinessRule(
                        "The delivery photo has not finished uploading. Wait for the upload, then submit again.".into(),
                    ));
                }
                pin_waived = true;
                tracing::warn!(
                    shipment_id = %pod.shipment_id,
                    pod_id      = %pod.id,
                    "Delivery PIN never reached the recipient — waived on photo evidence (PIN_UNDELIVERED)"
                );
                None
            }
            (PinRequirement::NotRequired, _) => None,
        };
        if let Some(otp) = &pin {
            pod.mark_otp_verified(otp.id);
        }

        // Record COD collection
        if let Some(amount) = cmd.cod_collected_cents {
            pod.record_cod(amount);
        }

        // Finalize — validates evidence completeness
        pod.submit().map_err(|e| AppError::BusinessRule(e.to_string()))?;
        let pod_id = pod.id;

        // POD captured: payments reconciles COD and issues a payment receipt for
        // customer-booked shipments. Stored with the POD; the relay sends it, so
        // a Kafka outage neither fails the driver's submit nor loses the event.
        let event = OutboxEvent::new(pod.id, topics::POD_CAPTURED, "pod.captured", tenant_id.inner(), PodCaptured {
            pod_id:                 pod.id,
            shipment_id:            pod.shipment_id,
            task_id:                pod.task_id,
            tenant_id:              tenant_id.inner(),
            driver_id:              driver_id.inner(),
            recipient_name:         pod.recipient_name.clone(),
            has_signature:          pod.signature_data.is_some(),
            photo_count:            pod.photos.len(),
            otp_verified:           pod.otp_verified,
            cod_amount_cents:       pod.cod_collected_cents.unwrap_or(0),
            captured_at:            pod.captured_at.to_rfc3339(),
            // device_timestamp forwarded for chain-of-custody audit; absent on older clients.
            device_timestamp:       pod.device_timestamp.map(|t| t.to_rfc3339()),
            // Soft audit flag written to billing workflow_metadata by payments consumer.
            out_of_bounds_handover: pod.out_of_bounds_handover,
            tenant_code:            cmd.tenant_code.clone(),
            booked_by_customer:     cmd.booked_by_customer,
            customer_id:            cmd.customer_id,
            customer_email:         cmd.customer_email.clone(),
            // customer_phone from driver app task screen — enables payments/engagement
            // to send WhatsApp receipts without a cross-service customer lookup.
            customer_phone:         cmd.customer_phone.clone(),
        })
        .map_err(AppError::Internal)?;
        if !self.pod_repo.save_submitted(&pod, &event).await.map_err(save_error)? {
            return Err(AppError::BusinessRule("POD has already been submitted".into()));
        }

        if pin_waived {
            if let Err(e) = self.telemetry.append(TelemetryEntry {
                tenant_id:        tenant_id.inner(),
                shipment_id:      pod.shipment_id,
                task_id:          Some(pod.task_id),
                driver_id:        Some(driver_id.inner()),
                event_type:       "POD_PIN_UNDELIVERED".into(),
                device_timestamp: cmd.device_timestamp.unwrap_or(pod.captured_at),
                server_timestamp: chrono::Utc::now(),
                lat:              Some(pod.capture_lat),
                lng:              Some(pod.capture_lng),
                metadata:         serde_json::json!({ "pin_exception": crate::domain::entities::proof::PIN_UNDELIVERED, "photo_count": pod.photos.len() }),
            }).await {
                tracing::warn!(error = %e, pod_id = %pod_id, "Failed to append POD_PIN_UNDELIVERED telemetry — non-fatal");
            }
        }

        // The PIN is burned only now. Burning it before the evidence check and the
        // save meant a missing photo or a failed write consumed the recipient's
        // PIN, and every retry was refused with no live PIN. The POD is already
        // final here (assert_draft refuses a second submit), so a failure below
        // leaves an unused PIN behind, never a stuck delivery.
        if let Some(mut otp) = pin {
            otp.mark_used();
            if let Err(e) = self.otp_repo.save(&otp).await {
                tracing::error!(error = %e, otp_id = %otp.id, "POD submitted but its delivery PIN was not marked used");
            }
        }

        // Append telemetry log entry (fire-and-forget — never block the POD submit).
        let device_ts = cmd.device_timestamp.unwrap_or(pod.captured_at);
        let telemetry_meta = if pod.out_of_bounds_handover {
            serde_json::json!({
                "telemetry_exception": "OUT_OF_BOUNDS_HANDOVER",
                "geofence_verified": pod.geofence_verified,
            })
        } else {
            serde_json::json!({
                "geofence_verified": pod.geofence_verified,
            })
        };
        if let Err(e) = self.telemetry.append(TelemetryEntry {
            tenant_id:        tenant_id.inner(),
            shipment_id:      pod.shipment_id,
            task_id:          Some(pod.task_id),
            driver_id:        Some(driver_id.inner()),
            event_type:       "pod_submitted".into(),
            device_timestamp: device_ts,
            server_timestamp: chrono::Utc::now(),
            lat:              Some(pod.capture_lat),
            lng:              Some(pod.capture_lng),
            metadata:         telemetry_meta,
        }).await {
            tracing::warn!(error = %e, pod_id = %pod_id, "Failed to append pod_submitted telemetry — non-fatal");
        }

        tracing::info!(
            pod_id = %pod_id,
            shipment_id = %pod.shipment_id,
            driver_id = %driver_id,
            out_of_bounds_handover = %pod.out_of_bounds_handover,
            "POD submitted"
        );
        Ok(pod_id)
    }

    // ── Proof of Pickup ────────────────────────────────────────────────────────

    /// What the driver is to collect before completing a pickup. Stores nothing.
    pub async fn pickup_payment(&self, driver_id: &DriverId, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<PickupPayment> {
        let due = self.verified_booking(tenant_id.inner(), shipment_id).await?.due;
        self.check_holder(tenant_id.inner(), shipment_id, driver_id.inner(), JobLeg::Pickup, None).await?;
        Ok(PickupPayment {
            due_cents:   due.as_ref().map(|d| d.cents),
            paid_online: due.as_ref().is_some_and(|d| d.paid_online),
            currency:    due.map_or_else(|| "PHP".into(), |d| d.currency),
            required:    self.require_box_payment,
        })
    }

    /// Step P1: Driver initiates a Proof of Pickup at the merchant/hub.
    /// Performs geofence + OUT_OF_BOUNDS_HANDOVER checks against the pickup address.
    pub async fn initiate_pickup(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        cmd: InitiatePickupCommand,
    ) -> AppResult<ProofOfPickup> {
        // Ownership first, and it is verified or refused: a POP written under the
        // wrong tenant would publish PICKUP_CAPTURED and move that shipment.
        let booking = self.verified_booking(tenant_id.inner(), cmd.shipment_id).await?;

        // Idempotency: return existing draft if this driver already started one.
        let existing = self.pickup_repo.find_by_shipment(tenant_id.inner(), cmd.shipment_id).await.map_err(AppError::Internal)?;
        let own = existing.as_ref().is_some_and(|p| p.driver_id == driver_id.inner());
        let holds = !own
            && self
                .check_holder(tenant_id.inner(), cmd.shipment_id, driver_id.inner(), JobLeg::Pickup, Some(cmd.task_id))
                .await?;
        // An earlier driver's draft does not stand in the way of who holds the job now.
        let existing = existing.filter(|p| !(holds && p.status == crate::domain::entities::PopStatus::Draft));
        if let Some(mut existing) = existing {
            if existing.driver_id == driver_id.inner() {
                // The draft keeps up with the booking: it may have been paid online since.
                if existing.status == crate::domain::entities::PopStatus::Draft {
                    if let Some(due) = booking.due {
                        if (existing.due_cents, existing.due_currency.as_deref()) != (Some(due.cents), Some(due.currency.as_str())) {
                            existing.due_cents = Some(due.cents);
                            existing.due_currency = Some(due.currency);
                            self.pickup_repo.save(&existing).await.map_err(save_error)?;
                        }
                    }
                }
                return Ok(existing);
            }
            return Err(AppError::BusinessRule(format!(
                "POP for shipment {} already initiated by another driver. Ask ops to clear the draft.",
                cmd.shipment_id
            )));
        }

        let driver_pos  = Coordinates { lat: cmd.capture_lat, lng: cmd.capture_lng };
        let pickup_pos  = Coordinates { lat: cmd.pickup_lat,  lng: cmd.pickup_lng  };
        let distance_m  = driver_pos.distance_km(&pickup_pos) * 1000.0;
        let geofence_verified       = distance_m <= POD_GEOFENCE_METERS;
        let out_of_bounds_handover  = distance_m > OUT_OF_BOUNDS_HANDOVER_METERS;

        tracing::info!(
            driver_id              = %driver_id,
            distance_m             = %distance_m,
            geofence_verified      = %geofence_verified,
            out_of_bounds_handover = %out_of_bounds_handover,
            "POP geofence check"
        );

        if out_of_bounds_handover {
            tracing::warn!(
                driver_id   = %driver_id,
                distance_m  = %distance_m,
                shipment_id = %cmd.shipment_id,
                "OUT_OF_BOUNDS_HANDOVER: driver is >{}m from pickup address; \
                 audit flag set on POP (non-blocking)",
                OUT_OF_BOUNDS_HANDOVER_METERS as u32
            );
        }

        // The handset is not authoritative for the billing track, nor for the
        // amount that debits that same driver's ledger: both come from the booking
        // that just proved this shipment is the caller's.
        let (service_code, declared_value_cents) =
            billing_from_booking(&booking, cmd.shipment_id, &cmd.service_code);

        let mut pop = ProofOfPickup::new(
            tenant_id.inner(),
            cmd.shipment_id,
            cmd.task_id,
            driver_id.inner(),
            cmd.capture_lat,
            cmd.capture_lng,
            geofence_verified,
            out_of_bounds_handover,
            cmd.declared_weight_g,
            service_code,
            declared_value_cents,
            cmd.device_timestamp,
        );
        if let Some(due) = booking.due {
            pop.due_cents = Some(due.cents);
            pop.due_currency = Some(due.currency);
        }

        self.pickup_repo.save(&pop).await.map_err(save_error)?;
        Ok(pop)
    }

    /// Whether one of this POD's own photos is really in the bucket:
    /// attach_photo only records the key the app names.
    async fn has_stored_photo(&self, pod: &ProofOfDelivery) -> AppResult<bool> {
        for key in pod.minted_photo_keys() {
            let found = self.pod_storage.object_exists(&key).await.map_err(|e| {
                tracing::warn!(error = %e, pod_id = %pod.id, "photo storage did not answer");
                AppError::ServiceUnavailable("The delivery photo could not be checked. Retry later.".into())
            })?;
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What a packing delivery collects, and `None` for every other delivery.
    /// Read from the booking only for a draft that does not carry it.
    async fn packing_due(&self, tenant_id: Uuid, pod: &ProofOfDelivery) -> AppResult<Option<(i64, String)>> {
        let stored = pod.due_cents.zip(pod.due_currency.clone());
        let (service, due) = match &pod.service_code {
            Some(service) if service != PACKING_DELIVERY || stored.is_some() => (service.clone(), stored),
            _ => {
                let booking = self.verified_booking(tenant_id, pod.shipment_id).await?;
                (booking.service_code, booking.due.map(|d| (d.cents, d.currency)))
            }
        };
        if service != PACKING_DELIVERY {
            return Ok(None);
        }
        due.map(Some).ok_or_else(|| {
            AppError::ServiceUnavailable("What is to be collected for this delivery is not known yet. Retry later.".into())
        })
    }

    /// The box sizes the driver may choose from at this pickup.
    pub async fn box_sizes(&self, driver_id: &DriverId, tenant_id: &TenantId, pop_id: Uuid) -> AppResult<BoxPriceAnswer> {
        let pop = self.open_own_pickup(driver_id, tenant_id, pop_id).await?;
        self.box_pricing()?.box_sizes(pop.shipment_id).await.map_err(pricing_down)
    }

    /// Prices the boxes at the door. With an agreed total, order-intake stores
    /// it and the pickup's amount due follows.
    pub async fn box_price(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        pop_id: Uuid,
        size_ids: Vec<String>,
        agreed_total_cents: Option<i64>,
    ) -> AppResult<BoxPriceAnswer> {
        let mut pop = self.open_own_pickup(driver_id, tenant_id, pop_id).await?;
        let request = BoxPriceRequest { size_ids, agreed_total_cents, actor_id: driver_id.inner() };
        let answer = self.box_pricing()?.box_price(pop.shipment_id, &request).await.map_err(pricing_down)?;
        if let (BoxPriceAnswer::Ok(price), Some(_)) = (&answer, agreed_total_cents) {
            let (Some(total), Some(currency)) = (price["total_cents"].as_i64(), price["currency"].as_str()) else {
                return Err(pricing_down(anyhow::anyhow!("order-intake's price names no total")));
            };
            // Less than the total when part is paid by card.
            pop.due_cents = Some(price["due_cents"].as_i64().unwrap_or(total));
            pop.due_currency = Some(currency.to_owned());
            self.pickup_repo.save(&pop).await.map_err(save_error)?;
        }
        Ok(answer)
    }

    /// The caller's own pickup, still open, for a job they still hold.
    async fn open_own_pickup(&self, driver_id: &DriverId, tenant_id: &TenantId, pop_id: Uuid) -> AppResult<ProofOfPickup> {
        let pop = self.pickup_repo.find_by_id(tenant_id.inner(), pop_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "POP", id: pop_id.to_string() })?;
        if pop.driver_id != driver_id.inner() {
            return Err(AppError::Forbidden { resource: "POP".into() });
        }
        if pop.status == crate::domain::entities::PopStatus::Submitted {
            return Err(AppError::BusinessRule("POP has already been submitted".into()));
        }
        self.check_holder(tenant_id.inner(), pop.shipment_id, driver_id.inner(), JobLeg::Pickup, Some(pop.task_id)).await?;
        Ok(pop)
    }

    fn box_pricing(&self) -> AppResult<&dyn BoxPricing> {
        self.box_pricing.as_deref().ok_or_else(|| pricing_down(anyhow::anyhow!("SERVICES__ORDER_INTAKE_URL is not set")))
    }

    /// The recipient's phone for a shipment, from the booking record.
    ///
    /// Resolved through the same verified lookup as POD/POP initiate
    /// (`verified_booking`): a foreign or missing shipment is NotFound, and an
    /// unverifiable one is a 503. There is no caller-supplied fallback: that is
    /// the hole this closes (a driver pointing the PIN at their own handset).
    pub async fn recipient_phone_for_shipment(&self, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<String> {
        let ctx = self.verified_booking(tenant_id.inner(), shipment_id).await?;
        if ctx.service_code == PACKING_DELIVERY {
            return Err(AppError::BusinessRule("A packing delivery needs no delivery PIN".into()));
        }

        ctx.customer_phone
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| {
                AppError::BusinessRule(format!(
                    "Shipment {shipment_id} has no recipient phone on the booking — \
                     cannot send a delivery PIN"
                ))
            })
    }

    /// The user who booked `shipment_id`, for the caller's tenant: `Some(id)`, or
    /// `None` when order-intake says the shipment is not this tenant's. Used to
    /// decide whether a merchant or customer may read the shipment's proofs.
    ///
    /// An outage, or an order-intake too old to name the booker, is a 503: an
    /// owner that cannot be verified is refused, never assumed.
    pub async fn shipment_booker(&self, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<Option<Uuid>> {
        match self.verified_booking(tenant_id.inner(), shipment_id).await {
            Ok(ctx) => ctx.merchant_id.map(Some).ok_or_else(|| {
                AppError::ServiceUnavailable(
                    "order-intake did not name the shipment's booker; ownership cannot be verified. Retry later.".into(),
                )
            }),
            Err(AppError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The booking of a shipment, for the caller's tenant, or a refusal. Ownership is
    /// verified or refused, never assumed:
    ///
    /// - order-intake answers and the booking's tenant is the caller's: proceed;
    /// - the shipment is missing or another tenant's (`ShipmentNotFound`): 404;
    /// - anything else (outage, timeout, 5xx, malformed body, no `tenant_id`, or no
    ///   order-intake configured): 503, retry later.
    ///
    /// A POD/POP written for another tenant's shipment is not inert: it publishes
    /// events that move that shipment. The courier loses nothing by the 503: the
    /// driver app queues POD/POP and retries with backoff, with `device_timestamp`
    /// taken at capture.
    async fn verified_booking(&self, tenant_id: Uuid, shipment_id: Uuid) -> AppResult<ShipmentBillingContext> {
        let Some(source) = self.shipment_ctx.as_ref() else {
            tracing::error!(shipment_id = %shipment_id, "SERVICES__ORDER_INTAKE_URL is not set — shipment ownership cannot be verified");
            return Err(AppError::ServiceUnavailable(
                "SERVICES__ORDER_INTAKE_URL is not set — shipment ownership cannot be verified, \
                 so evidence cannot be opened. Retry later."
                    .into(),
            ));
        };
        match source.fetch(tenant_id, shipment_id).await {
            Ok(ctx) => Ok(ctx),
            Err(e) => {
                if let Some(refusal) = ownership_refusal(&e, shipment_id) {
                    return Err(refusal);
                }
                tracing::warn!(error = %e, shipment_id = %shipment_id, "shipment ownership could not be verified with order-intake; refusing (503)");
                Err(AppError::ServiceUnavailable(
                    "Shipment ownership could not be verified (order-intake did not answer \
                     usably). Nothing was recorded; retry the request."
                        .into(),
                ))
            }
        }
    }

    /// Step P2: Driver submits a completed Proof of Pickup.
    /// Validates barcode, records weight, publishes PickupCaptured event.
    pub async fn submit_pickup(
        &self,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        cmd:       SubmitPickupCommand,
        tenant_code: String,
    ) -> AppResult<Uuid> {
        let mut pop = self.pickup_repo.find_by_id(tenant_id.inner(), cmd.pop_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "POP", id: cmd.pop_id.to_string() })?;

        if pop.driver_id != driver_id.inner() {
            return Err(AppError::Forbidden { resource: "POP".into() });
        }
        if pop.status == crate::domain::entities::PopStatus::Submitted {
            return Err(AppError::BusinessRule("POP has already been submitted".into()));
        }
        self.check_holder(tenant_id.inner(), pop.shipment_id, driver_id.inner(), JobLeg::Pickup, Some(pop.task_id)).await?;
        // A stored amount is read again when cash is reported, or payment is required.
        let read_again = pop.due_cents.is_some() && (cmd.cash_collected_cents.is_some() || self.require_box_payment);
        // Required, and not known when the pickup was opened: ask again, and
        // refuse for now rather than let an unpaid box through.
        if self.require_box_payment && pop.due_cents.is_none() {
            let due = self.verified_booking(tenant_id.inner(), pop.shipment_id).await?.due.ok_or_else(|| {
                AppError::ServiceUnavailable(
                    "What is to be collected for this pickup is not known yet. Retry later.".into(),
                )
            })?;
            pop.due_cents = Some(due.cents);
            pop.due_currency = Some(due.currency);
        }

        // A price agreed at the door may be in order-intake and not stored here,
        // so what was collected is compared with what the booking says now.
        let mut paid_in_full = false;
        if let Some(stored) = pop.due_cents.filter(|_| read_again) {
            match self.verified_booking(tenant_id.inner(), pop.shipment_id).await {
                Ok(ctx) => {
                    if let Some(due) = ctx.due {
                        paid_in_full = due.paid_online && due.cents == 0;
                        pop.due_cents = Some(due.cents);
                        pop.due_currency = Some(due.currency);
                    }
                }
                // An answer, not an outage: the booking is gone or not this company's.
                Err(e @ AppError::NotFound { .. }) => return Err(e),
                Err(e) => match cmd.cash_collected_cents {
                    // Another amount and no way to confirm what is owed: retry.
                    Some(cents) if cents != stored && stored > 0 => return Err(e),
                    // An outage must not stop every ordinary pickup.
                    None if stored == 0 => tracing::warn!(pop_id = %pop.id, shipment_id = %pop.shipment_id, error = %e,
                        "amount due not confirmed with order-intake; nothing was due when stored"),
                    // The stored amount stands while order-intake is away.
                    _ => {}
                },
            }
        }

        // An air box is booked as `express`, so an amount due takes cash whatever
        // the service; it must be exactly that amount.
        match (cmd.cash_collected_cents, pop.due_cents.filter(|d| *d > 0)) {
            (Some(0), _) if paid_in_full => {}
            (Some(_), _) if paid_in_full => {
                return Err(AppError::Validation("Paid by card. Collect nothing.".into()));
            }
            (Some(cents), Some(due)) if cents != due => {
                return Err(AppError::Validation(format!("cash_collected_cents must be {due}, the amount due")));
            }
            (Some(_), Some(_)) | (None, None) => {}
            (Some(cents), None) => check_cash_collected(&pop.service_code, cents)?,
            (None, Some(due)) if self.require_box_payment => {
                return Err(AppError::BusinessRule(format!(
                    "{BOX_NOT_PAID}collect {:.2} {} in cash to complete this pickup",
                    due as f64 / 100.0,
                    pop.due_currency.as_deref().unwrap_or("PHP"),
                )));
            }
            (None, Some(due)) => {
                tracing::warn!(pop_id = %pop.id, shipment_id = %pop.shipment_id, due_cents = due,
                    "box picked up without a reported payment (REQUIRE_BOX_PAYMENT is off)");
            }
        }
        check_text("scanned_barcode", &cmd.scanned_barcode, MAX_REFERENCE_CHARS)?;
        if cmd.photo_s3_key.as_deref().is_some_and(|key| !pop.owns_photo_key(key)) {
            return Err(AppError::Validation("photo_s3_key is not an upload of this POP".into()));
        }
        pop.cash_collected_cents = cmd.cash_collected_cents;

        pop.record_scan(cmd.scanned_barcode.clone());

        if let Some(actual_g) = cmd.actual_weight_g {
            let declared_g = pop.declared_weight_g.unwrap_or(actual_g);
            pop.record_weight(actual_g, declared_g);
        }

        if let Some(ref key) = cmd.photo_s3_key {
            pop.attach_photo(key.clone(), cmd.photo_size_bytes.unwrap_or(0));
        }

        // AR dimensioning (driver app VERIFY mode) — persisted for the POP
        // size/quantity/anti-fraud audit. All fields optional.
        if cmd.verified_length_cm.is_some() || cmd.box_quantity.is_some() {
            pop.record_dimensions(
                cmd.verified_length_cm,
                cmd.verified_width_cm,
                cmd.verified_height_cm,
                cmd.verified_cbm,
                cmd.volumetric_weight_kg,
                cmd.box_quantity,
                cmd.dimension_integrity.clone(),
            );
        }

        // Override device_timestamp if provided at submit time (more accurate).
        if cmd.device_timestamp.is_some() {
            pop.device_timestamp = cmd.device_timestamp;
        }

        pop.submit();
        let pop_id = pop.id;

        // PickupCaptured: driver-ops marks the task IN_PROGRESS; payments opens
        // the billing chain of custody for Track A/B invoicing.
        let event = OutboxEvent::new(pop.id, topics::PICKUP_CAPTURED, "pickup.captured", tenant_id.inner(), PickupCaptured {
            pop_id:               pop.id,
            shipment_id:          pop.shipment_id,
            task_id:              pop.task_id,
            tenant_id:            tenant_id.inner(),
            driver_id:            driver_id.inner(),
            geofence_verified:    pop.geofence_verified,
            out_of_bounds_handover: pop.out_of_bounds_handover,
            barcode_scanned:      pop.barcode_scanned,
            // Billing routing — "balikbayan" triggers Track A driver ledger debit.
            service_code:         pop.service_code.clone(),
            declared_value_cents: pop.declared_value_cents,
            cash_collected_cents: pop.cash_collected_cents,
            due_cents:            pop.due_cents,
            due_currency:         pop.due_currency.clone(),
            actual_weight_g:      pop.actual_weight_g,
            declared_weight_g:    pop.declared_weight_g,
            weight_overage_ratio: pop.weight_overage_ratio(),
            photo_s3_key:         pop.photo_s3_key.clone(),
            captured_at:          pop.captured_at.to_rfc3339(),
            device_timestamp:     pop.device_timestamp.map(|t| t.to_rfc3339()),
            tenant_code,
        })
        .map_err(AppError::Internal)?;
        if !self.pickup_repo.save_submitted(&pop, &event).await.map_err(save_error)? {
            return Err(AppError::BusinessRule("POP has already been submitted".into()));
        }

        // Append telemetry log (fire-and-forget).
        let device_ts = pop.device_timestamp.unwrap_or(pop.captured_at);
        let mut tele_meta = serde_json::json!({
            "scanned_barcode": pop.scanned_barcode,
            "geofence_verified": pop.geofence_verified,
        });
        if pop.out_of_bounds_handover {
            tele_meta["telemetry_exception"] = serde_json::json!("OUT_OF_BOUNDS_HANDOVER");
        }
        if let Some(ratio) = pop.weight_overage_ratio() {
            tele_meta["weight_overage_ratio"] = serde_json::json!(ratio);
        }
        // AR dimensioning audit trail (anti-fraud / size / quantity).
        if pop.verified_length_cm.is_some() || pop.box_quantity.is_some() {
            tele_meta["ar_dimensions"] = serde_json::json!({
                "length_cm":            pop.verified_length_cm,
                "width_cm":             pop.verified_width_cm,
                "height_cm":            pop.verified_height_cm,
                "cbm":                  pop.verified_cbm,
                "volumetric_weight_kg": pop.volumetric_weight_kg,
                "box_quantity":         pop.box_quantity,
                "integrity":            pop.dimension_integrity,
            });
        }
        if let Err(e) = self.telemetry.append(TelemetryEntry {
            tenant_id:        tenant_id.inner(),
            shipment_id:      pop.shipment_id,
            task_id:          Some(pop.task_id),
            driver_id:        Some(driver_id.inner()),
            event_type:       "pop_submitted".into(),
            device_timestamp: device_ts,
            server_timestamp: chrono::Utc::now(),
            lat:              Some(pop.capture_lat),
            lng:              Some(pop.capture_lng),
            metadata:         tele_meta,
        }).await {
            tracing::warn!(error = %e, pop_id = %pop_id, "Failed to append pop_submitted telemetry — non-fatal");
        }

        tracing::info!(pop_id = %pop_id, shipment_id = %pop.shipment_id, driver_id = %driver_id, "POP submitted");
        Ok(pop_id)
    }

    /// Step P1b: Generate a pre-signed S3 upload URL for a pickup photo.
    ///
    /// Mirrors [`get_upload_url`] for POD photos, but scoped to a POP record and
    /// using a `pop/` key prefix so photos are partitioned from delivery evidence.
    /// The returned `s3_key` is passed in [`SubmitPickupCommand::photo_s3_key`] —
    /// there is no separate "attach photo" step for POP (single-photo, no limit check).
    pub async fn get_pop_upload_url(
        &self,
        pop_id: Uuid,
        driver_id: &DriverId,
        tenant_id: &TenantId,
        content_type: &str,
    ) -> AppResult<UploadUrlResponse> {
        if !is_allowed_content_type(content_type) {
            return Err(AppError::Validation(format!(
                "Content type '{content_type}' not allowed. Use image/jpeg, image/png, or image/webp"
            )));
        }

        let pop = self.pickup_repo.find_by_id(tenant_id.inner(), pop_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "POP", id: pop_id.to_string() })?;

        if pop.driver_id != driver_id.inner() {
            return Err(AppError::Forbidden { resource: "POP".into() });
        }
        if pop.status == crate::domain::entities::PopStatus::Submitted {
            return Err(AppError::BusinessRule("POP has already been submitted — cannot attach photo".into()));
        }

        let ext = if content_type.contains("png") { "png" }
            else if content_type.contains("webp") { "webp" }
            else { "jpg" };

        let s3_key = format!(
            "{}{}.{}",
            pop.upload_key_prefix(),
            Uuid::new_v4(),
            ext,
        );

        let presigned = self.pop_storage
            .presign_upload(&s3_key, content_type, 900)
            .await
            .map_err(AppError::Internal)?;

        Ok(UploadUrlResponse {
            upload_url: presigned.url,
            s3_key,
            upload_headers: presigned.headers,
        })
    }

    /// Issues the recipient's delivery PIN and texts it to them — or keeps the
    /// live one.
    ///
    /// The customer app issues it at booking; the driver app asks at the door
    /// only when the recipient has none. A live PIN is kept unless
    /// `cmd.reissue` is set, because replacing it kills the code already on the
    /// recipient's booking screen or in their earlier text. See
    /// `delivery_pin::issue_decision`.
    ///
    /// Whether the caller sees the code is the handler's decision; a driver never does.
    pub async fn generate_and_send_otp(
        &self,
        tenant_id: &TenantId,
        cmd: GenerateOtpCommand,
    ) -> AppResult<IssuedPin> {
        let live = self.otp_repo
            .find_active_by_shipment(cmd.shipment_id, tenant_id.inner()).await
            .map_err(AppError::Internal)?
            .filter(OtpCode::is_valid);
        if let Some(pin) = &live {
            if issue_decision(Some(pin.failed_attempts), cmd.reissue, self.pin_policy.max_attempts)
                == IssueDecision::KeepLive
            {
                return Ok(IssuedPin::KeptLive { otp_id: pin.id });
            }
        }

        // A replaced PIN needs no delete: find_active_by_shipment takes the newest.
        let code = generate_otp();
        let mut otp = OtpCode::new(
            tenant_id.inner(),
            cmd.shipment_id,
            cmd.recipient_phone.clone(),
            hash_otp(&code),
            self.pin_policy.ttl(),
        );
        let otp_id = otp.id;

        // SMS is best-effort. A Twilio failure (wrong creds, network, rate-limit)
        // must NOT prevent the PIN from being issued — the customer app shows it
        // to the booking account, and the recipient can ask for a new one.
        // It is sent before the single insert so the row records whether the PIN
        // reached the recipient, without a second write.
        let message = format!(
            "Your LogisticOS delivery PIN is {code}. Give it to the driver only when your delivery is in your hands."
        );
        let sms_sent = match self.sms.send(&cmd.recipient_phone, &message).await {
            Ok(()) => {
                tracing::info!(
                    shipment_id = %cmd.shipment_id,
                    phone       = %crate::infrastructure::external::sms::mask_recipient(&cmd.recipient_phone),
                    "OTP dispatched via SMS"
                );
                true
            }
            Err(e) => {
                tracing::error!(
                    error       = %e,
                    shipment_id = %cmd.shipment_id,
                    phone       = %crate::infrastructure::external::sms::mask_recipient(&cmd.recipient_phone),
                    "SMS delivery failed — delivery PIN still issued"
                );
                false
            }
        };
        let via = delivered_via(sms_sent, cmd.reveal_to_caller);

        // The newest row wins in find_active_by_shipment, so an undelivered
        // replacement would shadow a PIN the recipient holds and make the
        // delivery waivable. Leave the delivered PIN authoritative.
        let live_state = live.as_ref().map(|p| live_pin_state(p.delivered_via.as_deref()));
        if supersede_decision(live_state, via.is_some()) == SupersedeDecision::Refuse {
            tracing::warn!(
                shipment_id = %cmd.shipment_id,
                "New delivery PIN could not be delivered — keeping the recipient's existing PIN"
            );
            return Err(AppError::BusinessRule(
                "The new PIN could not be delivered; the recipient's existing PIN is still valid.".into(),
            ));
        }
        otp.record_delivery(via);

        self.otp_repo.save(&otp).await.map_err(AppError::Internal)?;

        Ok(IssuedPin::New { otp_id, code, via })
    }

    /// Retrieve a POD record by ID (for admin/ops views).
    pub async fn get_by_id(&self, tenant_id: &TenantId, pod_id: Uuid) -> AppResult<ProofOfDelivery> {
        self.load_pod(tenant_id.inner(), pod_id).await
    }

    /// Retrieve a POP record by ID (for admin/ops views).
    pub async fn get_pop_by_id(&self, tenant_id: &TenantId, pop_id: Uuid) -> AppResult<ProofOfPickup> {
        self.pickup_repo.find_by_id(tenant_id.inner(), pop_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "POP", id: pop_id.to_string() })
    }

    /// Retrieve the most recent POP for a shipment (for admin portal panel).
    pub async fn get_pop_by_shipment(&self, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<Option<ProofOfPickup>> {
        self.pickup_repo.find_by_shipment(tenant_id.inner(), shipment_id).await.map_err(AppError::Internal)
    }

    /// Retrieve the *completed* (submitted) POP for a shipment.
    /// Returns `None` when pickup has not yet been captured or is still in draft.
    /// Used by `pop_status_internal` and the carrier container-load guard.
    pub async fn get_completed_pop_by_shipment(&self, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<Option<ProofOfPickup>> {
        self.pickup_repo.find_completed_by_shipment(tenant_id.inner(), shipment_id).await.map_err(AppError::Internal)
    }

    /// Retrieve the most recent POD for a shipment (for admin portal panel).
    pub async fn get_by_shipment(&self, tenant_id: &TenantId, shipment_id: Uuid) -> AppResult<Option<ProofOfDelivery>> {
        self.pod_repo.find_by_shipment(tenant_id.inner(), shipment_id).await.map_err(AppError::Internal)
    }

    /// Map a POP entity to the JSON shape expected by the admin portal.
    /// Generates a presigned download URL for the pickup photo (1-hour TTL).
    ///
    /// Bucket selection: POP photos uploaded since the `logisticos-pop-photos`
    /// bucket went live live there. Legacy photos uploaded under the single
    /// shared adapter live in `logisticos-pod-photos`. To keep both renderable
    /// from the same `pop.photo_s3_key`, we HEAD the POP bucket first and fall
    /// back to the POD bucket on 404 — picking whichever bucket actually holds
    /// the object. presign_download itself never 404s (it just generates a
    /// URL), so without this check the admin portal would render a presigned
    /// URL that returns 404 to the browser.
    pub async fn pop_to_view(&self, pop: &ProofOfPickup) -> serde_json::Value {
        let photo_url: Option<String> = if let Some(key) = pop.photo_s3_key.as_ref().filter(|k| pop.owns_photo_key(k)) {
            let storage: &dyn StorageAdapter = match self.pop_storage.object_exists(key).await {
                Ok(true)  => self.pop_storage.as_ref(),
                Ok(false) => {
                    tracing::info!(
                        s3_key = %key,
                        "POP photo not in pop bucket — falling back to pod bucket (legacy upload)"
                    );
                    self.pod_storage.as_ref()
                }
                Err(e) => {
                    // HEAD failed for a non-404 reason (auth, network). Don't
                    // burn the request — best-effort presign against the POP
                    // bucket and let the browser surface any real failure.
                    tracing::warn!(error = %e, s3_key = %key, "HEAD pop bucket failed — falling back to presign pop bucket anyway");
                    self.pop_storage.as_ref()
                }
            };
            storage.presign_download(key, 3600).await
                .map_err(|e| tracing::warn!(error = %e, s3_key = %key, "Failed to presign POP photo"))
                .ok()
        } else {
            None
        };

        let status_str = if pop.status == crate::domain::entities::PopStatus::Submitted {
            "submitted"
        } else {
            "draft"
        };

        serde_json::json!({
            "pop_id":                 pop.id,
            "shipment_id":            pop.shipment_id,
            "task_id":                pop.task_id,
            "driver_id":              pop.driver_id,
            "status":                 status_str,
            "capture_lat":            pop.capture_lat,
            "capture_lng":            pop.capture_lng,
            "geofence_verified":      pop.geofence_verified,
            "out_of_bounds_handover": pop.out_of_bounds_handover,
            "barcode_scanned":        pop.barcode_scanned,
            "scanned_barcode":        pop.scanned_barcode,
            "actual_weight_g":        pop.actual_weight_g,
            "declared_weight_g":      pop.declared_weight_g,
            "weight_overage_ratio":   pop.weight_overage_ratio(),
            "verified_length_cm":     pop.verified_length_cm,
            "verified_width_cm":      pop.verified_width_cm,
            "verified_height_cm":     pop.verified_height_cm,
            "verified_cbm":           pop.verified_cbm,
            "volumetric_weight_kg":   pop.volumetric_weight_kg,
            "box_quantity":           pop.box_quantity,
            "dimension_integrity":    pop.dimension_integrity,
            "photo_url":              photo_url,
            "device_timestamp":       pop.device_timestamp,
            "captured_at":            pop.captured_at,
        })
    }

    /// Map a POD entity to the merchant/customer evidence shape.
    /// Presigns ALL photos into `photo_urls: Vec<String>` (not just the first).
    /// Used by the internal `/v1/internal/pop-evidence/:id` endpoint so the
    /// delivery-experience service can embed full photo evidence in tracking responses.
    pub async fn pod_evidence_to_view(&self, pod: &ProofOfDelivery) -> serde_json::Value {
        let mut photo_urls: Vec<String> = Vec::new();
        for photo in pod.photos.iter().filter(|p| pod.owns_photo_key(&p.s3_key)) {
            match self.pod_storage.presign_download(&photo.s3_key, 3600).await {
                Ok(url) => photo_urls.push(url),
                Err(e)  => tracing::warn!(
                    error = %e,
                    s3_key = %photo.s3_key,
                    "Failed to presign POD photo for evidence view — skipping"
                ),
            }
        }

        let signature_url = pod.signature_data.as_ref().map(|b64| {
            format!("data:image/png;base64,{b64}")
        });

        serde_json::json!({
            "photo_urls":        photo_urls,
            "signature_url":     signature_url,
            "delivered_at":      pod.captured_at,
            "recipient_name":    pod.recipient_name,
            "geofence_verified": pod.geofence_verified,
        })
    }

    /// Map a POD entity to the JSON shape expected by the admin portal.
    /// Generates a presigned download URL for the first photo (1-hour TTL)
    /// and converts signature base64 to a data URI the browser can render.
    pub async fn pod_to_view(&self, pod: &ProofOfDelivery) -> serde_json::Value {
        let photo_url: Option<String> = if let Some(photo) = pod.photos.iter().find(|p| pod.owns_photo_key(&p.s3_key)) {
            self.pod_storage.presign_download(&photo.s3_key, 3600).await
                .map_err(|e| tracing::warn!(error = %e, s3_key = %photo.s3_key, "Failed to presign POD photo"))
                .ok()
        } else {
            None
        };

        let signature_url = pod.signature_data.as_ref().map(|b64| {
            format!("data:image/png;base64,{b64}")
        });

        let status_str = match pod.status {
            crate::domain::entities::PodStatus::Draft     => "draft",
            crate::domain::entities::PodStatus::Submitted => "submitted",
            crate::domain::entities::PodStatus::Verified  => "verified",
            crate::domain::entities::PodStatus::Disputed  => "disputed",
        };

        serde_json::json!({
            "pod_id":              pod.id,
            "shipment_id":         pod.shipment_id,
            "task_id":             pod.task_id,
            "status":              status_str,
            "recipient_name":      pod.recipient_name,
            "geofence_verified":   pod.geofence_verified,
            "capture_lat":         pod.capture_lat,
            "capture_lng":         pod.capture_lng,
            "photo_url":           photo_url,
            "signature_url":       signature_url,
            "otp_verified":        pod.otp_verified,
            "pin_exception":       pod.pin_exception,
            "cod_collected_cents": pod.cod_collected_cents,
            "captured_at":         pod.captured_at,
        })
    }

    /// Standalone PIN check — the driver app verifies before submitting. Counts
    /// toward the lock exactly as submit does. Returns otp_id on success.
    pub async fn verify_otp_standalone(
        &self,
        tenant_id: Uuid,
        cmd: VerifyOtpCommand,
    ) -> AppResult<Uuid> {
        let otp = self.check_delivery_pin(tenant_id, cmd.shipment_id, cmd.code.trim()).await?;
        tracing::info!(shipment_id = %cmd.shipment_id, "Delivery PIN pre-verified");
        Ok(otp.id)
    }

    /// Checks a PIN against the shipment's live one. Shared by the standalone
    /// verify and by submit, so the two cannot drift.
    ///
    /// An attempt is claimed before the comparison and handed back on a match.
    /// Reading the counter and then comparing would let many parallel guesses
    /// all see an unlocked PIN; a claim is one UPDATE, so each guess either
    /// takes a slot or finds none left.
    async fn check_delivery_pin(&self, tenant_id: Uuid, shipment_id: Uuid, code: &str) -> AppResult<OtpCode> {
        let otp = self.otp_repo
            .find_active_by_shipment(shipment_id, tenant_id).await
            .map_err(AppError::Internal)?
            .filter(OtpCode::is_valid)
            .ok_or_else(|| AppError::BusinessRule(PinRejection::NotIssued.message()))?;

        let max = self.pin_policy.max_attempts;
        let used = self.otp_repo
            .claim_attempt(otp.id, max).await
            .map_err(AppError::Internal)?
            .ok_or_else(|| AppError::BusinessRule(PinRejection::Locked.message()))?;

        if verify_otp(code, &otp.code_hash) {
            self.otp_repo.release_attempt(otp.id).await.map_err(AppError::Internal)?;
            Ok(otp)
        } else {
            tracing::warn!(shipment_id = %shipment_id, attempts_used = used, "Wrong delivery PIN");
            Err(AppError::BusinessRule(
                PinRejection::Wrong { attempts_left: attempts_left(max, used) }.message(),
            ))
        }
    }

    async fn load_pod(&self, tenant_id: Uuid, pod_id: Uuid) -> AppResult<ProofOfDelivery> {
        self.pod_repo.find_by_id(tenant_id, pod_id).await.map_err(AppError::Internal)?
            .ok_or_else(|| AppError::NotFound { resource: "POD", id: pod_id.to_string() })
    }

    /// A draft that may still be changed, by the one driver it belongs to.
    async fn load_own_draft(&self, driver_id: &DriverId, tenant_id: &TenantId, pod_id: Uuid) -> AppResult<ProofOfDelivery> {
        let pod = self.load_pod(tenant_id.inner(), pod_id).await?;
        if pod.driver_id != driver_id.inner() {
            return Err(AppError::Forbidden { resource: "POD".into() });
        }
        self.assert_draft(&pod)?;
        Ok(pod)
    }

    fn assert_draft(&self, pod: &ProofOfDelivery) -> AppResult<()> {
        use crate::domain::entities::PodStatus;
        if pod.status != PodStatus::Draft {
            return Err(AppError::BusinessRule("POD has already been submitted".into()));
        }
        Ok(())
    }
}

/// POP billing classification from the verified booking. Track A (Balikbayan)
/// debits `declared_value_cents` to the driver's ledger at pickup, so the value
/// comes from the booking, never the device. The device's service code
/// disagreeing is logged and the booking wins; a Balikbayan booking with no
/// declared value is logged loudly (the ledger debit will not fire) but is not
/// refused here.
fn billing_from_booking(
    booking:             &ShipmentBillingContext,
    shipment_id:         Uuid,
    client_service_code: &str,
) -> (String, Option<i64>) {
    if !booking.service_code.eq_ignore_ascii_case(client_service_code) {
        tracing::warn!(
            shipment_id   = %shipment_id,
            device_value  = %client_service_code,
            booking_value = %booking.service_code,
            "POP service_code from device disagrees with the booking — using the booking value"
        );
    }
    if booking.service_code.eq_ignore_ascii_case("balikbayan")
        && booking.declared_value_cents.unwrap_or(0) <= 0
    {
        tracing::warn!(
            shipment_id = %shipment_id,
            "Track A (Balikbayan) shipment carries no declared value on the booking — \
             the driver ledger debit will not fire for this pickup"
        );
    }
    (booking.service_code.clone(), booking.declared_value_cents)
}

/// The one rule for turning a failed ownership lookup into a refusal: an explicit
/// `ShipmentNotFound` (missing or another tenant's, indistinguishable by design)
/// is `NotFound("Shipment")`; anything else is an outage and is not a refusal.
fn ownership_refusal(e: &anyhow::Error, shipment_id: Uuid) -> Option<AppError> {
    e.downcast_ref::<crate::domain::repositories::ShipmentNotFound>()
        .map(|_| AppError::NotFound { resource: "Shipment", id: shipment_id.to_string() })
}

/// `survey/{tenant}/{shipment}/{uuid}.{ext}`
pub fn survey_key(tenant_id: Uuid, shipment_id: Uuid, content_type: &str) -> String {
    let ext = if content_type.contains("png") { "png" } else if content_type.contains("webp") { "webp" } else { "jpg" };
    format!("survey/{tenant_id}/{shipment_id}/{}.{ext}", Uuid::new_v4())
}

pub fn is_survey_key(key: &str) -> bool {
    key.starts_with("survey/") && !key.contains("..") && key.len() <= 200
}

/// Longest text taken from the app into a proof or its event: an event too big
/// for the broker could never be sent.
const MAX_NAME_CHARS: usize = 200;
const MAX_EMAIL_CHARS: usize = 320;
const MAX_PHONE_CHARS: usize = 64;
const MAX_REFERENCE_CHARS: usize = 512;

fn check_text(field: &str, value: &str, max: usize) -> AppResult<()> {
    if value.chars().count() > max {
        return Err(AppError::Validation(format!("{field} is longer than {max} characters")));
    }
    Ok(())
}

fn save_error(e: anyhow::Error) -> AppError {
    match e.downcast_ref::<ProofConflict>() {
        Some(conflict) => AppError::Conflict(conflict.to_string()),
        None => AppError::Internal(e),
    }
}

/// PHP 100,000: far above any balikbayan fee, low enough to catch a typing slip.
const MAX_CASH_COLLECTED_CENTS: i64 = 10_000_000;

/// The driver is charged this amount, so only a balikbayan pickup may carry it.
fn pricing_down(e: anyhow::Error) -> AppError {
    tracing::warn!(error = %e, "box price not available from order-intake");
    AppError::ServiceUnavailable("The price could not be worked out. Try again.".into())
}

fn check_cash_collected(service_code: &str, cents: i64) -> AppResult<()> {
    if !service_code.eq_ignore_ascii_case("balikbayan") {
        return Err(AppError::Validation(
            "cash_collected_cents is only accepted for balikbayan pickups".into(),
        ));
    }
    if !(0..=MAX_CASH_COLLECTED_CENTS).contains(&cents) {
        return Err(AppError::Validation(format!(
            "cash_collected_cents must be between 0 and {MAX_CASH_COLLECTED_CENTS}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod survey_key_tests {
    use super::{is_survey_key, survey_key};
    use uuid::Uuid;

    #[test]
    fn a_survey_key_names_tenant_and_shipment_and_only_survey_keys_are_signed() {
        let (t, sh) = (Uuid::new_v4(), Uuid::new_v4());
        let k = survey_key(t, sh, "image/jpeg");
        assert!(k.starts_with(&format!("survey/{t}/{sh}/")));
        assert!(k.ends_with(".jpg"));
        assert!(survey_key(t, sh, "image/png").ends_with(".png"));
        assert!(is_survey_key(&k));
        // Not a way to read a POD's evidence.
        assert!(!is_survey_key("pod/abc/def.jpg"));
        assert!(!is_survey_key("survey/../pod/x.jpg"));
    }
}
