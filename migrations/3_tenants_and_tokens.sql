-- Services authenticate with a token issued by `registerService`; only its SHA-256 hash is stored.
-- A service belongs to the tenant that registered (or claimed) it.
-- Both columns are nullable while legacy, unauthenticated services still exist (see #24).
ALTER TABLE Services
    ADD COLUMN token_hash bytea UNIQUE,
    ADD COLUMN tenant_id varchar(64);
