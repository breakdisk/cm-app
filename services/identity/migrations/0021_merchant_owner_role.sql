-- Migration: 0021 — Identity: `merchant_owner` for self-signed-up merchants
--
-- Self-signup makes a tenant with one user, role `merchant`, who could not read
-- their own invoices, wallet or COD remittances. Only a user who is ALONE in
-- their tenant and is a merchant and nothing else gets the role: the wallet and
-- invoice list are per tenant, so an invited merchant must not. Safe to run twice.

UPDATE identity.users u
   SET roles = array_append(u.roles, 'merchant_owner')
 WHERE u.roles = ARRAY['merchant']::text[]
   AND NOT EXISTS (
       SELECT 1 FROM identity.users o WHERE o.tenant_id = u.tenant_id AND o.id <> u.id
   );
