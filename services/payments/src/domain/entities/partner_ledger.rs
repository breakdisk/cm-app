//! What a neighborhood store earns and how it is paid out. Money is integer
//! cents in one currency; balances are never added across currencies.

use chrono::{DateTime, Utc};
use logisticos_events::payloads::PartnerJobChanged;
use serde::Serialize;
use uuid::Uuid;

/// Largest per-parcel fee an event may carry. Above it is a fault, not a rate.
pub const MAX_FEE_CENTS: i64 = 100_000_000;
/// Largest single manual adjustment, either direction.
pub const MAX_ADJUSTMENT_CENTS: i64 = 10_000_000_000;

pub fn is_currency(c: &str) -> bool {
    c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeeKind {
    Delivery,
    FailedAttempt,
}

impl FeeKind {
    pub fn entry_type(self) -> &'static str {
        match self {
            Self::Delivery => "delivery_fee",
            Self::FailedAttempt => "failed_attempt_fee",
        }
    }
}

/// A fee a job event earns the store.
#[derive(Debug, Clone)]
pub struct Fee {
    pub kind:         FeeKind,
    pub tenant_id:    Uuid,
    pub carrier_id:   Uuid,
    pub job_id:       Uuid,
    pub shipment_id:  Uuid,
    pub awb:          String,
    pub attempt_no:   i32,
    pub amount_cents: i64,
    pub currency:     String,
    pub occurred_at:  DateTime<Utc>,
}

impl Fee {
    /// One delivery fee per shipment for its whole life; one failed fee per
    /// attempt of a job, since a returned shipment can become a new job.
    pub fn idempotency_key(&self) -> String {
        match self.kind {
            FeeKind::Delivery => format!("fee:{}", self.shipment_id),
            FeeKind::FailedAttempt => format!("failfee:{}:{}", self.job_id, self.attempt_no),
        }
    }
}

/// The fee a job event earns, if any. `Err` is an event that must not be applied.
/// Amount and currency come from the event only.
pub fn fee_for(job: &PartnerJobChanged) -> Result<Option<Fee>, String> {
    let (kind, amount) = match job.status.as_str() {
        "delivered" => (FeeKind::Delivery, job.delivery_fee_cents),
        "failed" | "return_pending" => (FeeKind::FailedAttempt, job.failed_attempt_fee_cents),
        _ => return Ok(None),
    };
    if !(0..=MAX_FEE_CENTS).contains(&amount) {
        return Err(format!("{} fee {amount} is out of range", kind.entry_type()));
    }
    if !is_currency(&job.currency) {
        return Err(format!("currency {:?} is not an ISO 4217 code", job.currency));
    }
    if kind == FeeKind::FailedAttempt && (!job.evidence_ok || job.attempt_no < 1) {
        return Ok(None);
    }
    if amount == 0 {
        if kind == FeeKind::Delivery {
            tracing::info!(job_id = %job.job_id, shipment_id = %job.shipment_id, "zero delivery fee; nothing written");
        }
        return Ok(None);
    }
    Ok(Some(Fee {
        kind,
        tenant_id:    job.tenant_id,
        carrier_id:   job.carrier_id,
        job_id:       job.job_id,
        shipment_id:  job.shipment_id,
        awb:          job.awb.clone(),
        attempt_no:   job.attempt_no,
        amount_cents: amount,
        currency:     job.currency.clone(),
        occurred_at:  job.occurred_at,
    }))
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct LedgerEntry {
    pub id:            Uuid,
    pub carrier_id:    Uuid,
    pub entry_type:    String,
    pub bucket:        String,
    pub amount_cents:  i64,
    pub currency:      String,
    pub shipment_id:   Option<Uuid>,
    pub awb:           Option<String>,
    pub attempt_no:    Option<i32>,
    pub reason:        Option<String>,
    pub occurred_at:   DateTime<Utc>,
    pub recorded_at:   DateTime<Utc>,
    pub settlement_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Balance {
    pub currency:      String,
    /// Earned and adjusted, less what was paid out.
    pub balance_cents: i64,
}

/// A store's entries in one currency that no live settlement holds.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Unsettled {
    pub carrier_id:      Uuid,
    pub currency:        String,
    pub entry_count:     i64,
    pub total_cents:     i64,
    pub oldest_entry_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Settlement {
    pub id:             Uuid,
    pub carrier_id:     Uuid,
    pub currency:       String,
    pub period_start:   DateTime<Utc>,
    pub period_end:     DateTime<Utc>,
    pub status:         String,
    pub total_cents:    i64,
    pub entry_count:    i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by:     Option<Uuid>,
    pub created_at:     DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_by:    Option<Uuid>,
    pub approved_at:    Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paid_by:        Option<Uuid>,
    pub paid_at:        Option<DateTime<Utc>>,
    pub bank_reference: Option<String>,
}

impl Settlement {
    /// The store's view: which staff member acted is not the store's business.
    pub fn for_store(mut self) -> Self {
        self.created_by = None;
        self.approved_by = None;
        self.paid_by = None;
        self
    }
}

#[derive(Debug, Clone)]
pub struct NewAdjustment {
    pub tenant_id:       Uuid,
    pub carrier_id:      Uuid,
    pub amount_cents:    i64,
    pub currency:        String,
    pub reason:          String,
    pub idempotency_key: String,
    pub shipment_id:     Option<Uuid>,
    pub actor_id:        Uuid,
}

#[derive(Debug, Clone)]
pub struct NewSettlement {
    pub tenant_id:    Uuid,
    pub carrier_id:   Uuid,
    pub currency:     String,
    pub period_start: DateTime<Utc>,
    pub period_end:   DateTime<Utc>,
    pub actor_id:     Uuid,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(status: &str, fee: i64, fail_fee: i64, evidence_ok: bool) -> PartnerJobChanged {
        serde_json::from_value(serde_json::json!({
            "job_id": Uuid::new_v4(), "tenant_id": Uuid::new_v4(), "shipment_id": Uuid::new_v4(),
            "awb": "A", "carrier_id": Uuid::new_v4(), "status": status, "attempt_no": 2,
            "rate_id": Uuid::new_v4(), "delivery_fee_cents": fee,
            "failed_attempt_fee_cents": fail_fee, "currency": "PHP",
            "evidence_ok": evidence_ok, "version": 1, "occurred_at": "2026-01-01T00:00:00Z",
        }))
        .expect("job")
    }

    fn earned(j: &PartnerJobChanged) -> Option<(FeeKind, i64)> {
        fee_for(j).expect("accepted").map(|f| (f.kind, f.amount_cents))
    }

    #[test]
    fn only_delivered_and_evidenced_failures_earn() {
        assert_eq!(earned(&job("delivered", 2500, 700, false)), Some((FeeKind::Delivery, 2500)));
        for status in ["failed", "return_pending"] {
            assert_eq!(earned(&job(status, 2500, 700, true)), Some((FeeKind::FailedAttempt, 700)));
            assert_eq!(earned(&job(status, 2500, 700, false)), None);
            assert_eq!(earned(&job(status, 2500, 0, true)), None);
        }
        for status in ["reserved", "at_store", "assigned", "out_for_delivery", "returned", "cancelled"] {
            assert_eq!(earned(&job(status, 2500, 700, true)), None, "{status}");
        }
        assert_eq!(earned(&job("delivered", 0, 0, false)), None);
    }

    #[test]
    fn a_bad_amount_or_currency_is_refused() {
        assert!(fee_for(&job("delivered", -1, 0, false)).is_err());
        assert!(fee_for(&job("delivered", MAX_FEE_CENTS + 1, 0, false)).is_err());
        assert!(fee_for(&job("failed", 0, -5, true)).is_err());
        for currency in ["", "php", "PESO"] {
            let mut j = job("delivered", 100, 0, false);
            j.currency = currency.into();
            assert!(fee_for(&j).is_err(), "{currency:?}");
        }
    }

    #[test]
    fn the_keys_follow_the_contract() {
        let j = job("delivered", 1, 1, true);
        let f = fee_for(&j).expect("ok").expect("fee");
        assert_eq!(f.idempotency_key(), format!("fee:{}", j.shipment_id));
        let j = job("failed", 1, 1, true);
        let f = fee_for(&j).expect("ok").expect("fee");
        assert_eq!(f.idempotency_key(), format!("failfee:{}:2", j.job_id));
    }
}
