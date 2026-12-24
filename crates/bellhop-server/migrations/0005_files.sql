CREATE TABLE files (
    account_id bytea NOT NULL REFERENCES accounts ON DELETE CASCADE,
    id bytea NOT NULL CHECK (length(id) = 16),
    size bigint NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    links_until timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    free_since timestamptz,
    PRIMARY KEY (account_id, id)
);
CREATE INDEX records_by_file ON records (account_id, file_id) WHERE file_id IS NOT NULL;
