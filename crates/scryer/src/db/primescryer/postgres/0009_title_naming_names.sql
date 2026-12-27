CREATE TABLE ps_title_naming_names (
    title_id TEXT COLLATE "C" PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    chosen_at TIMESTAMPTZ NOT NULL,
    chosen_by_user_id TEXT COLLATE "C" NOT NULL
);
