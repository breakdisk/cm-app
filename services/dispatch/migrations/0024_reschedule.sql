-- A customer's rescheduled date: the queue row waits for it. NULL = now.
ALTER TABLE dispatch.dispatch_queue
    ADD COLUMN IF NOT EXISTS not_before TIMESTAMPTZ;

-- shipment.rescheduled events already applied, so a redelivery changes nothing.
CREATE TABLE IF NOT EXISTS dispatch.handled_reschedules (
    event_id    UUID        PRIMARY KEY,
    tenant_id   UUID        NOT NULL,
    shipment_id UUID        NOT NULL,
    handled_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
