-- Migration: 0031 - the timeline is the outbox for status announcements (ADR-0023)
--
-- `seq` is the version consumers order by. A row whose status differs from the
-- one before and has no `published_at` is waiting to be sent.

ALTER TABLE order_intake.shipment_events
    ADD COLUMN IF NOT EXISTS seq          BIGSERIAL,
    ADD COLUMN IF NOT EXISTS published_at TIMESTAMPTZ;

-- History is not replayed.
UPDATE order_intake.shipment_events SET published_at = NOW() WHERE published_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_shipment_events_unannounced
    ON order_intake.shipment_events (seq)
    WHERE published_at IS NULL AND from_status IS DISTINCT FROM to_status;
