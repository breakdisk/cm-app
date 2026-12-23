//! The routes, with tokens carrying each role's real permissions.

use axum::{body::Body, http::Request};
use logisticos_auth::rbac::default_permissions_for_role;
use tower::ServiceExt;

use super::*;
use crate::infrastructure::messaging::test_support::pool;

const SECRET: &str = "test-secret-test-secret-test-secret";

struct Api {
    router: Router,
    jwt:    Arc<JwtService>,
    tenant: Uuid,
}

async fn api() -> Option<Api> {
    let repo = PartnerLedgerRepo::new(pool().await?);
    let jwt = Arc::new(JwtService::new(SECRET, 3600, 86400));
    Some(Api { router: router(repo, jwt.clone()), jwt, tenant: Uuid::new_v4() })
}

impl Api {
    fn token(&self, role: &str, pid: Option<Uuid>) -> String {
        let claims = Claims::new(
            Uuid::new_v4(),
            self.tenant,
            "demo".into(),
            "growth".into(),
            "x@example.com".into(),
            vec![role.into()],
            default_permissions_for_role(role).iter().map(|p| (*p).to_owned()).collect(),
            3600,
        )
        .with_partner(pid);
        self.jwt.issue_access_token(claims).expect("token")
    }

    async fn call(&self, method: &str, uri: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request");
        let response = self.router.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn adjust(&self, store: Uuid, amount: i64, currency: &str) -> (StatusCode, Value) {
        let body = json!({
            "carrier_id": store, "amount_cents": amount, "currency": currency,
            "reason": "opening", "idempotency_key": Uuid::new_v4(),
        });
        self.call("POST", "/v1/partner-ledger/adjustments", &self.token("finance", None), body).await
    }
}

fn finance_calls() -> [(&'static str, String); 7] {
    let id = Uuid::new_v4();
    [
        ("GET", "/v1/partner-settlements".to_owned()),
        ("GET", format!("/v1/partner-settlements/{id}")),
        ("POST", "/v1/partner-settlements".to_owned()),
        ("POST", format!("/v1/partner-settlements/{id}/approve")),
        ("POST", format!("/v1/partner-settlements/{id}/pay")),
        ("POST", format!("/v1/partner-settlements/{id}/cancel")),
        ("POST", "/v1/partner-ledger/adjustments".to_owned()),
    ]
}

/// A body every finance route accepts, so a refusal is the permission check.
fn any_body() -> Value {
    json!({
        "carrier_id": Uuid::new_v4(), "currency": "PHP", "amount_cents": 1, "reason": "r",
        "idempotency_key": Uuid::new_v4(), "bank_reference": "R",
        "period_start": "2026-01-01T00:00:00Z", "period_end": "2026-01-08T00:00:00Z",
    })
}

#[tokio::test]
async fn only_tenant_finance_reaches_the_finance_routes() {
    let Some(api) = api().await else { return };
    let outsiders = [
        ("store_manager", Some(Uuid::new_v4())),
        ("store_clerk", Some(Uuid::new_v4())),
        ("partner", Some(Uuid::new_v4())),
        ("partner", None),
        ("merchant", None),
        ("customer", None),
        ("driver", None),
        ("driver", Some(Uuid::new_v4())),
        ("dispatcher", None),
        ("hub_scanner", None),
        ("readonly", None),
        // Even a finance permission does not help a partner-bound token.
        ("finance", Some(Uuid::new_v4())),
    ];
    for (role, pid) in outsiders {
        let token = api.token(role, pid);
        for (method, uri) in finance_calls() {
            let (status, _) = api.call(method, &uri, &token, any_body()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} {method} {uri}");
        }
    }
    for role in ["finance", "admin", "tenant_admin"] {
        let (status, _) = api
            .call("GET", "/v1/partner-settlements", &api.token(role, None), Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK, "{role}");
    }
}

#[tokio::test]
async fn a_store_sees_only_its_own_and_cannot_name_another() {
    let Some(api) = api().await else { return };
    let (mine, theirs) = (Uuid::new_v4(), Uuid::new_v4());
    assert_eq!(api.adjust(mine, 100, "PHP").await.0, StatusCode::CREATED);
    assert_eq!(api.adjust(mine, 40, "AED").await.0, StatusCode::CREATED);
    assert_eq!(api.adjust(theirs, 999, "PHP").await.0, StatusCode::CREATED);
    let finance = api.token("finance", None);
    let draft = json!({
        "carrier_id": theirs, "currency": "PHP",
        "period_start": "2026-01-01T00:00:00Z", "period_end": Utc::now().to_rfc3339(),
    });
    assert_eq!(api.call("POST", "/v1/partner-settlements", &finance, draft).await.0, StatusCode::CREATED);

    let token = api.token("store_manager", Some(mine));
    let uri = format!("/v1/partner-ledger/me?carrier_id={theirs}&per_page=1000");
    let (status, body) = api.call("GET", &uri, &token, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((body["total"].as_i64(), body["per_page"].as_i64()), (Some(2), Some(100)));
    assert_eq!(
        body["balances"],
        json!([{ "currency": "AED", "balance_cents": 40 }, { "currency": "PHP", "balance_cents": 100 }])
    );
    assert!(body["data"].as_array().expect("data").iter().all(|e| e["carrier_id"] == json!(mine)));

    let (status, body) = api.call("GET", "/v1/partner-settlements/me", &token, Value::Null).await;
    assert_eq!((status, body["total"].as_i64()), (StatusCode::OK, Some(0)));
    let other = api.token("store_manager", Some(theirs));
    let (_, body) = api.call("GET", "/v1/partner-settlements/me", &other, Value::Null).await;
    assert_eq!(body["total"].as_i64(), Some(1));
    assert!(body["data"][0].get("created_by").is_none(), "{body}");
}

#[tokio::test]
async fn the_store_routes_need_the_permission_and_a_partner_id() {
    let Some(api) = api().await else { return };
    for (role, pid) in [
        ("store_clerk", Some(Uuid::new_v4())),
        ("partner", Some(Uuid::new_v4())),
        ("merchant", None),
        ("finance", None),
        ("store_manager", None),
    ] {
        let token = api.token(role, pid);
        for uri in ["/v1/partner-ledger/me", "/v1/partner-settlements/me"] {
            let (status, _) = api.call("GET", uri, &token, Value::Null).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{role} {uri}");
        }
    }
}

#[tokio::test]
async fn finance_settles_and_records_the_bank_reference() {
    let Some(api) = api().await else { return };
    let store = Uuid::new_v4();
    let finance = api.token("finance", None);
    assert_eq!(api.adjust(store, 500, "PHP").await.0, StatusCode::CREATED);
    let draft = json!({
        "carrier_id": store, "currency": "PHP",
        "period_start": "2026-01-01T00:00:00Z", "period_end": Utc::now().to_rfc3339(),
    });
    let (status, first) = api.call("POST", "/v1/partner-settlements", &finance, draft.clone()).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, again) = api.call("POST", "/v1/partner-settlements", &finance, draft).await;
    assert_eq!((status, &again["data"]["id"]), (StatusCode::OK, &first["data"]["id"]));
    let id = first["data"]["id"].as_str().expect("id").to_owned();

    let pay = format!("/v1/partner-settlements/{id}/pay");
    let body = json!({ "bank_reference": "  TRX-9  " });
    assert_eq!(api.call("POST", &pay, &finance, body.clone()).await.0, StatusCode::CONFLICT);
    let approve = format!("/v1/partner-settlements/{id}/approve");
    let second = api.token("finance", None);
    assert_eq!(api.call("POST", &approve, &second, Value::Null).await.0, StatusCode::OK);
    let blank = json!({ "bank_reference": "  " });
    assert_eq!(api.call("POST", &pay, &finance, blank).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, paid) = api.call("POST", &pay, &finance, body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paid["data"]["bank_reference"], "TRX-9");
    assert!(paid["data"]["approved_by"].is_string() && paid["data"]["paid_by"].is_string());
}

#[tokio::test]
async fn approval_takes_a_second_person() {
    let Some(api) = api().await else { return };
    let store = Uuid::new_v4();
    let (drafter, adjuster) = (api.token("finance", None), api.token("finance", None));
    let adjustment = json!({
        "carrier_id": store, "amount_cents": 500, "currency": "PHP",
        "reason": "correction", "idempotency_key": Uuid::new_v4(),
    });
    let (status, _) = api.call("POST", "/v1/partner-ledger/adjustments", &adjuster, adjustment).await;
    assert_eq!(status, StatusCode::CREATED);
    let draft = json!({
        "carrier_id": store, "currency": "PHP",
        "period_start": "2026-01-01T00:00:00Z", "period_end": Utc::now().to_rfc3339(),
    });
    let (_, created) = api.call("POST", "/v1/partner-settlements", &drafter, draft).await;
    let uri = format!("/v1/partner-settlements/{}", created["data"]["id"].as_str().expect("id"));
    let approve = format!("{uri}/approve");

    for token in [&drafter, &adjuster] {
        let (status, body) = api.call("POST", &approve, token, Value::Null).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "second_person_required");
        assert!(body["error"]["message"].is_string(), "{body}");
    }
    let (_, unchanged) = api.call("GET", &uri, &drafter, Value::Null).await;
    assert_eq!(unchanged["data"], created["data"]);

    let third = api.token("finance", None);
    let (status, approved) = api.call("POST", &approve, &third, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    // Already approved: returned as it is, whoever asks.
    let (status, again) = api.call("POST", &approve, &drafter, Value::Null).await;
    assert_eq!((status, &again["data"]), (StatusCode::OK, &approved["data"]));
    let body = json!({ "bank_reference": "TRX-2" });
    let (status, paid) = api.call("POST", &format!("{uri}/pay"), &drafter, body).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
}

#[tokio::test]
async fn bad_input_is_refused() {
    let Some(api) = api().await else { return };
    let store = Uuid::new_v4();
    for (amount, currency) in [(0, "PHP"), (i64::MIN, "PHP"), (1, "php")] {
        assert_eq!(api.adjust(store, amount, currency).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let finance = api.token("finance", None);
    let mut body = any_body();
    body["reason"] = " ".into();
    let (status, _) = api.call("POST", "/v1/partner-ledger/adjustments", &finance, body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let mut body = any_body();
    body["period_end"] = (Utc::now() + chrono::Duration::days(1)).to_rfc3339().into();
    let (status, _) = api.call("POST", "/v1/partner-settlements", &finance, body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_settlement_shows_its_entries_to_finance_and_to_its_own_store() {
    let Some(api) = api().await else { return };
    let store = Uuid::new_v4();
    let finance = api.token("finance", None);
    for amount in [500, -20, 7] {
        assert_eq!(api.adjust(store, amount, "PHP").await.0, StatusCode::CREATED);
    }
    let draft = json!({
        "carrier_id": store, "currency": "PHP",
        "period_start": "2026-01-01T00:00:00Z", "period_end": Utc::now().to_rfc3339(),
    });
    let (_, created) = api.call("POST", "/v1/partner-settlements", &finance, draft).await;
    let id = created["data"]["id"].as_str().expect("id").to_owned();
    // Not part of the draft.
    assert_eq!(api.adjust(store, 1000, "PHP").await.0, StatusCode::CREATED);

    let uri = format!("/v1/partner-settlements/{id}");
    let (status, body) = api.call("GET", &format!("{uri}?per_page=2"), &finance, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["total_cents"], 487);
    assert!(body["data"]["created_by"].is_string());
    let entries = &body["entries"];
    assert_eq!((entries["total"].as_i64(), entries["total_pages"].as_i64()), (Some(3), Some(2)));
    let first = entries["data"][0].as_object().expect("entry");
    for field in ["awb", "entry_type", "amount_cents", "attempt_no", "reason", "occurred_at"] {
        assert!(first.contains_key(field), "{field}: {first:?}");
    }
    assert!(!first.contains_key("actor_id"));
    let (_, next) = api.call("GET", &format!("{uri}?per_page=2&page=2"), &finance, Value::Null).await;
    assert_eq!(next["entries"]["data"].as_array().map(Vec::len), Some(1));
    let (_, capped) = api.call("GET", &format!("{uri}?per_page=1000"), &finance, Value::Null).await;
    assert_eq!(capped["entries"]["per_page"], 100);

    let mine = format!("/v1/partner-settlements/me/{id}");
    let owner = api.token("store_manager", Some(store));
    let (status, body) = api.call("GET", &mine, &owner, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entries"]["total"], 3);
    for field in ["created_by", "approved_by", "paid_by"] {
        assert!(body["data"].get(field).is_none(), "{field}: {body}");
    }

    let other_store = api.token("store_manager", Some(Uuid::new_v4()));
    assert_eq!(api.call("GET", &mine, &other_store, Value::Null).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.call("GET", &mine, &finance, Value::Null).await.0, StatusCode::FORBIDDEN);

    // Another tenant, over the same database.
    let Some(stranger) = super::tests::api().await else { return };
    let token = stranger.token("finance", None);
    assert_eq!(stranger.call("GET", &uri, &token, Value::Null).await.0, StatusCode::NOT_FOUND);
    let token = stranger.token("store_manager", Some(store));
    assert_eq!(stranger.call("GET", &mine, &token, Value::Null).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn only_tenant_finance_sees_what_is_unsettled() {
    let Some(api) = api().await else { return };
    let uri = "/v1/partner-ledger/unsettled";
    let store = Uuid::new_v4();
    assert_eq!(api.adjust(store, 500, "PHP").await.0, StatusCode::CREATED);
    for (role, pid) in [
        ("store_manager", Some(store)),
        ("store_clerk", Some(store)),
        ("partner", Some(Uuid::new_v4())),
        ("partner", None),
        ("merchant", None),
        ("driver", None),
        ("driver", Some(store)),
        ("dispatcher", None),
        ("finance", Some(store)),
    ] {
        let (status, _) = api.call("GET", uri, &api.token(role, pid), Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{role} {pid:?}");
    }

    let (status, body) = api
        .call("GET", &format!("{uri}?per_page=1000"), &api.token("finance", None), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((body["total"].as_i64(), body["per_page"].as_i64()), (Some(1), Some(100)));
    let row = &body["data"][0];
    assert_eq!(
        (&row["carrier_id"], &row["currency"], &row["entry_count"], &row["total_cents"]),
        (&json!(store), &json!("PHP"), &json!(1), &json!(500))
    );
    assert!(row["oldest_entry_at"].is_string(), "{body}");

    let elsewhere = Api { tenant: Uuid::new_v4(), router: api.router.clone(), jwt: api.jwt.clone() };
    let (status, body) = elsewhere.call("GET", uri, &elsewhere.token("finance", None), Value::Null).await;
    assert_eq!((status, body["total"].as_i64()), (StatusCode::OK, Some(0)), "{body}");
}
