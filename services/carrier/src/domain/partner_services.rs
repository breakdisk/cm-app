//! The services a partner offers, how each one changes state, and the one rule
//! for whether it is open for new work.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Service { BalikbayanBox, Pickup, LastMile, Freight, Microhub, Hub, Relocation, Fulfillment }

impl Service {
    pub const ALL: [Service; 8] = [
        Self::BalikbayanBox, Self::Pickup, Self::LastMile, Self::Freight,
        Self::Microhub, Self::Hub, Self::Relocation, Self::Fulfillment,
    ];

    /// The others are shown as "Not open yet": the system cannot use them.
    pub fn can_apply(self) -> bool {
        matches!(self, Self::BalikbayanBox | Self::Pickup | Self::LastMile | Self::Freight)
    }
}

/// "Proof expired" is not one: it is worked out from `valid_until`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status { Draft, Submitted, Approved, SentBack, Stopped }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Country {
    #[serde(rename = "UAE")]
    Uae,
    #[serde(rename = "PH")]
    Ph,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode { Road, Sea, Air }

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Details {
    pub country: Option<Country>,
    pub cities:  Vec<String>,
    pub modes:   Vec<Mode>,
    pub routes:  String,
}

/// The longest reason a partner is shown.
pub const MAX_REASON_CHARS: usize = 500;

/// A document the service was approved on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proof {
    pub code:        String,
    pub document_id: Uuid,
    pub expiry_date: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartnerService {
    pub tenant_id:       Uuid,
    pub carrier_id:      Uuid,
    pub service:         Service,
    pub status:          Status,
    /// Switched off by the partner itself.
    pub paused:          bool,
    pub details:         Details,
    /// A change to an approved service that waits for the company.
    pub pending_details: Option<Details>,
    pub proof:           Vec<Proof>,
    /// The last day it is open; `None` does not expire.
    pub valid_until:     Option<NaiveDate>,
    /// Approved before proof was asked.
    pub carried_over:    bool,
    pub reason:          Option<String>,
    pub version:         i32,
    pub submitted_at:    Option<DateTime<Utc>>,
    pub decided_by:      Option<Uuid>,
    pub decided_at:      Option<DateTime<Utc>>,
}

/// A document a service needs in a country.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProofRule {
    pub code:           String,
    pub name:           String,
    pub needs_end_date: bool,
}

impl ProofRule {
    /// Whether a document ending on `expiry` can serve as this proof. Without
    /// the date the rule asks for, the service would never expire.
    pub fn accepts_end_date(&self, expiry: Option<NaiveDate>) -> bool {
        !self.needs_end_date || expiry.is_some()
    }
}

/// One entry of a service's history.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceEvent {
    pub version:    i32,
    pub action:     String,
    pub reason:     Option<String>,
    pub actor_id:   Uuid,
    pub before:     Option<serde_json::Value>,
    pub after:      serde_json::Value,
    pub created_at: DateTime<Utc>,
}

/// Why a service brings no new work. `check` reports the first that applies,
/// in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Closed {
    PartnerNotActive,
    NotOffered,
    NotApproved,
    Stopped,
    Paused,
    ProofExpired,
    PickupNotOpen,
    NoPriceCard,
    /// For callers that find no `Facts` for a partner.
    UnknownPartner,
}

/// Everything the rule needs to know about one partner.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub carrier_id:     Uuid,
    pub name:           String,
    pub active:         bool,
    pub has_price_card: bool,
    pub services:       Vec<PartnerService>,
}

impl Facts {
    /// The one rule for "open for new work". Every check uses it.
    pub fn check(&self, service: Service, now: DateTime<Utc>) -> Result<(), Closed> {
        if !self.active {
            return Err(Closed::PartnerNotActive);
        }
        let s = self.services.iter().find(|s| s.service == service).ok_or(Closed::NotOffered)?;
        match s.status {
            Status::Approved => {}
            Status::Stopped => return Err(Closed::Stopped),
            Status::Draft | Status::Submitted | Status::SentBack => return Err(Closed::NotApproved),
        }
        if s.paused {
            return Err(Closed::Paused);
        }
        if s.valid_until.is_some_and(|last| last < today(s.details.country, now)) {
            return Err(Closed::ProofExpired);
        }
        // The partner's own drivers collect the boxes.
        if service == Service::BalikbayanBox {
            self.check(Service::Pickup, now).map_err(|_| Closed::PickupNotOpen)?;
            if !self.has_price_card {
                return Err(Closed::NoPriceCard);
            }
        }
        Ok(())
    }
}

/// The date where the partner is. Neither country moves its clocks.
pub(crate) fn today(country: Option<Country>, now: DateTime<Utc>) -> NaiveDate {
    let hours = match country {
        Some(Country::Uae) => 4,
        Some(Country::Ph) => 8,
        None => 0,
    };
    (now + Duration::hours(hours)).date_naive()
}

/// Something done to a service.
#[derive(Debug, Clone)]
pub enum Move {
    // The partner.
    Save { details: Details, submit: bool },
    Pause,
    Resume,
    // The company.
    Approve { proof: Vec<Proof> },
    SendBack { reason: String },
    Stop { reason: String },
    // The documents.
    Renew { proof: Vec<Proof> },
    ProofRejected { reason: String },
}

impl PartnerService {
    /// A service the partner has not saved yet. The first move makes it version 1.
    pub fn new(tenant_id: Uuid, carrier_id: Uuid, service: Service) -> Self {
        Self {
            tenant_id,
            carrier_id,
            service,
            status: Status::Draft,
            paused: false,
            details: Details::default(),
            pending_details: None,
            proof: Vec::new(),
            valid_until: None,
            carried_over: false,
            reason: None,
            version: 0,
            submitted_at: None,
            decided_by: None,
            decided_at: None,
        }
    }

    /// The service after `m`, or why it is not allowed. Who may ask for a move
    /// is the caller's check.
    pub fn apply(&self, m: Move, by: Uuid, now: DateTime<Utc>) -> Result<PartnerService, String> {
        let mut next = self.clone();
        next.version += 1;
        match m {
            Move::Save { details, submit } => {
                if !self.service.can_apply() {
                    return Err("This service is not open yet.".into());
                }
                if self.status == Status::Stopped {
                    return Err("Your company stopped this service. Ask the company to open it again.".into());
                }
                if submit {
                    ready(self.service, &details)?;
                    next.submitted_at = Some(now);
                    next.reason = None;
                }
                if self.status == Status::Approved {
                    if !submit {
                        return Err("This service is approved. Send the change for approval.".into());
                    }
                    next.pending_details = Some(details);
                } else {
                    next.status = if submit { Status::Submitted } else { Status::Draft };
                    next.details = details;
                    if !submit {
                        next.submitted_at = None;
                    }
                }
            }
            Move::Pause | Move::Resume => {
                if self.status != Status::Approved {
                    return Err("Only an approved service can be paused or resumed.".into());
                }
                next.paused = matches!(m, Move::Pause);
            }
            Move::Approve { proof } => {
                if !self.awaits_approval() {
                    return Err("There is nothing to approve.".into());
                }
                if proof.is_empty() {
                    if !self.reopens_without_proof() {
                        return Err("Approve the documents before you approve the service.".into());
                    }
                } else {
                    if let Some(details) = next.pending_details.take() {
                        next.details = details;
                    }
                    next.carried_over = false;
                }
                next.status = Status::Approved;
                next.set_proof(proof);
                next.reason = None;
                next.decided(by, now);
            }
            Move::SendBack { reason } => {
                let reason = required(&reason)?;
                match self.status {
                    Status::Submitted => next.status = Status::SentBack,
                    // The approved version stays open.
                    Status::Approved if self.pending_details.is_some() => next.pending_details = None,
                    _ => return Err("There is nothing to send back.".into()),
                }
                next.reason = Some(reason);
                next.decided(by, now);
            }
            Move::Stop { reason } => {
                let reason = required(&reason)?;
                if self.status != Status::Approved {
                    return Err("Only an approved service can be stopped.".into());
                }
                next.status = Status::Stopped;
                // Reopening restores what the company approved; the history
                // keeps the change, and the partner can ask for it again.
                next.pending_details = None;
                next.reason = Some(reason);
                next.decided(by, now);
            }
            Move::Renew { proof } => {
                // A carried-over service was approved on no documents.
                if self.status != Status::Approved || self.carried_over || proof.is_empty() {
                    return Err("Only an approved service with new documents can be renewed.".into());
                }
                next.set_proof(proof);
            }
            Move::ProofRejected { reason } => {
                if self.status != Status::Approved {
                    return Err("Only an approved service can be sent back for its documents.".into());
                }
                // It is applied for again, with the latest details asked for.
                if let Some(details) = next.pending_details.take() {
                    next.details = details;
                }
                next.status = Status::SentBack;
                next.reason = Some(reason);
                next.decided(by, now);
            }
        }
        Ok(next)
    }

    /// The country whose documents an approval rests on. `None` when it needs
    /// none, or there is nothing to approve.
    pub fn country_to_prove(&self) -> Option<Country> {
        if !self.awaits_approval() || self.reopens_without_proof() {
            return None;
        }
        self.pending_details.as_ref().unwrap_or(&self.details).country
    }

    fn awaits_approval(&self) -> bool {
        match self.status {
            Status::Submitted | Status::Stopped => true,
            Status::Approved => self.pending_details.is_some(),
            Status::Draft | Status::SentBack => false,
        }
    }

    /// A carried-over service was approved on no documents, and is opened again
    /// the same way.
    fn reopens_without_proof(&self) -> bool {
        self.status == Status::Stopped && self.carried_over
    }

    fn set_proof(&mut self, proof: Vec<Proof>) {
        self.valid_until = proof.iter().filter_map(|p| p.expiry_date).min();
        self.proof = proof;
    }

    fn decided(&mut self, by: Uuid, now: DateTime<Utc>) {
        self.decided_by = Some(by);
        self.decided_at = Some(now);
    }
}

/// What a service must say before it can be sent for approval.
fn ready(service: Service, details: &Details) -> Result<(), String> {
    if details.country.is_none() {
        return Err("Choose a country.".into());
    }
    if matches!(service, Service::Pickup | Service::LastMile)
        && details.cities.iter().all(|c| c.trim().is_empty())
    {
        return Err("Add at least one city.".into());
    }
    if service == Service::Freight && (details.modes.is_empty() || details.routes.trim().is_empty()) {
        return Err("Choose road, sea or air, and write your routes.".into());
    }
    Ok(())
}

fn required(reason: &str) -> Result<String, String> {
    match reason.trim() {
        "" => Err("Write a reason. The partner will see it.".into()),
        reason => Ok(reason.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, NaiveDate, Utc};
    use uuid::Uuid;

    use super::*;

    fn at(text: &str) -> DateTime<Utc> { text.parse().expect("time") }
    fn day(text: &str) -> NaiveDate { text.parse().expect("date") }
    fn now() -> DateTime<Utc> { at("2027-01-10T08:00:00Z") }

    fn details() -> Details {
        Details { country: Some(Country::Ph), cities: vec!["Cebu".into()], modes: vec![Mode::Sea], routes: "Dubai to Cebu".into() }
    }

    fn proof(expiry: Option<&str>) -> Proof {
        Proof { code: "PH_PARTNER_GOODS_INSURANCE".into(), document_id: Uuid::new_v4(), expiry_date: expiry.map(day) }
    }

    fn new(service: Service) -> PartnerService { PartnerService::new(Uuid::new_v4(), Uuid::new_v4(), service) }

    fn go(s: &PartnerService, m: Move) -> PartnerService { s.apply(m, Uuid::new_v4(), now()).expect("allowed") }

    fn refused(s: &PartnerService, m: Move) -> bool { s.apply(m, Uuid::new_v4(), now()).is_err() }

    fn submitted(service: Service) -> PartnerService {
        go(&new(service), Move::Save { details: details(), submit: true })
    }

    fn approved(service: Service) -> PartnerService {
        go(&submitted(service), Move::Approve { proof: vec![proof(None)] })
    }

    fn facts(services: Vec<PartnerService>) -> Facts {
        Facts { carrier_id: Uuid::new_v4(), name: "Partner".into(), active: true, has_price_card: true, services }
    }

    fn check(s: &PartnerService) -> Result<(), Closed> { facts(vec![s.clone()]).check(s.service, now()) }

    fn why() -> Move { Move::Stop { reason: "No insurance".into() } }

    #[test]
    fn an_approved_service_of_an_active_partner_is_open() {
        assert_eq!(check(&approved(Service::Pickup)), Ok(()));
    }

    #[test]
    fn each_reason_closes_it() {
        let open = approved(Service::Pickup);
        let inactive = Facts { active: false, ..facts(vec![open.clone()]) };
        assert_eq!(inactive.check(Service::Pickup, now()), Err(Closed::PartnerNotActive));
        assert_eq!(facts(vec![]).check(Service::Pickup, now()), Err(Closed::NotOffered));
        assert_eq!(check(&submitted(Service::Pickup)), Err(Closed::NotApproved));
        assert_eq!(check(&go(&open, why())), Err(Closed::Stopped));
        assert_eq!(check(&go(&open, Move::Pause)), Err(Closed::Paused));
        assert_eq!(check(&go(&go(&open, Move::Pause), Move::Resume)), Ok(()));
        let expired = go(&submitted(Service::Pickup), Move::Approve { proof: vec![proof(Some("2027-01-09"))] });
        assert_eq!(check(&expired), Err(Closed::ProofExpired));
    }

    #[test]
    fn it_is_open_on_the_last_day_and_closed_the_day_after() {
        let s = go(&submitted(Service::Pickup), Move::Approve { proof: vec![proof(Some("2027-03-14"))] });
        let f = facts(vec![s]);
        assert_eq!(f.check(Service::Pickup, at("2027-03-14T15:59:59Z")), Ok(()));
        assert_eq!(f.check(Service::Pickup, at("2027-03-14T16:00:00Z")), Err(Closed::ProofExpired));

        // The UAE day ends four hours before UTC's.
        let mut uae = f;
        uae.services[0].details.country = Some(Country::Uae);
        assert_eq!(uae.check(Service::Pickup, at("2027-03-14T19:59:59Z")), Ok(()));
        assert_eq!(uae.check(Service::Pickup, at("2027-03-14T20:00:00Z")), Err(Closed::ProofExpired));
    }

    #[test]
    fn no_end_date_means_it_does_not_expire() {
        let s = approved(Service::Pickup);
        assert_eq!(s.valid_until, None);
        assert_eq!(facts(vec![s]).check(Service::Pickup, at("2099-01-01T00:00:00Z")), Ok(()));
    }

    #[test]
    fn a_box_needs_pickup_open_and_a_price_card() {
        let boxes = approved(Service::BalikbayanBox);
        let mut f = Facts { has_price_card: false, ..facts(vec![boxes]) };
        assert_eq!(f.check(Service::BalikbayanBox, now()), Err(Closed::PickupNotOpen));
        f.services.push(approved(Service::Pickup));
        assert_eq!(f.check(Service::BalikbayanBox, now()), Err(Closed::NoPriceCard));
        f.has_price_card = true;
        assert_eq!(f.check(Service::BalikbayanBox, now()), Ok(()));
    }

    #[test]
    fn a_change_to_an_open_service_waits_while_it_stays_open() {
        let open = approved(Service::Pickup);
        let mut other = details();
        other.cities = vec!["Davao".into()];
        assert!(refused(&open, Move::Save { details: other.clone(), submit: false }));

        let changed = go(&open, Move::Save { details: other.clone(), submit: true });
        assert_eq!(changed.status, Status::Approved);
        assert_eq!(changed.details, details());
        assert_eq!(changed.pending_details, Some(other.clone()));
        assert_eq!(changed.version, open.version + 1);
        assert_eq!(check(&changed), Ok(()));

        let accepted = go(&changed, Move::Approve { proof: vec![proof(None)] });
        assert_eq!((accepted.details, accepted.pending_details), (other, None));
    }

    #[test]
    fn sending_back_a_change_keeps_the_approved_version() {
        let changed = go(&approved(Service::Pickup), Move::Save { details: details(), submit: true });
        let back = go(&changed, Move::SendBack { reason: "Which city?".into() });
        assert_eq!(back.status, Status::Approved);
        assert_eq!(back.pending_details, None);
        assert_eq!(back.reason.as_deref(), Some("Which city?"));
        assert_eq!(check(&back), Ok(()));
    }

    #[test]
    fn a_partner_cannot_resume_what_the_company_stopped() {
        let stopped = go(&go(&approved(Service::Pickup), Move::Pause), why());
        assert!(refused(&stopped, Move::Resume));
        assert!(refused(&stopped, Move::Pause));
        assert!(refused(&stopped, Move::Save { details: details(), submit: true }));
    }

    #[test]
    fn a_reason_is_needed_to_send_back_or_stop() {
        assert!(refused(&submitted(Service::Pickup), Move::SendBack { reason: "  ".into() }));
        assert!(refused(&approved(Service::Pickup), Move::Stop { reason: "  ".into() }));
    }

    #[test]
    fn approving_sets_the_earliest_end_date() {
        let s = go(&submitted(Service::Freight), Move::Approve {
            proof: vec![proof(Some("2027-09-01")), proof(None), proof(Some("2027-03-14"))],
        });
        assert_eq!(s.valid_until, Some(day("2027-03-14")));
        assert_eq!(s.version, 2);
        assert!(s.decided_by.is_some() && s.decided_at == Some(now()));

        let renewed = go(&s, Move::Renew { proof: vec![proof(Some("2028-03-14"))] });
        assert_eq!((renewed.status, renewed.valid_until), (Status::Approved, Some(day("2028-03-14"))));
        assert!(refused(&s, Move::Renew { proof: vec![] }));
    }

    #[test]
    fn a_carried_over_service_cannot_be_renewed() {
        let carried = PartnerService {
            status: Status::Approved, carried_over: true, version: 1, ..new(Service::Pickup)
        };
        assert!(refused(&carried, Move::Renew { proof: vec![proof(Some("2028-03-14"))] }));
    }

    #[test]
    fn a_rejected_proof_sends_an_open_service_back() {
        let sent = go(&approved(Service::Pickup), Move::ProofRejected { reason: "Wrong name".into() });
        assert_eq!(sent.status, Status::SentBack);
        assert_eq!(sent.reason.as_deref(), Some("Wrong name"));
        assert!(refused(&submitted(Service::Pickup), Move::ProofRejected { reason: "x".into() }));
    }

    #[test]
    fn only_what_is_waiting_or_stopped_can_be_approved() {
        let approve = || Move::Approve { proof: vec![proof(None)] };
        let draft = go(&new(Service::Pickup), Move::Save { details: details(), submit: false });
        assert_eq!((draft.status, draft.version, draft.submitted_at), (Status::Draft, 1, None));
        assert!(refused(&draft, approve()));
        assert!(refused(&go(&submitted(Service::Pickup), Move::SendBack { reason: "x".into() }), approve()));
        assert!(refused(&approved(Service::Pickup), approve()));
        assert!(refused(&submitted(Service::Pickup), Move::Approve { proof: vec![] }));
        // A draft cannot reach approval by being stopped first.
        assert!(refused(&draft, why()));

        let again = go(&submitted(Service::Pickup), Move::Save { details: details(), submit: false });
        assert_eq!(again.status, Status::Draft);
    }

    #[test]
    fn submitting_needs_the_details_of_the_service() {
        let submit = |service, details| refused(&new(service), Move::Save { details, submit: true });
        assert!(submit(Service::BalikbayanBox, Details::default()));
        let country = Details { country: Some(Country::Uae), ..Details::default() };
        assert!(!submit(Service::BalikbayanBox, country.clone()));
        assert!(submit(Service::Pickup, country.clone()));
        assert!(submit(Service::LastMile, Details { cities: vec![" ".into()], ..country.clone() }));
        assert!(submit(Service::Freight, Details { routes: "Dubai".into(), ..country.clone() }));
        assert!(submit(Service::Freight, Details { modes: vec![Mode::Air], ..country }));
        assert!(!submit(Service::Freight, details()));
    }

    #[test]
    fn a_service_that_is_not_ready_cannot_be_applied_for() {
        for service in [Service::Microhub, Service::Hub, Service::Relocation, Service::Fulfillment] {
            assert!(!service.can_apply());
            assert!(refused(&new(service), Move::Save { details: details(), submit: false }));
        }
    }

    #[test]
    fn a_stopped_carried_over_service_can_be_reopened_without_proof() {
        let carried = PartnerService {
            status: Status::Approved, carried_over: true, version: 1, ..new(Service::Pickup)
        };
        let stopped = go(&carried, why());
        let reopened = go(&stopped, Move::Approve { proof: vec![] });
        assert_eq!((reopened.status, reopened.carried_over, reopened.valid_until), (Status::Approved, true, None));
        assert_eq!(check(&reopened), Ok(()));

        // Not for a service approved on proof.
        assert!(refused(&go(&approved(Service::Pickup), why()), Move::Approve { proof: vec![] }));
        let proven = go(&stopped, Move::Approve { proof: vec![proof(None)] });
        assert!(!proven.carried_over);
    }

    #[test]
    fn stopping_drops_a_waiting_change() {
        let carried = PartnerService {
            status: Status::Approved, carried_over: true, version: 1, ..new(Service::Pickup)
        };
        let stopped = go(&go(&carried, Move::Save { details: details(), submit: true }), why());
        assert_eq!(stopped.pending_details, None);
        // It opens again as the company had approved it.
        let reopened = go(&stopped, Move::Approve { proof: vec![] });
        assert_eq!((reopened.details, reopened.pending_details), (carried.details, None));
    }
}
