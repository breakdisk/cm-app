-- Neighborhood store earnings: an append-only ledger and the settlements that
-- pay it out. Separate from the wallet, the driver ledger and COD. Additive:
-- the previous image never reads or writes these tables (ADR-0012).
--
-- Append-only is enforced by triggers, not grants: the service connects as the
-- table owner, which a REVOKE does not bind.

CREATE TABLE IF NOT EXISTS payments.partner_ledger_entries (
    id               UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id        UUID        NOT NULL,
    carrier_id       UUID        NOT NULL,
    entry_type       TEXT        NOT NULL
                     CHECK (entry_type IN ('delivery_fee', 'failed_attempt_fee', 'adjustment', 'payout')),
    bucket           TEXT        NOT NULL DEFAULT 'earnings' CHECK (bucket IN ('earnings', 'cod_held')),
    amount_cents     BIGINT      NOT NULL CHECK (amount_cents <> 0),
    currency         TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    shipment_id      UUID,
    awb              TEXT,
    tote_id          UUID,
    attempt_no       INT,
    idempotency_key  TEXT        NOT NULL,
    source_event_id  UUID,
    reason           TEXT,
    actor_id         UUID,
    occurred_at      TIMESTAMPTZ NOT NULL,
    recorded_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- Per tenant: one tenant's key can never block another's.
    UNIQUE (tenant_id, idempotency_key)
);

CREATE INDEX IF NOT EXISTS partner_ledger_entries_store_idx
    ON payments.partner_ledger_entries (tenant_id, carrier_id, currency, occurred_at DESC);

CREATE TABLE IF NOT EXISTS payments.partner_settlements (
    id               UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id        UUID        NOT NULL,
    carrier_id       UUID        NOT NULL,
    currency         TEXT        NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    period_start     TIMESTAMPTZ NOT NULL,
    period_end       TIMESTAMPTZ NOT NULL,
    status           TEXT        NOT NULL DEFAULT 'draft'
                     CHECK (status IN ('draft', 'approved', 'paid', 'cancelled')),
    total_cents      BIGINT      NOT NULL DEFAULT 0,
    entry_count      BIGINT      NOT NULL DEFAULT 0,
    created_by       UUID        NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    approved_by      UUID,
    approved_at      TIMESTAMPTZ,
    paid_by          UUID,
    paid_at          TIMESTAMPTZ,
    bank_reference   TEXT,
    payout_entry_id  UUID        REFERENCES payments.partner_ledger_entries (id),
    cancelled_by     UUID,
    cancelled_at     TIMESTAMPTZ,
    CHECK (period_start < period_end),
    CHECK (status NOT IN ('approved', 'paid')
           OR (approved_by IS NOT NULL AND approved_at IS NOT NULL AND total_cents > 0)),
    CHECK (status <> 'paid'
           OR (paid_by IS NOT NULL AND paid_at IS NOT NULL
               AND bank_reference IS NOT NULL AND payout_entry_id IS NOT NULL))
);

CREATE UNIQUE INDEX IF NOT EXISTS partner_settlements_period_uq
    ON payments.partner_settlements (tenant_id, carrier_id, currency, period_end)
    WHERE status <> 'cancelled';

CREATE UNIQUE INDEX IF NOT EXISTS partner_settlements_bank_reference_uq
    ON payments.partner_settlements (tenant_id, bank_reference)
    WHERE bank_reference IS NOT NULL;

CREATE INDEX IF NOT EXISTS partner_settlements_store_idx
    ON payments.partner_settlements (tenant_id, carrier_id, period_end DESC);

-- The primary key is what keeps an entry in at most one settlement.
CREATE TABLE IF NOT EXISTS payments.partner_settlement_entries (
    entry_id       UUID PRIMARY KEY REFERENCES payments.partner_ledger_entries (id),
    settlement_id  UUID NOT NULL REFERENCES payments.partner_settlements (id),
    tenant_id      UUID NOT NULL
);

CREATE INDEX IF NOT EXISTS partner_settlement_entries_settlement_idx
    ON payments.partner_settlement_entries (settlement_id);

CREATE OR REPLACE FUNCTION payments.partner_ledger_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'payments.partner_ledger_entries is append-only';
END $$;

CREATE TRIGGER partner_ledger_entries_no_change
    BEFORE UPDATE OR DELETE ON payments.partner_ledger_entries
    FOR EACH ROW EXECUTE FUNCTION payments.partner_ledger_append_only();

CREATE TRIGGER partner_ledger_entries_no_truncate
    BEFORE TRUNCATE ON payments.partner_ledger_entries
    FOR EACH STATEMENT EXECUTE FUNCTION payments.partner_ledger_append_only();

-- draft -> approved -> paid, or draft -> cancelled. Past draft, the money is fixed.
CREATE OR REPLACE FUNCTION payments.partner_settlement_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'a settlement is never deleted';
    END IF;
    IF (NEW.tenant_id, NEW.carrier_id, NEW.currency, NEW.period_start, NEW.period_end, NEW.created_by)
       IS DISTINCT FROM
       (OLD.tenant_id, OLD.carrier_id, OLD.currency, OLD.period_start, OLD.period_end, OLD.created_by) THEN
        RAISE EXCEPTION 'a settlement cannot be moved';
    END IF;
    IF (OLD.status, NEW.status) NOT IN
       (('draft', 'draft'), ('draft', 'approved'), ('draft', 'cancelled'), ('approved', 'paid')) THEN
        RAISE EXCEPTION 'settlement cannot go from % to %', OLD.status, NEW.status;
    END IF;
    IF NOT (OLD.status = 'draft' AND NEW.status = 'draft')
       AND (NEW.total_cents, NEW.entry_count) IS DISTINCT FROM (OLD.total_cents, OLD.entry_count) THEN
        RAISE EXCEPTION 'the total of a settlement is fixed';
    END IF;
    IF OLD.status = 'approved'
       AND (NEW.approved_by, NEW.approved_at) IS DISTINCT FROM (OLD.approved_by, OLD.approved_at) THEN
        RAISE EXCEPTION 'the approval of a settlement is fixed';
    END IF;
    -- A second person: neither the drafter nor anyone who adjusted what it pays.
    IF OLD.status = 'draft' AND NEW.status = 'approved'
       AND (NEW.approved_by = OLD.created_by OR EXISTS (
           SELECT 1 FROM payments.partner_settlement_entries l
           JOIN payments.partner_ledger_entries e ON e.id = l.entry_id
           WHERE l.settlement_id = OLD.id AND e.entry_type = 'adjustment'
             AND e.actor_id = NEW.approved_by)) THEN
        RAISE EXCEPTION 'someone else must approve this settlement';
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER partner_settlements_guard
    BEFORE UPDATE OR DELETE ON payments.partner_settlements
    FOR EACH ROW EXECUTE FUNCTION payments.partner_settlement_guard();

-- Entries join or leave a settlement only while it is a draft.
CREATE OR REPLACE FUNCTION payments.partner_settlement_entry_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    target UUID;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        RAISE EXCEPTION 'a settlement link is never edited';
    END IF;
    IF TG_OP = 'DELETE' THEN
        target := OLD.settlement_id;
    ELSE
        target := NEW.settlement_id;
    END IF;
    PERFORM 1 FROM payments.partner_settlements WHERE id = target AND status = 'draft' FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'only a draft settlement can change its entries';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER partner_settlement_entries_guard
    BEFORE INSERT OR UPDATE OR DELETE ON payments.partner_settlement_entries
    FOR EACH ROW EXECUTE FUNCTION payments.partner_settlement_entry_guard();
