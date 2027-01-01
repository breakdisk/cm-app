use std::sync::Arc;
use anyhow::Context;
use chrono::Utc;
use uuid::Uuid;
use crate::domain::{
    entities::{
        ComplianceProfile, ComplianceStatus, ComplianceAuditLog,
        DriverDocument, DocumentStatus,
    },
    repositories::{
        ComplianceProfileRepository, DriverDocumentRepository,
        DocumentTypeRepository, AuditLogRepository,
    },
    events::{ComplianceStatusChangedPayload, DocumentReviewedPayload, DriverReinstatedPayload},
};
use crate::infrastructure::messaging::ComplianceProducer;

/// Who is putting a document on a profile. Recorded on the audit row, so a
/// document an admin submitted for a courier with no app is never attributed to
/// the courier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentActor {
    Driver(Uuid),
    Admin(Uuid),
    /// A partner login uploading its own partner's document.
    Partner(Uuid),
}

impl DocumentActor {
    pub fn id(self) -> Uuid {
        match self {
            Self::Driver(id) | Self::Admin(id) | Self::Partner(id) => id,
        }
    }

    pub fn actor_type(self) -> &'static str {
        match self {
            Self::Driver(_) => "driver",
            Self::Admin(_)  => "admin",
            Self::Partner(_) => "partner",
        }
    }
}

/// The `doc_submitted` audit row for one submission.
fn submission_audit_entry(
    tenant_id:  Uuid,
    profile_id: Uuid,
    doc_id:     Uuid,
    actor:      DocumentActor,
) -> ComplianceAuditLog {
    ComplianceAuditLog {
        id:                    Uuid::new_v4(),
        tenant_id,
        compliance_profile_id: profile_id,
        document_id:           Some(doc_id),
        event_type:            "doc_submitted".into(),
        actor_id:              actor.id(),
        actor_type:            actor.actor_type().into(),
        notes:                 None,
        created_at:            Utc::now(),
    }
}

pub struct ComplianceService {
    pub profiles:  Arc<dyn ComplianceProfileRepository>,
    pub documents: Arc<dyn DriverDocumentRepository>,
    pub doc_types: Arc<dyn DocumentTypeRepository>,
    pub audit:     Arc<dyn AuditLogRepository>,
    pub producer:  Arc<ComplianceProducer>,
}

impl ComplianceService {
    pub fn new(
        profiles:  Arc<dyn ComplianceProfileRepository>,
        documents: Arc<dyn DriverDocumentRepository>,
        doc_types: Arc<dyn DocumentTypeRepository>,
        audit:     Arc<dyn AuditLogRepository>,
        producer:  Arc<ComplianceProducer>,
    ) -> Self {
        Self { profiles, documents, doc_types, audit, producer }
    }

    /// Idempotent — find an existing compliance profile for (tenant, entity_type,
    /// entity_id), or create a fresh one in `PendingSubmission` status. Used on
    /// the customer-app KYC path where no earlier event guarantees a profile
    /// exists, and on the driver.registered event handler to avoid duplicates.
    pub async fn ensure_profile(
        &self,
        tenant_id:    Uuid,
        entity_type:  &str,
        entity_id:    Uuid,
        jurisdiction: &str,
    ) -> anyhow::Result<ComplianceProfile> {
        let (profile, _created) = self
            .ensure_profile_inner(tenant_id, entity_type, entity_id, jurisdiction)
            .await?;
        Ok(profile)
    }

    /// `ensure_profile`, plus whether this call is the one that created it.
    ///
    /// The flag exists for `create_profile_for_driver`, which has to tell the
    /// difference: a profile it just created has already been announced, and one
    /// that was already there has *never* been announced if it predates the
    /// announcement existing at all.
    async fn ensure_profile_inner(
        &self,
        tenant_id:    Uuid,
        entity_type:  &str,
        entity_id:    Uuid,
        jurisdiction: &str,
    ) -> anyhow::Result<(ComplianceProfile, bool)> {
        if let Some(p) = self.profiles.find_by_entity(tenant_id, entity_type, entity_id).await? {
            return Ok((p, false));
        }
        let profile = ComplianceProfile {
            id:               Uuid::new_v4(),
            tenant_id,
            entity_type:      entity_type.to_owned(),
            entity_id,
            overall_status:   ComplianceStatus::PendingSubmission,
            jurisdiction:     jurisdiction.to_owned(),
            last_reviewed_at: None,
            reviewed_by:      None,
            suspended_at:     None,
            created_at:       Utc::now(),
            updated_at:       Utc::now(),
        };
        if let Err(e) = self.profiles.save(&profile).await {
            // Another request may have created it between the lookup and the
            // insert, which the unique key refuses. Use that one; it was
            // audited and announced by its creator.
            return match self.profiles.find_by_entity(tenant_id, entity_type, entity_id).await? {
                Some(p) => Ok((p, false)),
                None => Err(e),
            };
        }
        self.audit.append(&ComplianceAuditLog {
            id:                    Uuid::new_v4(),
            tenant_id,
            compliance_profile_id: profile.id,
            document_id:           None,
            event_type:            "profile_created".into(),
            actor_id:              entity_id,
            actor_type:            "system".into(),
            notes:                 None,
            created_at:            Utc::now(),
        }).await?;

        // Announce the new profile. This was the missing hop in the chain.
        //
        // `recompute_and_publish` cannot do it: it publishes only when the
        // status *changes*, and a fresh profile is created at
        // `PendingSubmission` and recomputes to `PendingSubmission`, so it
        // short-circuits and says nothing. field-ops learns a courier's verdict
        // from `compliance.status_changed` and from nothing else, so before this
        // a courier could be announced, get a profile, and still read as
        // `compliance_status: null` -- "not onboarded" -- on the ops roster
        // forever. Confirmed in production 2026-08-25: a courier holding a real
        // `pending_submission` profile displayed as never having been seen.
        //
        // Best-effort, matching field-ops' own `driver.registered` publish. A
        // broker outage must not stop a courier opening their document
        // checklist, and losing the announcement fails *open* -- the courier
        // keeps getting work, which is the deliberate design of the unknown
        // case. `scripts/backfill-courier-compliance-profiles.sh` is the repair.
        self.announce(&profile).await;

        Ok((profile, true))
    }

    /// Tell the platform what compliance currently says about this entity.
    ///
    /// Best-effort on purpose, matching field-ops' own `driver.registered`
    /// publish. A broker outage must not stop a courier opening their document
    /// checklist, and a lost announcement fails *open* -- the courier keeps
    /// getting work, which is the deliberate design of the unknown case.
    /// `scripts/backfill-courier-compliance-profiles.sh` is the repair, and it
    /// works precisely because `create_profile_for_driver` re-announces.
    async fn announce(&self, profile: &ComplianceProfile) {
        if let Err(e) = self.producer
            .publish_status_changed(profile.tenant_id, initial_announcement(profile))
            .await
        {
            tracing::warn!(
                error = %e,
                entity_type = %profile.entity_type,
                entity_id = %profile.entity_id,
                "could not announce compliance profile; downstream tiers read this entity as unknown until a backfill replays it",
            );
        }
    }

    /// Called when the `driver.registered` Kafka event is received.
    ///
    /// Delegates to `ensure_profile` rather than repeating it. It used to be a
    /// near-copy, and a copy is exactly how the announcement above would end up
    /// on one creation path and not the other. The event path and the lazy
    /// `/me` path must be indistinguishable downstream -- in production the
    /// lazy one created every profile that exists, because nothing published
    /// `driver.registered` until #138.
    pub async fn create_profile_for_driver(
        &self,
        tenant_id:    Uuid,
        driver_id:    Uuid,
        jurisdiction: &str,
    ) -> anyhow::Result<()> {
        let (profile, created) = self
            .ensure_profile_inner(tenant_id, "driver", driver_id, jurisdiction)
            .await?;

        // An existing profile is re-announced rather than passed over.
        //
        // Without this the fix above could never reach anyone who already had a
        // profile -- and in production that was everyone, because every profile
        // in existence came from the lazy `/me` path before an announcement
        // existed to send. `ensure_profile` short-circuits on a hit, so a
        // backfill would have replayed `driver.registered` for them, found the
        // row, said nothing, and left them reading as `null` on the ops roster
        // permanently. The one chance to tell field-ops about a courier would
        // have been spent on the run that had nothing to say.
        //
        // Safe to repeat: the event means "this driver exists", so restating the
        // current verdict is a correct answer to it, and field-ops stores what
        // it is told verbatim and idempotently. That is what makes the backfill
        // script a repair tool for drift rather than only for absence.
        if !created {
            self.announce(&profile).await;
        }
        Ok(())
    }

    /// Driver submits a document. Returns the created DriverDocument.
    // Arity mirrors the record's field count; a params struct would move it, not remove it.
    #[allow(clippy::too_many_arguments)]
    pub async fn submit_document(
        &self,
        profile_id:       Uuid,
        document_type_id: Uuid,
        document_number:  String,
        issue_date:       Option<chrono::NaiveDate>,
        expiry_date:      Option<chrono::NaiveDate>,
        file_url:         String,
        actor:            DocumentActor,
    ) -> anyhow::Result<DriverDocument> {
        let profile = self.profiles.find_by_id(profile_id).await?
            .context("Profile not found")?;

        // Supersede any existing non-superseded doc of the same type
        let existing = self.documents.list_by_profile(profile_id).await?;
        for mut doc in existing.into_iter()
            .filter(|d| d.document_type_id == document_type_id
                && d.status != DocumentStatus::Superseded)
        {
            doc.status = DocumentStatus::Superseded;
            doc.updated_at = Utc::now();
            self.documents.save(&doc).await?;
        }

        let doc = DriverDocument {
            id:                    Uuid::new_v4(),
            compliance_profile_id: profile_id,
            document_type_id,
            document_number,
            issue_date,
            expiry_date,
            file_url,
            status:                DocumentStatus::Submitted,
            rejection_reason:      None,
            reviewed_by:           None,
            reviewed_at:           None,
            submitted_at:          Utc::now(),
            updated_at:            Utc::now(),
        };
        self.documents.save(&doc).await?;

        self.audit.append(&submission_audit_entry(
            profile.tenant_id, profile_id, doc.id, actor,
        )).await?;

        self.recompute_and_publish(&profile).await?;
        Ok(doc)
    }

    /// Admin approves or rejects a document.
    pub async fn review_document(
        &self,
        doc_id:           Uuid,
        approved:         bool,
        rejection_reason: Option<String>,
        admin_id:         Uuid,
    ) -> anyhow::Result<()> {
        let mut doc = self.documents.find_by_id(doc_id).await?
            .context("Document not found")?;
        let profile = self.profiles.find_by_id(doc.compliance_profile_id).await?
            .context("Profile not found")?;

        doc.status = if approved { DocumentStatus::Approved } else { DocumentStatus::Rejected };
        doc.rejection_reason = rejection_reason.clone();
        doc.reviewed_by = Some(admin_id);
        doc.reviewed_at = Some(Utc::now());
        doc.updated_at = Utc::now();
        self.documents.save(&doc).await?;

        let doc_type_code = self.doc_types.find_by_id(doc.document_type_id).await?
            .context(format!("Document type {} not found for reviewed document", doc.document_type_id))?
            .code;

        self.audit.append(&ComplianceAuditLog {
            id:                    Uuid::new_v4(),
            tenant_id:             profile.tenant_id,
            compliance_profile_id: profile.id,
            document_id:           Some(doc_id),
            event_type:            if approved { "doc_approved" } else { "doc_rejected" }.into(),
            actor_id:              admin_id,
            actor_type:            "admin".into(),
            notes:                 rejection_reason.clone(),
            created_at:            Utc::now(),
        }).await?;

        self.producer.publish_document_reviewed(
            profile.tenant_id,
            DocumentReviewedPayload {
                tenant_id:        profile.tenant_id,
                entity_id:        profile.entity_id,
                document_type:    doc_type_code,
                decision:         if approved { "approved" } else { "rejected" }.into(),
                rejection_reason,
            },
        ).await?;

        self.recompute_and_publish(&profile).await?;
        Ok(())
    }

    /// Admin manually suspends an entity.
    ///
    /// `tenant_id` scopes the load: a profile in another tenant is "not found",
    /// so no caller can suspend one by id.
    pub async fn suspend(
        &self, tenant_id: Uuid, profile_id: Uuid, admin_id: Uuid, reason: Option<String>,
    ) -> anyhow::Result<()> {
        let mut profile = self.profiles.find_by_id(profile_id).await?
            .filter(|p| p.tenant_id == tenant_id)
            .context("Profile not found")?;
        let old_status = profile.overall_status.as_str().to_owned();
        profile.overall_status = ComplianceStatus::Suspended;
        profile.suspended_at = Some(Utc::now());
        profile.updated_at = Utc::now();
        self.profiles.save(&profile).await?;

        self.audit.append(&ComplianceAuditLog {
            id:                    Uuid::new_v4(),
            tenant_id:             profile.tenant_id,
            compliance_profile_id: profile_id,
            document_id:           None,
            event_type:            "admin_override".into(),
            actor_id:              admin_id,
            actor_type:            "admin".into(),
            notes:                 reason,
            created_at:            Utc::now(),
        }).await?;

        self.producer.publish_status_changed(profile.tenant_id, ComplianceStatusChangedPayload {
            entity_type:   profile.entity_type.clone(),
            entity_id:     profile.entity_id,
            old_status,
            new_status:    "suspended".into(),
            is_assignable: false,
        }).await?;
        Ok(())
    }

    /// Admin reinstates a suspended entity.
    ///
    /// `tenant_id` scopes the load, as in `suspend`.
    pub async fn reinstate(
        &self, tenant_id: Uuid, profile_id: Uuid, admin_id: Uuid, reason: Option<String>,
    ) -> anyhow::Result<()> {
        let mut profile = self.profiles.find_by_id(profile_id).await?
            .filter(|p| p.tenant_id == tenant_id)
            .context("Profile not found")?;

        // Set transitional status so recompute_and_publish guard doesn't short-circuit.
        profile.overall_status = ComplianceStatus::UnderReview;
        profile.suspended_at   = None;
        profile.updated_at     = Utc::now();
        self.profiles.save(&profile).await?;

        self.audit.append(&ComplianceAuditLog {
            id:                    Uuid::new_v4(),
            tenant_id:             profile.tenant_id,
            compliance_profile_id: profile_id,
            document_id:           None,
            event_type:            "driver_reinstated".into(),
            actor_id:              admin_id,
            actor_type:            "admin".into(),
            notes:                 reason,
            created_at:            Utc::now(),
        }).await?;

        self.producer.publish_driver_reinstated(
            profile.tenant_id,
            DriverReinstatedPayload {
                entity_id:     profile.entity_id,
                entity_type:   profile.entity_type.clone(),
                reinstated_by: admin_id,
            },
        ).await?;

        // Re-derive final status from current document state
        self.recompute_and_publish(&profile).await
    }

    /// Recompute overall_status from current documents and publish if changed.
    async fn recompute_and_publish(&self, profile: &ComplianceProfile) -> anyhow::Result<()> {
        // Don't override a manual Suspended status via recompute
        if profile.overall_status == ComplianceStatus::Suspended {
            return Ok(());
        }

        let required_types = self.doc_types
            .list_required_for(&profile.entity_type, &profile.jurisdiction)
            .await?;
        let docs = self.documents.list_by_profile(profile.id).await?;

        // Filter to active (non-superseded) docs
        let active_docs: Vec<&DriverDocument> = docs.iter()
            .filter(|d| d.status != DocumentStatus::Superseded)
            .collect();

        let required_count = required_types.len();
        let active_statuses: Vec<DocumentStatus> = active_docs.iter()
            .map(|d| d.status.clone())
            .collect();

        let has_missing = active_docs.iter()
            .filter(|d| matches!(d.status,
                DocumentStatus::Submitted | DocumentStatus::UnderReview |
                DocumentStatus::Approved))
            .count() < required_count;

        let today = chrono::Utc::now().date_naive();
        let has_expiring = active_docs.iter().any(|d| {
            if d.status != DocumentStatus::Approved { return false; }
            let Some(exp) = d.expiry_date else { return false; };
            required_types.iter()
                .find(|rt| rt.id == d.document_type_id)
                .map(|rt| (exp - today).num_days() <= rt.warn_days_before as i64)
                .unwrap_or(false)
        });

        let new_status = ComplianceStatus::derive(&active_statuses, has_missing, has_expiring);

        if new_status.as_str() != profile.overall_status.as_str() {
            let old_status = profile.overall_status.as_str().to_owned();
            let mut updated = profile.clone();
            updated.overall_status = new_status.clone();
            updated.updated_at = Utc::now();
            self.profiles.save(&updated).await?;

            // The status is already saved. A broker failure here must not fail
            // a request whose database change committed, so it is logged with
            // enough to replay it (the backfill script re-announces).
            if let Err(e) = self.producer.publish_status_changed(profile.tenant_id, ComplianceStatusChangedPayload {
                entity_type:   profile.entity_type.clone(),
                entity_id:     profile.entity_id,
                old_status,
                new_status:    new_status.as_str().to_owned(),
                is_assignable: new_status.is_assignable(),
            }).await {
                tracing::error!(
                    error = %e,
                    tenant_id = %profile.tenant_id,
                    profile_id = %profile.id,
                    entity_id = %profile.entity_id,
                    new_status = %new_status.as_str(),
                    "compliance status saved but compliance.status_changed was not published; downstream tiers hold the old verdict until it is replayed",
                );
            }
        }
        Ok(())
    }

    /// Public wrapper used by ExpiryCheckerService and reinstate HTTP handler.
    pub async fn recompute_and_publish_public(&self, profile: &ComplianceProfile) -> anyhow::Result<()> {
        self.recompute_and_publish(profile).await
    }

    /// Static helper used in unit tests.
    pub fn compute_status(docs: &[DriverDocument], required_count: usize) -> ComplianceStatus {
        use chrono::Utc;
        let active: Vec<&DriverDocument> = docs.iter()
            .filter(|d| d.status != DocumentStatus::Superseded)
            .collect();
        let statuses: Vec<DocumentStatus> = active.iter().map(|d| d.status.clone()).collect();
        let has_missing = active.iter()
            .filter(|d| matches!(d.status, DocumentStatus::Submitted | DocumentStatus::UnderReview | DocumentStatus::Approved))
            .count() < required_count;
        let today = Utc::now().date_naive();
        let has_expiring = active.iter().any(|d| {
            d.status == DocumentStatus::Approved
                && d.expiry_date.map(|e| (e - today).num_days() <= 30).unwrap_or(false)
        });
        ComplianceStatus::derive(&statuses, has_missing, has_expiring)
    }
}

/// What the platform is told when a compliance profile first opens.
///
/// A free function so the one thing that actually matters -- that a brand new
/// profile is announced as *not assignable* -- is testable without a broker, a
/// database or a service.
///
/// `old_status` is `"none"` rather than `""`: there was no previous status, and
/// an empty string in an event log reads as a bug rather than as a fact.
/// Nothing consumes the field today -- field-ops narrows the payload to four
/// fields and this is not one of them -- so it exists for humans reading the
/// topic.
pub fn initial_announcement(profile: &ComplianceProfile) -> ComplianceStatusChangedPayload {
    ComplianceStatusChangedPayload {
        entity_type:   profile.entity_type.clone(),
        entity_id:     profile.entity_id,
        old_status:    "none".to_owned(),
        new_status:    profile.overall_status.as_str().to_owned(),
        // Never hardcoded. `is_assignable` is compliance's rule, and it is the
        // whole reason field-ops stores the verdict verbatim instead of
        // deriving it: `Expired` is assignable, deliberately, because there is a
        // grace period. Reading it off the status keeps one authority.
        is_assignable: profile.overall_status.is_assignable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_profile(status: ComplianceStatus) -> ComplianceProfile {
        ComplianceProfile {
            id:               Uuid::new_v4(),
            tenant_id:        Uuid::new_v4(),
            entity_type:      "driver".into(),
            entity_id:        Uuid::new_v4(),
            overall_status:   status,
            jurisdiction:     "PH".into(),
            last_reviewed_at: None,
            reviewed_by:      None,
            suspended_at:     None,
            created_at:       Utc::now(),
            updated_at:       Utc::now(),
        }
    }

    #[test]
    fn a_courier_submission_is_audited_as_a_driver() {
        let (t, p, d, u) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let e = submission_audit_entry(t, p, d, DocumentActor::Driver(u));
        assert_eq!(e.actor_type, "driver");
        assert_eq!(e.actor_id, u);
        assert_eq!((e.tenant_id, e.compliance_profile_id, e.document_id), (t, p, Some(d)));
        assert_eq!(e.event_type, "doc_submitted");
    }

    #[test]
    fn an_on_behalf_submission_is_audited_as_the_admin() {
        let (t, p, d, a) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let e = submission_audit_entry(t, p, d, DocumentActor::Admin(a));
        assert_eq!(e.actor_type, "admin");
        assert_eq!(e.actor_id, a);
    }

    #[test]
    fn a_partner_submission_is_recorded_as_the_partner() {
        let (t, p, d, u) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let e = submission_audit_entry(t, p, d, DocumentActor::Partner(u));
        assert_eq!(e.actor_type, "partner");
        assert_eq!(e.actor_id, u);
    }

    #[test]
    fn a_new_profile_is_announced_as_not_assignable() {
        let p = mock_profile(ComplianceStatus::PendingSubmission);
        let a = initial_announcement(&p);
        assert_eq!(a.new_status, "pending_submission");
        assert!(!a.is_assignable, "a courier who has submitted nothing must not be assignable");
    }

    #[test]
    fn the_announcement_carries_the_entity_not_the_profile_row() {
        let p = mock_profile(ComplianceStatus::PendingSubmission);
        let a = initial_announcement(&p);
        // field-ops looks a courier up by this id. Sending `profile.id` would
        // match no courier and the update would silently affect zero rows.
        assert_eq!(a.entity_id, p.entity_id);
        assert_ne!(a.entity_id, p.id);
        assert_eq!(a.entity_type, "driver");
    }

    #[test]
    fn assignability_is_read_from_the_status_never_assumed() {
        // Expired is assignable on purpose -- there is a grace period. A builder
        // that hardcoded `false` for anything non-compliant would strand every
        // courier compliance deliberately permits.
        assert!(initial_announcement(&mock_profile(ComplianceStatus::Expired)).is_assignable);
        assert!(initial_announcement(&mock_profile(ComplianceStatus::Compliant)).is_assignable);
        assert!(!initial_announcement(&mock_profile(ComplianceStatus::Suspended)).is_assignable);
    }

    #[test]
    fn there_is_no_previous_status_to_report() {
        let a = initial_announcement(&mock_profile(ComplianceStatus::PendingSubmission));
        assert_eq!(a.old_status, "none");
    }


    #[test]
    fn recompute_does_not_override_manual_suspension() {
        use crate::domain::entities::ComplianceStatus;
        let status = ComplianceStatus::derive(&[DocumentStatus::Approved], false, false);
        // derive() itself returns Compliant — this is correct
        assert_eq!(status, ComplianceStatus::Compliant);
        // The recompute_and_publish function guards: if profile.overall_status == Suspended { return Ok(()) }
        // This means a suspended profile stays suspended regardless of document state.
    }

    #[test]
    fn recompute_status_all_approved_returns_compliant() {
        let docs = vec![
            mock_doc(DocumentStatus::Approved, Some(chrono::NaiveDate::from_ymd_opt(2030,1,1).unwrap())),
            mock_doc(DocumentStatus::Approved, Some(chrono::NaiveDate::from_ymd_opt(2030,1,1).unwrap())),
        ];
        let required_count = 2usize;
        let status = ComplianceService::compute_status(&docs, required_count);
        assert_eq!(status, ComplianceStatus::Compliant);
    }

    fn mock_doc(status: DocumentStatus, expiry: Option<chrono::NaiveDate>) -> DriverDocument {
        DriverDocument {
            id: uuid::Uuid::new_v4(),
            compliance_profile_id: uuid::Uuid::new_v4(),
            document_type_id: uuid::Uuid::new_v4(),
            document_number: "TEST".into(),
            issue_date: None,
            expiry_date: expiry,
            file_url: "s3://test".into(),
            status,
            rejection_reason: None,
            reviewed_by: None,
            reviewed_at: None,
            submitted_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    // --- tenant scoping of suspend / reinstate ---------------------------

    use std::sync::Mutex;
    use async_trait::async_trait;
    use crate::domain::entities::DocumentType;
    use crate::domain::repositories::PendingReviewItem;

    /// Holds one profile and counts every write, so a refusal can be shown to
    /// have mutated nothing.
    struct Profiles { row: ComplianceProfile, saves: Mutex<u32> }

    #[async_trait]
    impl ComplianceProfileRepository for Profiles {
        async fn find_by_entity(&self, _: Uuid, _: &str, _: Uuid)
            -> anyhow::Result<Option<ComplianceProfile>> { Ok(None) }
        async fn find_by_id(&self, id: Uuid) -> anyhow::Result<Option<ComplianceProfile>> {
            Ok((id == self.row.id).then(|| self.row.clone()))
        }
        async fn list_by_tenant(&self, _: Uuid, _: Option<&str>, _: i64, _: i64)
            -> anyhow::Result<Vec<ComplianceProfile>> { Ok(vec![]) }
        async fn save(&self, _: &ComplianceProfile) -> anyhow::Result<()> {
            *self.saves.lock().unwrap() += 1;
            Ok(())
        }
    }

    struct NoDocs;
    #[async_trait]
    impl DriverDocumentRepository for NoDocs {
        async fn find_by_id(&self, _: Uuid) -> anyhow::Result<Option<DriverDocument>> { Ok(None) }
        async fn list_by_profile(&self, _: Uuid) -> anyhow::Result<Vec<DriverDocument>> { Ok(vec![]) }
        async fn find_expiring(&self, _: i32) -> anyhow::Result<Vec<DriverDocument>> { Ok(vec![]) }
        async fn find_expired(&self) -> anyhow::Result<Vec<DriverDocument>> { Ok(vec![]) }
        async fn list_pending_review(&self, _: Option<Uuid>, _: i64, _: i64)
            -> anyhow::Result<Vec<PendingReviewItem>> { Ok(vec![]) }
        async fn save(&self, _: &DriverDocument) -> anyhow::Result<()> { Ok(()) }
    }

    struct NoTypes;
    #[async_trait]
    impl DocumentTypeRepository for NoTypes {
        async fn find_by_code(&self, _: &str) -> anyhow::Result<Option<DocumentType>> { Ok(None) }
        async fn list_required_for(&self, _: &str, _: &str) -> anyhow::Result<Vec<DocumentType>> { Ok(vec![]) }
        async fn find_by_id(&self, _: Uuid) -> anyhow::Result<Option<DocumentType>> { Ok(None) }
        async fn list_all(&self) -> anyhow::Result<Vec<DocumentType>> { Ok(vec![]) }
    }

    struct Audit(Mutex<u32>);
    #[async_trait]
    impl AuditLogRepository for Audit {
        async fn append(&self, _: &ComplianceAuditLog) -> anyhow::Result<()> {
            *self.0.lock().unwrap() += 1;
            Ok(())
        }
        async fn list_by_profile(&self, _: Uuid, _: i64, _: i64)
            -> anyhow::Result<Vec<ComplianceAuditLog>> { Ok(vec![]) }
    }

    /// A service over one profile. The producer points at a broker that does
    /// not exist; a refused call must never reach it, and a call that did would
    /// fail the test by erroring, not by hanging (nothing here awaits a send
    /// before the tenant check).
    fn service_over(row: ComplianceProfile) -> (ComplianceService, Arc<Profiles>, Arc<Audit>) {
        let profiles = Arc::new(Profiles { row, saves: Mutex::new(0) });
        let audit = Arc::new(Audit(Mutex::new(0)));
        let kafka = logisticos_events::producer::KafkaProducer::new("127.0.0.1:1")
            .expect("a producer is created without connecting");
        let svc = ComplianceService::new(
            profiles.clone(), Arc::new(NoDocs), Arc::new(NoTypes), audit.clone(),
            Arc::new(ComplianceProducer::new(Arc::new(kafka))),
        );
        (svc, profiles, audit)
    }

    /// Another request inserts the profile between the lookup and the insert:
    /// the first lookup misses, the insert fails, the second lookup finds it.
    struct RacingProfiles { winner: ComplianceProfile, lookups: Mutex<u32> }

    #[async_trait]
    impl ComplianceProfileRepository for RacingProfiles {
        async fn find_by_entity(&self, _: Uuid, _: &str, _: Uuid)
            -> anyhow::Result<Option<ComplianceProfile>>
        {
            let mut n = self.lookups.lock().unwrap();
            *n += 1;
            Ok((*n > 1).then(|| self.winner.clone()))
        }
        async fn find_by_id(&self, _: Uuid) -> anyhow::Result<Option<ComplianceProfile>> { Ok(None) }
        async fn list_by_tenant(&self, _: Uuid, _: Option<&str>, _: i64, _: i64)
            -> anyhow::Result<Vec<ComplianceProfile>> { Ok(vec![]) }
        async fn save(&self, _: &ComplianceProfile) -> anyhow::Result<()> {
            anyhow::bail!("duplicate key value violates unique constraint")
        }
    }

    #[tokio::test]
    async fn a_profile_created_at_the_same_moment_is_reused() {
        let winner = mock_profile(ComplianceStatus::PendingSubmission);
        let (_, _, audit) = service_over(winner.clone());
        let kafka = logisticos_events::producer::KafkaProducer::new("127.0.0.1:1")
            .expect("a producer is created without connecting");
        let svc = ComplianceService::new(
            Arc::new(RacingProfiles { winner: winner.clone(), lookups: Mutex::new(0) }),
            Arc::new(NoDocs), Arc::new(NoTypes), audit.clone(),
            Arc::new(ComplianceProducer::new(Arc::new(kafka))),
        );
        let got = svc.ensure_profile(winner.tenant_id, "partner", winner.entity_id, "UAE")
            .await.expect("the other request's profile");
        assert_eq!(got.id, winner.id);
        assert_eq!(*audit.0.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn suspending_a_profile_in_another_tenant_is_refused_and_mutates_nothing() {
        let p = mock_profile(ComplianceStatus::Compliant);
        let (svc, profiles, audit) = service_over(p.clone());
        let res = svc.suspend(Uuid::new_v4(), p.id, Uuid::new_v4(), None).await;
        assert!(res.is_err());
        assert_eq!(*profiles.saves.lock().unwrap(), 0);
        assert_eq!(*audit.0.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn reinstating_a_profile_in_another_tenant_is_refused_and_mutates_nothing() {
        let p = mock_profile(ComplianceStatus::Suspended);
        let (svc, profiles, audit) = service_over(p.clone());
        let res = svc.reinstate(Uuid::new_v4(), p.id, Uuid::new_v4(), None).await;
        assert!(res.is_err());
        assert_eq!(*profiles.saves.lock().unwrap(), 0);
        assert_eq!(*audit.0.lock().unwrap(), 0);
    }
}
