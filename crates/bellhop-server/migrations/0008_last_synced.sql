-- The day on which a device last synced, in UTC. The user sees it in the list of
-- devices, and finds the one that nobody uses any more.
ALTER TABLE devices ADD COLUMN last_synced date;
