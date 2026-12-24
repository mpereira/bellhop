-- A row can name a file. None does yet.
ALTER TABLE records ADD COLUMN file_id bytea CHECK (length(file_id) = 16);
