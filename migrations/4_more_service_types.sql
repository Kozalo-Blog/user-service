-- 'telegram-channel' and 'application' are deprecated: existing rows stay valid,
-- but registerService no longer creates services of these types.
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'android-application';
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'ios-application';
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'desktop-application';
ALTER TYPE service_type ADD VALUE IF NOT EXISTS 'backend';
