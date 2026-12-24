-- Pickup in one country and delivery in another are two jobs: the first driver
-- collects only, the last mile is dispatched once the parcel is at the hub.
ALTER TABLE dispatch.dispatch_queue ADD COLUMN IF NOT EXISTS cross_border BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE dispatch.dispatch_queue ADD COLUMN IF NOT EXISTS at_hub BOOLEAN NOT NULL DEFAULT FALSE;
