-- A courier handing collected cash back. Nothing reaches the ledger until ops
-- confirms what was actually received.
CREATE TABLE IF NOT EXISTS field_ops.cash_handins (
    id             UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id      UUID        NOT NULL,
    courier_id     UUID        NOT NULL REFERENCES field_ops.couriers(id),
    amount_cents   BIGINT      NOT NULL CHECK (amount_cents > 0),
    received_cents BIGINT      CHECK (received_cents IS NULL OR received_cents > 0),
    reference      TEXT,
    status         TEXT        NOT NULL DEFAULT 'pending'
                               CHECK (status IN ('pending','confirmed','rejected')),
    declared_by    UUID        NOT NULL,
    declared_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    decided_by     UUID,
    decided_at     TIMESTAMPTZ,
    note           TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_cash_handin_pending
    ON field_ops.cash_handins (tenant_id, courier_id)
    WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS idx_cash_handins_status
    ON field_ops.cash_handins (tenant_id, status, declared_at);
