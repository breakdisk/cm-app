# Handover: OmniDeliv gap closure (2026-11-30)

**Branch:** `claude/keen-tesla-v5y1dr`, with draft PR
[breakdisk/cm-app#177](https://github.com/breakdisk/cm-app/pull/177) against `master`.
**Read first:**
- Design and audit: `docs/superpowers/specs/2026-11-30-omnideliv-gap-closure-design.md`
- Deploy runbook: `docs/runbooks/omnideliv-gap-closure-deploy.md`

Everything below is pushed. A new session (any account) can resume with:

```bash
git fetch origin claude/keen-tesla-v5y1dr && git checkout claude/keen-tesla-v5y1dr
```

## Where each of the eight items stands

| # | Item | State |
|---|---|---|
| 1 | **Refund trap** (courier exceptions Phases 2 and 3) | **Built and merged.** See "Phase 2" and "Phase 3" below. |
| 2 | 3 stuck orders (`30059b79…`, `75217c87…`, `76d9a08a…`, 389.00) logged every minute | **Code built.** The sweep escalates once (`orders.escalated_at`, migration `0031`), the ops queue is `GET /v1/omnideliv/admin/orders/escalated`, and re-offer is `POST …/admin/orders/:id/reoffer`. **The three live orders still need an operator after deploy:** runbook §"Stuck orders". They are not `Online` orders; that path auto-voids at 30 min. Confirm with the SQL there. |
| 3 | Courier APK: GPS fix sent empty | **Code fixed.** `CourierLocationSource` (fused, 5 s, then last-known, then null). The timestamp is taken at the tap. The app, the Hilt bindings and the unit tests compile and pass in CI. **Owed:** a run on a real device (runbook §2). |
| 4 | NI credentials are placeholders; partial capture unverified | **Guard built.** payments refuses to boot in production on `sandbox-*`, empty values, or the sandbox base URL. **Owed:** real NI credentials, and the NI sandbox verification (runbook, last section). NI's docs host could not be reached from the cloud container, so partial capture, refund and void behaviour is still unconfirmed. |
| 5a | Re-offer on `Recovery::Retry` | **Was already built** (`recovery_service.rs`). Closed. |
| 5b | Vendor push, WhatsApp and SMS | **In progress at handover.** See "Wave 2 W2" below. FCM push is out of scope until an FCM project exists. |
| 5c | Per-product gateway (deployment plan Tasks 1-2) | **Built and merged.** Config-driven routes come from `GATEWAY__ROUTES_FILE`, with `infra/gateways/{logistics,omnideliv}.routes.toml`. A golden test proves an unset file routes exactly as before. |
| 5d | Plan 10 Task 4 events | **Built and merged:** `basket.proposed`, `vendor.leg.picked_up` and `vendor.payout.accrued`, plus new `order.cancelled`, `order.failed` and `order.refunded`. |
| 5e | Plan 9 Task 5 Postgres test | **Built and merged:** `services/omnideliv/tests/mesh_run.rs`. |
| 6 | PR #128 not merged; #155 not deployed | **#128 was merged 2026-08-17 and #155 on 2026-09-03.** Both ship with this branch's images. Deployment is a VPS step (runbook §1). |
| 7 | `MeshToolBox` tenant and location from config | **Was already fixed:** the box is built per run from the JWT tenant and the request's point. The dead `default_tenant_id/lat/lng` config was removed. |
| 8 | Vendor TLS: verified domains, not a catch-all | **Built and merged.** DNS TXT `_omnideliv-challenge.<domain>`, migration `0032`, storefront serves verified domains only, `GET /v1/omnideliv/internal/tls/domains`, and `scripts/edge/render-vendor-routers.sh`, which renders one Traefik router per verified domain and never a `HostRegexp`. |

### Refund trap: what was built

- **Phase 2, field-ops:**
  - `POST /v1/field-ops/admin/exceptions/:id/resolve {resolution: retry|failed}`, gated on `drivers:manage`.
  - `AssignmentStatus::Failed`, and the courier's `attempt_fee` ledger credit.
  - The `CourierEvent::ExceptionResolved` event.
  - Migration `0012`.
- **Phase 3, OmniDeliv:**
  - Consumes `ExceptionRaised` (flag only) and `ExceptionResolved`. On `failed`, the order goes to `Failed`, then a captured payment is refunded, an authorized one is voided, and COD needs nothing.
  - Payment states `RefundPending` and `Refunded`, migration `0030`.
  - A refund retry in the sweep.
  - Ops cancel at `POST /v1/omnideliv/admin/orders/:id/cancel`. It refuses courier-held orders with 409.
- **Payments:** internal `POST /v1/internal/payments/intents/:id/refund` and the `logisticos.payments.intent.refunded` event.
- **Engagement:** customer notifications for `order.cancelled`, `order.failed` and `order.refunded`.

## Open at the moment of handover

1. **Wave 2 W2: vendor WhatsApp/SMS alerts. Unfinished.** The implementing agent
   stopped at its usage limit. Its work is saved as two patches in
   `docs/handover/w2-vendor-alerts-wip/`, and both apply cleanly on `14f45a2`
   (`git apply --check` passes).
   - `0001`, OmniDeliv side, committed by the agent:
     - migration `0033_vendor_contact_phone.sql`;
     - the vendor phone entity, its repo and the admin verify route;
     - `vendor_alert` on `leg.received`;
     - `tests/vendor_contact_phone.rs`.
     The agent committed it, but **the orchestrator has not reviewed or run it.**
   - `0002`, engagement side, **WIP**:
     - consumer arm plus `vendor_alert.rs`;
     - migration `engagement/0011_vendor_alert_claims.sql`, the dedupe claim
       table;
     - integration test.
     It was stopped mid-edit: the agent's last note was "fix the two fakes",
     meaning engagement test doubles that don't yet implement the new
     repository method. **It has never compiled.**

   To resume:
   ```bash
   git am docs/handover/w2-vendor-alerts-wip/*.patch
   ```
   Then finish the fakes, run `cargo clippy -p logisticos-omnideliv -p logisticos-engagement --tests -- -D warnings`
   and the tests (Postgres needed), and review against these decisions before
   merging:
   - **D-V1. Human-verified vendor phone.** Migration `services/omnideliv/migrations/0033_vendor_contact_phone.sql` adds `contact_phone`, `contact_phone_verified_at` and `alert_channel`. Verification is by admin, through `POST /v1/omnideliv/admin/vendors/:id/contact-phone/verify`.
   - **D-V2. Alert details on the leg event.** The `leg.received` payload gains `vendor_alert: Option<{phone, channel}>`, set only when the phone is verified, with `#[serde(default)]` on the consumer.
   - **D-V3. Engagement sends the alert.** It consumes `omnideliv.vendor.leg.received`, sends WhatsApp and falls back to SMS once, and dedupes on (vendor, order).
   - **Out of scope:** re-alert and FCM.
2. **CI on #177 is green on `14f45a2`:** 49 checks pass and 1 is skipped. That
   includes Security Audit after the hickory 0.26 upgrade, and the Android
   courier build with its unit tests, so the Kotlin GPS fix compiles. Red runs
   on older commits came from runs cancelled by newer pushes, or from the
   pre-upgrade hickory version.
3. **Business sign-offs:**
   - `FAILED_ATTEMPT_FEE_BPS` defaults to 5000, which pays the courier 50% of the
     trip on a failed attempt.
   - The refund policy `full` refunds the whole captured amount, even on a
     customer no-show.
4. **Known gaps, deliberately left** (runbook "Known gaps"):
   - Ops cannot cancel a courier-held order. It needs a field-ops
     assignment-cancel endpoint.
   - An `Online` order cancelled while its payment is `pending` can get a late
     authorization that is never voided. This predates the branch.
   - Re-offers do not expire losing offers.
5. **Security, unrelated but urgent:** a real Android signing keystore is still
   committed as `apps/driver-app-android/{keystore-base64,google_services_json,maps_api_key}.txt`,
   three copies of the same PKCS#12. It needs rotation plus a history purge.

## Deploy, when ready

Follow `docs/runbooks/omnideliv-gap-closure-deploy.md` exactly. In short:

1. Create the Kafka topics, then deploy in this order: payments, omnideliv,
   engagement, **field-ops last**, then the gateway.
2. Field-ops goes last because the `ExceptionResolved` consumer must exist
   before its producer publishes.
3. Warn vendors serving on their own domains first. Migration `0032` un-verifies
   their domains.
4. Production payments needs real NI values and a non-sandbox base URL, or the
   new guard refuses to boot it.

## How this session worked, to reproduce

- **Local build:** needs `libsasl2-dev libcurl4-openssl-dev libzstd-dev zlib1g-dev`
  (rdkafka, same as CI).
- **DB tests:** ran against a local Postgres 16 (`DATABASE_URL=postgres://postgres@localhost:5432/<db>`).
  field-ops DB tests need PostGIS, which CI has. Without it, stub the three
  `st_*`/`geography` functions.
- **Shared `CARGO_TARGET_DIR` across worktrees:** run `touch libs/events/src/*.rs`
  first, or a stale `logisticos-events` artifact can hide new constants.
- **Results on head `14f45a2`:**
  - clippy `-D warnings` is clean on omnideliv, mesh, field-ops, payments,
    engagement, api-gateway and events;
  - omnideliv has 400 passing tests including DB suites, mesh 64, field-ops 133
    unit, payments 200, engagement 30 unit, api-gateway 29 lib plus golden;
  - the Kotlin compiles only in CI.
