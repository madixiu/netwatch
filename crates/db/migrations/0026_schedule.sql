-- Fixed schedule: devices no longer use a per-device poll interval.
ALTER TABLE devices ADD COLUMN IF NOT EXISTS inventory_refresh_requested BOOLEAN NOT NULL DEFAULT false;
