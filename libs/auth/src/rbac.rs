//! Role-Based Access Control permission definitions.
//!
//! Permissions follow the pattern: `<resource>:<action>`
//! Resources map 1:1 to microservices.
//! Actions: create, read, update, delete, list, assign, approve, export

/// Well-known permission constants used across all services.
/// Services check these via `claims.has_permission(permissions::SHIPMENT_CREATE)`.
pub mod permissions {
    // ── Shipments ────────────────────────────────────────────
    pub const SHIPMENT_CREATE:   &str = "shipments:create";
    pub const SHIPMENT_READ:     &str = "shipments:read";
    pub const SHIPMENT_UPDATE:   &str = "shipments:update";
    pub const SHIPMENT_CANCEL:   &str = "shipments:cancel";
    pub const SHIPMENT_BULK:     &str = "shipments:bulk";
    pub const SHIPMENT_EXPORT:   &str = "shipments:export";

    // ── Dispatch ─────────────────────────────────────────────
    pub const DISPATCH_ASSIGN:   &str = "dispatch:assign";
    pub const DISPATCH_REROUTE:  &str = "dispatch:reroute";
    pub const DISPATCH_VIEW:     &str = "dispatch:view";

    // ── Drivers ──────────────────────────────────────────────
    pub const DRIVER_CREATE:     &str = "drivers:create";
    pub const DRIVER_READ:       &str = "drivers:read";
    pub const DRIVER_MANAGE:     &str = "drivers:manage";

    // ── Fleet ────────────────────────────────────────────────
    pub const FLEET_READ:        &str = "fleet:read";
    pub const FLEET_MANAGE:      &str = "fleet:manage";
    // Aliases used by driver-ops HTTP handlers
    pub const FLEET_VIEW:        &str = "fleet:read";

    // ── Payments / Billing ───────────────────────────────────
    pub const PAYMENTS_READ:     &str = "payments:read";
    pub const PAYMENTS_RECONCILE:&str = "payments:reconcile";
    pub const PAYMENTS_EXPORT:   &str = "payments:export";
    // Aliases used by the payments service HTTP handlers
    pub const BILLING_VIEW:      &str = "payments:read";
    pub const BILLING_MANAGE:    &str = "payments:reconcile";
    /// Elevated billing admin — approve/disburse/reject withdrawal requests.
    pub const BILLING_ADMIN:     &str = "payments:admin";
    // Narrow self-scoped permission: a driver may read their own day's COD
    // summary (end-of-shift cash bag) but nothing else billing-related.
    pub const DRIVER_COD_VIEW:   &str = "payments:cod-read-own";
    // The end-customer equivalent: their own receipts, nothing else. Not
    // BILLING_VIEW -- that is tenant-wide and also gates the wallet summary,
    // the COD batches and the partner commission ledger.
    pub const BILLING_READ_OWN:  &str = "payments:read-own";

    // ── Analytics ────────────────────────────────────────────
    pub const ANALYTICS_VIEW:    &str = "analytics:view";
    pub const ANALYTICS_EXPORT:  &str = "analytics:export";

    // ── Marketing ────────────────────────────────────────────
    pub const CAMPAIGNS_CREATE:  &str = "campaigns:create";
    pub const CAMPAIGNS_SEND:    &str = "campaigns:send";

    // ── Engagement (notifications, templates) ─────────────────
    // The engagement service used to declare these strings privately, so they
    // matched no entry below and every one of its endpoints answered 403 to
    // every caller, including admins. It now imports these constants, which
    // makes the link a compile error rather than a silent mismatch.
    pub const ENGAGEMENT_READ:   &str = "engagement:read";
    pub const ENGAGEMENT_SEND:   &str = "engagement:send";
    pub const ENGAGEMENT_TEMPLATES_WRITE: &str = "engagement:templates:write";
    // Self-scoped, like DRIVER_COD_VIEW above: an end customer reads their own
    // notification history and nothing else. ENGAGEMENT_READ is tenant-wide —
    // granting it to the customer role would expose every customer's messages.
    pub const ENGAGEMENT_READ_OWN: &str = "engagement:read-own";

    // ── Users / Tenants (admin) ───────────────────────────────
    pub const USERS_INVITE:      &str = "users:invite";
    pub const USERS_MANAGE:      &str = "users:manage";
    pub const TENANT_MANAGE:     &str = "tenants:manage";
    pub const API_KEYS_MANAGE:   &str = "api_keys:manage";

    // ── Onboarding (draft-tenant scope) ──────────────────────
    // Narrow permissions minted by AuthService::exchange_firebase for draft
    // tenants. These are the ONLY permissions a draft-tenant JWT receives;
    // `finalize_self` promotes the tenant to active, after which the owner
    // gets the full `merchant` permission set on next refresh.
    //
    // TENANT_UPDATE_SELF is also the standing permission for a tenant admin
    // editing their *own* tenant: profile fields and white-label branding.
    // It is deliberately not TENANT_MANAGE, which is platform-scoped -- that
    // one gates `PUT /v1/pricing/features/:key/tiers`, which takes no tenant
    // id and rewrites the pricing matrix for every tenant on the platform,
    // and `PUT /v1/tenants/:id/tier`, which would be a free self-upgrade to
    // Enterprise. Platform admins reach those through the `*` wildcard; no
    // role grants TENANT_MANAGE, and that is intentional.
    pub const TENANT_UPDATE_SELF: &str = "tenants:update-self";
    pub const BILLING_SETUP:      &str = "billing:setup";

    /// Buy, change or cancel the tenant's own SaaS plan.
    ///
    /// Notably NOT a permission to set a tier. It reaches the checkout and the
    /// cancel endpoint and nothing else; the tier itself only ever moves as a
    /// consequence of a captured payment, through a mesh-internal call no
    /// tenant credential can make. That separation is the whole reason
    /// TENANT_MANAGE stays ungranted -- see `no_role_may_hold_tenant_manage`.
    pub const BILLING_SUBSCRIBE:  &str = "billing:subscribe";

    /// The tenant's own invoices, wallet and COD remittances, read only. Held by
    /// `merchant_owner` alone: an invited `merchant` shares its tenant.
    pub const BILLING_VIEW_OWN:   &str = "billing:view_own";

    // ── OmniDeliv vendors ────────────────────────────────────
    // Approving a store is the review that stands between "anyone with a
    // login" and "food listed to customers", so it is an operator action.
    // Until this existed the approve route took `_claims` and checked
    // nothing -- an applicant could approve their own application.
    pub const VENDORS_MANAGE:    &str = "vendors:manage";
    /// A vendor runs the one store it owns.
    pub const VENDOR_OPERATE_OWN: &str = "vendors:operate-own";

    // ── Carriers ─────────────────────────────────────────────
    /// Tenant-wide carrier authority: onboard, edit, activate/suspend, and
    /// mint API keys for **any** carrier in the tenant. Admin/tenant_admin only.
    pub const CARRIERS_MANAGE:   &str = "carriers:manage";
    // Narrow self-scoped permission: a partner may edit the profile, rate
    // cards and API key of the single carrier named by their `pid` claim — and
    // nothing else carrier-related. It does NOT
    // grant onboarding new carriers, lifecycle transitions (activate/suspend),
    // or compliance/KYB overrides; those stay with CARRIERS_MANAGE so the
    // tenant retains its lever over the partner. See ADR-0013.
    pub const CARRIERS_MANAGE_OWN: &str = "carriers:manage-own";
    pub const CARRIERS_READ:     &str = "carriers:read";

    // ── Vehicle marketplace (spot truck booking) ─────────────
    /// Browse available vehicle listings and place a spot booking against one.
    ///
    /// The buy side, not the sell side: `CARRIERS_*` gates a carrier operating
    /// its own listings, and reusing it here would have let every partner book
    /// trucks on the tenant's account. Held by merchants and tenant operators;
    /// deliberately NOT by `partner`, whose whole relationship to the
    /// marketplace is supplying capacity to it.
    pub const MARKETPLACE_BOOK:  &str = "marketplace:book";

    // ── Customers / CDP ───────────────────────────────────────
    pub const CUSTOMERS_VIEW:    &str = "customers:read";
    pub const CUSTOMERS_MANAGE:  &str = "customers:manage";

    // ── Segments ─────────────────────────────────────────────
    pub const SEGMENTS_VIEW:     &str = "segments:read";
    pub const SEGMENTS_MANAGE:   &str = "segments:manage";

    // ── Compliance ───────────────────────────────────────────
    pub const COMPLIANCE_REVIEW: &str = "compliance:review";
    pub const COMPLIANCE_ADMIN:  &str = "compliance:admin";

    // ── Webhooks ─────────────────────────────────────────────
    pub const WEBHOOKS_READ:     &str = "webhooks:read";
    pub const WEBHOOKS_MANAGE:   &str = "webhooks:manage";

    // ── Neighborhood delivery network (totes and stores) ─────
    // None of these implies tenant-wide reach. A store holds them together with
    // a `pid` claim, and every read is scoped to that partner. `hub_scanner` is
    // deliberately not reused for stores: it holds tenant-wide `shipments:update`.
    pub const TOTES_READ:          &str = "totes:read";
    pub const TOTES_RECEIVE:       &str = "totes:receive";
    pub const TOTES_RELEASE:       &str = "totes:release";
    /// Hub sorters. Granted to hub roles in Phase 2.
    pub const TOTES_SORT:          &str = "totes:sort";
    /// Platform transfer drivers. Granted in Phase 2.
    pub const TOTES_CARRY:         &str = "totes:carry";
    pub const STORE_RIDERS_MANAGE: &str = "store_riders:manage";
    pub const STORE_BATCHES_ASSIGN: &str = "store_batches:assign";
    pub const STORE_LEDGER_READ:   &str = "store_ledger:read";

    // ── Platform staff ───────────────────────────────────────
    // Held by platform tokens only, never by a company role.
    pub const PLATFORM_REVIEW:     &str = "platform:review";
    pub const PLATFORM_MANAGE:     &str = "platform:manage";
}

/// Permissions of a platform staff level. Kept apart from
/// [`default_permissions_for_role`] so no company role can resolve to one.
pub fn platform_permissions(level: &str) -> Vec<&'static str> {
    match level {
        "owner" => vec![permissions::PLATFORM_REVIEW, permissions::PLATFORM_MANAGE],
        "reviewer" => vec![permissions::PLATFORM_REVIEW],
        _ => vec![],
    }
}

/// All an API key can be given: booking, following and cancelling shipments.
/// The gateway admits a key to those routes only (`api_keys::key_may_reach`),
/// so a permission added here needs its routes added there.
pub const API_KEY_SCOPES: &[&str] = &[
    permissions::SHIPMENT_CREATE,
    permissions::SHIPMENT_READ,
    permissions::SHIPMENT_CANCEL,
];

/// Predefined role → permissions mappings applied at tenant setup.
/// Each role is additive; a user can hold multiple roles.
pub fn default_permissions_for_role(role: &str) -> Vec<&'static str> {
    match role {
        // Full access within the tenant (not cross-tenant)
        "admin" => vec![
            permissions::SHIPMENT_CREATE, permissions::SHIPMENT_READ,
            permissions::SHIPMENT_UPDATE, permissions::SHIPMENT_CANCEL,
            permissions::SHIPMENT_BULK, permissions::SHIPMENT_EXPORT,
            permissions::DISPATCH_ASSIGN, permissions::DISPATCH_REROUTE, permissions::DISPATCH_VIEW,
            permissions::DRIVER_CREATE, permissions::DRIVER_READ, permissions::DRIVER_MANAGE,
            permissions::FLEET_READ, permissions::FLEET_MANAGE,
            permissions::PAYMENTS_READ, permissions::PAYMENTS_RECONCILE, permissions::PAYMENTS_EXPORT,
            permissions::BILLING_ADMIN,
            permissions::ANALYTICS_VIEW, permissions::ANALYTICS_EXPORT,
            permissions::CAMPAIGNS_CREATE, permissions::CAMPAIGNS_SEND,
            permissions::ENGAGEMENT_READ, permissions::ENGAGEMENT_SEND,
            permissions::ENGAGEMENT_TEMPLATES_WRITE,
            permissions::USERS_INVITE, permissions::USERS_MANAGE,
            permissions::TENANT_UPDATE_SELF,
            permissions::API_KEYS_MANAGE,
            permissions::VENDORS_MANAGE,
            permissions::CARRIERS_MANAGE, permissions::CARRIERS_READ,
            permissions::MARKETPLACE_BOOK,
            permissions::BILLING_SUBSCRIBE,
            permissions::CUSTOMERS_VIEW, permissions::CUSTOMERS_MANAGE,
            permissions::SEGMENTS_VIEW, permissions::SEGMENTS_MANAGE,
            permissions::COMPLIANCE_REVIEW, permissions::COMPLIANCE_ADMIN,
            permissions::WEBHOOKS_READ, permissions::WEBHOOKS_MANAGE,
        ],
        "dispatcher" => vec![
            permissions::SHIPMENT_READ, permissions::SHIPMENT_UPDATE,
            permissions::DISPATCH_ASSIGN, permissions::DISPATCH_REROUTE, permissions::DISPATCH_VIEW,
            permissions::DRIVER_READ, permissions::FLEET_READ,
        ],
        "merchant" => vec![
            permissions::SHIPMENT_CREATE, permissions::SHIPMENT_READ,
            permissions::SHIPMENT_CANCEL, permissions::SHIPMENT_BULK,
            permissions::MARKETPLACE_BOOK,
        ],
        // Added beside `merchant` for the one user of a self-signed-up tenant.
        // Never invitable. These reads are company-wide, and that company is theirs.
        "merchant_owner" => vec![
            permissions::BILLING_VIEW_OWN,
            permissions::ANALYTICS_VIEW,
            permissions::CUSTOMERS_VIEW,
            permissions::SEGMENTS_VIEW,
            permissions::ENGAGEMENT_READ,
        ],
        "vendor" => vec![permissions::VENDOR_OPERATE_OWN],
        "driver" => vec![
            permissions::SHIPMENT_READ,
            permissions::DISPATCH_VIEW,
            permissions::DRIVER_COD_VIEW,
        ],
        "finance" => vec![
            permissions::PAYMENTS_READ, permissions::PAYMENTS_RECONCILE,
            permissions::PAYMENTS_EXPORT, permissions::BILLING_ADMIN,
            permissions::ANALYTICS_VIEW,
        ],
        "readonly" => vec![
            permissions::SHIPMENT_READ, permissions::DISPATCH_VIEW,
            permissions::ANALYTICS_VIEW,
        ],
        // End-customer: can book and track their own shipments
        "customer" => vec![
            permissions::SHIPMENT_CREATE, permissions::SHIPMENT_READ,
            permissions::SHIPMENT_CANCEL,
            // Self-scoped only. The customer app's notification screen reads
            // its own history; the handler pins customer_id to the token.
            permissions::ENGAGEMENT_READ_OWN,
            // Likewise the Invoices and Receipt screens.
            permissions::BILLING_READ_OWN,
        ],
        // A partner is a carrier's own operator. It gets self-scoped carrier
        // authority only — CARRIERS_MANAGE would let one partner edit, suspend
        // or mint an API key for a competing carrier in the same tenant.
        "partner" => vec![
            permissions::CARRIERS_READ,
            permissions::CARRIERS_MANAGE_OWN,
            permissions::SHIPMENT_READ,
            // Deliberately no payments:read (the tenant's own wallet, invoices
            // and COD balances) and no analytics:view (tenant-wide KPIs): a
            // partner reads its own SLA from carrier and its own statements
            // from the partner ledger. Tokens minted before this change keep
            // the strings until they expire, which is why the handlers also
            // refuse a partner-bound token.
        ],
        "tenant_admin" => vec![
            permissions::SHIPMENT_CREATE, permissions::SHIPMENT_READ,
            permissions::SHIPMENT_UPDATE, permissions::SHIPMENT_CANCEL,
            permissions::SHIPMENT_BULK, permissions::SHIPMENT_EXPORT,
            permissions::DISPATCH_ASSIGN, permissions::DISPATCH_REROUTE, permissions::DISPATCH_VIEW,
            permissions::DRIVER_CREATE, permissions::DRIVER_READ, permissions::DRIVER_MANAGE,
            permissions::FLEET_READ, permissions::FLEET_MANAGE,
            permissions::PAYMENTS_READ, permissions::PAYMENTS_RECONCILE, permissions::PAYMENTS_EXPORT,
            permissions::BILLING_ADMIN,
            permissions::ANALYTICS_VIEW, permissions::ANALYTICS_EXPORT,
            permissions::CAMPAIGNS_CREATE, permissions::CAMPAIGNS_SEND,
            permissions::ENGAGEMENT_READ, permissions::ENGAGEMENT_SEND,
            permissions::ENGAGEMENT_TEMPLATES_WRITE,
            permissions::USERS_INVITE, permissions::USERS_MANAGE,
            permissions::TENANT_UPDATE_SELF,
            permissions::API_KEYS_MANAGE,
            permissions::VENDORS_MANAGE,
            permissions::CARRIERS_MANAGE, permissions::CARRIERS_READ,
            permissions::MARKETPLACE_BOOK,
            permissions::BILLING_SUBSCRIBE,
            permissions::CUSTOMERS_VIEW, permissions::CUSTOMERS_MANAGE,
            permissions::SEGMENTS_VIEW, permissions::SEGMENTS_MANAGE,
            permissions::COMPLIANCE_REVIEW, permissions::COMPLIANCE_ADMIN,
            permissions::WEBHOOKS_READ, permissions::WEBHOOKS_MANAGE,
        ],
        "hub_scanner" => vec![
            permissions::SHIPMENT_READ,
            permissions::SHIPMENT_UPDATE,
        ],
        // A neighborhood store's owner. Reaches only its own partner's totes,
        // riders, batches and statements, through the `pid` claim.
        "store_manager" => vec![
            permissions::TOTES_READ,
            permissions::TOTES_RECEIVE,
            permissions::STORE_RIDERS_MANAGE,
            permissions::STORE_BATCHES_ASSIGN,
            permissions::STORE_LEDGER_READ,
        ],
        // A store's counter staff: receives and releases, nothing financial.
        "store_clerk" => vec![
            permissions::TOTES_READ,
            permissions::TOTES_RECEIVE,
            permissions::TOTES_RELEASE,
        ],
        _ => vec![],
    }
}

/// Whether a caller reaches every shipment in their tenant, or only the ones
/// they booked.
///
/// Merchants and customers can create shipments but not update them, and are
/// limited to their own. Everyone else reaches the whole tenant: operators
/// (create and update), dispatchers and hub scanners (update), drivers,
/// partners and read-only users (neither).
///
/// Derived from permissions rather than role names, so a new role is scoped by
/// what it is granted, not by remembering to add it to a list. order-intake
/// applies it to by-id actions and delivery-experience to tracking reads; it
/// lives here so the two cannot drift.
pub fn shipments_tenant_wide(can_create: bool, can_update: bool) -> bool {
    !(can_create && !can_update)
}

#[cfg(test)]
mod store_role_tests {
    use super::*;

    #[test]
    fn store_manager_holds_exactly_the_manager_permissions() {
        let mut got = default_permissions_for_role("store_manager");
        let mut want = vec![
            permissions::TOTES_READ,
            permissions::TOTES_RECEIVE,
            permissions::STORE_RIDERS_MANAGE,
            permissions::STORE_BATCHES_ASSIGN,
            permissions::STORE_LEDGER_READ,
        ];
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(got, want);
    }

    #[test]
    fn store_clerk_holds_exactly_the_clerk_permissions() {
        let mut got = default_permissions_for_role("store_clerk");
        let mut want = vec![
            permissions::TOTES_READ,
            permissions::TOTES_RECEIVE,
            permissions::TOTES_RELEASE,
        ];
        got.sort_unstable();
        want.sort_unstable();
        assert_eq!(got, want);
    }

    /// A store must never inherit tenant-wide reach. These are what the
    /// existing `partner` and `driver` roles hold that stores must not.
    #[test]
    fn store_roles_hold_no_tenant_wide_permission() {
        for role in ["store_manager", "store_clerk"] {
            let p = default_permissions_for_role(role);
            for banned in [
                permissions::SHIPMENT_READ,
                permissions::SHIPMENT_UPDATE,
                permissions::PAYMENTS_READ,
                permissions::ANALYTICS_VIEW,
                permissions::DISPATCH_VIEW,
                permissions::FLEET_READ,
            ] {
                assert!(!p.contains(&banned), "{role} must not hold {banned}");
            }
        }
    }
}

#[cfg(test)]
mod merchant_owner_tests {
    use super::*;

    #[test]
    fn merchant_owner_keeps_the_reads_of_a_company_of_one() {
        let mut got = default_permissions_for_role("merchant_owner");
        got.sort_unstable();
        assert_eq!(got, ["analytics:view", "billing:view_own", "customers:read", "engagement:read", "segments:read"]);
    }

    #[test]
    fn a_merchant_reads_nothing_company_wide() {
        let p = default_permissions_for_role("merchant");
        for banned in ["customers:read", "segments:read", "analytics:view", "engagement:read"] {
            assert!(!p.contains(&banned), "{banned}");
        }
    }

    #[test]
    fn vendor_runs_its_own_store_and_nothing_else() {
        assert_eq!(default_permissions_for_role("vendor"), ["vendors:operate-own"]);
        for role in ["admin", "tenant_admin", "merchant", "merchant_owner", "dispatcher", "driver", "finance",
                     "readonly", "customer", "partner", "hub_scanner", "store_manager", "store_clerk"] {
            assert!(!default_permissions_for_role(role).contains(&"vendors:operate-own"), "{role}");
        }
    }

    /// An invited merchant shares its tenant with others, and wallet and
    /// invoice list are per tenant.
    #[test]
    fn no_other_role_holds_it_and_merchant_reads_no_billing() {
        for role in ["admin", "tenant_admin", "merchant", "dispatcher", "driver", "finance",
                     "readonly", "customer", "partner", "hub_scanner", "store_manager", "store_clerk", "vendor"] {
            assert!(!default_permissions_for_role(role).contains(&"billing:view_own"), "{role}");
        }
        for p in default_permissions_for_role("merchant") {
            assert!(!p.starts_with("payments:") && !p.starts_with("billing:"), "{p}");
        }
    }
}

#[cfg(test)]
mod grant_tests {
    use super::*;

    fn perms(role: &str) -> Vec<&'static str> { default_permissions_for_role(role) }

    fn tenant_wide(role: &str) -> bool {
        let p = perms(role);
        shipments_tenant_wide(
            p.contains(&permissions::SHIPMENT_CREATE),
            p.contains(&permissions::SHIPMENT_UPDATE),
        )
    }

    /// The people who book are limited to what they booked. If a role change
    /// ever gave merchants `shipments:update`, they would silently start
    /// reading every customer's tracking in the tenant, and this names it.
    #[test]
    fn only_the_people_who_book_are_owner_scoped() {
        for role in ["merchant", "customer"] {
            assert!(!tenant_wide(role), "{role} must see only what they booked");
        }
        for role in ["admin", "tenant_admin", "dispatcher", "hub_scanner", "driver", "partner", "readonly"] {
            assert!(tenant_wide(role), "{role} works across the tenant");
        }
    }

    /// The invariant behind the split. TENANT_MANAGE gates
    /// `PUT /v1/pricing/features/:key/tiers`, which takes no tenant id and
    /// rewrites the pricing matrix for the whole platform, and the tier
    /// upgrade, which would be a free jump to Enterprise. Both endpoints
    /// currently answer 403 to every role, and that is the correct state --
    /// granting this to "fix" the 403 is the mistake this test exists to stop.
    /// Platform admins hold the `*` wildcard instead.
    #[test]
    fn no_role_may_hold_tenant_manage() {
        for role in ["admin", "tenant_admin", "merchant", "dispatcher", "driver",
                     "finance", "readonly", "customer", "partner", "hub_scanner", "vendor"] {
            assert!(
                !perms(role).contains(&permissions::TENANT_MANAGE),
                "{role} must not hold {} -- it is platform-scoped",
                permissions::TENANT_MANAGE,
            );
        }
    }

    /// Paying for the platform is the tenant owner's act. A `merchant` is a
    /// shipper client of the tenant, not the account holder, so they book
    /// trucks but do not buy the plan -- and a `partner` does neither.
    #[test]
    fn only_tenant_operators_can_buy_the_plan() {
        for role in ["admin", "tenant_admin"] {
            assert!(perms(role).contains(&permissions::BILLING_SUBSCRIBE), "{role}");
        }
        for role in ["merchant", "partner", "finance", "driver", "customer", "readonly"] {
            assert!(!perms(role).contains(&permissions::BILLING_SUBSCRIBE), "{role}");
        }
    }

    /// The separation the subscription design rests on: buying a plan is a
    /// permission, setting a tier is not. If `billing:subscribe` ever implied
    /// `tenants:manage`, the checkout would become a free self-upgrade to
    /// Enterprise and a way to rewrite the platform's pricing matrix.
    #[test]
    fn buying_a_plan_never_confers_the_power_to_set_a_tier() {
        for role in ["admin", "tenant_admin"] {
            let p = perms(role);
            assert!(p.contains(&permissions::BILLING_SUBSCRIBE));
            assert!(!p.contains(&permissions::TENANT_MANAGE));
        }
    }

    /// Booking a truck spends the tenant's money. The buy side must reach
    /// merchants and tenant operators, and must not reach a `partner` — a
    /// partner supplies capacity to this marketplace, and granting them the
    /// buy side would let a carrier's own operator book trucks on the
    /// tenant's account.
    #[test]
    fn the_marketplace_buy_side_reaches_merchants_and_not_partners() {
        for role in ["merchant", "admin", "tenant_admin"] {
            assert!(
                perms(role).contains(&permissions::MARKETPLACE_BOOK),
                "{role} must be able to book a vehicle",
            );
        }
        for role in ["partner", "driver", "customer", "readonly", "hub_scanner"] {
            assert!(
                !perms(role).contains(&permissions::MARKETPLACE_BOOK),
                "{role} must not be able to book a vehicle",
            );
        }
    }

    /// Tenant admins edit their own tenant and their own branding. Without
    /// this the white-label feature is unreachable by anyone.
    #[test]
    fn tenant_admins_can_edit_their_own_tenant() {
        for role in ["admin", "tenant_admin"] {
            assert!(perms(role).contains(&permissions::TENANT_UPDATE_SELF), "{role}");
        }
    }

    /// Every engagement endpoint was gated on strings no role held.
    #[test]
    fn staff_roles_can_reach_the_engagement_api() {
        for role in ["admin", "tenant_admin"] {
            let p = perms(role);
            assert!(p.contains(&permissions::ENGAGEMENT_READ), "{role} read");
            assert!(p.contains(&permissions::ENGAGEMENT_SEND), "{role} send");
            assert!(p.contains(&permissions::ENGAGEMENT_TEMPLATES_WRITE), "{role} templates");
        }
        assert!(perms("merchant_owner").contains(&permissions::ENGAGEMENT_READ));
    }

    /// The customer app reads its own notification history -- and only that.
    /// ENGAGEMENT_READ is tenant-wide: holding it would let any end customer
    /// list every message the tenant ever sent to anyone.
    #[test]
    fn a_customer_gets_self_scoped_read_and_not_tenant_wide_read() {
        let p = perms("customer");
        assert!(p.contains(&permissions::ENGAGEMENT_READ_OWN), "needs own-read");
        assert!(!p.contains(&permissions::ENGAGEMENT_READ), "must NOT be tenant-wide");
    }

    /// An unknown role is not a free pass.
    /// Same rule as the engagement pair: the customer app's billing screens
    /// need their own receipts, and BILLING_VIEW is tenant-wide -- it also
    /// gates the wallet summary, COD batches and the partner commission
    /// ledger, none of which belong to an end customer.
    #[test]
    fn a_customer_gets_self_scoped_billing_and_not_tenant_wide_billing() {
        let p = perms("customer");
        assert!(p.contains(&permissions::BILLING_READ_OWN), "needs own-read");
        assert!(!p.contains(&permissions::BILLING_VIEW), "must NOT be tenant-wide");
        assert!(!p.contains(&permissions::PAYMENTS_READ), "same string as BILLING_VIEW");
    }

    /// `POST /v1/wallet/withdraw` reserves against the **tenant's** settlement
    /// wallet -- `TransactionType::Withdrawal` is commented "Merchant bank
    /// transfer" -- and is gated on BILLING_MANAGE. The customer app shipped a
    /// Wallet screen with a "Request Withdrawal" button pointed straight at it.
    /// The only thing between an end customer and the merchant's money was this
    /// grant being absent.
    ///
    /// The screen is gone now, but the incentive that made it dangerous is not:
    /// a broken customer-facing screen invites someone to "fix" the 403 by
    /// granting the permission. That is the mistake this test exists to stop.
    #[test]
    fn a_customer_can_never_reach_the_tenant_wallet() {
        let p = perms("customer");
        assert!(!p.contains(&permissions::BILLING_MANAGE), "withdraws tenant funds");
        assert!(!p.contains(&permissions::PAYMENTS_RECONCILE), "same string as BILLING_MANAGE");
        assert!(!p.contains(&permissions::BILLING_ADMIN), "approves withdrawals");
    }

    /// Approving a vendor is what stands between "anyone with a login" and
    /// "a store listed to customers". The route checked nothing at all until
    /// 2026-08-14, so an applicant could approve their own application; the
    /// permission is useless if no operator role can hold it.
    #[test]
    fn operators_can_approve_vendors_and_merchants_cannot() {
        for role in ["admin", "tenant_admin"] {
            assert!(perms(role).contains(&permissions::VENDORS_MANAGE), "{role}");
        }
        // A merchant applies; they do not review their own application.
        assert!(!perms("merchant").contains(&permissions::VENDORS_MANAGE));
        assert!(!perms("customer").contains(&permissions::VENDORS_MANAGE));
    }

    /// Same self-scoping rule as the two customer pairs above, applied to the
    /// partner role. A partner is a carrier's own operator; CARRIERS_MANAGE is
    /// tenant-wide, so holding it lets one partner edit, suspend, or mint an
    /// API key for a competing carrier in the same tenant. That last one is
    /// the sharp edge -- the key authenticates the JWT-less tracking webhook.
    /// See ADR-0013 and `services/carrier/src/application/authz.rs`.
    #[test]
    fn a_partner_gets_self_scoped_carrier_authority_and_not_tenant_wide() {
        let p = perms("partner");
        assert!(p.contains(&permissions::CARRIERS_MANAGE_OWN), "needs own-manage");
        assert!(!p.contains(&permissions::CARRIERS_MANAGE), "must NOT be tenant-wide");
        assert!(p.contains(&permissions::CARRIERS_READ));
    }

    /// `payments:read` opens the tenant wallet, its transactions, withdrawals,
    /// invoices and COD balances: the company's own money. `analytics:view`
    /// opens tenant-wide KPIs. A partner had both, so it could read them across
    /// every carrier and merchant. A partner reads its own SLA from carrier and
    /// will read its own statements from the partner ledger instead.
    #[test]
    fn a_partner_holds_neither_tenant_money_nor_tenant_kpis() {
        let p = perms("partner");
        assert!(!p.contains(&permissions::PAYMENTS_READ), "tenant wallet and invoices");
        assert!(!p.contains(&permissions::ANALYTICS_VIEW), "tenant-wide KPIs");
    }

    /// Removing them from the partner must not touch anyone who legitimately
    /// reads them.
    #[test]
    fn finance_and_operators_keep_money_and_kpis() {
        for role in ["finance", "admin", "tenant_admin"] {
            assert!(perms(role).contains(&permissions::PAYMENTS_READ), "{role} lost payments:read");
            assert!(perms(role).contains(&permissions::ANALYTICS_VIEW), "{role} lost analytics:view");
        }
        for role in ["merchant_owner", "readonly"] {
            assert!(perms(role).contains(&permissions::ANALYTICS_VIEW), "{role} lost analytics:view");
        }
    }

    /// The narrow permission belongs to the partner alone -- handing it to an
    /// operator role would be harmless but signals confusion about which is
    /// which, and operators must keep the tenant-wide grant.
    #[test]
    fn operators_keep_tenant_wide_carrier_manage_and_no_one_else_gets_manage_own() {
        for role in ["admin", "tenant_admin"] {
            assert!(perms(role).contains(&permissions::CARRIERS_MANAGE), "{role} lost it");
        }
        for role in ["admin", "tenant_admin", "dispatcher", "merchant", "driver",
                     "finance", "readonly", "customer", "hub_scanner"] {
            assert!(
                !perms(role).contains(&permissions::CARRIERS_MANAGE_OWN),
                "{role} should not hold carriers:manage-own",
            );
        }
    }

    /// The two carrier strings must stay distinct -- a substring-matching
    /// check anywhere would otherwise silently conflate them.
    #[test]
    fn carrier_permission_strings_are_distinct() {
        assert_ne!(permissions::CARRIERS_MANAGE, permissions::CARRIERS_MANAGE_OWN);
    }

    #[test]
    fn an_unknown_role_gets_nothing() {
        assert!(perms("not_a_role").is_empty());
    }
}

#[cfg(test)]
mod platform_grant_tests {
    use super::*;

    #[test]
    fn no_company_role_holds_a_platform_permission() {
        for role in ["admin", "tenant_admin", "merchant", "merchant_owner", "dispatcher", "driver", "finance",
                     "readonly", "customer", "partner", "hub_scanner", "store_manager", "store_clerk", "vendor",
                     "platform_owner", "platform_reviewer"] {
            for p in default_permissions_for_role(role) {
                assert!(!p.starts_with("platform:"), "{role} must not hold {p}");
            }
        }
    }

    #[test]
    fn each_platform_level_holds_its_own_permissions() {
        assert_eq!(platform_permissions("owner"), ["platform:review", "platform:manage"]);
        assert_eq!(platform_permissions("reviewer"), ["platform:review"]);
        for other in ["", "admin", "Owner", "platform_owner"] {
            assert!(platform_permissions(other).is_empty(), "{other}");
        }
    }
}
