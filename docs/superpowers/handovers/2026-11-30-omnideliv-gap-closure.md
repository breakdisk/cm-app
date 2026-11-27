# Handover: OmniDeliv gap closure (2026-11-30)

State checked 2026-11-30 09:58 UTC. Re-check PR and VPS state before acting.
This file is untracked in the main checkout; it is not on any branch.

Runbook (on `master`, corrected): `docs/runbooks/omnideliv-gap-closure-deploy.md`
Spec: `docs/superpowers/specs/2026-11-30-omnideliv-gap-closure-design.md`
Both are on `master` but **not** in the main checkout, which is still on
`feat/field-ops/delivery-exceptions`. Read them with
`git show origin/master:<path>`.

## Done

| Item | Evidence |
|---|---|
| PR #177 merged, `ff116622` | tree identical to the CI-tested head `14f45a2c` |
| 7 Kafka topics pre-created | all 304 partitions answered |
| payments, omnideliv, engagement, field-ops, api-gateway rolled, 05:54-05:59 UTC | still up four hours later, 0 restarts, public `/health` 200 |
| Migrations omnideliv 0030-0032, field-ops 0012 | `_sqlx_migrations` at 32 and 12 |
| Stuck-order log spam stopped | one `order.escalated` row per order in four hours |
| PR #178 merged, `702b048e` | runbook corrections, docs only, no images built |

Only those five services were rolled. #177 changed `Cargo.lock`, so every other
image was rebuilt too, and those new images are **not** running.

Rollback tags on the VPS: `rollback/logisticos-<service>:pre-pr177`. The
migrations are not reversed by a rollback.

**Not proven:** no refund, failed-delivery resolution, ops cancel or re-offer has
been run live. There are 0 `refund_pending` / `refunded` orders. api-gateway was
verified by image id only; the other four also by a string in the binary.

## Decisions the owner made

- Merge #177 without W2 (vendor alerts) and without PR approvals.
- Accept the 50% failed-attempt fee (`FAILED_ATTEMPT_FEE_BPS=5000`) going live.
- Merge #178.

Not decided: merging or deploying #179 and #180, and cancelling the stuck orders.
Ask before any of them.

## Update 2026-11-30 10:47 UTC: #180 and #179 deployed

The owner said to merge and deploy both.

- #180 merged `61d361ed`; #179 merged `897d9d6a` (conflict resolved in `4dd0efd2`).
  The `master` tree equals the tree tested locally (521 tests, clippy clean) and
  by CI on the PR. Master CI is green.
- omnideliv `bff35a1d174b` and engagement `8da65cd0be0f` live, `/health` and
  `/ready` 200, 0 errors. Migration 33 applied. field-ops was not restarted.
- #180's string is in the running binary and absent from the old image. #179's
  strings are in both binaries. engagement holds all 3 partitions of
  `omnideliv.vendor.leg.received`.
- Rollback: `rollback/logisticos-{omnideliv,engagement}:pre-pr179`.
- Not exercised live: the 409 refusal, phone verification, and any alert. 0
  vendors have a phone, 0 alerts sent. Twilio values are set on the VPS, so SMS is
  probably real; WhatsApp is log-only (`META_WHATSAPP_*` unset).
- Not checked: whether any of the 3 active vendors activated itself before #180.
- No portal screen yet for the contact phone or for verifying it (API only).

Where earlier sections say #179/#180 are undecided, this section is newer.

## Open, in suggested order

Items 1-3 (merge and deploy #180 and #179) are done.

### 4. Cancel the three stuck orders (owner; needs an admin token)

All three are COD, `pending`, `awaiting_courier`, 389.00 each, from 7-8 August.
`30059b79` and `75217c87` have no delivery point, so re-offer returns 409.
`76d9a08a` has one but is nearly four months old. Recommendation: cancel all
three. It cannot be undone, and the customer may get a push. Claude must not sign
in to production with a password; the owner supplies the token or runs these:

```powershell
Invoke-RestMethod -Method Post -Uri "https://os-api.cargomarket.net/v1/omnideliv/admin/orders/30059b79-cc86-4451-b62a-003ba3dc857c/cancel" -Headers @{Authorization="Bearer $env:ADMIN_TOKEN"} -ContentType "application/json" -Body '{"reason":"no courier available"}'
```
```powershell
Invoke-RestMethod -Method Post -Uri "https://os-api.cargomarket.net/v1/omnideliv/admin/orders/75217c87-e414-4ed9-b4d8-7a38c613e922/cancel" -Headers @{Authorization="Bearer $env:ADMIN_TOKEN"} -ContentType "application/json" -Body '{"reason":"no courier available"}'
```
```powershell
Invoke-RestMethod -Method Post -Uri "https://os-api.cargomarket.net/v1/omnideliv/admin/orders/76d9a08a-92c3-418a-b339-3b504ca1f12b/cancel" -Headers @{Authorization="Bearer $env:ADMIN_TOKEN"} -ContentType "application/json" -Body '{"reason":"no courier available"}'
```

### 5. Courier APK on a device (owner)

Artifact `omnideliv-courier-debug` from CI run `46360145246`. Send "Report an
issue" once with location permission and once without. Query is in the runbook.

### 6. NI sandbox checks (owner)

The VPS has `sandbox-*` placeholders and `APP__ENV=development`. With real sandbox
credentials set, run the runbook's "NI sandbox verification": partial capture,
refund, void. Until then do not claim refunds work.

Moving the VPS to `APP__ENV=production` makes payments refuse to boot unless real
NI values **and** a non-sandbox base URL are set at the same time.

### 7. Business and config

- Sign off the 50% fee or give another number. `docker-compose.yml` does not pass
  `FAILED_ATTEMPT_FEE_BPS`, `FAILED_DELIVERY_REFUND_POLICY` or
  `GATEWAY__ROUTES_FILE` through, so `.env` alone changes nothing.
- engagement logs WhatsApp and email instead of sending (`META_WHATSAPP_*` and
  `SES_FROM_EMAIL` unset).
- Edge vendor-domain script not installed: 0 vendors have a custom domain.

## Traps

- api-gateway `/ready` returns 401 behind auth. It did before too; use `/health`.
- VPS compose checkout: never `git reset --hard` (deletes the API route).
  `docker-compose.yml` showing `M` there is normal.
- Dokploy pulls git on push but does not recreate backend containers.
- C: 11 GB and D: 9 GB free. Set `CARGO_INCREMENTAL=0`.

## Workspace

- Main checkout: `feat/field-ops/delivery-exceptions`, 31 uncommitted entries
  (logo and layout work that predates this session, plus this file's folder).
  Leave them alone.
- `.worktrees/runbook-fix`: branch merged, clean, safe to remove once no session
  is running from it.
- Sessions: vendor alerts `local_45e722ac-de91-47c1-95d6-92fb09551435` (#179),
  self-activation `local_cb0a4c72-871c-4929-9d01-feb00d040bac` (#180).
