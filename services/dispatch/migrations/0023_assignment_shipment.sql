-- The shipment a 1:1 assignment (dispatched or claimed from an offer) was made for. A route made by quick dispatch has
-- no stops, so until driver-ops writes its tasks nothing else links the two, and
-- an unanswered assignment could not be traced back to its queue row.
-- NULL = route-based assignment, or a row from before this column.
ALTER TABLE dispatch.driver_assignments
    ADD COLUMN IF NOT EXISTS shipment_id UUID;
