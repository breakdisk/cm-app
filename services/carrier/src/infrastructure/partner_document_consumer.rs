//! A review decision on a partner's document reaches the services approved on
//! it. The event does not say what kind of person it is about, so the lookup
//! decides: a driver has no services.
//!
//! Outcomes:
//! * another event type, unreadable, or nobody's services -> `Ok`;
//! * database or compliance error -> `Err`, retried by
//!   `RetryPolicy::idempotent`; the daily check covers what is given up on.

use std::sync::Arc;

use logisticos_events::{consumer::KafkaConsumer, retry::RetryPolicy};
use serde::Deserialize;
use uuid::Uuid;

use crate::application::services::proof_refresh::refresh;
use crate::infrastructure::compliance_client::PartnerDocuments;
use crate::infrastructure::db::PartnerServiceRepository;

/// Compliance's one topic.
pub const TOPIC_COMPLIANCE: &str = "compliance";

pub async fn start_partner_document_consumer(
    brokers: &str,
    group_id: &str,
    repo: Arc<dyn PartnerServiceRepository>,
    docs: Arc<dyn PartnerDocuments>,
) -> anyhow::Result<()> {
    let consumer = KafkaConsumer::new(
        brokers,
        &format!("{group_id}-partner-documents"),
        &[TOPIC_COMPLIANCE],
    )?
    // Safe to run again: a service that already follows its documents is not
    // written.
    .with_retry(RetryPolicy::idempotent());

    consumer
        .run(move |_topic, json| {
            let (repo, docs) = (Arc::clone(&repo), Arc::clone(&docs));
            async move { handle(repo.as_ref(), docs.as_ref(), json).await }
        })
        .await
}

#[derive(Deserialize)]
struct Reviewed {
    /// From the envelope.
    tenant_id: Uuid,
    data:      Document,
}

#[derive(Deserialize)]
struct Document {
    entity_id: Uuid,
}

pub(crate) async fn handle(
    repo: &dyn PartnerServiceRepository,
    docs: &dyn PartnerDocuments,
    json: serde_json::Value,
) -> anyhow::Result<()> {
    if json.get("event_type").and_then(|kind| kind.as_str()) != Some("compliance.document_reviewed") {
        return Ok(());
    }
    let event: Reviewed = match serde_json::from_value(json) {
        Ok(event) => event,
        Err(e) => {
            tracing::warn!(err = %e, "skipped an unreadable document review");
            return Ok(());
        }
    };
    refresh(repo, docs, event.tenant_id, event.data.entity_id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::SeqCst;

    use serde_json::{json, Value};
    use uuid::Uuid;

    use super::*;
    use crate::domain::partner_services::{
        Country, Details, Facts, PartnerService, Proof, Service, Status,
    };
    use crate::infrastructure::compliance_client::PartnerDocument;
    use crate::test_support::{PartnerDocs, PartnerServices};

    /// A partner whose pickup rests on a document that is now refused.
    fn world() -> (PartnerServices, PartnerDocs, Uuid, Uuid) {
        let (repo, docs) = (PartnerServices::default(), PartnerDocs::default());
        let (tenant, carrier, document) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        repo.partners.lock().unwrap().push((tenant, Facts {
            carrier_id: carrier, name: "Partner".into(), active: true, has_price_card: true, services: vec![],
        }));
        repo.rows.lock().unwrap().push(PartnerService {
            status: Status::Approved,
            details: Details { country: Some(Country::Uae), ..Details::default() },
            proof: vec![Proof { code: "C".into(), document_id: document, expiry_date: None }],
            version: 2,
            ..PartnerService::new(tenant, carrier, Service::Pickup)
        });
        docs.docs.lock().unwrap().push((tenant, carrier, PartnerDocument {
            id: document,
            code: "C".into(),
            name: "Trade licence".into(),
            status: "rejected".into(),
            expiry_date: None,
            rejection_reason: Some("Blurred".into()),
            submitted_at: chrono::Utc::now(),
        }));
        (repo, docs, tenant, carrier)
    }

    /// As compliance publishes it.
    fn event(kind: &str, tenant: Uuid, entity: Uuid) -> Value {
        json!({
            "id": Uuid::new_v4(), "source": "logisticos/compliance", "event_type": kind,
            "time": "2027-01-10T08:00:00Z", "tenant_id": tenant,
            "data": {
                "tenant_id": tenant, "entity_id": entity, "document_type": "C",
                "decision": "rejected", "rejection_reason": "Blurred",
            },
        })
    }

    const REVIEWED: &str = "compliance.document_reviewed";

    fn status(repo: &PartnerServices) -> Status { repo.rows.lock().unwrap()[0].status }

    #[tokio::test]
    async fn a_review_of_a_partners_document_reaches_its_services() {
        let (repo, docs, tenant, carrier) = world();
        handle(&repo, &docs, event(REVIEWED, tenant, carrier)).await.expect("handled");
        assert_eq!(status(&repo), Status::SentBack);
    }

    #[tokio::test]
    async fn an_event_about_a_driver_is_ignored() {
        let (repo, docs, tenant, _) = world();
        // Nothing is asked about a driver.
        docs.unreadable.store(true, SeqCst);
        handle(&repo, &docs, event(REVIEWED, tenant, Uuid::new_v4())).await.expect("ignored");
        assert_eq!(status(&repo), Status::Approved);
    }

    #[tokio::test]
    async fn other_events_and_unreadable_ones_are_skipped() {
        let (repo, docs, tenant, carrier) = world();
        for json in [
            event("compliance.status_changed", tenant, carrier),
            event(REVIEWED, Uuid::new_v4(), carrier), // another company
            json!({ "event_type": REVIEWED, "tenant_id": tenant, "data": { "entity_id": "nope" } }),
            json!({ "event_type": REVIEWED }),
            json!([1]),
        ] {
            handle(&repo, &docs, json.clone()).await.unwrap_or_else(|e| panic!("{json}: {e:#}"));
        }
        assert_eq!(status(&repo), Status::Approved);
    }

    #[tokio::test]
    async fn documents_that_cannot_be_read_fail_the_event_so_it_is_retried() {
        let (repo, docs, tenant, carrier) = world();
        docs.unreadable.store(true, SeqCst);
        assert!(handle(&repo, &docs, event(REVIEWED, tenant, carrier)).await.is_err());
        assert_eq!(status(&repo), Status::Approved);
    }
}
