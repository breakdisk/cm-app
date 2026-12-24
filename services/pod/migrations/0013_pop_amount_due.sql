-- What the driver is to collect for a box at pickup, fixed when the pickup was
-- opened. NULL: not known, the rules from before. Safe to run twice.
ALTER TABLE pod.proofs_of_pickup ADD COLUMN IF NOT EXISTS due_cents    BIGINT CHECK (due_cents >= 0);
ALTER TABLE pod.proofs_of_pickup ADD COLUMN IF NOT EXISTS due_currency TEXT;
