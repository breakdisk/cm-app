# Handover: OmniDeliv dine-in settlement (2026-12-01)

**PR:** https://github.com/breakdisk/cm-app/pull/187 (open, ready for review, Auto-fix on)
**Branch:** `fix/omnideliv/dine-in-capture-and-credit`, worktree `D:\LogisticOS\.worktrees\dine-in-money`
**Commits:** `83c22fb9` (feature), `fc09c0f0` (security review fixes), `0b9242a9` (credit dedupe + open-ledger lock). All pushed.

## Problem fixed
Dine-in (QR table) orders had no money path:
- Online tables were authorized, then never captured or voided. The hold expired and the diner was never charged.
- Served legs never credited the vendor ledger, so no commission was recorded.

## What was built
- `services/omnideliv/src/application/services/table_settlement.rs`. Payment follows the ADR-0017 acceptance barrier:
  - All stalls accepted: capture in full.
  - All stalls declined: void the hold and cancel the order.
  - Mixed (foodcourt): partial capture, behind `DINE_IN_PARTIAL_CAPTURE_ENABLED` (default off). While off, the hold is left for ops.
  - Served legs are credited once money exists. A cash table gets a `cash_held` entry, so the stall ends up owing the commission. The leg then moves `served -> settled`.
- Settlement runs from the vendor-action fast path (spawned) and from a 60-second paged sweep.
- Migration `0034_table_settlement.sql`:
  - Adds the `cash_held` kind; the CHECK is replaced by matching its definition, in a `DO` block.
  - Adds an index on `leg_id`.
  - Adds a unique index on `(leg_id, kind)` for credit kinds. It is created only if live data has no duplicates; otherwise the migration logs a WARNING and skips it.
- `VendorLedgerRepository::save` now:
  - locks only an **open** ledger row;
  - skips a duplicate leg credit while holding that lock;
  - recomputes `balance_cents` from the entries in SQL;
  - no longer writes the status of an existing ledger.

  **This also changes the courier credit path.**
- ADR-0017 is amended.

## Verified
- 351 omnideliv lib tests pass, including 16 new ones.
- `cargo clippy -p logisticos-omnideliv --all-targets -- -D warnings` is clean.

## Resumed session, 2026-12-01 (pushed as `e9931ea9`)
- **CI for PR #187 at `0b9242a9` is green** and the PR is mergeable. CI ran all 34 migrations on Postgres 16.
- **Migration 0034 exercised on Postgres 16** against non-empty tables: renamed CHECK replaced, unique index created on clean data, WARNING and no index on duplicate data. `cash_held` accepted in both.
- **New `services/omnideliv/tests/vendor_ledger_save.rs`** (12 DB tests, concurrent credits included). Mutation-checked: removing the index, the dedupe or the row lock each turns it red.
- **Bug found and fixed in `save`:** two writers opening the same vendor period at once made the loser fail on the period unique index. This PR adds the second writer, and `libs/events` `KafkaConsumer` does not redeliver a failed event, so a courier credit could be lost. The loser now posts into the winner's ledger. The comment in `bootstrap.rs` that claimed redelivery is corrected.
- Full omnideliv suite (351 lib + DB tests) and clippy `-D warnings` pass with these edits.

## NOT verified / owed
- CI result for `e9931ea9`.
- On deploy, check the log for the duplicate-credit WARNING from 0034.
- No live run of a cash table or an online table. Online needs real NI credentials, which are still placeholders.
- `libs/events/src/consumer.rs`: a handler error is skipped by the next successful commit, platform-wide. Separate follow-up.
- `D:	gt187` is a throwaway cargo target (~2 GB) left on disk; delete by hand.

## Open decisions for the owner
- **Foodcourt cash:** the code assumes each stall takes the cash for its own food. With a central cashier, cash tables would need the courier-path credit shape instead.
- **Platform vs merchant gateways:** keep the platform as merchant of record (current state: one NI account per deployment), or move to split-pay.

## Follow-ups not started
- A vendor payout run. `record_payout` has no production caller, and it must handle negative balances.
- A stall that never answers leaves the hold sitting until it expires.
- A disabled partial capture logs an error every sweep tick for each affected order.

## Local build notes
- The crate is `logisticos-omnideliv`.
- rdkafka-sys needs cmake on PATH: `/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin`.
- C: drive was at ~2.2 GB free. Build with `CARGO_INCREMENTAL=0 CARGO_TARGET_DIR=C:/cargo-target-logisticos SQLX_OFFLINE=true`.
