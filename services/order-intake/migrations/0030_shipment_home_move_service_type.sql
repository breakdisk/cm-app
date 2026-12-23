-- Whole-home moves are stored as 'home_move', which the check from 0007 never
-- allowed: every booking failed on it.
--
-- NOT VALID: the list only grows, so every existing row already passed a
-- narrower check and there is nothing to scan. New writes are checked.
-- One statement, safe to run twice.
ALTER TABLE order_intake.shipments
    DROP CONSTRAINT IF EXISTS shipments_service_type_check,
    ADD CONSTRAINT shipments_service_type_check
        CHECK (service_type IN ('standard','express','same_day','balikbayan','international','home_move'))
        NOT VALID;
