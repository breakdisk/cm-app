-- PostgreSQL refuses INSERT ... ON CONFLICT on a table that has an UPDATE rule,
-- so every event insert failed. The rule also turned the COD amount update into
-- a silent no-op. The DELETE rule stays.
DROP RULE IF EXISTS no_update_shipment_events ON analytics.shipment_events;
