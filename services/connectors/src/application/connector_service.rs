//! ConnectorService — orchestrates HMAC verification, payload mapping, shipment
//! creation, and bidirectional tracking push-back for Shopify and WooCommerce.
//!
//! A shop sends an order once, so it is stored before the shop is answered and
//! booked afterwards. Whatever goes wrong while booking, the order is either
//! tried again or kept for a person to look at.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use logisticos_errors::{AppError, AppResult};
use logisticos_outbound::{check_url, OutboundClient};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    adapters::{shopify, woocommerce},
    domain::{
        entities::{ConnectorCredentials, IncomingOrder, PickupAddress, Platform},
        repositories::{CredentialsRepository, OrderInbox},
    },
    infrastructure::{
        company_check::CompanyCheck,
        hmac,
        order_intake_client::{InternalCreateShipmentRequest, OrderIntakeClient},
    },
};

/// Attempts are at most an hour apart, so this is about a day.
const MAX_ATTEMPTS: i32 = 30;

/// 1, 2, 4 ... minutes, and then every hour.
fn wait_after(attempts: i32) -> Duration {
    let doublings = u32::try_from(attempts - 1).unwrap_or(0).min(6);
    Duration::from_secs((60_u64 << doublings).min(3600))
}

/// Whether trying the same order again can end differently.
fn is_temporary(e: &AppError) -> bool {
    !matches!(
        e,
        AppError::Validation(_) | AppError::BusinessRule(_) | AppError::NotFound { .. } | AppError::Conflict(_)
    )
}

/// What the company reads next to the order.
fn reason(e: &AppError) -> String {
    match e {
        AppError::Validation(said) | AppError::BusinessRule(said) | AppError::Conflict(said) => said.clone(),
        _ => "Our booking system could not take the order.".into(),
    }
}

/// Request body for creating / updating connector credentials (authenticated endpoint).
#[derive(Debug, Deserialize)]
pub struct UpsertCredentialsCommand {
    pub platform:        String,   // "shopify" | "woocommerce"
    pub webhook_secret:  String,
    pub config:          serde_json::Value,
}

/// Public summary returned from the list/create credentials endpoints.
#[derive(Debug, Serialize)]
pub struct CredentialsSummary {
    pub id:              Uuid,
    pub platform:        String,
    pub is_active:       bool,
    pub webhook_url:     String,   // pre-constructed URL for merchant to paste into platform
    /// `None` = orders from this shop cannot be booked yet.
    pub pickup_address:  Option<serde_json::Value>,
    /// `None` = never synced. The console shows that as its own state rather
    /// than as a blank, because "connected but nothing pulled yet" is the case
    /// a merchant is most likely to be staring at and least able to diagnose.
    pub last_synced_at:  Option<chrono::DateTime<chrono::Utc>>,
    /// Minutes between scheduled sweeps, so the console can tell overdue from
    /// merely recent without hard-coding the schedule. `None` = no schedule;
    /// this connection only moves when someone presses Sync.
    pub sync_interval_mins: Option<i32>,
    pub created_at:      chrono::DateTime<chrono::Utc>,
}

/// Refuses a shop address we would later refuse to call. `shop_domain` is put
/// into a URL, so it has to be a host name and nothing else.
pub fn check_shop_addresses(config: &serde_json::Value) -> AppResult<()> {
    let text = |key: &str| config.get(key).and_then(serde_json::Value::as_str);
    let invalid = |key: &str, why: String| AppError::Validation(format!("config.{key}: {why}"));
    if let Some(url) = text("store_url") {
        check_url(url).map_err(|e| invalid("store_url", e.to_string()))?;
    }
    if let Some(domain) = text("shop_domain") {
        if !domain.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
            return Err(invalid("shop_domain", "must be a host name only".into()));
        }
        check_url(&format!("https://{domain}"))
            .map_err(|e| invalid("shop_domain", e.to_string()))?;
    }
    Ok(())
}

/// The shop is answered as usual and nothing is recorded, so this line is the
/// only trace of the order.
fn warn_not_taken(company_id: Uuid, platform: &str, order_number: &str) {
    tracing::warn!(
        company_id = %company_id,
        platform,
        order_number,
        "shop order not taken: the company takes no new work; it is not picked up later"
    );
}

pub struct ConnectorService {
    pub creds_repo:   Arc<dyn CredentialsRepository>,
    pub inbox:        Arc<dyn OrderInbox>,
    pub order_intake: Arc<OrderIntakeClient>,
    /// A shop order arrives without a token, so no one upstream has checked
    /// that its company may take new work.
    pub companies:    Arc<CompanyCheck>,
    /// Only for the merchant's own shop.
    pub http:         OutboundClient,
}

impl ConnectorService {
    pub fn new(
        creds_repo:   Arc<dyn CredentialsRepository>,
        inbox:        Arc<dyn OrderInbox>,
        order_intake: Arc<OrderIntakeClient>,
        companies:    Arc<CompanyCheck>,
    ) -> Self {
        let http = OutboundClient::new(std::time::Duration::from_secs(10))
            .expect("failed to build outbound HTTP client");
        Self { creds_repo, inbox, order_intake, companies, http }
    }

    // ── Shop orders ───────────────────────────────────────────────────────────

    /// Takes in one webhook. `Ok` means the shop need not send it again; any
    /// error but `Unauthorized` means it was not stored and the shop should.
    pub async fn receive(
        self: &Arc<Self>,
        platform:  Platform,
        tenant_id: Uuid,
        topic:     &str,
        body:      &Bytes,
        signature: &str,
    ) -> AppResult<()> {
        let name = platform.as_str();
        let new_order = match platform {
            Platform::Shopify => "orders/create",
            Platform::Woocommerce => "order.created",
        };
        if topic != new_order {
            tracing::debug!(platform = name, topic, "ignoring a webhook that is not a new order");
            return Ok(());
        }

        let creds = self.creds_repo.find(tenant_id, name).await?.ok_or_else(|| {
            AppError::Unauthorized(format!("{name} is not connected for this company"))
        })?;

        // Before the payload is looked at.
        let secret = creds.webhook_secret.as_bytes();
        let signed = match platform {
            Platform::Shopify => hmac::verify_shopify(secret, body, signature),
            Platform::Woocommerce => hmac::verify_woocommerce(secret, body, signature),
        };
        if !signed {
            return Err(AppError::Unauthorized("HMAC signature mismatch".into()));
        }

        let order = IncomingOrder::received(&creds, body);
        if !self.companies.takes_new_work(tenant_id).await {
            warn_not_taken(tenant_id, name, &order.order_number);
            return Ok(());
        }

        if !self.inbox.store(&order).await? {
            tracing::info!(company_id = %tenant_id, platform = name, order_number = %order.order_number,
                "the shop sent an order again; it is already here");
            return Ok(());
        }

        // Shopify gives up after five seconds, so it is not kept waiting.
        let svc = Arc::clone(self);
        tokio::spawn(async move { svc.process(order).await });
        Ok(())
    }

    /// One attempt at an order this caller holds, with its outcome written down.
    pub async fn process(&self, order: IncomingOrder) {
        let (id, name) = (order.id, order.platform.as_str());
        let written = match self.book(&order).await {
            Ok(()) => return,
            Err(e) if is_temporary(&e) && order.attempts < MAX_ATTEMPTS => {
                tracing::warn!(error = %e, order_id = %id, company_id = %order.tenant_id, platform = name,
                    attempts = order.attempts, "shop order not booked; it is tried again");
                self.inbox.try_later(id, &reason(&e), wait_after(order.attempts)).await
            }
            Err(e) => {
                // The text may repeat the buyer's details, so only its kind is logged.
                tracing::error!(code = e.error_code(), order_id = %id, company_id = %order.tenant_id,
                    platform = name, attempts = order.attempts, "shop order needs attention");
                self.inbox.needs_attention(id, &reason(&e)).await
            }
        };
        if let Err(e) = written {
            tracing::error!(error = ?e, order_id = %id, "could not write down how a shop order went; it is tried again");
        }
    }

    async fn book(&self, order: &IncomingOrder) -> AppResult<()> {
        let platform = order.platform.as_str();
        let creds = self
            .creds_repo
            .find(order.tenant_id, platform)
            .await?
            .ok_or_else(|| AppError::BusinessRule("This shop is no longer connected.".into()))?;
        // Another shop's pickup address and keys would be used.
        if creds.shop() != order.shop {
            return Err(AppError::BusinessRule(format!(
                "This order came from {}, which is no longer the connected shop.",
                if order.shop.is_empty() { "another shop" } else { &order.shop },
            )));
        }
        // It did when the order arrived. That may have been a day ago.
        if !self.companies.takes_new_work(order.tenant_id).await {
            return Err(AppError::BusinessRule("Your company cannot take new orders right now.".into()));
        }

        let Mapped { mut command, shop_order_id, is_cod } = map(order, &creds)?;
        command.idempotency_key = Some(order.idempotency_key());
        let awb = self.order_intake.create_shipment(&command).await?.awb;
        tracing::info!(%awb, order_id = %order.id, company_id = %order.tenant_id, platform, is_cod, "shop order booked");

        // If this fails the order is tried again, and gets the same shipment.
        self.inbox.booked(order.id, &awb).await?;

        let http = self.http.clone();
        tokio::spawn(async move {
            let url = format!("https://track.cargomarket.net/{awb}");
            let pushed = match creds.platform {
                Platform::Shopify => {
                    shopify::push_tracking_back(&http, &creds, shop_order_id, &awb, &url, is_cod).await
                }
                Platform::Woocommerce => {
                    woocommerce::push_tracking_back(&http, &creds, shop_order_id, &awb, &url, is_cod).await
                }
            };
            match pushed {
                Ok(()) => tracing::info!(%awb, "the shop was given the tracking number"),
                Err(e) => tracing::error!(error = %e, %awb, "the shop could not be given the tracking number"),
            }
        });
        Ok(())
    }

    // ── Pickup address (authenticated) ────────────────────────────────────────

    pub async fn set_pickup_address(
        &self,
        tenant_id: Uuid,
        platform:  &str,
        address:   &PickupAddress,
    ) -> AppResult<()> {
        if let Some(problem) = address.problem() {
            return Err(AppError::Validation(problem.into()));
        }
        if self.creds_repo.set_pickup_address(tenant_id, platform, address).await? {
            Ok(())
        } else {
            Err(AppError::NotFound { resource: "Shop connection", id: platform.into() })
        }
    }

    // ── Credentials management (authenticated) ────────────────────────────────

    pub async fn list_credentials(
        &self,
        tenant_id:  Uuid,
        public_url: &str,
    ) -> AppResult<Vec<CredentialsSummary>> {
        let all = self.creds_repo.list_for_tenant(tenant_id).await?;
        Ok(all
            .into_iter()
            .map(|c| CredentialsSummary {
                id:          c.id,
                platform:    c.platform.as_str().to_string(),
                is_active:   c.is_active,
                webhook_url: format!(
                    "{}/v1/connectors/{}/{}/webhook",
                    public_url.trim_end_matches('/'),
                    c.platform.as_str(),
                    c.tenant_id,
                ),
                pickup_address: c.origin_address().cloned(),
                last_synced_at: c.last_synced_at,
                sync_interval_mins: c.sync_interval_mins,
                created_at: c.created_at,
            })
            .collect())
    }

    pub async fn delete_credentials(
        &self,
        tenant_id: Uuid,
        platform:  &str,
    ) -> AppResult<()> {
        self.creds_repo.delete(tenant_id, platform).await
    }
}

struct Mapped {
    command:       InternalCreateShipmentRequest,
    shop_order_id: u64,
    is_cod:        bool,
}

fn map(order: &IncomingOrder, creds: &ConnectorCredentials) -> AppResult<Mapped> {
    let unreadable = |_: serde_json::Error| {
        AppError::Validation("The order is not in a form we can read. Book it by hand.".into())
    };
    Ok(match order.platform {
        Platform::Shopify => {
            let o: shopify::ShopifyOrder = serde_json::from_slice(&order.payload).map_err(unreadable)?;
            let is_cod = o.gateway.as_deref().is_some_and(|gw| creds.shopify_cod_gateways().contains(&gw));
            Mapped { command: shopify::map_to_command(&o, creds)?, shop_order_id: o.id, is_cod }
        }
        Platform::Woocommerce => {
            let o: woocommerce::WooCommerceOrder = serde_json::from_slice(&order.payload).map_err(unreadable)?;
            let is_cod = creds.woo_cod_payment_methods().contains(&o.payment_method.as_str());
            Mapped { command: woocommerce::map_to_command(&o, creds)?, shop_order_id: o.id, is_cod }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempts_slow_down_to_one_an_hour_and_last_about_a_day() {
        let waits: Vec<u64> = (1..=8).map(|n| wait_after(n).as_secs() / 60).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
        let all: u64 = (1..MAX_ATTEMPTS).map(|n| wait_after(n).as_secs()).sum();
        assert!((20..30).contains(&(all / 3600)), "{} hours", all / 3600);
    }
}
