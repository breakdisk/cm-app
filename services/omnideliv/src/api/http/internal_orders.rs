//! Service-to-service reads of an order. The gateway refuses `/internal/`.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use logisticos_auth::{claims::Claims, middleware::AuthClaims};
use serde::Serialize;
use uuid::Uuid;

use crate::api::http::AppState;
use crate::domain::repositories::OrderRepository;

/// Held by the field-ops service token only.
const READ_PICKUPS: &str = "omnideliv:read-pickups";

#[derive(Debug, Serialize)]
struct OutstandingPickups {
    pickup_refs: Vec<Uuid>,
    /// Pickups that will not be supplied.
    refused_refs: Vec<Uuid>,
    /// What the courier still collects, after any refusal.
    cash_due_cents: i64,
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/v1/omnideliv/internal/orders/:order_id/outstanding-pickups",
        get(outstanding_pickups),
    )
}

async fn outstanding_pickups(
    State(st): State<Arc<AppState>>,
    claims: AuthClaims,
    Path(order_id): Path<Uuid>,
) -> Result<Json<OutstandingPickups>, StatusCode> {
    Ok(Json(outstanding_for(&*st.orders, &claims, order_id).await?))
}

async fn outstanding_for(
    orders: &dyn OrderRepository,
    claims: &Claims,
    order_id: Uuid,
) -> Result<OutstandingPickups, StatusCode> {
    if !claims.has_permission(READ_PICKUPS) {
        return Err(StatusCode::FORBIDDEN);
    }
    // Tenant from the token only: another tenant's order reads as absent.
    let order = orders
        .find_by_id(claims.tenant_id, order_id)
        .await
        .map_err(|e| {
            tracing::error!(err = %e, %order_id, "outstanding pickups lookup failed");
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(OutstandingPickups {
        pickup_refs: order.outstanding_pickups(),
        refused_refs: order.legs.iter()
            .filter(|l| l.status.declined())
            .map(|l| l.vendor_id)
            .collect(),
        cash_due_cents: order.cod_amount_cents(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::entities::{Order, VendorLeg};
    use crate::domain::repositories::{EscalatedOrder, OrderSummary};

    const TENANT: Uuid = Uuid::from_u128(1);

    struct Orders(Order);

    #[async_trait::async_trait]
    impl OrderRepository for Orders {
        async fn save(&self, _: &Order) -> anyhow::Result<()> { unreachable!("read only") }
        async fn find_by_id(&self, t: Uuid, id: Uuid) -> anyhow::Result<Option<Order>> {
            Ok((t == self.0.tenant_id && id == self.0.id).then(|| self.0.clone()))
        }
        async fn find_awaiting_courier(&self) -> anyhow::Result<Vec<Order>> { Ok(vec![]) }
        async fn list_summaries_for_customer(&self, _: Uuid, _: Uuid, _: i64)
            -> anyhow::Result<Vec<OrderSummary>> { Ok(vec![]) }
        async fn mark_escalated(&self, _: Uuid, _: Uuid) -> anyhow::Result<bool> { Ok(false) }
        async fn list_escalated(&self, _: Uuid) -> anyhow::Result<Vec<EscalatedOrder>> { Ok(vec![]) }
    }

    fn orders() -> (Orders, Uuid, Uuid) {
        let vendor = Uuid::new_v4();
        let order = Order::place(
            TENANT, Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(),
            vec![VendorLeg::settle(TENANT, vendor, 10_000, 1_500)], 4_900, 0, 4_000, 14.6, 121.0,
        );
        let id = order.id;
        (Orders(order), id, vendor)
    }

    fn caller(tenant: Uuid, permissions: &[&str]) -> Claims {
        Claims::new(
            Uuid::new_v4(), tenant, "service".into(), "internal".into(), "s@service.internal".into(),
            Vec::new(), permissions.iter().map(|p| p.to_string()).collect(), 60,
        )
    }

    #[tokio::test]
    async fn without_the_permission_it_is_forbidden() {
        let (orders, id, _) = orders();
        let claims = caller(TENANT, &["field-ops:offer-jobs"]);

        assert_eq!(outstanding_for(&orders, &claims, id).await.err(), Some(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn another_tenants_order_is_not_found() {
        let (orders, id, _) = orders();
        let claims = caller(Uuid::from_u128(2), &[READ_PICKUPS]);

        assert_eq!(outstanding_for(&orders, &claims, id).await.err(), Some(StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn it_returns_the_vendors_still_to_collect_from() {
        let (orders, id, vendor) = orders();
        let claims = caller(TENANT, &[READ_PICKUPS]);

        assert_eq!(outstanding_for(&orders, &claims, id).await.unwrap().pickup_refs, vec![vendor]);
    }

    #[tokio::test]
    async fn it_says_what_cash_is_still_due() {
        let (mut orders, id, _) = orders();
        orders.0.legs.push(VendorLeg::settle(TENANT, Uuid::new_v4(), 5_000, 1_500));
        orders.0.grand_total_cents += 5_000;
        orders.0.legs[1].status = crate::domain::entities::LegStatus::Rejected;
        let refused = orders.0.legs[1].vendor_id;
        let claims = caller(TENANT, &[READ_PICKUPS]);

        let answer = outstanding_for(&orders, &claims, id).await.unwrap();

        let answer = serde_json::to_value(answer).unwrap();
        assert_eq!(answer["cash_due_cents"], 14_900);
        assert_eq!(answer["refused_refs"], serde_json::json!([refused]));
    }
}
