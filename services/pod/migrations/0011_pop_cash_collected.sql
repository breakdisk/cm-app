-- Cash the driver took at a balikbayan pickup. NULL means none was reported,
-- which is not the same as zero.
ALTER TABLE pod.proofs_of_pickup
    ADD COLUMN IF NOT EXISTS cash_collected_cents BIGINT
        CHECK (cash_collected_cents IS NULL OR cash_collected_cents >= 0);
