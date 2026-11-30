-- Proof that a vendor controls the custom domain they claimed.
--
-- Until now `custom_domain` was only shape-checked, so any vendor could claim
-- any hostname and the storefront lookup would serve it -- and an edge that
-- issues TLS for "every claimed domain" would mint certificates for names
-- nobody proved they own. Ownership is proved by a TXT record at
-- `_omnideliv-challenge.<domain>` containing `custom_domain_token`.
--
-- `custom_domain_verified_at` is NULL until the TXT lookup succeeds. Changing or
-- clearing `custom_domain` resets both columns (done in the application, in the
-- same UPDATE as the domain itself).
--
-- Existing vendors with a claimed domain become UNVERIFIED by this migration:
-- they never proved anything, so they must now. That is deliberate.
ALTER TABLE omnideliv.vendors
    ADD COLUMN IF NOT EXISTS custom_domain_verified_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS custom_domain_token       TEXT;

-- Existing claimed domains get a token so the vendor can verify without
-- re-entering the domain.
UPDATE omnideliv.vendors
   SET custom_domain_token = replace(gen_random_uuid()::text, '-', '')
                          || replace(gen_random_uuid()::text, '-', '')
 WHERE custom_domain IS NOT NULL AND custom_domain_token IS NULL;

-- The TLS-domain list and the `ask` endpoint read only verified, published rows.
CREATE INDEX IF NOT EXISTS idx_vendor_verified_domain
    ON omnideliv.vendors (lower(custom_domain))
    WHERE custom_domain IS NOT NULL
      AND custom_domain_verified_at IS NOT NULL
      AND public_enabled = TRUE;
