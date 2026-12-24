-- Invites and store sign-in match an address across all tenants without regard
-- to case (tenant isolation is application-layer, ADR-0016).
CREATE INDEX IF NOT EXISTS idx_users_email_lower ON identity.users (lower(email));
