-- All rows of an account in one value, so that a device can see whether it knows
-- them all.
ALTER TABLE accounts ADD COLUMN rows_sum bytea NOT NULL
    DEFAULT '\x00000000000000000000000000000000' CHECK (length(rows_sum) = 16);

UPDATE accounts SET rows_sum = int8send(substring(sum FROM 1 FOR 64)::bigint)
                            || int8send(substring(sum FROM 65)::bigint)
FROM (
    SELECT account_id, bit_xor(('x' || left(encode(sha256(
        'bellhop/v2/row'::bytea || int8send(seq) || write_id), 'hex'), 32))::bit(128)) AS sum
    FROM records GROUP BY account_id
) AS rows WHERE account_id = id;
