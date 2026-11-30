-- 'telegram-channel' and 'application' are deprecated: existing rows stay valid,
-- but registerService no longer creates services of these types.
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'application-android';
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'application-ios';
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'application-desktop';
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'application-backend';
