-- Migration: 0034 — the bank page of a shipment to be paid by card. Safe to run twice.
ALTER TABLE order_intake.shipments ADD COLUMN IF NOT EXISTS checkout_url TEXT;
