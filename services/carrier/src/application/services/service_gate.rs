//! Whether a partner may be given new work of a kind.
//!
//! Until `PARTNER_SERVICES__ENFORCE` is on this only reports: nothing is
//! refused, and each closed partner is logged so that it can be counted.

use std::{collections::{HashMap, HashSet}, sync::Arc};

use chrono::Utc;
use logisticos_errors::{AppError, AppResult};
use uuid::Uuid;

use crate::domain::partner_services::{Closed, Facts, Service};
use crate::infrastructure::db::partner_service_repo::word;
use crate::infrastructure::db::PartnerServiceRepository;

pub struct ServiceGate {
    repo:    Arc<dyn PartnerServiceRepository>,
    enforce: bool,
}

impl ServiceGate {
    pub fn new(repo: Arc<dyn PartnerServiceRepository>, enforce: bool) -> Self { Self { repo, enforce } }

    pub fn enforces(&self) -> bool { self.enforce }

    /// The ids of `ids` that may have this work. In report mode all of them,
    /// also when the check cannot be made. Each closed one is logged once per
    /// call; `at` says where the work was about to be given.
    pub async fn keep(
        &self, tenant: Uuid, service: Service, ids: &[Uuid], at: &'static str,
    ) -> AppResult<HashSet<Uuid>> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let partners: HashMap<Uuid, Facts> = match self.repo.facts(tenant, None).await {
            Ok(all) => all.into_iter().map(|f| (f.carrier_id, f)).collect(),
            Err(e) if !self.enforce => {
                tracing::error!(tenant_id = %tenant, at, err = %format!("{e:#}"),
                    "partner services could not be checked; nothing is refused");
                return Ok(ids.iter().copied().collect());
            }
            Err(e) => return Err(AppError::internal(e)),
        };

        let now = Utc::now();
        let mut seen = HashSet::new();
        let mut kept = HashSet::new();
        for &id in ids.iter().filter(|id| seen.insert(**id)) {
            let open = partners.get(&id).map_or(Err(Closed::UnknownPartner), |f| f.check(service, now));
            if let Err(reason) = open {
                tracing::warn!(
                    tenant_id  = %tenant,
                    carrier_id = %id,
                    service    = %word(service).unwrap_or_default(),
                    reason     = %word(reason).unwrap_or_default(),
                    at,
                    refused    = self.enforce,
                    "partner service closed"
                );
                if self.enforce {
                    continue;
                }
            }
            kept.insert(id);
        }
        Ok(kept)
    }

    /// For a query with a limit, which must leave the closed partners out
    /// itself: the open ones, or `None` in report mode.
    pub async fn only(&self, tenant: Uuid, service: Service) -> AppResult<Option<Vec<Uuid>>> {
        if !self.enforce {
            return Ok(None);
        }
        let now = Utc::now();
        let open = self.repo.facts(tenant, None).await?
            .into_iter()
            .filter(|f| f.check(service, now).is_ok())
            .map(|f| f.carrier_id)
            .collect();
        Ok(Some(open))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{atomic::Ordering, Mutex},
    };

    use tracing::{field::{Field, Visit}, span, subscriber::Interest, Metadata, Subscriber};

    use super::*;
    use crate::test_support::PartnerServices;

    type Line = BTreeMap<String, String>;

    /// Keeps every event's fields, the message among them.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<Line>>>);

    struct Fields<'a>(&'a mut Line);

    impl Visit for Fields<'_> {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().into(), value.into());
        }
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0.insert(field.name().into(), format!("{value:?}"));
        }
    }

    impl Subscriber for Lines {
        fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest { Interest::sometimes() }
        fn enabled(&self, _: &Metadata<'_>) -> bool { true }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id { span::Id::from_u64(1) }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut line = Line::new();
            event.record(&mut Fields(&mut line));
            self.0.lock().expect("lock").push(line);
        }
    }

    impl Lines {
        fn closed(&self) -> Vec<Line> {
            self.0.lock().expect("lock").iter()
                .filter(|l| l.get("message").is_some_and(|m| m == "partner service closed"))
                .cloned()
                .collect()
        }
    }

    #[tokio::test]
    async fn each_closed_partner_is_logged_once_and_kept_only_in_report_mode() {
        let (tenant, open, closed, stranger) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let services = Arc::new(PartnerServices::default());
        services.add_partner(tenant, open, &[Service::Freight]);
        services.add_partner(tenant, closed, &[]);
        let ids = [open, closed, closed, stranger, open];

        for enforce in [false, true] {
            let lines = Lines::default();
            let _guard = tracing::subscriber::set_default(lines.clone());
            let kept = ServiceGate::new(services.clone(), enforce)
                .keep(tenant, Service::Freight, &ids, "booking")
                .await
                .expect("kept");
            let expected: HashSet<Uuid> = if enforce { [open].into() } else { [open, closed, stranger].into() };
            assert_eq!(kept, expected);

            let line = |carrier: Uuid, reason: &str| Line::from([
                ("message", "partner service closed".to_owned()),
                ("tenant_id", tenant.to_string()),
                ("carrier_id", carrier.to_string()),
                ("service", "freight".to_owned()),
                ("reason", reason.to_owned()),
                ("at", "booking".to_owned()),
                ("refused", enforce.to_string()),
            ].map(|(k, v)| (k.to_owned(), v)));
            assert_eq!(lines.closed(), vec![line(closed, "not_offered"), line(stranger, "unknown_partner")]);
        }
    }

    #[tokio::test]
    async fn only_names_the_open_partners_when_enforcing() {
        let (tenant, open, closed) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let services = Arc::new(PartnerServices::default());
        services.add_partner(tenant, open, &[Service::Freight]);
        services.add_partner(tenant, closed, &[]);

        let report = ServiceGate::new(services.clone(), false);
        assert_eq!(report.only(tenant, Service::Freight).await.expect("report"), None);
        let enforce = ServiceGate::new(services.clone(), true);
        assert_eq!(enforce.only(tenant, Service::Freight).await.expect("enforce"), Some(vec![open]));
        assert_eq!(enforce.only(Uuid::new_v4(), Service::Freight).await.expect("another company"), Some(vec![]));

        services.reads_fail.store(true, Ordering::SeqCst);
        assert!(enforce.only(tenant, Service::Freight).await.is_err());
        assert!(enforce.keep(tenant, Service::Freight, &[open], "booking").await.is_err());
        assert_eq!(report.only(tenant, Service::Freight).await.expect("report"), None);
        assert_eq!(report.keep(tenant, Service::Freight, &[closed], "booking").await.expect("all"), [closed].into());
        // Nothing to ask about: no question.
        assert!(enforce.keep(tenant, Service::Freight, &[], "booking").await.expect("empty").is_empty());
    }
}
