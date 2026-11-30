-- Ops resolution of a courier's delivery exception (Phase 2).
--
-- WHY `failed` IS A NEW ASSIGNMENT STATUS RATHER THAN `released`.
-- `released` means the courier let go of a job that still has to be done.
-- `failed` means the job was attempted and ended: nobody will redo it under
-- this assignment, and the courier is owed an attempt fee for the trip they
-- made. Reusing `released` would make those two stories indistinguishable to
-- every query and every consumer downstream.
--
-- `uq_courier_single_live_claim` is `WHERE status = 'claimed'`, so a failed
-- assignment frees the courier's single live claim with no index change.
ALTER TABLE field_ops.courier_assignments
    DROP CONSTRAINT IF EXISTS courier_assignments_status_check;
ALTER TABLE field_ops.courier_assignments
    ADD CONSTRAINT courier_assignments_status_check
    CHECK (status IN ('offered','claimed','completed','released','expired','failed'));

-- What the courier is paid if the delivery fails, declared by the offering
-- product exactly like `trip_cents`: field-ops never computes pay.
ALTER TABLE field_ops.courier_assignments
    ADD COLUMN IF NOT EXISTS attempt_fee_cents BIGINT NOT NULL DEFAULT 0
    CHECK (attempt_fee_cents >= 0);

-- The attempt fee is its own ledger kind. Folding it into `trip_earning` would
-- leave `uq_courier_ledger_entry_job` (tenant, courier, kind, external_ref)
-- unable to tell a failed attempt's fee from a trip credit for the same job.
ALTER TABLE field_ops.courier_ledger_entries
    DROP CONSTRAINT IF EXISTS courier_ledger_entries_kind_check;
ALTER TABLE field_ops.courier_ledger_entries
    ADD CONSTRAINT courier_ledger_entries_kind_check
    CHECK (kind IN ('trip_earning','tip','adjustment','payout',
                    'cod_collected','cod_remitted','attempt_fee'));

-- `resolved_at/resolved_by/resolution` exist since 0011. Close the set of
-- resolutions here, and keep ops' free-text reason beside the verdict.
ALTER TABLE field_ops.assignment_exceptions
    DROP CONSTRAINT IF EXISTS assignment_exceptions_resolution_check;
ALTER TABLE field_ops.assignment_exceptions
    ADD CONSTRAINT assignment_exceptions_resolution_check
    CHECK (resolution IS NULL OR resolution IN ('retry','failed'));
ALTER TABLE field_ops.assignment_exceptions
    ADD COLUMN IF NOT EXISTS resolution_note TEXT;
