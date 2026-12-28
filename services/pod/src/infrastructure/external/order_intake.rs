//! HTTP client for order-intake's internal shipment endpoints.
//!
//! Implements:
//! - `ShipmentBillingContextSource` — `GET /v1/internal/shipments/:id/billing`
//! - `BoxPricing` — `GET .../box-sizes`, `POST .../box-price`
//!
//! No JWT is attached: the `/v1/internal/*` routes are mTLS-only by design
//! (Istio enforces that only in-mesh services can reach them), matching how
//! payments' `OrderIntakeClient` calls the same endpoint.

use async_trait::async_trait;
use uuid::Uuid;

use crate::domain::repositories::{
    BoxPriceAnswer, BoxPriceRequest, BoxPricing, PickupDue, ShipmentBillingContext, ShipmentBillingContextSource,
    PACKING_DELIVERY,
};

/// Wall-clock ceiling for the lookup. A hung order-intake becomes a fast error,
/// which initiate turns into a 503 (the driver app retries), rather than a hung
/// request.
const LOOKUP_TIMEOUT_SECS: u64 = 5;

pub struct OrderIntakeClient {
    base_url: String,
    http:     reqwest::Client,
}

impl OrderIntakeClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            http:     reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(LOOKUP_TIMEOUT_SECS))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    fn shipment_url(&self, shipment_id: Uuid, what: &str) -> String {
        format!("{}/v1/internal/shipments/{shipment_id}/{what}", self.base_url.trim_end_matches('/'))
    }
}

/// Subset of `GET /v1/internal/shipments/:id/billing` that POP cares about.
/// The endpoint also returns the computed fee breakdown, which is ignored here.
#[derive(Debug, serde::Deserialize)]
struct BillingContextResponse {
    #[serde(default)]
    service_code:         Option<String>,
    #[serde(default)]
    declared_value_cents: Option<i64>,
    #[serde(default)]
    customer_phone:       Option<String>,
    /// The booking's tenant. Absent from an order-intake that predates it.
    #[serde(default)]
    tenant_id:            Option<Uuid>,
    /// The booker (`shipment.merchant_id`).
    #[serde(default)]
    merchant_id:          Option<Uuid>,
    /// "parcel" | "box" | "move" for a customer's booking.
    #[serde(default)]
    booking_kind:         Option<String>,
    /// The price fixed at booking.
    #[serde(default)]
    fee_cents:            Option<i64>,
    #[serde(default)]
    fee_currency:         Option<String>,
    #[serde(default)]
    currency:             Option<String>,
    /// Absent from an order-intake that predates the box payment fields.
    #[serde(default)]
    paid_online:          Option<bool>,
    /// How much was paid by card; absent when nothing was, or from an older
    /// order-intake.
    #[serde(default)]
    paid_online_cents:    Option<i64>,
}

#[async_trait]
impl ShipmentBillingContextSource for OrderIntakeClient {
    async fn fetch(&self, tenant_id: Uuid, shipment_id: Uuid) -> anyhow::Result<ShipmentBillingContext> {
        let url = self.shipment_url(shipment_id, "billing");

        let resp = self.http
            .get(&url)
            .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
            .send()
            .await?;
        // An explicit 404 is the one answer that says the shipment does not
        // exist; every other failure is an outage: ownership cannot be shown, so the caller refuses (503) and writes nothing.
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(anyhow::Error::new(crate::domain::repositories::ShipmentNotFound(shipment_id)));
        }
        let resp = resp
            .error_for_status()?
            .json::<BillingContextResponse>()
            .await?;

        context_from_response(tenant_id, shipment_id, resp)
    }
}

#[async_trait]
impl BoxPricing for OrderIntakeClient {
    async fn box_sizes(&self, shipment_id: Uuid) -> anyhow::Result<BoxPriceAnswer> {
        let url = self.shipment_url(shipment_id, "box-sizes");
        price_answer(self.http.get(url)).await
    }

    async fn box_price(&self, shipment_id: Uuid, request: &BoxPriceRequest) -> anyhow::Result<BoxPriceAnswer> {
        let url = self.shipment_url(shipment_id, "box-price");
        price_answer(self.http.post(url).json(request)).await
    }
}

/// A refusal the driver can act on is an answer; anything else is an outage.
async fn price_answer(request: reqwest::RequestBuilder) -> anyhow::Result<BoxPriceAnswer> {
    let resp = request
        .header(logisticos_auth::internal::HEADER, logisticos_auth::internal::secret())
        .send()
        .await?;
    let status = resp.status().as_u16();
    if matches!(status, 400 | 404 | 409 | 422 | 503) {
        let body = resp.json().await.unwrap_or_else(|_| {
            serde_json::json!({ "error": {
                "code": "SERVICE_UNAVAILABLE",
                "message": "The price could not be worked out. Try again.",
            } })
        });
        return Ok(BoxPriceAnswer::Refused { status, body });
    }
    let body: serde_json::Value = resp.error_for_status()?.json().await?;
    Ok(BoxPriceAnswer::Ok(body.get("data").cloned().unwrap_or(body)))
}

/// Maps order-intake's answer to the context, enforcing tenant ownership.
///
/// - the booking's tenant differs from the caller's: [`ShipmentNotFound`], the
///   same error a 404 produces, so a caller cannot tell "foreign" from "missing";
/// - no `tenant_id` in the response: an order-intake that predates the field.
///   That is an outage, not a pass: ownership cannot be shown, so it must never
///   be read as "owned";
/// - a missing `service_code` is likewise an error rather than a silent
///   classification of a Balikbayan parcel as "standard".
fn context_from_response(
    tenant_id:   Uuid,
    shipment_id: Uuid,
    resp:        BillingContextResponse,
) -> anyhow::Result<ShipmentBillingContext> {
    match resp.tenant_id {
        Some(owner) if owner != tenant_id => {
            return Err(anyhow::Error::new(crate::domain::repositories::ShipmentNotFound(shipment_id)));
        }
        Some(_) => {}
        None => anyhow::bail!(
            "order-intake returned no tenant_id for shipment {shipment_id} \
             (deployed version predates tenant_id); ownership cannot be verified"
        ),
    }

    let service_code = resp.service_code.ok_or_else(|| {
        anyhow::anyhow!(
            "order-intake returned no service_code for shipment {shipment_id} \
             (deployed version predates the POP billing-context fields?)"
        )
    })?;

    let currency = resp.fee_currency.or(resp.currency).unwrap_or_else(|| "PHP".into());
    // `paid_online` in the answer means nothing is left to collect, so an app
    // that only reads it still takes the difference in cash.
    let by_card = resp.paid_online_cents;
    let left = |fee: i64| fee.saturating_sub(by_card.unwrap_or(0)).max(0);
    let due = if service_code == PACKING_DELIVERY {
        // Cash at the door: the booked fee less any card payment. No fee: not known.
        resp.fee_cents.map(|fee| {
            let cents = left(fee);
            PickupDue { cents, currency, paid_online: by_card.is_some() && cents == 0 }
        })
    } else {
        // A box with a stored price is collected at pickup, less any card payment.
        resp.paid_online.map(|paid_online| {
            let cents = match (resp.booking_kind.as_deref(), resp.fee_cents) {
                (Some("box"), Some(fee)) if by_card.is_some() || !paid_online => left(fee),
                _ => 0,
            };
            PickupDue { cents, currency, paid_online: paid_online && cents == 0 }
        })
    };

    Ok(ShipmentBillingContext {
        service_code,
        declared_value_cents: resp.declared_value_cents,
        customer_phone:       resp.customer_phone,
        merchant_id:          resp.merchant_id,
        due,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(tenant: Option<Uuid>) -> BillingContextResponse {
        BillingContextResponse {
            service_code: Some("standard".into()),
            declared_value_cents: None,
            customer_phone: Some("+639171234567".into()),
            tenant_id: tenant,
            merchant_id: None,
            booking_kind: None,
            fee_cents: None,
            fee_currency: None,
            currency: Some("PHP".into()),
            paid_online: None,
            paid_online_cents: None,
        }
    }

    /// (cents, paid_online) for a booking with this fee and this much paid by card.
    fn owed(service: &str, fee: i64, paid_online: Option<bool>, by_card: Option<i64>) -> Option<(i64, bool)> {
        let t = Uuid::new_v4();
        let r = BillingContextResponse {
            service_code: Some(service.into()),
            booking_kind: (service != PACKING_DELIVERY).then(|| "box".into()),
            fee_cents: Some(fee),
            fee_currency: Some("AED".into()),
            paid_online,
            paid_online_cents: by_card,
            ..resp(Some(t))
        };
        context_from_response(t, Uuid::new_v4(), r).expect("owned").due.map(|d| (d.cents, d.paid_online))
    }

    #[test]
    fn packing_paid_by_card_owes_nothing() {
        assert_eq!(owed(PACKING_DELIVERY, 4_500, Some(true), Some(4_500)), Some((0, true)));
    }

    #[test]
    fn a_box_paid_by_card_owes_only_the_difference() {
        assert_eq!(owed("balikbayan", 60_000, Some(true), Some(48_500)), Some((11_500, false)));
        // Repriced smaller: payments returns the difference.
        assert_eq!(owed("balikbayan", 40_000, Some(true), Some(48_500)), Some((0, true)));
        assert_eq!(owed("express", 48_500, Some(true), Some(48_500)), Some((0, true)));
    }

    #[test]
    fn an_older_order_intake_reads_as_before() {
        assert_eq!(owed("balikbayan", 50_000, Some(true), None), Some((0, true)));
        assert_eq!(owed("balikbayan", 50_000, Some(false), None), Some((50_000, false)));
        assert_eq!(owed(PACKING_DELIVERY, 4_500, None, None), Some((4_500, false)));
        assert_eq!(owed(PACKING_DELIVERY, 4_500, Some(false), None), Some((4_500, false)));
        let json = serde_json::json!({ "service_code": "balikbayan", "paid_online": true });
        let parsed: BillingContextResponse = serde_json::from_value(json).expect("parses");
        assert_eq!(parsed.paid_online_cents, None);
    }

    #[test]
    fn only_an_unpaid_box_with_a_stored_price_has_something_due() {
        let t = Uuid::new_v4();
        let due = |kind: Option<&str>, fee, paid| {
            let r = BillingContextResponse {
                booking_kind: kind.map(Into::into),
                fee_cents: fee,
                fee_currency: fee.map(|_| "AED".into()),
                paid_online: paid,
                ..resp(Some(t))
            };
            context_from_response(t, Uuid::new_v4(), r).expect("owned").due.map(|d| (d.cents, d.currency))
        };
        let aed = |c| Some((c, "AED".to_string()));
        assert_eq!(due(Some("box"), Some(50_000), Some(false)), aed(50_000));
        assert_eq!(due(Some("box"), Some(50_000), Some(true)), aed(0));
        assert_eq!(due(Some("parcel"), Some(50_000), Some(false)), aed(0));
        assert_eq!(due(Some("box"), None, Some(false)), Some((0, "PHP".into())));
        // An older order-intake: not known, not zero.
        assert_eq!(due(Some("box"), Some(50_000), None), None);
    }

    #[test]
    fn a_packing_delivery_owes_its_fee_whatever_else_the_booking_says() {
        let t = Uuid::new_v4();
        let r = BillingContextResponse {
            service_code: Some("packing_delivery".into()),
            fee_cents: Some(4_500),
            fee_currency: Some("AED".into()),
            ..resp(Some(t))
        };
        let due = context_from_response(t, Uuid::new_v4(), r).expect("owned").due.expect("due");
        assert_eq!((due.cents, due.currency.as_str()), (4_500, "AED"));
    }

    #[tokio::test]
    async fn a_refusal_from_order_intake_keeps_its_status_and_code() {
        use axum::{http::StatusCode, routing::{get, post}, Json};
        let router = axum::Router::new()
            .route("/v1/internal/shipments/:id/box-sizes", get(|| async {
                (StatusCode::OK, Json(serde_json::json!({ "boxes": 1, "due_cents": 11_500, "paid_cents": 48_500 })))
            }))
            .route("/v1/internal/shipments/:id/box-price", post(|| async {
                (StatusCode::CONFLICT, Json(serde_json::json!({ "error": { "code": "PRICE_CHANGED", "message": "changed" } })))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move { axum::serve(listener, router).await });
        let client = OrderIntakeClient::new(url);

        let sizes = client.box_sizes(Uuid::new_v4()).await.expect("answered");
        // The driver app gets the whole answer, what is due and paid included.
        assert_eq!(sizes, BoxPriceAnswer::Ok(serde_json::json!({ "boxes": 1, "due_cents": 11_500, "paid_cents": 48_500 })));
        let request = BoxPriceRequest { size_ids: vec!["xl".into()], agreed_total_cents: None, actor_id: Uuid::new_v4() };
        let price = client.box_price(Uuid::new_v4(), &request).await.expect("answered");
        assert_eq!(price, BoxPriceAnswer::Refused {
            status: 409,
            body: serde_json::json!({ "error": { "code": "PRICE_CHANGED", "message": "changed" } }),
        });
    }

    #[test]
    fn own_tenant_maps_to_the_context() {
        let t = Uuid::new_v4();
        let ctx = context_from_response(t, Uuid::new_v4(), resp(Some(t))).expect("owned");
        assert_eq!(ctx.service_code, "standard");
    }

    #[test]
    fn another_tenants_shipment_is_shipment_not_found() {
        let err = context_from_response(Uuid::new_v4(), Uuid::new_v4(), resp(Some(Uuid::new_v4()))).unwrap_err();
        assert!(err.downcast_ref::<crate::domain::repositories::ShipmentNotFound>().is_some());
    }

    #[test]
    fn a_response_with_no_tenant_id_is_an_outage_not_a_pass() {
        let err = context_from_response(Uuid::new_v4(), Uuid::new_v4(), resp(None)).unwrap_err();
        assert!(
            err.downcast_ref::<crate::domain::repositories::ShipmentNotFound>().is_none(),
            "must not read as an explicit refusal"
        );
        assert!(err.to_string().contains("predates tenant_id"), "{err}");
    }
}
