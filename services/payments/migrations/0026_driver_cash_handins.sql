-- Cash a driver hands to finance. Safe to run twice. No RLS, like the other
-- payments tables since 0014 (ADR-0016): every query filters on tenant_id.
CREATE TABLE IF NOT EXISTS payments.driver_cash_handins (
    id               UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id        UUID        NOT NULL,
    driver_id        UUID        NOT NULL,
    amount_cents     BIGINT      NOT NULL CHECK (amount_cents > 0),
    note             TEXT,
    confirmed_by     UUID        NOT NULL,
    idempotency_key  TEXT        NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, idempotency_key)
);

-- FALSE for the rows already here, so they are batched as before. New rows are
-- inserted with TRUE and wait for the driver's cash.
ALTER TABLE payments.cod_collections
    ADD COLUMN IF NOT EXISTS needs_handin BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS handed_in_at TIMESTAMPTZ;

-- TRUE once `cod.collected` is on the broker. The rows already here count as
-- announced; new rows are inserted FALSE.
ALTER TABLE payments.cod_collections
    ADD COLUMN IF NOT EXISTS announced BOOLEAN NOT NULL DEFAULT TRUE;

ALTER TABLE payments.cod_remittance_batches
    ADD COLUMN IF NOT EXISTS confirmed_by UUID;

-- One debit per proof of delivery. Nothing wrote 'cod_debit' before this.
CREATE UNIQUE INDEX IF NOT EXISTS driver_ledger_entries_cod_once
    ON payments.driver_ledger_entries (reference) WHERE kind = 'cod_debit';
