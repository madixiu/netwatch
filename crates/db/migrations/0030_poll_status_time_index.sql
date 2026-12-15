-- no-transaction
CREATE INDEX CONCURRENTLY poll_status_ts_idx ON poll_status (ts);
