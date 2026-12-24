-- Web ordering from the public storefront. Additive: every column has a default,
-- so the previous version keeps writing rows while this is applied.
ALTER TABLE omnideliv.vendors
    ADD COLUMN IF NOT EXISTS web_ordering_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- The company slug a web customer signs in under. Taken from the operator's
    -- token when the switch is turned on; this service does not otherwise know it.
    ADD COLUMN IF NOT EXISTS web_ordering_tenant_slug TEXT;

-- Dropped first so that a second run of this file is harmless.
ALTER TABLE omnideliv.vendors
    DROP CONSTRAINT IF EXISTS vendors_web_ordering_needs_slug;
ALTER TABLE omnideliv.vendors
    ADD CONSTRAINT vendors_web_ordering_needs_slug
    CHECK (NOT web_ordering_enabled OR web_ordering_tenant_slug IS NOT NULL);

ALTER TABLE omnideliv.orders
    ADD COLUMN IF NOT EXISTS source TEXT NOT NULL DEFAULT 'app'
    CHECK (source IN ('app', 'web'));
