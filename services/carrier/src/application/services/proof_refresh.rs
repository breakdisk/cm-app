//! A later decision on a document reaches the services approved on it: an
//! approved renewal moves the date, and a refused proof document sends the
//! service back.

use std::sync::Arc;
use std::time::Duration;

use chrono::{NaiveDate, Utc};
use tokio::sync::watch;
use uuid::Uuid;

use crate::domain::partner_services::{
    today, Move, PartnerService, Proof, ProofRule, Status, MAX_REASON_CHARS,
};
use crate::infrastructure::compliance_client::{PartnerDocument, PartnerDocuments};
use crate::infrastructure::db::PartnerServiceRepository;

const DAILY: Duration = Duration::from_secs(24 * 60 * 60);
/// When the check did not get through: compliance may still be starting.
const RETRY: Duration = Duration::from_secs(10 * 60);

/// What the documents now say about a service's proof.
#[derive(Debug, Clone, PartialEq)]
pub enum ProofChange {
    Same,
    Renewed(Vec<Proof>),
    /// A document it rests on was refused and nothing replaces it.
    Rejected { reason: String },
}

/// `documents` are all of the partner's, and `rules` those of the service's
/// country on the date `today` there. "Newer" is by the time of submission.
pub fn next_proof(
    current: &[Proof],
    documents: &[PartnerDocument],
    rules: &[ProofRule],
    today: NaiveDate,
) -> ProofChange {
    let mut renewed = false;
    let mut next = Vec::with_capacity(current.len());
    for proof in current {
        // Without the document itself nothing says which others are newer.
        let Some(held) = documents.iter().find(|d| d.id == proof.document_id) else {
            next.push(proof.clone());
            continue;
        };
        match replacement(proof, held, documents, rules, today) {
            Some(newer) => {
                renewed = true;
                next.push(Proof {
                    code: proof.code.clone(),
                    document_id: newer.id,
                    expiry_date: newer.expiry_date,
                });
            }
            None if was_refused(held) => return ProofChange::Rejected { reason: refusal(held) },
            None => next.push(proof.clone()),
        }
    }
    if renewed {
        ProofChange::Renewed(next)
    } else {
        ProofChange::Same
    }
}

/// An upload marks the refused document before it as superseded, and it keeps
/// its reason: a refusal sets one, perhaps empty, and an approval clears it.
fn was_refused(document: &PartnerDocument) -> bool {
    document.status == "rejected"
        || (document.status == "superseded" && document.rejection_reason.is_some())
}

/// The newest approved document of the same kind that is newer than `held` and
/// can serve as proof.
fn replacement<'a>(
    proof: &Proof,
    held: &PartnerDocument,
    documents: &'a [PartnerDocument],
    rules: &[ProofRule],
    today: NaiveDate,
) -> Option<&'a PartnerDocument> {
    let rule = rules.iter().find(|r| r.code == proof.code);
    documents
        .iter()
        .filter(|d| d.code == proof.code && d.status == "approved" && d.submitted_at > held.submitted_at)
        .filter(|d| {
            // A kind no longer asked for must not lose an end date it had.
            let end_date_ok = rule.map_or(
                proof.expiry_date.is_none() || d.expiry_date.is_some(),
                |r| r.accepts_end_date(d.expiry_date),
            );
            let usable = end_date_ok && d.expiry_date.is_none_or(|last| last >= today);
            if !usable {
                tracing::debug!(
                    document_id = %d.id,
                    proof_document_id = %held.id,
                    "an approved document cannot replace the proof: its end date is missing or past"
                );
            }
            usable
        })
        .max_by_key(|d| d.submitted_at)
}

/// What the partner is told.
fn refusal(document: &PartnerDocument) -> String {
    let reason = document
        .rejection_reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map_or_else(|| format!("{} was refused", document.name), str::to_owned);
    reason.chars().take(MAX_REASON_CHARS).collect()
}

/// Applies the partner's documents to its services, and says how many changed.
/// Running it again changes nothing.
pub async fn refresh(
    repo: &dyn PartnerServiceRepository,
    docs: &dyn PartnerDocuments,
    tenant: Uuid,
    carrier: Uuid,
) -> anyhow::Result<usize> {
    let services = resting_on_documents(repo, tenant, carrier).await?;
    // Most events are about drivers, who have no services.
    if services.is_empty() {
        return Ok(0);
    }
    let documents = docs.list(tenant, carrier).await?;

    let mut changed = 0;
    for service in services {
        let saved = match apply_documents(repo, &service, &documents).await? {
            Some(saved) => saved,
            // Changed elsewhere meanwhile: read it again and decide again.
            None => {
                let now = resting_on_documents(repo, tenant, carrier).await?;
                match now.into_iter().find(|s| s.service == service.service) {
                    Some(again) => apply_documents(repo, &again, &documents).await?.ok_or_else(|| {
                        anyhow::anyhow!("a service changed twice while its documents were applied")
                    })?,
                    None => false,
                }
            }
        };
        changed += usize::from(saved);
    }
    Ok(changed)
}

/// The partner's approved services that have proof. A carried-over one has none.
async fn resting_on_documents(
    repo: &dyn PartnerServiceRepository,
    tenant: Uuid,
    carrier: Uuid,
) -> anyhow::Result<Vec<PartnerService>> {
    Ok(repo
        .facts(tenant, Some(carrier))
        .await?
        .into_iter()
        .flat_map(|partner| partner.services)
        .filter(|s| s.status == Status::Approved && !s.carried_over && !s.proof.is_empty())
        .collect())
}

/// Whether the service was changed; `None` when its version is old.
async fn apply_documents(
    repo: &dyn PartnerServiceRepository,
    current: &PartnerService,
    documents: &[PartnerDocument],
) -> anyhow::Result<Option<bool>> {
    let rules = match current.details.country {
        Some(country) => repo.proof_rules(current.service, country).await?,
        None => Vec::new(),
    };
    let now = Utc::now();
    let today = today(current.details.country, now);
    let (change, action) = match next_proof(&current.proof, documents, &rules, today) {
        ProofChange::Same => return Ok(Some(false)),
        ProofChange::Renewed(proof) => (Move::Renew { proof }, "renewed"),
        ProofChange::Rejected { reason } => (Move::ProofRejected { reason }, "proof_rejected"),
    };
    // The nil id is the system's.
    let next = current.apply(change, Uuid::nil(), now).map_err(anyhow::Error::msg)?;
    if !repo.save(&next, current.version, action, Uuid::nil()).await? {
        return Ok(None);
    }
    tracing::info!(
        tenant_id = %next.tenant_id, carrier_id = %next.carrier_id, service = ?next.service, action,
        "a partner's service followed its documents"
    );
    Ok(Some(true))
}

/// Every partner with proof, one after the other. A failure is logged and the
/// rest go on. `false` when anything failed.
pub async fn refresh_all(repo: &dyn PartnerServiceRepository, docs: &dyn PartnerDocuments) -> bool {
    let partners = match repo.carriers_with_proof().await {
        Ok(partners) => partners,
        Err(e) => {
            tracing::error!(err = %e, "could not list the partners whose documents to check");
            return false;
        }
    };
    let mut all_done = true;
    for (tenant, carrier) in partners {
        if let Err(e) = refresh(repo, docs, tenant, carrier).await {
            tracing::warn!(tenant_id = %tenant, carrier_id = %carrier, err = %e, "could not apply a partner's documents");
            all_done = false;
        }
    }
    all_done
}

/// `refresh_all` at start-up and then daily, sooner after a failure, until
/// shutdown. It covers events that were lost. Two copies at once are harmless:
/// a save checks the version.
pub async fn run_daily(
    repo: Arc<dyn PartnerServiceRepository>,
    docs: Arc<dyn PartnerDocuments>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut wait = Duration::ZERO;
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                // A dropped sender stops the loop too.
                if changed.is_err() || *shutdown.borrow_and_update() { break; }
            }
            () = tokio::time::sleep(wait) => {
                wait = if refresh_all(repo.as_ref(), docs.as_ref()).await { DAILY } else { RETRY };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::SeqCst;

    use chrono::{DateTime, NaiveDate, Utc};
    use tokio::time::{sleep_until, Instant};
    use uuid::Uuid;

    use super::*;
    use crate::domain::partner_services::{Country, Details, Facts, Service};
    use crate::test_support::{PartnerDocs, PartnerServices};

    const LICENCE: &str = "UAE_PARTNER_TRADE_LICENSE";
    const INSURANCE: &str = "UAE_PARTNER_GOODS_INSURANCE";

    fn day(text: &str) -> NaiveDate { text.parse().expect("date") }
    fn today() -> NaiveDate { day("2027-01-10") }

    fn rules() -> Vec<ProofRule> {
        [(LICENCE, "Trade licence"), (INSURANCE, "Goods in transit insurance")]
            .map(|(code, name)| ProofRule { code: code.into(), name: name.into(), needs_end_date: true })
            .to_vec()
    }

    /// A document submitted `age` days ago.
    fn document(code: &str, status: &str, expiry: Option<&str>, age: i64) -> PartnerDocument {
        let submitted_at: DateTime<Utc> = "2027-01-01T00:00:00Z".parse().expect("time");
        PartnerDocument {
            id: Uuid::new_v4(),
            code: code.into(),
            name: "Trade licence".into(),
            status: status.into(),
            expiry_date: expiry.map(day),
            rejection_reason: None,
            submitted_at: submitted_at - chrono::Duration::days(age),
        }
    }

    fn proof_on(d: &PartnerDocument) -> Proof {
        Proof { code: d.code.clone(), document_id: d.id, expiry_date: d.expiry_date }
    }

    fn change(current: &[Proof], documents: &[PartnerDocument]) -> ProofChange {
        next_proof(current, documents, &rules(), today())
    }

    /// The licence a service was approved on, which ends in 2027.
    fn held(status: &str) -> PartnerDocument { document(LICENCE, status, Some("2027-06-01"), 100) }

    #[test]
    fn an_uploaded_renewal_changes_nothing_yet() {
        let old = held("superseded");
        let new = document(LICENCE, "submitted", Some("2028-06-01"), 1);
        assert_eq!(change(&[proof_on(&old)], &[new, old]), ProofChange::Same);
    }

    #[test]
    fn a_refused_renewal_leaves_the_service_open() {
        let old = held("superseded");
        let new = document(LICENCE, "rejected", Some("2028-06-01"), 1);
        assert_eq!(change(&[proof_on(&old)], &[new, old]), ProofChange::Same);
    }

    #[test]
    fn an_approved_renewal_moves_the_date() {
        let old = held("superseded");
        let other = document(INSURANCE, "approved", Some("2029-01-01"), 100);
        let new = document(LICENCE, "approved", Some("2028-06-01"), 1);
        let current = [proof_on(&other), proof_on(&old)];
        assert_eq!(
            change(&current, &[new.clone(), old, other.clone()]),
            ProofChange::Renewed(vec![proof_on(&other), proof_on(&new)]),
        );
    }

    #[test]
    fn rejecting_the_document_it_was_approved_on_sends_it_back() {
        let mut old = held("rejected");
        old.rejection_reason = Some("  The name does not match.  ".into());
        assert_eq!(
            change(&[proof_on(&old)], &[old]),
            ProofChange::Rejected { reason: "The name does not match.".into() },
        );
    }

    #[test]
    fn a_refusal_without_a_reason_names_the_document_and_a_long_one_is_cut() {
        for given in [None, Some("   ".to_owned())] {
            let mut old = held("rejected");
            old.rejection_reason = given;
            assert_eq!(
                change(&[proof_on(&old)], &[old]),
                ProofChange::Rejected { reason: "Trade licence was refused".into() },
            );
        }
        let mut old = held("rejected");
        old.rejection_reason = Some("é".repeat(600));
        assert_eq!(change(&[proof_on(&old)], &[old]), ProofChange::Rejected { reason: "é".repeat(500) });
    }

    #[test]
    fn an_older_approved_document_does_not_replace_a_newer_one() {
        let current = held("approved");
        let older = document(LICENCE, "approved", Some("2029-06-01"), 200);
        assert_eq!(change(&[proof_on(&current)], &[current, older]), ProofChange::Same);
    }

    #[test]
    fn the_newest_approved_document_replaces_it() {
        let old = held("superseded");
        let newer = document(LICENCE, "approved", Some("2029-01-01"), 20);
        let newest = document(LICENCE, "approved", Some("2028-01-01"), 2);
        assert_eq!(
            change(&[proof_on(&old)], &[newer, newest.clone(), old]),
            ProofChange::Renewed(vec![proof_on(&newest)]),
        );
    }

    #[test]
    fn a_refused_proof_with_a_newer_approved_one_is_replaced() {
        let old = held("rejected");
        let new = document(LICENCE, "approved", Some("2028-06-01"), 1);
        assert_eq!(change(&[proof_on(&old)], &[new.clone(), old]), ProofChange::Renewed(vec![proof_on(&new)]));
    }

    #[test]
    fn a_document_without_the_end_date_or_past_it_never_replaces_the_proof() {
        for expiry in [None, Some("2027-01-09")] {
            let bad = document(LICENCE, "approved", expiry, 1);
            let old = held("superseded");
            assert_eq!(change(&[proof_on(&old)], &[bad.clone(), old]), ProofChange::Same, "{expiry:?}");
            let refused = held("rejected");
            assert!(
                matches!(change(&[proof_on(&refused)], &[bad, refused]), ProofChange::Rejected { .. }),
                "{expiry:?}"
            );
        }
        // Its last day still serves.
        let old = held("superseded");
        let last_day = document(LICENCE, "approved", Some("2027-01-10"), 1);
        assert!(matches!(change(&[proof_on(&old)], &[last_day, old]), ProofChange::Renewed(_)));
    }

    #[test]
    fn a_proof_document_that_is_gone_replaced_or_expired_changes_nothing() {
        let old = held("approved");
        let newer = document(LICENCE, "approved", Some("2028-06-01"), 1);
        assert_eq!(change(&[proof_on(&old)], &[]), ProofChange::Same);
        // Not in the list: nothing says the other one is newer.
        assert_eq!(change(&[proof_on(&old)], &[newer]), ProofChange::Same);
        for status in ["superseded", "expired"] {
            let old = held(status);
            assert_eq!(change(&[proof_on(&old)], &[old]), ProofChange::Same, "{status}");
        }
    }

    /// A licence that was refused and then replaced by a newer upload.
    fn refused_then_replaced() -> PartnerDocument {
        let mut old = held("superseded");
        // Compliance accepts an empty reason.
        old.rejection_reason = Some(String::new());
        old
    }

    #[test]
    fn a_refused_proof_stays_refused_after_another_upload() {
        for status in ["submitted", "rejected"] {
            let old = refused_then_replaced();
            let new = document(LICENCE, status, Some("2028-06-01"), 1);
            assert_eq!(
                change(&[proof_on(&old)], &[new, old]),
                ProofChange::Rejected { reason: "Trade licence was refused".into() },
                "{status}"
            );
        }
    }

    #[test]
    fn a_refused_proof_is_replaced_once_the_new_upload_is_approved() {
        let old = refused_then_replaced();
        let new = document(LICENCE, "approved", Some("2028-06-01"), 1);
        assert_eq!(change(&[proof_on(&old)], &[new.clone(), old]), ProofChange::Renewed(vec![proof_on(&new)]));
    }

    /// One partner with each of `services` approved on the same licence.
    struct World {
        repo:    PartnerServices,
        docs:    PartnerDocs,
        tenant:  Uuid,
        carrier: Uuid,
        licence: PartnerDocument,
    }

    fn world(services: &[Service]) -> World {
        let (repo, docs) = (PartnerServices::default(), PartnerDocs::default());
        let (tenant, carrier) = (Uuid::new_v4(), Uuid::new_v4());
        let licence = document(LICENCE, "approved", Some("2099-06-01"), 100);
        add_partner(&repo, &docs, tenant, carrier, services, &licence);
        for service in services {
            repo.rules.lock().unwrap().push((*service, Country::Uae, rules()[0].clone()));
        }
        World { repo, docs, tenant, carrier, licence }
    }

    fn add_partner(
        repo: &PartnerServices,
        docs: &PartnerDocs,
        tenant: Uuid,
        carrier: Uuid,
        services: &[Service],
        licence: &PartnerDocument,
    ) {
        repo.partners.lock().unwrap().push((tenant, Facts {
            carrier_id: carrier, name: "Partner".into(), active: true, has_price_card: true, services: vec![],
        }));
        for service in services {
            repo.rows.lock().unwrap().push(PartnerService {
                status: Status::Approved,
                details: Details { country: Some(Country::Uae), ..Details::default() },
                proof: vec![proof_on(licence)],
                valid_until: licence.expiry_date,
                version: 2,
                ..PartnerService::new(tenant, carrier, *service)
            });
        }
        docs.docs.lock().unwrap().push((tenant, carrier, licence.clone()));
    }

    impl World {
        async fn refresh(&self) -> anyhow::Result<usize> {
            refresh(&self.repo, &self.docs, self.tenant, self.carrier).await
        }

        fn row(&self, at: usize) -> PartnerService { self.repo.rows.lock().unwrap()[at].clone() }

        fn actions(&self) -> Vec<(String, Uuid)> {
            self.repo.history.lock().unwrap().iter()
                .map(|(_, _, _, e)| (e.action.clone(), e.actor_id))
                .collect()
        }

        fn refuse_licence(&self) { self.docs.docs.lock().unwrap()[0].2.status = "rejected".into(); }

        fn renew_licence(&self) -> PartnerDocument {
            let new = document(LICENCE, "approved", Some("2100-06-01"), 1);
            let mut docs = self.docs.docs.lock().unwrap();
            docs[0].2.status = "superseded".into();
            docs.push((self.tenant, self.carrier, new.clone()));
            new
        }
    }

    #[tokio::test]
    async fn one_rejected_licence_sends_back_every_service_that_used_it() {
        let w = world(&[Service::Pickup, Service::LastMile]);
        w.refuse_licence();
        assert_eq!(w.refresh().await.expect("refresh"), 2);
        for at in 0..2 {
            let row = w.row(at);
            assert_eq!((row.status, row.version), (Status::SentBack, 3));
            assert_eq!(row.reason.as_deref(), Some("Trade licence was refused"));
        }
        let system = ("proof_rejected".to_owned(), Uuid::nil());
        assert_eq!(w.actions(), vec![system.clone(), system]);
    }

    #[tokio::test]
    async fn running_it_twice_changes_nothing_the_second_time() {
        let w = world(&[Service::Pickup]);
        let new = w.renew_licence();
        assert_eq!(w.refresh().await.expect("first"), 1);
        assert_eq!(w.refresh().await.expect("second"), 0);
        let row = w.row(0);
        assert_eq!((row.status, row.version, row.valid_until), (Status::Approved, 3, new.expiry_date));
        assert_eq!(w.actions(), vec![("renewed".to_owned(), Uuid::nil())]);
    }

    #[tokio::test]
    async fn a_waiting_change_survives_a_renewal() {
        let w = world(&[Service::Pickup]);
        let waiting = Details { country: Some(Country::Uae), cities: vec!["Sharjah".into()], ..Details::default() };
        w.repo.rows.lock().unwrap()[0].pending_details = Some(waiting.clone());
        w.renew_licence();
        assert_eq!(w.refresh().await.expect("refresh"), 1);
        assert_eq!(w.row(0).pending_details, Some(waiting));
    }

    #[tokio::test]
    async fn only_approved_services_with_proof_are_touched() {
        let w = world(&[Service::Pickup, Service::LastMile, Service::Freight]);
        {
            let mut rows = w.repo.rows.lock().unwrap();
            rows[0].status = Status::Stopped;
            rows[1].status = Status::Submitted;
            rows[2].proof = vec![];
            rows[2].carried_over = true;
        }
        w.refuse_licence();
        // Nothing rests on a document, so none is even asked for.
        w.docs.unreadable.store(true, SeqCst);
        assert_eq!(w.refresh().await.expect("refresh"), 0);
        assert!(w.actions().is_empty());
    }

    #[tokio::test]
    async fn documents_that_cannot_be_read_are_an_error() {
        let w = world(&[Service::Pickup]);
        w.docs.unreadable.store(true, SeqCst);
        assert!(w.refresh().await.is_err());
        assert!(w.actions().is_empty());
    }

    #[tokio::test]
    async fn a_stale_version_is_read_again_once() {
        let w = world(&[Service::Pickup]);
        w.refuse_licence();
        w.repo.lose_saves.store(1, SeqCst);
        assert_eq!(w.refresh().await.expect("refresh"), 1);
        assert_eq!(w.row(0).status, Status::SentBack);

        let w = world(&[Service::Pickup]);
        w.refuse_licence();
        w.repo.lose_saves.store(2, SeqCst);
        assert!(w.refresh().await.is_err());
        assert_eq!(w.row(0).status, Status::Approved);
    }

    #[tokio::test]
    async fn one_partner_that_fails_does_not_stop_the_others() {
        let w = world(&[Service::Pickup]);
        // The larger id, so it comes second.
        let second = Uuid::max();
        add_partner(&w.repo, &w.docs, w.tenant, second, &[Service::Pickup], &w.licence);
        for (_, _, d) in w.docs.docs.lock().unwrap().iter_mut() {
            d.status = "rejected".into();
        }
        w.repo.lose_saves.store(2, SeqCst);
        assert!(!refresh_all(&w.repo, &w.docs).await);
        assert_eq!(w.row(0).status, Status::Approved);
        assert_eq!(w.row(1).status, Status::SentBack);
        assert!(refresh_all(&w.repo, &w.docs).await);
        assert_eq!(w.row(0).status, Status::SentBack);
    }

    #[tokio::test(start_paused = true)]
    async fn the_check_runs_at_once_then_daily_and_sooner_after_a_failure() {
        let w = world(&[Service::Pickup]);
        w.refuse_licence();
        // The first run fails.
        w.repo.lose_saves.store(2, SeqCst);
        let repo = Arc::new(w.repo);
        let (stop, stopped) = watch::channel(false);
        let start = Instant::now();
        let task = tokio::spawn(run_daily(repo.clone(), Arc::new(w.docs), stopped));

        let runs_at = |seconds: u64| {
            let repo = repo.clone();
            async move {
                sleep_until(start + Duration::from_secs(seconds)).await;
                repo.sweeps.load(SeqCst)
            }
        };
        const DAY: u64 = 24 * 60 * 60;
        assert_eq!(runs_at(1).await, 1);
        assert_eq!(runs_at(599).await, 1);
        assert_eq!(runs_at(601).await, 2);
        // That one went well, so the next is a day later.
        assert_eq!(runs_at(599 + DAY).await, 2);
        assert_eq!(runs_at(601 + DAY).await, 3);

        stop.send(true).expect("running");
        task.await.expect("stopped");
        assert_eq!(runs_at(3 * DAY).await, 3);
    }
}
