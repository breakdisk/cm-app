use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{ConnectorCredentials, Platform};

/// A shop order as it arrived, before it is a shipment.
#[derive(Debug, Clone)]
pub struct IncomingOrder {
    pub id:                Uuid,
    pub tenant_id:         Uuid,
    pub platform:          Platform,
    pub shop:              String,
    pub external_order_id: String,
    pub order_number:      String,
    /// The body as the shop sent it. Holds the buyer's personal data: never log it.
    pub payload:           Vec<u8>,
    /// Counts the attempt now being made.
    pub attempts:          i32,
}

impl IncomingOrder {
    /// Never fails: an order we cannot read is kept under the hash of its body,
    /// so that a person can look at it.
    pub fn received(creds: &ConnectorCredentials, body: &[u8]) -> Self {
        let json: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        let text = |key: &str| match json.get(key) {
            Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(serde_json::Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let external_order_id =
            text("id").unwrap_or_else(|| format!("sha256:{:x}", Sha256::digest(body)));
        let number = match creds.platform {
            Platform::Shopify => text("name"),
            Platform::Woocommerce => text("number"),
        };
        Self {
            id:           Uuid::new_v4(),
            tenant_id:    creds.tenant_id,
            platform:     creds.platform.clone(),
            shop:         creds.shop(),
            order_number: number.unwrap_or_else(|| external_order_id.clone()),
            external_order_id,
            payload:      body.to_vec(),
            attempts:     1,
        }
    }

    /// One order makes one shipment, however often it is tried.
    pub fn idempotency_key(&self) -> String {
        format!("shop-order:{}", self.id)
    }
}

/// An order that is not a shipment yet, as the company sees it.
#[derive(Debug, Clone, Serialize)]
pub struct OpenOrder {
    pub id:              Uuid,
    pub platform:        String,
    pub order_number:    String,
    /// `waiting` is tried again by itself; `needs_attention` is not.
    pub status:          String,
    pub reason:          Option<String>,
    pub attempts:        i32,
    pub next_attempt_at: DateTime<Utc>,
    pub received_at:     DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn creds(platform: Platform, config: serde_json::Value) -> ConnectorCredentials {
        ConnectorCredentials {
            id: Uuid::new_v4(), tenant_id: Uuid::new_v4(), merchant_id: Uuid::new_v4(),
            tenant_slug: "demo".into(), platform, webhook_secret: "s".into(), config,
            is_active: true, last_synced_at: None, sync_interval_mins: None, created_at: Utc::now(),
        }
    }

    #[test]
    fn an_order_is_known_by_its_shop_and_its_number() {
        let woo = creds(Platform::Woocommerce, json!({ "store_url": "https://Shop.example/" }));
        let order = IncomingOrder::received(&woo, br#"{"id": 7, "number": "1007"}"#);
        assert_eq!((order.shop.as_str(), order.external_order_id.as_str()), ("shop.example", "7"));
        assert_eq!(order.order_number, "1007");

        let shopify = creds(Platform::Shopify, json!({ "shop_domain": "a.myshopify.com" }));
        let order = IncomingOrder::received(&shopify, br##"{"id": 8, "name": "#1008"}"##);
        assert_eq!((order.shop.as_str(), order.order_number.as_str()), ("a.myshopify.com", "#1008"));
    }

    #[test]
    fn an_order_without_a_number_or_that_is_not_json_is_still_kept() {
        let shop = creds(Platform::Shopify, json!({}));
        for body in [&b"not json"[..], b"{}", b"[1]", b"\xff\x00"] {
            let order = IncomingOrder::received(&shop, body);
            assert!(order.external_order_id.starts_with("sha256:"));
            assert_eq!(order.external_order_id, IncomingOrder::received(&shop, body).external_order_id);
            assert_eq!(order.payload, body);
        }
    }
}
