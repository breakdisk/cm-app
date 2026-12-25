-- What the booking said when a delivery was opened. service_code NULL: opened
-- before this, read from the booking at submit. due_*: what a packing delivery
-- must collect. Safe to run twice.
ALTER TABLE pod.proofs ADD COLUMN IF NOT EXISTS service_code TEXT;
ALTER TABLE pod.proofs ADD COLUMN IF NOT EXISTS due_cents    BIGINT CHECK (due_cents >= 0);
ALTER TABLE pod.proofs ADD COLUMN IF NOT EXISTS due_currency TEXT;
