//! Golden table for `ProxyClient::resolve_upstream` with NO routes file.
//!
//! This was written against the original hand-written `else if` chain BEFORE
//! it was replaced by the table-driven resolver, and passes unchanged on both.
//! It enumerates representative paths for every branch of that chain,
//! including its quirks (raw `starts_with`, no segment boundary; the
//! `/v1/customers/<x>/sends` suffix rules; the `cancel-assignment` shape).
//! If this test needs editing, production routing has changed.

use logisticos_api_gateway::{
    config::{GatewayConfig, ServicesConfig},
    proxy::ProxyClient,
};

const REQUIRED: [&str; 16] = [
    "identity", "cdp", "engagement", "order_intake", "dispatch", "driver_ops",
    "delivery_experience", "fleet", "hub_ops", "carrier", "pod", "payments",
    "analytics", "marketing", "business_logic", "ai_layer",
];
const OPTIONAL: [&str; 6] = [
    "compliance", "webhooks", "connectors", "field_ops", "omnideliv", "promotions",
];

fn services(names: &[&[&str]]) -> ServicesConfig {
    let mut v = serde_json::Map::new();
    for group in names {
        for n in group.iter() {
            v.insert(format!("{n}_url"), format!("http://{}", n.replace('_', "-")).into());
        }
    }
    serde_json::from_value(v.into()).expect("ServicesConfig deserialises")
}

fn resolve(path: &str) -> Option<String> {
    ProxyClient::new(services(&[&REQUIRED, &OPTIONAL]))
        .resolve_upstream(path)
        .map(str::to_owned)
}

#[rustfmt::skip]
const GOLDEN: &[(&str, Option<&str>)] = &[
        // internal guard (before everything)
        ("/v1/internal/x", None),
        ("/v1/internalfoo", None),
        ("/v1/users/internal/x", None),
        ("/v1/field-ops/internal/x", None),
        ("/mcp/internal/x", None),
        // tier-prefixed
        ("/v1/field-ops/assignments/offer", Some("http://field-ops")),
        ("/v1/field-ops", Some("http://field-ops")),
        ("/v1/omnideliv/orders", Some("http://omnideliv")),
        ("/v1/promotions/offers", Some("http://promotions")),
        // identity
        ("/v1/auth/login", Some("http://identity")),
        ("/v1/users/me", Some("http://identity")),
        ("/v1/tenants/me", Some("http://identity")),
        ("/v1/api-keys", Some("http://identity")),
        ("/v1/invitations", Some("http://identity")),
        ("/v1/team", Some("http://identity")),
        ("/v1/team/abc/role", Some("http://identity")),
        ("/v1/platform", Some("http://identity")),
        ("/v1/platform/companies/abc/close", Some("http://identity")),
        ("/v1/tenants/me/vendor-signup", Some("http://identity")),
        ("/v1/omnideliv/admin/vendors/abc/reject", Some("http://omnideliv")),
        ("/v1/invitations/abc/renew", Some("http://identity")),
        ("/v1/audit-log", Some("http://identity")),
        ("/v1/push-tokens", Some("http://identity")),
        ("/v1/public/branding", Some("http://identity")),
        ("/v1/pickup-addresses", Some("http://identity")),
        ("/v1/pickup-addresses/abc/default", Some("http://identity")),
        ("/v1/pricing/features", Some("http://identity")),
        ("/v1/pricing/features/white_label/tiers", Some("http://identity")),
        // order-intake
        ("/v1/shipments/abc", Some("http://order-intake")),
        ("/v1/box-orders/abc/ready", Some("http://order-intake")),
        ("/v1/orders", Some("http://order-intake")),
        ("/v1/address/autocomplete", Some("http://order-intake")),
        ("/v1/accessorials", Some("http://order-intake")),
        // dispatch
        ("/v1/routes/1", Some("http://dispatch")),
        ("/v1/drivers/abc/cancel-assignment", Some("http://dispatch")),
        ("/v1/queue", Some("http://dispatch")),
        ("/v1/assignments/1/accept", Some("http://dispatch")),
        ("/v1/offers/open", Some("http://dispatch")),
        ("/v1/home-reservations", Some("http://dispatch")),
        ("/v1/home-moves", Some("http://dispatch")),
        // driver-ops (incl. near-misses of the cancel-assignment shape)
        ("/v1/drivers", Some("http://driver-ops")),
        ("/v1/drivers/abc/status", Some("http://driver-ops")),
        ("/v1/drivers//cancel-assignment", Some("http://driver-ops")),
        ("/v1/drivers/a/b/cancel-assignment", Some("http://driver-ops")),
        ("/v1/drivers/cancel-assignment", Some("http://driver-ops")),
        ("/v1/tasks", Some("http://driver-ops")),
        ("/v1/location", Some("http://driver-ops")),
        // delivery-experience
        ("/v1/tracking/public/CM-1", Some("http://delivery-experience")),
        ("/v1/delivery/feedback", Some("http://delivery-experience")),
        // fleet
        ("/v1/fleet/vehicles", Some("http://fleet")),
        ("/v1/vehicles", Some("http://fleet")),
        // hub-ops
        ("/v1/hubs", Some("http://hub-ops")),
        ("/v1/consolidation/plans", Some("http://hub-ops")),
        ("/v1/containers", Some("http://hub-ops")),
        ("/v1/pallets", Some("http://hub-ops")),
        ("/v1/hub-transfer/scan", Some("http://hub-ops")),
        // carrier
        ("/v1/carriers/me", Some("http://carrier")),
        ("/v1/marketplace/listings", Some("http://carrier")),
        // pod
        ("/v1/pod/submit", Some("http://pod")),
        ("/v1/pops", Some("http://pod")),
        ("/v1/pickups/abc/box-price", Some("http://pod")),
        // Identity's saved addresses stay with identity.
        ("/v1/pickup-addresses", Some("http://identity")),
        ("/v1/otps/verify", Some("http://pod")),
        // payments
        ("/v1/payments/intents", Some("http://payments")),
        ("/v1/invoices", Some("http://payments")),
        ("/v1/wallet", Some("http://payments")),
        ("/v1/cod/remittances", Some("http://payments")),
        ("/v1/driver-cash", Some("http://payments")),
        ("/v1/driver-cash/d1/hand-ins", Some("http://payments")),
        ("/v1/subscriptions/current", Some("http://payments")),
        ("/v1/customers/c1/invoices", Some("http://payments")),
        // analytics / marketing
        ("/v1/analytics/metrics", Some("http://analytics")),
        ("/v1/campaigns", Some("http://marketing")),
        ("/v1/journeys", Some("http://marketing")),
        // engagement + the /sends suffix rule (incl. its no-overlap-check quirk)
        ("/v1/customers/c1/sends", Some("http://engagement")),
        ("/v1/customers/sends", Some("http://engagement")),
        ("/v1/notifications", Some("http://engagement")),
        ("/v1/engagement/x", Some("http://engagement")),
        ("/v1/templates", Some("http://engagement")),
        // cdp
        ("/v1/customers", Some("http://cdp")),
        ("/v1/customers/c1", Some("http://cdp")),
        ("/v1/customers/c1/sends/extra", Some("http://cdp")),
        ("/v1/customers/c1/invoices/extra", Some("http://cdp")),
        ("/v1/segments", Some("http://cdp")),
        ("/v1/profiles/abc", Some("http://cdp")),
        // ai-layer (incl. /mcp)
        ("/v1/ai/chat", Some("http://ai-layer")),
        ("/v1/agents/sessions", Some("http://ai-layer")),
        ("/mcp", Some("http://ai-layer")),
        ("/mcp/", Some("http://ai-layer")),
        // business-logic, optional services
        ("/v1/rules", Some("http://business-logic")),
        ("/api/v1/compliance/documents", Some("http://compliance")),
        ("/v1/webhooks", Some("http://webhooks")),
        ("/v1/connectors/shopify/callback", Some("http://connectors")),
        // raw `starts_with` semantics: NO segment boundary today. Preserved.
        ("/v1/ordersomething", Some("http://order-intake")),
        ("/v1/airline", Some("http://ai-layer")),
        ("/mcpx", Some("http://ai-layer")),
        ("/v1/userselse", Some("http://identity")),
        // unmatched
        ("/", None),
        ("/v1", None),
        ("/v2/shipments", None),
        ("/shipments", None),
        ("/v1/nope", None),
        ("/health", None),
        ("/api/v1/other", None),
        ("v1/users", None),
];

#[test]
fn every_branch_of_the_default_table_is_pinned() {
    for (path, want) in GOLDEN {
        assert_eq!(resolve(path).as_deref(), *want, "{path}");
    }
}

/// `infra/gateways/logistics.routes.toml` must be behaviourally identical to
/// having no routes file at all.
#[test]
fn the_logistics_routes_file_reproduces_the_golden_table() {
    let file = format!("{}/../../infra/gateways/logistics.routes.toml", env!("CARGO_MANIFEST_DIR"));
    let routes = GatewayConfig { routes_file: Some(file) }.load_routes().expect("loads");
    let p = ProxyClient::with_routes(services(&[&REQUIRED, &OPTIONAL]), routes);
    for (path, want) in GOLDEN {
        assert_eq!(p.resolve_upstream(path), *want, "{path}");
    }
}

#[test]
fn no_routes_file_means_the_built_in_table() {
    for gw in [GatewayConfig::default(), GatewayConfig { routes_file: Some("  ".into()) }] {
        let p = ProxyClient::with_routes(services(&[&REQUIRED, &OPTIONAL]), gw.load_routes().unwrap());
        for (path, want) in GOLDEN {
            assert_eq!(p.resolve_upstream(path), *want, "{path}");
        }
    }
}

#[test]
fn a_missing_or_invalid_routes_file_fails_boot() {
    assert!(GatewayConfig { routes_file: Some("/nonexistent/routes.toml".into()) }.load_routes().is_err());
}

#[test]
fn optional_upstreams_unconfigured_resolve_to_nothing() {
    let p = ProxyClient::new(services(&[&REQUIRED]));
    for path in [
        "/v1/field-ops/x", "/v1/omnideliv/x", "/v1/promotions/x",
        "/api/v1/compliance/x", "/v1/webhooks", "/v1/connectors/x",
    ] {
        assert_eq!(p.resolve_upstream(path), None, "{path}");
    }
    assert_eq!(p.resolve_upstream("/v1/users/me"), Some("http://identity"));
}
