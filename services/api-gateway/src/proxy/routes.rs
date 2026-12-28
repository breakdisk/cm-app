//! Config-driven path -> upstream routing (ADR-0009: "every gateway is the same
//! binary with different routing config").
//!
//! A [`RouteTable`] maps request paths to a named [`Upstream`]; the base URL for
//! each name still comes from the existing `[services]` config fields, so a
//! routes file never carries URLs or secrets.
//!
//! # Behaviour contract
//!
//! * With no routes file, [`RouteTable::logistics_default`] is used. It is the
//!   exact table the former hand-written `else if` chain encoded, and
//!   `tests/routing_golden.rs` pins it path-for-path.
//! * **Matching is raw `starts_with`, not segment-aware.** The old chain used
//!   `path.starts_with("/v1/orders")`, so `/v1/ordersomething` routed to
//!   order-intake. Reproducing that exactly was a hard requirement, so the same
//!   semantics apply to routes files. Write a trailing `/` in a prefix if you
//!   need a boundary.
//! * Resolution order is deterministic and independent of declaration order:
//!   rules with a `suffix` (the more specific shape) first, then longer prefix
//!   first, then lexicographic. The default table has no two plain prefixes
//!   where one prefixes the other with a different upstream, so this is
//!   equivalent to the old first-match-wins order (asserted by a test).
//! * `/v1/internal*` and any path containing `/internal/` are refused before
//!   any rule is consulted, whatever the table says.

use std::fmt;

use serde::Deserialize;

use crate::config::ServicesConfig;

/// A named downstream service. Names are the `ServicesConfig` field names
/// without the `_url` suffix (e.g. `order_intake`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Upstream {
    Identity,
    Cdp,
    Engagement,
    OrderIntake,
    Dispatch,
    DriverOps,
    DeliveryExperience,
    Fleet,
    HubOps,
    Carrier,
    Pod,
    Payments,
    Analytics,
    Marketing,
    BusinessLogic,
    AiLayer,
    Compliance,
    Webhooks,
    Connectors,
    FieldOps,
    Omnideliv,
    Promotions,
}

impl Upstream {
    pub const ALL: [Upstream; 22] = [
        Upstream::Identity, Upstream::Cdp, Upstream::Engagement, Upstream::OrderIntake,
        Upstream::Dispatch, Upstream::DriverOps, Upstream::DeliveryExperience, Upstream::Fleet,
        Upstream::HubOps, Upstream::Carrier, Upstream::Pod, Upstream::Payments,
        Upstream::Analytics, Upstream::Marketing, Upstream::BusinessLogic, Upstream::AiLayer,
        Upstream::Compliance, Upstream::Webhooks, Upstream::Connectors, Upstream::FieldOps,
        Upstream::Omnideliv, Upstream::Promotions,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Upstream::Identity => "identity",
            Upstream::Cdp => "cdp",
            Upstream::Engagement => "engagement",
            Upstream::OrderIntake => "order_intake",
            Upstream::Dispatch => "dispatch",
            Upstream::DriverOps => "driver_ops",
            Upstream::DeliveryExperience => "delivery_experience",
            Upstream::Fleet => "fleet",
            Upstream::HubOps => "hub_ops",
            Upstream::Carrier => "carrier",
            Upstream::Pod => "pod",
            Upstream::Payments => "payments",
            Upstream::Analytics => "analytics",
            Upstream::Marketing => "marketing",
            Upstream::BusinessLogic => "business_logic",
            Upstream::AiLayer => "ai_layer",
            Upstream::Compliance => "compliance",
            Upstream::Webhooks => "webhooks",
            Upstream::Connectors => "connectors",
            Upstream::FieldOps => "field_ops",
            Upstream::Omnideliv => "omnideliv",
            Upstream::Promotions => "promotions",
        }
    }

    pub fn parse(name: &str) -> Option<Upstream> {
        Self::ALL.into_iter().find(|u| u.name() == name)
    }

    /// Base URL for this upstream. `None` for an optional upstream that is not
    /// configured (the caller then returns "no upstream", as before).
    pub fn url(self, s: &ServicesConfig) -> Option<&str> {
        match self {
            Upstream::Identity => Some(&s.identity_url),
            Upstream::Cdp => Some(&s.cdp_url),
            Upstream::Engagement => Some(&s.engagement_url),
            Upstream::OrderIntake => Some(&s.order_intake_url),
            Upstream::Dispatch => Some(&s.dispatch_url),
            Upstream::DriverOps => Some(&s.driver_ops_url),
            Upstream::DeliveryExperience => Some(&s.delivery_experience_url),
            Upstream::Fleet => Some(&s.fleet_url),
            Upstream::HubOps => Some(&s.hub_ops_url),
            Upstream::Carrier => Some(&s.carrier_url),
            Upstream::Pod => Some(&s.pod_url),
            Upstream::Payments => Some(&s.payments_url),
            Upstream::Analytics => Some(&s.analytics_url),
            Upstream::Marketing => Some(&s.marketing_url),
            Upstream::BusinessLogic => Some(&s.business_logic_url),
            Upstream::AiLayer => Some(&s.ai_layer_url),
            Upstream::Compliance => s.compliance_url.as_deref(),
            Upstream::Webhooks => s.webhooks_url.as_deref(),
            Upstream::Connectors => s.connectors_url.as_deref(),
            Upstream::FieldOps => s.field_ops_url.as_deref(),
            Upstream::Omnideliv => s.omnideliv_url.as_deref(),
            Upstream::Promotions => s.promotions_url.as_deref(),
        }
    }
}

impl fmt::Display for Upstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One routing rule.
///
/// * plain rule: `path.starts_with(prefix)`
/// * with `suffix`: additionally `path.ends_with(suffix)` (no overlap check,
///   matching the old `/v1/customers/` + `/sends` chain arm)
/// * with `single_segment = true` (requires `suffix`): the text between prefix
///   and suffix must be exactly one non-empty path segment, and prefix/suffix
///   must not overlap (matching the old `cancel-assignment` shape check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRule {
    pub prefix: String,
    pub suffix: Option<String>,
    pub single_segment: bool,
    pub upstream: Upstream,
}

impl RouteRule {
    pub fn plain(prefix: &str, upstream: Upstream) -> Self {
        Self { prefix: prefix.into(), suffix: None, single_segment: false, upstream }
    }

    pub fn with_suffix(prefix: &str, suffix: &str, upstream: Upstream) -> Self {
        Self { prefix: prefix.into(), suffix: Some(suffix.into()), single_segment: false, upstream }
    }

    pub fn single_segment(prefix: &str, suffix: &str, upstream: Upstream) -> Self {
        Self { prefix: prefix.into(), suffix: Some(suffix.into()), single_segment: true, upstream }
    }

    fn matches(&self, path: &str) -> bool {
        if !path.starts_with(self.prefix.as_str()) {
            return false;
        }
        let Some(suffix) = self.suffix.as_deref() else { return true };
        if self.single_segment {
            path.strip_prefix(self.prefix.as_str())
                .and_then(|rest| rest.strip_suffix(suffix))
                .is_some_and(|mid| !mid.is_empty() && !mid.contains('/'))
        } else {
            path.ends_with(suffix)
        }
    }

    /// Identity of a rule for duplicate detection.
    fn key(&self) -> (&str, Option<&str>, bool) {
        (self.prefix.as_str(), self.suffix.as_deref(), self.single_segment)
    }
}

/// Why a routes file was rejected. Every variant names the offending entry so
/// a bad deploy fails at boot with an actionable message.
#[derive(Debug, thiserror::Error)]
pub enum RoutesError {
    #[error("cannot read routes file {path}: {source}")]
    Read { path: String, #[source] source: std::io::Error },
    #[error("routes file is not valid TOML / schema: {0}")]
    Parse(String),
    #[error("routes file defines no routes; a gateway with an empty table would 404 everything")]
    Empty,
    #[error("route #{index} has an empty prefix")]
    EmptyPrefix { index: usize },
    #[error("route #{index} prefix {prefix:?} must start with '/'")]
    PrefixNotAbsolute { index: usize, prefix: String },
    #[error("route #{index} ({prefix}) has an empty suffix")]
    EmptySuffix { index: usize, prefix: String },
    #[error("route #{index} ({prefix}) sets single_segment but has no suffix")]
    SingleSegmentWithoutSuffix { index: usize, prefix: String },
    #[error("route #{index} ({prefix}) names unknown upstream {name:?}; known upstreams: {known}")]
    UnknownUpstream { index: usize, prefix: String, name: String, known: String },
    #[error("duplicate route for prefix {prefix:?}{}", suffix.as_deref().map(|s| format!(" (suffix {s:?})")).unwrap_or_default())]
    Duplicate { prefix: String, suffix: Option<String> },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    routes: Vec<RawRoute>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRoute {
    prefix: String,
    upstream: String,
    #[serde(default)]
    suffix: Option<String>,
    #[serde(default)]
    single_segment: bool,
}

/// Immutable, pre-sorted routing table.
#[derive(Debug, Clone)]
pub struct RouteTable {
    rules: Vec<RouteRule>,
}

impl RouteTable {
    /// Build from rules, sorting into the deterministic resolution order.
    pub fn from_rules(mut rules: Vec<RouteRule>) -> Self {
        rules.sort_by(|a, b| {
            b.suffix.is_some().cmp(&a.suffix.is_some())
                .then_with(|| b.prefix.len().cmp(&a.prefix.len()))
                .then_with(|| a.prefix.cmp(&b.prefix))
                .then_with(|| a.suffix.cmp(&b.suffix))
        });
        Self { rules }
    }

    pub fn rules(&self) -> &[RouteRule] {
        &self.rules
    }

    /// Resolve a path to the owning upstream name.
    pub fn resolve(&self, path: &str) -> Option<Upstream> {
        // Defence in depth on top of identity's internal-secret guard: internal
        // routes are never reachable from a public gateway, whatever the table.
        if path.starts_with("/v1/internal") || path.contains("/internal/") {
            return None;
        }
        self.rules.iter().find(|r| r.matches(path)).map(|r| r.upstream)
    }

    pub fn from_toml_str(src: &str) -> Result<Self, RoutesError> {
        let raw: RawFile = toml::from_str(src).map_err(|e| RoutesError::Parse(e.to_string()))?;
        if raw.routes.is_empty() {
            return Err(RoutesError::Empty);
        }
        let known = Upstream::ALL.map(Upstream::name).join(", ");
        let mut rules: Vec<RouteRule> = Vec::with_capacity(raw.routes.len());
        for (i, r) in raw.routes.into_iter().enumerate() {
            let index = i + 1;
            if r.prefix.is_empty() {
                return Err(RoutesError::EmptyPrefix { index });
            }
            if !r.prefix.starts_with('/') {
                return Err(RoutesError::PrefixNotAbsolute { index, prefix: r.prefix });
            }
            if r.suffix.as_deref() == Some("") {
                return Err(RoutesError::EmptySuffix { index, prefix: r.prefix });
            }
            if r.single_segment && r.suffix.is_none() {
                return Err(RoutesError::SingleSegmentWithoutSuffix { index, prefix: r.prefix });
            }
            let Some(upstream) = Upstream::parse(&r.upstream) else {
                return Err(RoutesError::UnknownUpstream {
                    index, prefix: r.prefix, name: r.upstream, known,
                });
            };
            let rule = RouteRule {
                prefix: r.prefix, suffix: r.suffix, single_segment: r.single_segment, upstream,
            };
            if rules.iter().any(|x| x.key() == rule.key()) {
                return Err(RoutesError::Duplicate { prefix: rule.prefix, suffix: rule.suffix });
            }
            rules.push(rule);
        }
        Ok(Self::from_rules(rules))
    }

    pub fn from_file(path: &str) -> Result<Self, RoutesError> {
        let src = std::fs::read_to_string(path)
            .map_err(|source| RoutesError::Read { path: path.to_owned(), source })?;
        Self::from_toml_str(&src)
    }

    /// The built-in table: the former `resolve_upstream` chain, arm for arm.
    /// Used whenever no routes file is configured.
    pub fn logistics_default() -> Self {
        use Upstream::*;
        let plain = |upstream: Upstream, prefixes: &[&str]| -> Vec<RouteRule> {
            prefixes.iter().map(|p| RouteRule::plain(p, upstream)).collect()
        };
        let mut rules = Vec::new();
        // Tier-prefixed (ADR-0009 / ADR-0015): own prefix per non-LogisticOS tier.
        rules.extend(plain(FieldOps, &["/v1/field-ops"]));
        rules.extend(plain(Omnideliv, &["/v1/omnideliv"]));
        rules.extend(plain(Promotions, &["/v1/promotions"]));
        rules.extend(plain(Identity, &[
            "/v1/auth", "/v1/users", "/v1/tenants", "/v1/api-keys", "/v1/audit-log",
            "/v1/push-tokens", "/v1/public", "/v1/pickup-addresses", "/v1/pricing/features",
            "/v1/invitations", "/v1/team", "/v1/platform",
        ]));
        rules.extend(plain(OrderIntake, &[
            "/v1/shipments", "/v1/box-orders", "/v1/orders", "/v1/address", "/v1/accessorials",
        ]));
        rules.extend(plain(Dispatch, &[
            "/v1/routes", "/v1/queue", "/v1/assignments", "/v1/offers",
            "/v1/home-reservations", "/v1/home-moves", "/v1/partner-delivery",
        ]));
        // The single dispatch route under driver-ops' `/v1/drivers`.
        rules.push(RouteRule::single_segment("/v1/drivers/", "/cancel-assignment", Dispatch));
        rules.extend(plain(DriverOps, &["/v1/drivers", "/v1/tasks", "/v1/location"]));
        rules.extend(plain(DeliveryExperience, &["/v1/tracking", "/v1/delivery"]));
        rules.extend(plain(Fleet, &["/v1/fleet", "/v1/vehicles"]));
        rules.extend(plain(HubOps, &[
            "/v1/hubs", "/v1/consolidation", "/v1/containers", "/v1/pallets", "/v1/hub-transfer",
            "/v1/store-parcels",
        ]));
        rules.extend(plain(Carrier, &["/v1/carriers", "/v1/marketplace", "/v1/store-partners"]));
        rules.extend(plain(Pod, &["/v1/pod", "/v1/pops", "/v1/pickups", "/v1/otps"]));
        rules.extend(plain(Payments, &[
            "/v1/payments", "/v1/invoices", "/v1/wallet", "/v1/cod", "/v1/subscriptions",
            "/v1/partner-ledger", "/v1/partner-settlements", "/v1/card-sales",
        ]));
        rules.extend(plain(Analytics, &["/v1/analytics"]));
        rules.extend(plain(Payments, &["/v1/driver-cash"]));
        rules.extend(plain(Marketing, &["/v1/campaigns", "/v1/journeys"]));
        // Must beat the generic /v1/customers -> CDP rule below.
        rules.push(RouteRule::with_suffix("/v1/customers/", "/sends", Engagement));
        rules.push(RouteRule::with_suffix("/v1/customers/", "/invoices", Payments));
        rules.extend(plain(Cdp, &["/v1/customers", "/v1/segments", "/v1/profiles"]));
        rules.extend(plain(Engagement, &["/v1/notifications", "/v1/engagement", "/v1/templates"]));
        // AI layer, including the remote MCP transport at /mcp (ADR-0004).
        rules.extend(plain(AiLayer, &["/v1/ai", "/v1/agents", "/mcp"]));
        rules.extend(plain(BusinessLogic, &["/v1/rules"]));
        rules.extend(plain(Compliance, &["/api/v1/compliance"]));
        rules.extend(plain(Webhooks, &["/v1/webhooks"]));
        rules.extend(plain(Connectors, &["/v1/connectors"]));
        Self::from_rules(rules)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(src: &str) -> RouteTable {
        RouteTable::from_toml_str(src).expect("valid routes")
    }

    #[test]
    fn longest_prefix_wins_regardless_of_declaration_order() {
        let a = table(r#"
            [[routes]]
            prefix = "/v1/o"
            upstream = "dispatch"
            [[routes]]
            prefix = "/v1/omnideliv"
            upstream = "omnideliv"
            [[routes]]
            prefix = "/v1/omnideliv/orders"
            upstream = "order_intake"
        "#);
        let b = table(r#"
            [[routes]]
            prefix = "/v1/omnideliv/orders"
            upstream = "order_intake"
            [[routes]]
            prefix = "/v1/o"
            upstream = "dispatch"
            [[routes]]
            prefix = "/v1/omnideliv"
            upstream = "omnideliv"
        "#);
        for t in [&a, &b] {
            assert_eq!(t.resolve("/v1/omnideliv/orders/x"), Some(Upstream::OrderIntake));
            assert_eq!(t.resolve("/v1/omnideliv/baskets"), Some(Upstream::Omnideliv));
            assert_eq!(t.resolve("/v1/other"), Some(Upstream::Dispatch));
            assert_eq!(t.resolve("/v1/zzz"), None);
        }
        assert_eq!(a.rules(), b.rules());
    }

    #[test]
    fn matching_is_raw_starts_with_like_the_old_chain() {
        let t = table("[[routes]]\nprefix = \"/v1/orders\"\nupstream = \"order_intake\"\n");
        assert_eq!(t.resolve("/v1/ordersomething"), Some(Upstream::OrderIntake));
    }

    #[test]
    fn internal_paths_are_refused_whatever_the_table_says() {
        let t = table("[[routes]]\nprefix = \"/v1/internal\"\nupstream = \"identity\"\n\
                       [[routes]]\nprefix = \"/v1/users\"\nupstream = \"identity\"\n");
        assert_eq!(t.resolve("/v1/internal/token-exchange"), None);
        assert_eq!(t.resolve("/v1/users/internal/x"), None);
        assert_eq!(t.resolve("/v1/users/me"), Some(Upstream::Identity));
    }

    #[test]
    fn validation_rejects_bad_files() {
        let err = |s: &str| RouteTable::from_toml_str(s).unwrap_err();
        assert!(matches!(err("[[routes]]\nprefix=\"/x\"\nupstream=\"nope\"\n"),
            RoutesError::UnknownUpstream { ref name, .. } if name == "nope"));
        assert!(matches!(err("[[routes]]\nprefix=\"\"\nupstream=\"identity\"\n"),
            RoutesError::EmptyPrefix { index: 1 }));
        assert!(matches!(err("[[routes]]\nprefix=\"x\"\nupstream=\"identity\"\n"),
            RoutesError::PrefixNotAbsolute { .. }));
        assert!(matches!(
            err("[[routes]]\nprefix=\"/x\"\nupstream=\"identity\"\n[[routes]]\nprefix=\"/x\"\nupstream=\"cdp\"\n"),
            RoutesError::Duplicate { .. }));
        assert!(matches!(err(""), RoutesError::Empty));
        assert!(matches!(err("[[routes]]\nprefix=\"/x\"\nupstream=\"identity\"\nbogus=1\n"),
            RoutesError::Parse(_)));
        assert!(matches!(err("[[routes]]\nprefix=\"/x\"\nupstream=\"identity\"\nsingle_segment=true\n"),
            RoutesError::SingleSegmentWithoutSuffix { .. }));
        // The same prefix with a different suffix is a distinct rule, not a duplicate.
        assert!(RouteTable::from_toml_str(
            "[[routes]]\nprefix=\"/x/\"\nsuffix=\"/a\"\nupstream=\"identity\"\n\
             [[routes]]\nprefix=\"/x/\"\nsuffix=\"/b\"\nupstream=\"cdp\"\n").is_ok());
    }

    #[test]
    fn error_messages_name_the_problem() {
        let e = RouteTable::from_toml_str("[[routes]]\nprefix=\"/x\"\nupstream=\"nope\"\n").unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("\"nope\"") && msg.contains("order_intake"), "{msg}");
    }

    /// With no two plain prefixes nesting across different upstreams, the
    /// sorted order cannot differ from the old declaration order.
    #[test]
    fn default_table_has_no_order_sensitive_plain_prefixes() {
        let t = RouteTable::logistics_default();
        let plain: Vec<_> = t.rules().iter().filter(|r| r.suffix.is_none()).collect();
        for a in &plain {
            for b in &plain {
                if a.prefix != b.prefix && b.prefix.starts_with(&a.prefix) {
                    assert_eq!(a.upstream, b.upstream, "{} shadows {}", a.prefix, b.prefix);
                }
            }
        }
    }

    #[test]
    fn card_sales_reach_payments() {
        let file = RouteTable::from_file(&infra("logistics.routes.toml")).expect("loads");
        for table in [RouteTable::logistics_default(), file] {
            for path in ["/v1/card-sales", "/v1/card-sales/me"] {
                assert_eq!(table.resolve(path), Some(Upstream::Payments), "{path}");
            }
        }
    }

    fn infra(name: &str) -> String {
        format!("{}/../../infra/gateways/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn logistics_routes_file_is_exactly_the_built_in_default() {
        let file = RouteTable::from_file(&infra("logistics.routes.toml")).expect("loads");
        assert_eq!(file.rules(), RouteTable::logistics_default().rules());
    }

    #[test]
    fn omnideliv_routes_file_loads_and_routes_its_tiers_only() {
        let t = RouteTable::from_file(&infra("omnideliv.routes.toml")).expect("loads");
        assert_eq!(t.resolve("/v1/omnideliv/baskets"), Some(Upstream::Omnideliv));
        assert_eq!(t.resolve("/v1/field-ops/assignments/offer"), Some(Upstream::FieldOps));
        assert_eq!(t.resolve("/v1/auth/login"), Some(Upstream::Identity));
        // OmniDeliv's host never fronts LogisticOS shipments.
        assert_eq!(t.resolve("/v1/orders"), None);
        assert_eq!(t.resolve("/v1/assignments/1/accept"), None);
    }
}
