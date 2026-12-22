//! Taking back the courier offers of an order that has ended.
//!
//! A failed withdraw never stops the cancel: it is queued on the order and the
//! recovery sweep asks again.

use uuid::Uuid;

use crate::application::services::CourierDispatch;
use crate::domain::repositories::OrderRepository;

pub async fn withdraw_or_queue(
    orders:    &dyn OrderRepository,
    dispatch:  &dyn CourierDispatch,
    tenant_id: Uuid,
    order_id:  Uuid,
) {
    let pending = match dispatch.withdraw(tenant_id, order_id).await {
        Ok(n) => {
            tracing::info!(%order_id, withdrawn = n, "courier offers withdrawn");
            false
        }
        Err(e) => {
            tracing::error!(%order_id, err = %e,
                "could not withdraw the courier offers — queued for the recovery sweep");
            true
        }
    };
    if let Err(e) = orders.set_offer_withdrawal_pending(tenant_id, order_id, pending).await {
        tracing::error!(%order_id, err = %e, pending, "could not record the offer withdrawal state");
    }
}

/// One pass over every queued withdrawal.
pub async fn retry_pending(orders: &dyn OrderRepository, dispatch: &dyn CourierDispatch) {
    match orders.find_offer_withdrawals_pending().await {
        Ok(pending) => {
            for (tenant_id, order_id) in pending {
                withdraw_or_queue(orders, dispatch, tenant_id, order_id).await;
            }
        }
        Err(e) => tracing::error!(err = %e, "could not list pending offer withdrawals"),
    }
}
