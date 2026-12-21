-- Minimal upstream tables for tests that exercise fork-owned tables in
-- isolation. Full-schema tests apply the upstream catalog before the fork.
CREATE TABLE indexer_search_candidate_sources (first_seen_at TEXT);
CREATE TABLE indexer_search_runs (created_at TEXT);
CREATE TABLE indexer_search_listing_runs (created_at TEXT);
CREATE TABLE indexer_search_listing_readers (observed_at TEXT);
CREATE TABLE indexer_search_listings (advanced_at TEXT);
CREATE TABLE lifecycle_claims (
    id TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT
);
