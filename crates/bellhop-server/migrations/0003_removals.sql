-- Lines for the removal log that are not in the file yet, a row for each change.
CREATE TABLE removals (
    lines text NOT NULL
);

-- Whether `serve` has made the removal log. From then on it must be there.
ALTER TABLE server ADD COLUMN has_removal_log boolean NOT NULL DEFAULT false;
UPDATE server SET has_removal_log = EXISTS (SELECT FROM accounts);
