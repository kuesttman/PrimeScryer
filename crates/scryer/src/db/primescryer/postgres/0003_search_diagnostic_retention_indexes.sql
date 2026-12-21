-- Age-ordered retention batches for search diagnostics.
CREATE INDEX ps_idx_search_candidate_sources_seen_at
    ON indexer_search_candidate_sources (first_seen_at);
CREATE INDEX ps_idx_search_runs_created_at
    ON indexer_search_runs (created_at);
CREATE INDEX ps_idx_search_listing_runs_created_at
    ON indexer_search_listing_runs (created_at);
CREATE INDEX ps_idx_search_listing_readers_observed_at
    ON indexer_search_listing_readers (observed_at);
CREATE INDEX ps_idx_search_listings_advanced_at
    ON indexer_search_listings (advanced_at);
