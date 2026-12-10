CREATE TABLE players (
    id           INTEGER PRIMARY KEY,
    sendou_id    INTEGER UNIQUE,
    legacy_name  TEXT UNIQUE,
    discord_id   INTEGER,
    display_name TEXT,
    language     TEXT,
    CHECK ((sendou_id IS NULL) <> (legacy_name IS NULL))
) STRICT;

CREATE INDEX players_discord_id ON players (discord_id);

-- Rows are in chronological order by id
CREATE TABLE tournaments (
    id           INTEGER PRIMARY KEY,
    sendou_id    INTEGER UNIQUE, -- NULL for snapshots imported from old CBOR databases
    name         TEXT NOT NULL,
    status       TEXT NOT NULL CHECK (status IN ('ongoing', 'finalized')),
    started_at   INTEGER NOT NULL DEFAULT (unixepoch()),
    finalized_at INTEGER -- Still set while a finalized tournament is being redone
) STRICT;

CREATE UNIQUE INDEX tournaments_single_ongoing ON tournaments (status) WHERE status = 'ongoing';

-- The ratings of every rated player as of the end of each finalized tournament
CREATE TABLE ratings (
    tournament_id INTEGER NOT NULL REFERENCES tournaments (id) ON DELETE CASCADE,
    player_id     INTEGER NOT NULL REFERENCES players (id),
    rating        REAL NOT NULL,
    deviation     REAL NOT NULL,
    volatility    REAL NOT NULL,
    calced        INTEGER NOT NULL,
    since_played  INTEGER NOT NULL,
    PRIMARY KEY (tournament_id, player_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE tournament_teams (
    tournament_id  INTEGER NOT NULL REFERENCES tournaments (id) ON DELETE CASCADE,
    team_id        INTEGER NOT NULL,
    player_id      INTEGER NOT NULL REFERENCES players (id),
    checked_in     INTEGER NOT NULL DEFAULT 0,
    -- Starting rating if the player is new
    seed_rating    REAL NOT NULL,
    seed_deviation REAL NOT NULL,
    channel_id     INTEGER,
    PRIMARY KEY (tournament_id, team_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE matches (
    match_id       INTEGER PRIMARY KEY,
    tournament_id  INTEGER NOT NULL REFERENCES tournaments (id) ON DELETE CASCADE,
    team1_id       INTEGER NOT NULL,
    team2_id       INTEGER NOT NULL,
    winner_team_id INTEGER NOT NULL
) STRICT;

CREATE INDEX matches_tournament_id ON matches (tournament_id);

-- Match results that have successfully been sent to a team on Discord
CREATE TABLE announcements (
    match_id INTEGER NOT NULL REFERENCES matches (match_id) ON DELETE CASCADE,
    team_id  INTEGER NOT NULL,
    PRIMARY KEY (match_id, team_id)
) STRICT, WITHOUT ROWID;

CREATE TABLE ignored_matches (
    tournament_id INTEGER NOT NULL REFERENCES tournaments (id) ON DELETE CASCADE,
    match_id      INTEGER NOT NULL,
    PRIMARY KEY (tournament_id, match_id)
) STRICT, WITHOUT ROWID;
