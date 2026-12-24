-- Since when `purge` deletes the parts. No record can name the file any more.
ALTER TABLE files ADD COLUMN deleting_since timestamptz;
-- When `restored` ran the last time. No file is deleted for some days after it.
ALTER TABLE server ADD COLUMN restored_at timestamptz;
