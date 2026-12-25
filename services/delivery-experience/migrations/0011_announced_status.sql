-- order-intake announces each status change (ADR-0023). Tracking applies only a
-- newer version than the last one it applied.
ALTER TABLE tracking.shipment_tracking
    ADD COLUMN IF NOT EXISTS status_version BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS failure_reason TEXT;

-- Changes for a shipment not tracked yet, applied when shipment.created arrives.
CREATE TABLE IF NOT EXISTS tracking.early_status_changes (
    tenant_id    UUID         NOT NULL,
    shipment_id  UUID         NOT NULL,
    version      BIGINT       NOT NULL,
    change       JSONB        NOT NULL,
    received_at  TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    PRIMARY KEY (shipment_id, version)
);

CREATE INDEX IF NOT EXISTS early_status_changes_received
    ON tracking.early_status_changes (received_at);
