-- A marketplace (spot truck) booking reserves its shipment: status 'held'
-- keeps platform auto-dispatch and gig offers away from it until the
-- carrier's own driver is assigned (or the booking is cancelled/released).
ALTER TABLE dispatch.dispatch_queue DROP CONSTRAINT IF EXISTS dispatch_queue_status_check;
ALTER TABLE dispatch.dispatch_queue
    ADD CONSTRAINT dispatch_queue_status_check
    CHECK (status IN ('pending','dispatched','cancelled','held'));

ALTER TABLE dispatch.dispatch_queue ADD COLUMN IF NOT EXISTS marketplace_booking_id UUID NULL;

CREATE INDEX IF NOT EXISTS idx_dispatch_queue_marketplace_booking
    ON dispatch.dispatch_queue (marketplace_booking_id)
    WHERE marketplace_booking_id IS NOT NULL;
