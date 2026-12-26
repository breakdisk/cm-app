//! POST /v1/internal/payments/intents — mesh-internal only (Istio mTLS gates
//! caller identity, same as every other route under /v1/internal). Callable
//! by order-intake to create a payment session for an amount order-intake has
//! already priced and verified — payments trusts the caller's amount here
//! specifically because this route is unreachable from any tenant-facing
//! credential, per the design spec's D3.

use axum::{extract::{Path, State}, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use logisticos_errors::AppError;

use crate::api::http::AppState;
use crate::application::services::payment_intent_service::{
    BankUnreachable, CloseOutcome, CreateIntentCommand, IntentConflict, UnknownIntentError,
};
use crate::domain::repositories::payment_gateway::PaymentAction;

#[derive(Deserialize)]
pub struct CreateIntentRequest {
    pub tenant_id: Uuid,
    pub purpose: String,
    pub reference_type: String,
    pub reference_id: Uuid,
    pub amount_cents: i64,
    pub currency: String,
    pub return_url: String,
    /// `"sale"` (immediate capture) or `"authorize"` (ring-fence only,
    /// captured/voided later via the routes below). Absent defaults to
    /// `"sale"` — every caller that existed before this feature (and every
    /// caller that doesn't explicitly ask for authorize-then-capture) keeps
    /// getting the original behavior unchanged.
    #[serde(default)]
    pub action: Option<String>,
}

#[derive(Serialize)]
pub struct CreateIntentResponse {
    pub intent_id: Uuid,
    pub checkout_url: String,
}

pub async fn create_intent(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateIntentRequest>,
) -> Result<(StatusCode, Json<CreateIntentResponse>), AppError> {
    let payment_intent_service = state.payment_intent_service.as_ref().ok_or_else(|| {
        AppError::ServiceUnavailable(
            "Online card payment is not configured for this deployment (Network \
             International credentials are unset) — no payment intent can be created"
                .into(),
        )
    })?;
    let action = match req.action.as_deref() {
        None => PaymentAction::Sale,
        Some(s) => PaymentAction::parse(s).ok_or_else(|| {
            AppError::Validation(format!(
                "unknown payment action {s:?} — expected \"sale\" or \"authorize\""
            ))
        })?,
    };
    let created = payment_intent_service.create_intent(CreateIntentCommand {
        tenant_id: req.tenant_id,
        purpose: req.purpose,
        reference_type: req.reference_type,
        reference_id: req.reference_id,
        amount_cents: req.amount_cents,
        currency: req.currency,
        return_url: req.return_url,
        action,
    }).await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateIntentResponse { intent_id: created.intent_id, checkout_url: created.checkout_url }),
    ))
}

/// `POST /v1/internal/payments/intents/:id/capture` — captures funds
/// previously ring-fenced by an `action: "authorize"` intent. Mesh-internal
/// only, same as `create_intent` above.
#[derive(Debug, Default, serde::Deserialize)]
pub struct CaptureRequest {
    /// Omit to capture the whole authorization — what every caller did before
    /// partial capture existed, and still right for a single-vendor order.
    /// Present to take less: ADR-0017's acceptance barrier captures only the
    /// subtotal of the stalls that accepted.
    #[serde(default)]
    pub amount_cents: Option<i64>,
}

pub async fn capture_intent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    // Optional body: a bare POST with no body at all still means "capture it
    // all", so an existing caller does not have to learn a new shape.
    body: Option<Json<CaptureRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    let payment_intent_service = state.payment_intent_service.as_ref().ok_or_else(|| {
        AppError::ServiceUnavailable(
            "Online card payment is not configured for this deployment (Network \
             International credentials are unset) — no payment intent can be captured"
                .into(),
        )
    })?;
    let amount_cents = body.and_then(|Json(b)| b.amount_cents);
    let capture_ref = payment_intent_service
        .capture_intent(id, amount_cents)
        .await
        .map_err(intent_error)?;
    // Idempotent: a retry of an already-captured intent returns the same body.
    Ok((StatusCode::OK, Json(serde_json::json!({ "capture_ref": capture_ref }))))
}

/// Maps a capture/void failure to an HTTP error: a state conflict (already
/// captured/voided, or held by another in-flight caller) is a 409; anything
/// else keeps its existing internal-error mapping.
fn intent_error(e: anyhow::Error) -> AppError {
    match e.downcast::<IntentConflict>() {
        Ok(conflict) => AppError::Conflict(conflict.0),
        Err(other) => AppError::from(other),
    }
}

/// `POST /v1/internal/payments/intents/:id/void` — releases an
/// authorization hold that was never captured (the no-courier path).
/// Mesh-internal only, same as `create_intent` above.
pub async fn void_intent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let payment_intent_service = state.payment_intent_service.as_ref().ok_or_else(|| {
        AppError::ServiceUnavailable(
            "Online card payment is not configured for this deployment (Network \
             International credentials are unset) — no payment intent can be voided"
                .into(),
        )
    })?;
    payment_intent_service.void_intent(id).await.map_err(intent_error)?;
    Ok(StatusCode::OK)
}

/// `POST /v1/internal/payments/intents/:id/refund` — refunds a captured
/// intent, in full or in part. Mesh-internal only, same as `capture`/`void`.
/// OmniDeliv calls it when a delivery fails after the card was captured.
#[derive(Debug, Default, serde::Deserialize)]
pub struct RefundRequest {
    /// Omit to refund everything not yet refunded; a larger value is clamped.
    #[serde(default)]
    pub amount_cents: Option<i64>,
    /// Why, for the log. Not stored: the intent row has no column for it.
    #[serde(default)]
    pub reason: String,
}

pub async fn refund_intent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    body: Option<Json<RefundRequest>>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    let payment_intent_service = state.payment_intent_service.as_ref().ok_or_else(|| {
        AppError::ServiceUnavailable(
            "Online card payment is not configured for this deployment (Network \
             International credentials are unset) — no payment intent can be refunded"
                .into(),
        )
    })?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    // 200 for an accepted refund and for an already-refunded intent alike;
    // 409 (via `intent_error`) when the intent was never captured.
    let outcome = payment_intent_service
        .refund_intent(id, req.amount_cents, &req.reason)
        .await
        .map_err(intent_error)?;
    Ok((StatusCode::OK, Json(serde_json::json!({
        "refunded_cents": outcome.refunded_cents,
        "total_refunded_cents": outcome.total_refunded_cents,
        "gateway_ref": outcome.gateway_ref,
    }))))
}

/// `intent_error`, plus what closing a page can fail with.
fn page_error(id: Uuid, e: anyhow::Error) -> AppError {
    if e.downcast_ref::<UnknownIntentError>().is_some() {
        AppError::NotFound { resource: "payment intent", id: id.to_string() }
    } else if e.downcast_ref::<BankUnreachable>().is_some() {
        tracing::warn!(id = %id, error = ?e, "the bank could not be asked about a payment");
        AppError::ServiceUnavailable("The payment could not be checked with the bank. Try again.".into())
    } else {
        intent_error(e)
    }
}

/// `POST /v1/internal/payments/intents/:id/close` — ends a payment page that
/// may still be open. `"paid"` means the money was already taken.
pub async fn close_intent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    let payment_intent_service = state.payment_intent_service.as_ref().ok_or_else(|| {
        AppError::ServiceUnavailable(
            "Online card payment is not configured for this deployment (Network \
             International credentials are unset), so no payment intent can be closed"
                .into(),
        )
    })?;
    let outcome = payment_intent_service.close_unpaid(id).await.map_err(|e| page_error(id, e))?;
    let outcome = match outcome {
        CloseOutcome::Closed => "closed",
        CloseOutcome::Paid => "paid",
    };
    Ok(Json(serde_json::json!({ "outcome": outcome })))
}

#[derive(Debug, Deserialize)]
pub struct RefundByReferenceRequest {
    pub purpose: String,
    pub reference_type: String,
    pub reference_id: Uuid,
}

/// `POST /v1/internal/payments/refunds` — returns what was paid for an order,
/// for a caller that does not hold the intent id.
pub async fn refund_by_reference(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RefundByReferenceRequest>,
) -> Result<Json<serde_json::Value>, AppError> {
    let payment_intent_service = state.payment_intent_service.as_ref().ok_or_else(|| {
        AppError::ServiceUnavailable(
            "Online card payment is not configured for this deployment (Network \
             International credentials are unset), so nothing can be refunded"
                .into(),
        )
    })?;
    let owed = payment_intent_service
        .refund_by_reference(&req.purpose, &req.reference_type, req.reference_id)
        .await
        .map_err(|e| page_error(req.reference_id, e))?;
    Ok(Json(serde_json::json!({ "refund": if owed { "owed" } else { "nothing_paid" } })))
}

#[cfg(test)]
mod tests {
    //! Router-level test: with Network International unconfigured, the real
    //! `POST /v1/internal/payments/intents` route must answer 503, not
    //! panic and not fall through to a 500.
    //!
    //! Builds the real `AppState` and the real `router()` — everything else
    //! in `AppState` is wired exactly as `bootstrap::run()` wires it, minus
    //! `payment_intent_service` (left `None`, the case under test). Kafka is
    //! real, not stubbed, over an in-process `rdkafka::mocking::MockCluster`
    //! — the same approach `payment_intent_service.rs`'s own test module
    //! uses, for the same reason: the services this state wires take a
    //! concrete `Arc<KafkaProducer>`, not a trait object. The `PgPool` is
    //! `connect_lazy` and never actually connects; that's fine because this
    //! route returns before any of these collaborators are ever touched.

    use std::sync::Arc;

    use axum::{body::Body, http::{Request, StatusCode}};
    use tower::ServiceExt as _;

    use logisticos_auth::jwt::JwtService;
    use logisticos_events::producer::KafkaProducer;

    use crate::api::http::{router, AppState};
    use crate::application::{
        queries::CommissionBreakdownQuery,
        services::{
            BillingAggregationService, CodRemittanceService, CodService, InvoiceService,
            WalletService, WithdrawalService,
        },
    };
    use crate::infrastructure::{
        cache::RedisSequenceSource,
        db::{
            PgBillingRunRepository, PgCodRemittanceBatchRepository, PgCodRepository,
            PgDriverLedgerRepository, PgInvoiceRepository, PgMerchantBillingAccountRepository,
            PgPartnerBonusRepo, PgWalletRepository, PgWithdrawalRequestRepository,
        },
        http::OrderIntakeClient,
    };

    fn test_kafka_producer() -> Arc<KafkaProducer> {
        use rdkafka::mocking::MockCluster;
        let cluster = MockCluster::new(1).expect("mock kafka cluster");
        let brokers = cluster.bootstrap_servers();
        // Leak the cluster so it outlives the producer for the duration of
        // this short-lived test process — same trade-off
        // `payment_intent_service.rs`'s identical helper makes.
        Box::leak(Box::new(cluster));
        Arc::new(KafkaProducer::new(&brokers).expect("kafka producer over mock cluster"))
    }

    /// Mirrors `bootstrap::run()`'s wiring for every `AppState` field this
    /// route's collaborators don't touch, with `payment_intent_service`
    /// fixed at `None` — the disabled-capability case under test.
    fn test_state_with_payment_disabled() -> Arc<AppState> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool construction is infallible");
        let kafka = test_kafka_producer();

        let invoice_repo = Arc::new(PgInvoiceRepository::new(pool.clone()));
        let cod_repo = Arc::new(PgCodRepository::new(pool.clone()));
        let cod_batch_repo = Arc::new(PgCodRemittanceBatchRepository::new(pool.clone()));
        let wallet_repo = Arc::new(PgWalletRepository::new(pool.clone()));
        let withdrawal_repo = Arc::new(PgWithdrawalRequestRepository::new(pool.clone()));
        let billing_run_repo = Arc::new(PgBillingRunRepository::new(pool.clone()));
        let merchant_billing_account_repo = Arc::new(PgMerchantBillingAccountRepository::new(pool.clone()));
        let sequence_source = Arc::new(
            RedisSequenceSource::new("redis://127.0.0.1:1")
                .expect("redis::Client::open parses the URL but does not connect"),
        );
        let order_intake_client = Arc::new(OrderIntakeClient::new("http://127.0.0.1:1"));
        let driver_ledger_repo = Arc::new(PgDriverLedgerRepository::new(pool.clone()));
        let partner_bonus_repo = Arc::new(PgPartnerBonusRepo::new(pool.clone()));
        let commission_query = Arc::new(CommissionBreakdownQuery::new(pool.clone()));

        let invoice_service = Arc::new(InvoiceService::new(
            Arc::clone(&invoice_repo) as _,
            Arc::clone(&kafka),
            sequence_source as _,
            Arc::clone(&order_intake_client) as _,
        ));
        let cod_service = Arc::new(CodService::new(
            Arc::clone(&cod_repo) as _,
            Arc::clone(&order_intake_client) as _,
            Arc::clone(&kafka),
        ));
        let cod_remittance_service = Arc::new(CodRemittanceService::new(
            Arc::clone(&cod_repo) as _,
            Arc::clone(&cod_batch_repo) as _,
            Arc::clone(&kafka),
            Arc::clone(&merchant_billing_account_repo) as _,
        ));
        let wallet_service = Arc::new(WalletService::new(Arc::clone(&wallet_repo) as _));
        let withdrawal_service = Arc::new(WithdrawalService::new(
            Arc::clone(&wallet_repo) as _,
            Arc::clone(&withdrawal_repo),
            Arc::clone(&kafka),
        ));
        let billing_service = Arc::new(BillingAggregationService::new(
            Arc::clone(&billing_run_repo) as _,
            Arc::clone(&order_intake_client) as _,
            Arc::clone(&invoice_service),
        ));

        Arc::new(AppState {
            invoice_service,
            cod_service,
            cod_remittance_service,
            wallet_service,
            billing_service,
            jwt: Arc::new(JwtService::new("test-jwt-secret", 3600, 86400)),
            merchant_billing_account_repo: merchant_billing_account_repo as _,
            commission_query,
            partner_bonus_repo,
            withdrawal_service,
            pdf_renderer: None,
            driver_ledger_repo: driver_ledger_repo as _,
            driver_cash: Arc::new(crate::infrastructure::db::PgDriverCashRepository::new(pool.clone())),
            payment_intent_service: None,
            // Present even with the gateway disabled: only `checkout` needs a
            // gateway, and the catalogue and current-plan reads must not
            // disappear with it.
            subscription_service: Arc::new(
                crate::application::services::SubscriptionService::new(
                    Arc::new(crate::infrastructure::db::PgSubscriptionRepository::new(pool.clone())) as _,
                    None,
                    None,
                    Arc::clone(&kafka),
                    "https://example.invalid/return".into(),
                ),
            ),
        })
    }

    const TEST_SECRET: &str = "payments-test-internal-secret";

    /// The router reads the secret once, when it is built.
    fn internal_app() -> axum::Router {
        std::env::set_var(logisticos_auth::internal::SECRET_ENV, TEST_SECRET);
        router(test_state_with_payment_disabled())
    }

    #[tokio::test]
    async fn moving_money_without_the_internal_secret_is_refused() {
        for action in ["capture", "void", "refund", "close"] {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/v1/internal/payments/intents/{}/{action}", uuid::Uuid::new_v4()))
                .body(Body::empty())
                .expect("build request");
            let resp = internal_app().oneshot(req).await.expect("oneshot request");
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{action}");
        }
        let req = Request::builder()
            .method("POST")
            .uri("/v1/internal/payments/refunds")
            .body(Body::empty())
            .expect("build request");
        let resp = internal_app().oneshot(req).await.expect("oneshot request");
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "refunds");
    }

    #[tokio::test]
    async fn closing_and_refunding_by_order_answer_503_without_a_gateway() {
        let order = serde_json::json!({
            "purpose": "shipping_fee",
            "reference_type": "shipment",
            "reference_id": uuid::Uuid::new_v4(),
        });
        for (path, body) in [
            (format!("/v1/internal/payments/intents/{}/close", uuid::Uuid::new_v4()), String::new()),
            ("/v1/internal/payments/refunds".to_string(), order.to_string()),
        ] {
            let req = Request::builder()
                .method("POST")
                .uri(&path)
                .header(logisticos_auth::internal::HEADER, TEST_SECRET)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .expect("build request");
            let resp = internal_app().oneshot(req).await.expect("oneshot request");
            assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        }
    }

    #[tokio::test]
    async fn create_intent_returns_503_when_network_international_is_unconfigured() {
        let app = internal_app();

        let body = serde_json::json!({
            "tenant_id": uuid::Uuid::new_v4(),
            "purpose": "shipping_fee",
            "reference_type": "shipment",
            "reference_id": uuid::Uuid::new_v4(),
            "amount_cents": 2_200,
            "currency": "AED",
            "return_url": "https://portal.test.local/payment/return",
        });

        let req = Request::builder()
            .method("POST")
            .uri("/v1/internal/payments/intents")
            .header(logisticos_auth::internal::HEADER, TEST_SECRET)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).expect("serialize body")))
            .expect("build request");

        let resp = app.oneshot(req).await.expect("oneshot request");
        assert_eq!(
            resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "an unconfigured NI gateway must surface as 503, not 500 and not a panic"
        );
    }

    #[tokio::test]
    async fn capture_intent_returns_503_when_network_international_is_unconfigured() {
        let app = internal_app();

        let req = Request::builder()
            .method("POST")
            .uri(format!("/v1/internal/payments/intents/{}/capture", uuid::Uuid::new_v4()))
            .header(logisticos_auth::internal::HEADER, TEST_SECRET)
            .body(Body::empty())
            .expect("build request");

        let resp = app.oneshot(req).await.expect("oneshot request");
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn void_intent_returns_503_when_network_international_is_unconfigured() {
        let app = internal_app();

        let req = Request::builder()
            .method("POST")
            .uri(format!("/v1/internal/payments/intents/{}/void", uuid::Uuid::new_v4()))
            .header(logisticos_auth::internal::HEADER, TEST_SECRET)
            .body(Body::empty())
            .expect("build request");

        let resp = app.oneshot(req).await.expect("oneshot request");
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn refund_intent_returns_503_when_network_international_is_unconfigured() {
        let app = internal_app();

        let req = Request::builder()
            .method("POST")
            .uri(format!("/v1/internal/payments/intents/{}/refund", uuid::Uuid::new_v4()))
            .header(logisticos_auth::internal::HEADER, TEST_SECRET)
            .header("content-type", "application/json")
            .body(Body::from(r#"{"reason":"failed_delivery"}"#))
            .expect("build request");

        let resp = app.oneshot(req).await.expect("oneshot request");
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn closing_failures_map_to_404_409_and_503() {
        use axum::response::IntoResponse;
        use crate::application::services::payment_intent_service::{
            BankUnreachable, IntentConflict, UnknownIntentError,
        };
        for (error, status) in [
            (anyhow::Error::from(UnknownIntentError("none".into())), StatusCode::NOT_FOUND),
            (IntentConflict("held".into()).into(), StatusCode::CONFLICT),
            (BankUnreachable(anyhow::anyhow!("timeout")).into(), StatusCode::SERVICE_UNAVAILABLE),
            (anyhow::anyhow!("db down"), StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            let mapped = super::page_error(uuid::Uuid::new_v4(), error);
            assert_eq!(mapped.into_response().status(), status);
        }
    }

    #[test]
    fn a_state_conflict_maps_to_409_and_anything_else_stays_internal() {
        use axum::response::IntoResponse;
        use crate::application::services::payment_intent_service::IntentConflict;
        let conflict = super::intent_error(IntentConflict("already voided".into()).into());
        assert_eq!(conflict.into_response().status(), StatusCode::CONFLICT);
        let other = super::intent_error(anyhow::anyhow!("db down"));
        assert_eq!(other.into_response().status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
