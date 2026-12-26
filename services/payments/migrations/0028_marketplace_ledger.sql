-- What a partner is owed for an order paid by card: the price and the company's
-- commission. Apart from the store ledger, and append-only the same way
-- (triggers, not grants). Additive: the previous image never reads it (ADR-0012).

CREATE TABLE IF NOT EXISTS payments.marketplace_ledger_entries (
    id               UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id        UUID        NOT NULL,
    carrier_id       UUID        NOT NULL,
    entry_type       TEXT        NOT NULL
                     CHECK (entry_type IN ('card_sale', 'commission', 'refund', 'commission_returned',
                                           'adjustment', 'payout', 'commission_paid_in')),
    amount_cents     BIGINT      NOT NULL CHECK (amount_cents <> 0),
    currency         TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    commission_bps   INT,
    shipment_id      UUID,
    awb              TEXT,
    idempotency_key  TEXT        NOT NULL,
    source_event_id  UUID,
    reason           TEXT,
    actor_id         UUID,
    occurred_at      TIMESTAMPTZ NOT NULL,
    recorded_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, idempotency_key)
);

CREATE INDEX IF NOT EXISTS marketplace_ledger_entries_partner_idx
    ON payments.marketplace_ledger_entries (tenant_id, carrier_id, currency, occurred_at DESC);

CREATE OR REPLACE FUNCTION payments.marketplace_ledger_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'payments.marketplace_ledger_entries is append-only';
END $$;

CREATE TRIGGER marketplace_ledger_entries_no_change
    BEFORE UPDATE OR DELETE ON payments.marketplace_ledger_entries
    FOR EACH ROW EXECUTE FUNCTION payments.marketplace_ledger_append_only();

CREATE TRIGGER marketplace_ledger_entries_no_truncate
    BEFORE TRUNCATE ON payments.marketplace_ledger_entries
    FOR EACH STATEMENT EXECUTE FUNCTION payments.marketplace_ledger_append_only();
