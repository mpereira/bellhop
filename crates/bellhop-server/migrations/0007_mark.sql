-- A number that goes up while the server runs, here and then in a file next to the
-- removal log. A restored database has an older one than the file. It has a table
-- of its own, because every write waits for whoever changes `server`.
CREATE TABLE mark (
    number bigint NOT NULL
);
INSERT INTO mark VALUES (0);
