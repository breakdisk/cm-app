-- The partner a box was booked with: its drivers alone are picked automatically
-- for the pickup. NULL means any driver.
ALTER TABLE dispatch.dispatch_queue ADD COLUMN IF NOT EXISTS partner_carrier_id UUID;
