-- Dispatch, completion and dispute state on a marketplace (spot truck) booking.
--
-- A booking can now be dispatched to one of the carrier's own drivers, finish
-- as 'delivered' (driver app or portal), be disputed by the merchant and
-- resolved by an admin. Completion events from driver-ops are matched to a
-- booking by shipment_id (a held shipment carries one live booking), so no
-- task-id columns are stored here.
ALTER TABLE carrier.marketplace_bookings
    ADD COLUMN IF NOT EXISTS driver_id                UUID,
    ADD COLUMN IF NOT EXISTS dispatch_error           TEXT,
    ADD COLUMN IF NOT EXISTS dispatch_assignment_id   UUID,
    ADD COLUMN IF NOT EXISTS dispatched_at            TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS hold_placed_at           TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS hold_released_at         TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS delivered_at             TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS delivered_by             TEXT,
    ADD COLUMN IF NOT EXISTS delivery_notes           TEXT,
    ADD COLUMN IF NOT EXISTS pop_id                   UUID,
    ADD COLUMN IF NOT EXISTS pod_id                   UUID,
    ADD COLUMN IF NOT EXISTS booked_by_email          TEXT,
    ADD COLUMN IF NOT EXISTS dispute_reason           TEXT,
    ADD COLUMN IF NOT EXISTS disputed_at              TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS disputed_by              UUID,
    ADD COLUMN IF NOT EXISTS dispute_outcome          TEXT
        CHECK (dispute_outcome IN ('delivered', 'cancelled')),
    ADD COLUMN IF NOT EXISTS dispute_resolution_notes TEXT,
    ADD COLUMN IF NOT EXISTS dispute_resolved_at      TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS dispute_resolved_by      UUID;

ALTER TABLE carrier.marketplace_bookings
    DROP CONSTRAINT IF EXISTS marketplace_bookings_status_check;
ALTER TABLE carrier.marketplace_bookings
    ADD CONSTRAINT marketplace_bookings_status_check
    CHECK (status IN ('pending', 'accepted', 'rejected', 'in_transit',
                      'delivered', 'cancelled', 'disputed'));

-- Driver-completion lookup by shipment.
CREATE INDEX IF NOT EXISTS idx_marketplace_bookings_shipment_id
    ON carrier.marketplace_bookings (shipment_id);

-- Dispatch sweeper: accepted, driver chosen, not yet dispatched.
CREATE INDEX IF NOT EXISTS idx_marketplace_bookings_awaiting_dispatch
    ON carrier.marketplace_bookings (updated_at)
    WHERE status = 'accepted' AND driver_id IS NOT NULL AND dispatched_at IS NULL;

-- Hold-release sweeper: ended bookings whose dispatch hold is still placed.
CREATE INDEX IF NOT EXISTS idx_marketplace_bookings_awaiting_hold_release
    ON carrier.marketplace_bookings (updated_at)
    WHERE status IN ('rejected', 'cancelled')
      AND hold_placed_at IS NOT NULL AND hold_released_at IS NULL;
