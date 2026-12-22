-- The assignment a marketplace booking's shipment was dispatched under, so a
-- repeated assign for the same booking returns it instead of assigning twice.
ALTER TABLE dispatch.dispatch_queue ADD COLUMN IF NOT EXISTS marketplace_assignment_id UUID NULL;
