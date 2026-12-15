CREATE INDEX raw_samples_ts_brin ON raw_samples USING BRIN (ts)
    WITH (pages_per_range = 32, autosummarize = on);
