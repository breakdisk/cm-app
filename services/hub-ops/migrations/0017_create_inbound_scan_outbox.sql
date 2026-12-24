-- HUB_PIECE_SCANNED_INBOUND for an induction, written with it and deleted once
-- the broker has it.
CREATE TABLE IF NOT EXISTS hub_ops.inbound_scan_outbox (
    induction_id UUID        PRIMARY KEY,
    tenant_id    UUID        NOT NULL,
    payload      JSONB       NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS inbound_scan_outbox_age ON hub_ops.inbound_scan_outbox (created_at);
