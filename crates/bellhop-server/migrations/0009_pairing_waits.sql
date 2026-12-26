-- The device that a pairing let in. From then on its messages wait without a time
-- limit, until the device signs in or is removed. The pairing changes before the
-- device is there, in one transaction.
ALTER TABLE pairings ALTER COLUMN expires_at DROP NOT NULL;
ALTER TABLE pairings ADD COLUMN device_id bytea;
ALTER TABLE pairings ADD FOREIGN KEY (account_id, device_id)
    REFERENCES devices ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX pairings_by_device ON pairings (account_id, device_id) WHERE device_id IS NOT NULL;
