-- The tables of a Bellhop server. The numbered files in migrations/ lead here,
-- and a test compares the two.

-- One row. A restore from a backup makes a new generation.
CREATE TABLE server (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    generation bytea NOT NULL CHECK (length(generation) = 16),
    -- Whether `serve` has made the removal log. From then on it must be there.
    has_removal_log boolean NOT NULL DEFAULT false,
    -- When `restored` ran the last time. No file is deleted for some days after it.
    restored_at timestamptz
);

CREATE TABLE accounts (
    id bytea PRIMARY KEY CHECK (length(id) = 16),
    -- The highest sequence number given out. A write locks this row, so
    -- nobody sees number 12 before number 11.
    counter bigint NOT NULL DEFAULT 0,
    key_epoch bigint NOT NULL DEFAULT 1,
    records bigint NOT NULL DEFAULT 0,
    bytes bigint NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- All rows in one value, so that a device can see whether it knows them all.
    rows_sum bytea NOT NULL DEFAULT '\x00000000000000000000000000000000'
        CHECK (length(rows_sum) = 16)
);

-- The recovery words sign in like a device.
CREATE TABLE devices (
    account_id bytea NOT NULL REFERENCES accounts ON DELETE CASCADE,
    id bytea NOT NULL CHECK (length(id) = 16),
    token_hash bytea NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    -- Whether it stands for the recovery words.
    recovery boolean NOT NULL,
    -- The device's last batch: its id, its hash and what became of each write.
    -- It holds no ciphertext, because nothing would delete it from here.
    last_batch text,
    -- The account's keys and its list of devices, encrypted for this one.
    bundle bytea NOT NULL,
    bundle_epoch bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- The day of the last sync, in UTC.
    last_synced date,
    PRIMARY KEY (account_id, id)
);

CREATE TABLE records (
    account_id bytea NOT NULL REFERENCES accounts ON DELETE CASCADE,
    collection_id bytea NOT NULL CHECK (length(collection_id) = 32),
    record_id bytea NOT NULL CHECK (length(record_id) = 32),
    seq bigint NOT NULL,
    write_id bytea NOT NULL CHECK (length(write_id) = 16),
    key_epoch bigint NOT NULL,
    deleted boolean NOT NULL,
    ciphertext bytea NOT NULL,
    generation bytea NOT NULL,
    written_at timestamptz NOT NULL DEFAULT now(),
    -- The file that the record holds.
    file_id bytea CHECK (length(file_id) = 16),
    PRIMARY KEY (account_id, collection_id, record_id)
);
CREATE UNIQUE INDEX records_by_seq ON records (account_id, seq);
CREATE INDEX records_by_file ON records (account_id, file_id) WHERE file_id IS NOT NULL;

-- The files whose encrypted parts are in the store, or on their way.
CREATE TABLE files (
    account_id bytea NOT NULL REFERENCES accounts ON DELETE CASCADE,
    id bytea NOT NULL CHECK (length(id) = 16),
    -- With the padding, and without the 16 bytes that each part has on top.
    size bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- After this no part can arrive any more.
    links_until timestamptz NOT NULL DEFAULT now(),
    -- When the store had all parts. A record can name the file from then on.
    finished_at timestamptz,
    -- Since when no record holds the finished file.
    free_since timestamptz,
    -- Since when `purge` deletes the parts. No record can name the file any more.
    deleting_since timestamptz,
    PRIMARY KEY (account_id, id)
);

CREATE TABLE pairings (
    id bytea PRIMARY KEY CHECK (length(id) = 16),
    account_id bytea NOT NULL REFERENCES accounts ON DELETE CASCADE,
    -- None once it is finished.
    expires_at timestamptz,
    join_message bytea,
    answer_message bytea,
    finish_message bytea,
    -- The device that it let in. The messages wait until it signs in or is removed.
    device_id bytea,
    FOREIGN KEY (account_id, device_id)
        REFERENCES devices ON DELETE CASCADE DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX pairings_by_device ON pairings (account_id, device_id) WHERE device_id IS NOT NULL;

CREATE TABLE invites (
    code_hash bytea PRIMARY KEY CHECK (length(code_hash) = 32),
    expires_at timestamptz NOT NULL
);

-- Lines for the removal log that are not in the file yet. Each row gets here in
-- the transaction that removes the devices or the account, and leaves before
-- anybody gets an answer about an account.
CREATE TABLE removals (
    lines text NOT NULL
);
