use crate::db::{PlayerId, SwitzerlandPlayer, TournamentRatingSnapshot};
use crate::error::{Error, Result};
use crate::sendou::SendouId;
use crate::sendou::lang::Language;
use serenity::all::{ChannelId, UserId};
use skillratings::glicko2::Glicko2Rating;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{FromRow, Sqlite, SqliteConnection, SqlitePool, Transaction};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The SQLite database
#[derive(Clone, Debug)]
pub struct Store {
    pool: SqlitePool,
    path: PathBuf,
}

/// The part of the [`Store`] concerning a tournament currently being run
#[derive(Clone, Debug)]
pub struct TournamentStore {
    store: Store,
    id: i64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BeginMode {
    Start,
    Resume,
    Redo,
}

pub struct NewTeam<'a> {
    pub team_id: SendouId,
    pub user_id: SendouId,
    pub discord_id: UserId,
    pub player_name: &'a str,
    pub seed_rating: f64,
    pub seed_deviation: f64,
}

#[derive(Copy, Clone)]
pub struct SavedTeam {
    pub seed_rating: f64,
    pub seed_deviation: f64,
    pub language: Option<Language>,
    pub channel_id: Option<ChannelId>,
}

#[derive(Debug, Default)]
pub struct LiveState {
    /// Map of match ID to the ID of the winning team
    pub completed_matches: HashMap<SendouId, SendouId>,
    /// Pairs of match ID and team ID
    pub announced: HashSet<(SendouId, SendouId)>,
    pub ignored_matches: HashSet<SendouId>,
}

#[derive(FromRow)]
struct PlayerRow {
    sendou_id: Option<SendouId>,
    legacy_name: Option<String>,
    display_name: Option<String>,
    language: Option<String>,
    rating: f64,
    deviation: f64,
    volatility: f64,
    calced: bool,
    since_played: u32,
}

impl From<PlayerRow> for SwitzerlandPlayer {
    fn from(row: PlayerRow) -> Self {
        Self {
            id: match (row.sendou_id, row.legacy_name) {
                (Some(id), _) => PlayerId::Sendou(id),
                (None, name) => PlayerId::LegacyName(name.unwrap_or_default()),
            },
            display_name: row.display_name,
            language: row.language.as_deref().and_then(Language::from_id),
            calced: row.calced,
            since_played: row.since_played,
            rank: None,
            rating: Glicko2Rating {
                rating: row.rating,
                deviation: row.deviation,
                volatility: row.volatility,
            },
            unrated: false,
        }
    }
}

impl Store {
    /// Opens a database that already exists
    pub async fn open(path: PathBuf) -> Result<Self> {
        if !path.try_exists()? {
            return Err(format!(
                "There is no database at {}. Create one with `init` or `import`, or set DATABASE_PATH if it's elsewhere.",
                path.display()
            )
            .into());
        }
        Self::connect(path, false).await
    }

    /// Creates a new database, failing if it already exists
    pub async fn create(path: PathBuf) -> Result<Self> {
        if path.try_exists()? {
            return Err(format!("There is already a database at {}", path.display()).into());
        }
        Self::open_or_create(path).await
    }

    pub async fn open_or_create(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Self::connect(path, true).await
    }

    async fn connect(path: PathBuf, create: bool) -> Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(create)
                    .busy_timeout(Duration::from_secs(10)),
            )
            .await?;
        sqlx::migrate!().run(&pool).await?;
        Ok(Self { pool, path })
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    async fn begin(&self) -> Result<Transaction<'static, Sqlite>> {
        // A deferred transaction can't wait for other writers once it has read something
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }

    /// Saves a copy of the database to the path, if there is one, only warning if it fails
    pub async fn backup_or_warn(&self, backup_path: Option<&Path>) {
        let Some(backup_path) = backup_path else {
            return;
        };
        match self.backup(backup_path).await {
            Ok(()) => println!("Backed up database to {}", backup_path.display()),
            Err(err) => eprintln!(
                "Warning: Failed to back up database to {}: {err}",
                backup_path.display()
            ),
        }
    }

    async fn backup(&self, backup_path: &Path) -> Result<()> {
        if let Some(parent) = backup_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Ok(existing_backup) = backup_path.canonicalize()
            && existing_backup == self.path.canonicalize()?
        {
            return Err("DATABASE_BACKUP_PATH is the same as the database itself".into());
        }

        // The backup may be in a synced folder, so SQLite doesn't write to it directly. The sync
        // client should only ever see a complete file.
        let vacuumed = with_suffix(&self.path, ".backup");
        let incoming = with_suffix(backup_path, ".tmp");
        remove_if_exists(&vacuumed)?;
        let result = self.write_backup(&vacuumed, &incoming, backup_path).await;
        let _ = remove_if_exists(&vacuumed);
        if result.is_err() {
            let _ = remove_if_exists(&incoming);
        }
        result
    }

    async fn write_backup(
        &self,
        vacuumed: &Path,
        incoming: &Path,
        backup_path: &Path,
    ) -> Result<()> {
        let vacuumed_str = vacuumed
            .to_str()
            .ok_or("The database path isn't valid Unicode")?;
        sqlx::query("VACUUM INTO ?")
            .bind(vacuumed_str)
            .execute(&self.pool)
            .await?;
        let mut output = File::create(incoming)?;
        io::copy(&mut File::open(vacuumed)?, &mut output)?;
        output.sync_all()?;
        drop(output);
        fs::rename(incoming, backup_path)?;
        Ok(())
    }

    /// The current state of all players, which is as of the latest finalized tournament
    pub async fn latest(&self) -> Result<TournamentRatingSnapshot> {
        let latest = self.latest_before(i64::MAX).await?;
        self.load_or_empty(latest).await
    }

    /// The states of all players before and after a finalized tournament, which is the latest one
    /// by default. The state before is [`None`] if there was nothing before it.
    pub async fn before_and_after(
        &self,
        tournament: Option<SendouId>,
    ) -> Result<(Option<TournamentRatingSnapshot>, TournamentRatingSnapshot)> {
        let after = match tournament {
            Some(tournament) => Some(self.finalized_id(tournament).await?),
            None => self.latest_before(i64::MAX).await?,
        };
        let before = match after {
            Some(after) => self.latest_before(after).await?,
            None => None,
        };
        let before = match before {
            Some(before) => Some(self.load(before).await?),
            None => None,
        };
        Ok((before, self.load_or_empty(after).await?))
    }

    /// The state of all players after a finalized tournament
    pub async fn after(&self, tournament: SendouId) -> Result<TournamentRatingSnapshot> {
        self.load(self.finalized_id(tournament).await?).await
    }

    async fn finalized_id(&self, tournament: SendouId) -> Result<i64> {
        sqlx::query_scalar(
            "SELECT id FROM tournaments WHERE sendou_id = ? AND status = 'finalized'",
        )
        .bind(tournament)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| format!("Tournament {tournament} isn't finalized in the database").into())
    }

    async fn latest_before(&self, id: i64) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM tournaments WHERE status = 'finalized' AND id < ? ORDER BY id DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn load_or_empty(&self, id: Option<i64>) -> Result<TournamentRatingSnapshot> {
        match id {
            Some(id) => self.load(id).await,
            None => Ok(TournamentRatingSnapshot::default()),
        }
    }

    async fn load(&self, id: i64) -> Result<TournamentRatingSnapshot> {
        let rows: Vec<PlayerRow> = sqlx::query_as(
            "SELECT sendou_id, legacy_name, display_name, language, rating, deviation, volatility, calced, since_played
            FROM ratings JOIN players ON players.id = ratings.player_id
            WHERE tournament_id = ?
            ORDER BY player_id",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let mut db = TournamentRatingSnapshot {
            players: rows.into_iter().map(Into::into).collect(),
        };
        db.sort();
        Ok(db)
    }

    /// Imports snapshots, in order from oldest to newest
    pub async fn import(&self, snapshots: &[(String, TournamentRatingSnapshot)]) -> Result<()> {
        let mut tx = self.begin().await?;
        let existing: i64 = sqlx::query_scalar("SELECT count(*) FROM tournaments")
            .fetch_one(&mut *tx)
            .await?;
        if existing != 0 {
            return Err("Can only import into a database without any tournaments".into());
        }
        for (name, db) in snapshots {
            let id = sqlx::query_scalar(
                "INSERT INTO tournaments (name, status, finalized_at) VALUES (?, 'finalized', unixepoch()) RETURNING id",
            )
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            for player in &db.players {
                upsert_player(
                    &mut tx,
                    &player.id,
                    player.display_name.as_deref(),
                    player.language,
                    None,
                )
                .await?;
            }
            insert_ratings(&mut tx, id, db).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Fails if there's an ongoing tournament
    pub async fn check_no_ongoing(&self) -> Result<()> {
        let ongoing: Option<SendouId> =
            sqlx::query_scalar("SELECT sendou_id FROM tournaments WHERE status = 'ongoing'")
                .fetch_optional(&self.pool)
                .await?;
        match ongoing {
            Some(id) => Err(ongoing_error(id)),
            None => Ok(()),
        }
    }

    /// Changes the ID of a player, returning false if the new ID is already taken
    pub async fn rename_legacy_player(
        &self,
        old_name: &str,
        new_id: &PlayerId,
        new_display_name: Option<&str>,
    ) -> Result<bool> {
        let (sendou_id, legacy_name) = split_player_id(new_id);
        let mut tx = self.begin().await?;
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM players
                WHERE (sendou_id = ?1 OR legacy_name = ?2) AND legacy_name IS NOT ?3
            )",
        )
        .bind(sendou_id)
        .bind(legacy_name)
        .bind(old_name)
        .fetch_one(&mut *tx)
        .await?;
        if taken {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE players SET sendou_id = ?, legacy_name = ?, display_name = ? WHERE legacy_name = ?",
        )
        .bind(sendou_id)
        .bind(legacy_name)
        .bind(new_display_name)
        .bind(old_name)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn set_language(&self, discord_id: UserId, language: Language) -> Result<()> {
        sqlx::query("UPDATE players SET language = ? WHERE discord_id = ?")
            .bind(language.id())
            .bind(discord_id.get() as i64)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Starts, resumes, or redoes a tournament, depending on its current status
    pub async fn begin_tournament(
        &self,
        tournament: SendouId,
        name: &str,
    ) -> Result<(TournamentStore, BeginMode)> {
        let mut tx = self.begin().await?;
        let other_ongoing: Option<SendouId> = sqlx::query_scalar(
            "SELECT sendou_id FROM tournaments WHERE status = 'ongoing' AND sendou_id <> ?",
        )
        .bind(tournament)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(other) = other_ongoing {
            return Err(ongoing_error(other));
        }

        let existing: Option<(i64, String)> =
            sqlx::query_as("SELECT id, status FROM tournaments WHERE sendou_id = ?")
                .bind(tournament)
                .fetch_optional(&mut *tx)
                .await?;
        let (id, mode) = match existing {
            None => {
                let id = sqlx::query_scalar(
                    "INSERT INTO tournaments (sendou_id, name, status) VALUES (?, ?, 'ongoing') RETURNING id",
                )
                .bind(tournament)
                .bind(name)
                .fetch_one(&mut *tx)
                .await?;
                (id, BeginMode::Start)
            }
            Some((id, status)) if status == "ongoing" => (id, BeginMode::Resume),
            Some((id, _)) => {
                let latest: i64 = sqlx::query_scalar("SELECT max(id) FROM tournaments")
                    .fetch_one(&mut *tx)
                    .await?;
                if id != latest {
                    return Err(format!(
                        "Tournament {tournament} can't be redone, because later tournaments build on its results"
                    )
                    .into());
                }
                sqlx::query("DELETE FROM matches WHERE tournament_id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM ignored_matches WHERE tournament_id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "UPDATE tournament_teams SET checked_in = 0, channel_id = NULL WHERE tournament_id = ?",
                )
                .bind(id)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE tournaments SET status = 'ongoing', name = ?, started_at = unixepoch() WHERE id = ?",
                )
                .bind(name)
                .bind(id)
                .execute(&mut *tx)
                .await?;
                (id, BeginMode::Redo)
            }
        };
        tx.commit().await?;
        let store = TournamentStore {
            store: self.clone(),
            id,
        };
        Ok((store, mode))
    }

    /// Gives up on an ongoing tournament. If it was being redone, its previous results are kept.
    /// Returns whether that was the case.
    pub async fn abandon_tournament(&self, tournament: SendouId) -> Result<bool> {
        let mut tx = self.begin().await?;
        let existing: Option<(i64, bool)> = sqlx::query_as(
            "SELECT id, finalized_at IS NOT NULL FROM tournaments WHERE sendou_id = ? AND status = 'ongoing'",
        )
        .bind(tournament)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, redo)) = existing else {
            return Err(format!("Tournament {tournament} isn't ongoing").into());
        };
        sqlx::query(if redo {
            "UPDATE tournaments SET status = 'finalized' WHERE id = ?"
        } else {
            "DELETE FROM tournaments WHERE id = ?"
        })
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(redo)
    }
}

impl TournamentStore {
    /// The state of all players before this tournament
    pub async fn base(&self) -> Result<TournamentRatingSnapshot> {
        let base = self.store.latest_before(self.id).await?;
        self.store.load_or_empty(base).await
    }

    /// Saves the teams, returning what's now known about each, which will include anything saved
    /// before a crash
    pub async fn save_teams(&self, teams: &[NewTeam<'_>]) -> Result<HashMap<SendouId, SavedTeam>> {
        let mut tx = self.store.begin().await?;
        let mut result = HashMap::with_capacity(teams.len());
        for team in teams {
            let player_id = upsert_player(
                &mut tx,
                &PlayerId::Sendou(team.user_id),
                Some(team.player_name),
                None,
                Some(team.discord_id),
            )
            .await?;
            let language: Option<String> =
                sqlx::query_scalar("SELECT language FROM players WHERE id = ?")
                    .bind(player_id)
                    .fetch_one(&mut *tx)
                    .await?;
            // What's saved is about the team's player, so it's all outdated if that changes
            let (seed_rating, seed_deviation, channel_id): (f64, f64, Option<i64>) =
                sqlx::query_as(
                    "INSERT INTO tournament_teams AS t (tournament_id, team_id, player_id, seed_rating, seed_deviation)
                    VALUES (?, ?, ?, ?, ?)
                    ON CONFLICT (tournament_id, team_id) DO UPDATE SET
                        player_id = excluded.player_id,
                        seed_rating = iif(t.player_id = excluded.player_id, t.seed_rating, excluded.seed_rating),
                        seed_deviation = iif(t.player_id = excluded.player_id, t.seed_deviation, excluded.seed_deviation),
                        channel_id = iif(t.player_id = excluded.player_id, t.channel_id, NULL)
                    RETURNING seed_rating, seed_deviation, channel_id",
                )
                .bind(self.id)
                .bind(team.team_id)
                .bind(player_id)
                .bind(team.seed_rating)
                .bind(team.seed_deviation)
                .fetch_one(&mut *tx)
                .await?;
            result.insert(
                team.team_id,
                SavedTeam {
                    seed_rating,
                    seed_deviation,
                    language: language.as_deref().and_then(Language::from_id),
                    channel_id: channel_id.map(|id| ChannelId::new(id as u64)),
                },
            );
        }
        tx.commit().await?;
        Ok(result)
    }

    pub async fn set_checked_in(&self, team: SendouId) -> Result<()> {
        sqlx::query(
            "UPDATE tournament_teams SET checked_in = 1 WHERE tournament_id = ? AND team_id = ?",
        )
        .bind(self.id)
        .bind(team)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    pub async fn set_channel(&self, team: SendouId, channel: ChannelId) -> Result<()> {
        sqlx::query(
            "UPDATE tournament_teams SET channel_id = ? WHERE tournament_id = ? AND team_id = ?",
        )
        .bind(channel.get() as i64)
        .bind(self.id)
        .bind(team)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    pub async fn clear_channels(&self) -> Result<()> {
        sqlx::query("UPDATE tournament_teams SET channel_id = NULL WHERE tournament_id = ?")
            .bind(self.id)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }

    /// Sets a player's language if they don't already have one
    pub async fn try_set_language(&self, user: SendouId, language: Language) -> Result<()> {
        sqlx::query("UPDATE players SET language = ? WHERE sendou_id = ? AND language IS NULL")
            .bind(language.id())
            .bind(user)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }

    pub async fn live_state(&self) -> Result<LiveState> {
        let completed: Vec<(SendouId, SendouId)> =
            sqlx::query_as("SELECT match_id, winner_team_id FROM matches WHERE tournament_id = ?")
                .bind(self.id)
                .fetch_all(&self.store.pool)
                .await?;
        let announced: Vec<(SendouId, SendouId)> = sqlx::query_as(
            "SELECT match_id, team_id FROM announcements JOIN matches USING (match_id) WHERE tournament_id = ?",
        )
        .bind(self.id)
        .fetch_all(&self.store.pool)
        .await?;
        let ignored: Vec<SendouId> =
            sqlx::query_scalar("SELECT match_id FROM ignored_matches WHERE tournament_id = ?")
                .bind(self.id)
                .fetch_all(&self.store.pool)
                .await?;
        Ok(LiveState {
            completed_matches: completed.into_iter().collect(),
            announced: announced.into_iter().collect(),
            ignored_matches: ignored.into_iter().collect(),
        })
    }

    pub async fn record_match(
        &self,
        match_id: SendouId,
        team1: SendouId,
        team2: SendouId,
        winner: SendouId,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO matches (match_id, tournament_id, team1_id, team2_id, winner_team_id)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (match_id) DO UPDATE SET
                team1_id = excluded.team1_id,
                team2_id = excluded.team2_id,
                winner_team_id = excluded.winner_team_id",
        )
        .bind(match_id)
        .bind(self.id)
        .bind(team1)
        .bind(team2)
        .bind(winner)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    /// Forgets about a match that's no longer complete
    pub async fn reopen_match(&self, match_id: SendouId) -> Result<()> {
        sqlx::query("DELETE FROM matches WHERE match_id = ?")
            .bind(match_id)
            .execute(&self.store.pool)
            .await?;
        Ok(())
    }

    pub async fn mark_announced(&self, match_id: SendouId, team: SendouId) -> Result<()> {
        // The match may have been reopened or ignored while the announcement was being sent
        sqlx::query(
            "INSERT OR IGNORE INTO announcements (match_id, team_id)
            SELECT match_id, ? FROM matches WHERE match_id = ?",
        )
        .bind(team)
        .bind(match_id)
        .execute(&self.store.pool)
        .await?;
        Ok(())
    }

    pub async fn ignore_match(&self, match_id: SendouId) -> Result<()> {
        let mut tx = self.store.begin().await?;
        sqlx::query(
            "INSERT OR IGNORE INTO ignored_matches (tournament_id, match_id) VALUES (?, ?)",
        )
        .bind(self.id)
        .bind(match_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM matches WHERE match_id = ? AND tournament_id = ?")
            .bind(match_id)
            .bind(self.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Saves the final ratings and marks the tournament as finalized
    pub async fn finalize(&self, db: &TournamentRatingSnapshot) -> Result<()> {
        let mut tx = self.store.begin().await?;
        sqlx::query("DELETE FROM ratings WHERE tournament_id = ?")
            .bind(self.id)
            .execute(&mut *tx)
            .await?;
        insert_ratings(&mut tx, self.id, db).await?;
        let updated = sqlx::query(
            "UPDATE tournaments SET status = 'finalized', finalized_at = unixepoch() WHERE id = ? AND status = 'ongoing'",
        )
        .bind(self.id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err("The tournament being finalized is no longer ongoing".into());
        }
        tx.commit().await?;
        Ok(())
    }
}

fn ongoing_error(id: SendouId) -> Error {
    format!(
        "Tournament {id} is still ongoing. Finish it with `sendou {id}`, or give up on it with `abandon {id}`."
    )
    .into()
}

fn split_player_id(id: &PlayerId) -> (Option<SendouId>, Option<&str>) {
    match id {
        PlayerId::Sendou(id) => (Some(*id), None),
        PlayerId::LegacyName(name) => (None, Some(name)),
    }
}

async fn upsert_player(
    conn: &mut SqliteConnection,
    id: &PlayerId,
    display_name: Option<&str>,
    language: Option<Language>,
    discord_id: Option<UserId>,
) -> Result<i64> {
    let (sendou_id, legacy_name) = split_player_id(id);
    Ok(sqlx::query_scalar(
        "INSERT INTO players AS p (sendou_id, legacy_name, display_name, language, discord_id)
        VALUES (?, ?, ?, ?, ?)
        ON CONFLICT DO UPDATE SET
            display_name = coalesce(excluded.display_name, p.display_name),
            language = coalesce(excluded.language, p.language),
            discord_id = coalesce(excluded.discord_id, p.discord_id)
        RETURNING id",
    )
    .bind(sendou_id)
    .bind(legacy_name)
    .bind(display_name)
    .bind(language.map(|lang| lang.id()))
    .bind(discord_id.map(|id| id.get() as i64))
    .fetch_one(conn)
    .await?)
}

/// Inserts the ratings of players that are already in the database
async fn insert_ratings(
    conn: &mut SqliteConnection,
    tournament_id: i64,
    db: &TournamentRatingSnapshot,
) -> Result<()> {
    for player in &db.players {
        let (sendou_id, legacy_name) = split_player_id(&player.id);
        let inserted = sqlx::query(
            "INSERT INTO ratings (tournament_id, player_id, rating, deviation, volatility, calced, since_played)
            SELECT ?, id, ?, ?, ?, ?, ? FROM players WHERE sendou_id = ? OR legacy_name = ?",
        )
        .bind(tournament_id)
        .bind(player.rating.rating)
        .bind(player.rating.deviation)
        .bind(player.rating.volatility)
        .bind(player.calced)
        .bind(player.since_played)
        .bind(sendou_id)
        .bind(legacy_name)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if inserted != 1 {
            return Err(format!("{} isn't in the database", player.display_name()).into());
        }
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut result = OsString::from(path);
    result.push(suffix);
    result.into()
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use tempfile::TempDir;

    const BASE: [(SendouId, f64); 2] = [(1, 1600.0), (2, 1400.0)];

    fn database(players: &[(SendouId, f64)]) -> TournamentRatingSnapshot {
        let players = players.iter().map(|&(id, rating)| SwitzerlandPlayer {
            id: PlayerId::Sendou(id),
            display_name: Some(format!("Player {id}")),
            calced: true,
            rating: Glicko2Rating {
                rating,
                deviation: 100.0,
                volatility: 0.06,
            },
            ..Default::default()
        });
        TournamentRatingSnapshot {
            players: players.collect(),
        }
    }

    fn ratings(db: &TournamentRatingSnapshot) -> Vec<(SendouId, f64)> {
        db.players
            .iter()
            .map(|p| (p.id.unwrap_sendou(), p.rating.rating))
            .collect()
    }

    fn team(team_id: SendouId, user_id: SendouId, seed_rating: f64) -> NewTeam<'static> {
        NewTeam {
            team_id,
            user_id,
            discord_id: UserId::new(u64::from(user_id) + 1000),
            player_name: "Name",
            seed_rating,
            seed_deviation: 300.0,
        }
    }

    /// A database with one imported snapshot
    async fn setup() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::create(dir.path().join("sub/db.db")).await.unwrap();
        store
            .import(&[("base".into(), database(&BASE))])
            .await
            .unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn opening() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("db.db");
        let error = Store::open(path.clone()).await.unwrap_err().to_string();
        assert!(error.contains(path.to_str().unwrap()));
        assert!(!path.exists());
        Store::create(path.clone()).await.unwrap();
        assert!(Store::create(path).await.is_err());
    }

    #[tokio::test]
    async fn import_only_once() {
        let (_dir, store) = setup().await;
        let again = [("again".to_string(), database(&[(1, 1.0)]))];
        assert!(store.import(&again).await.is_err());
        assert_eq!(ratings(&store.latest().await.unwrap()), BASE);
    }

    #[tokio::test]
    async fn start_resume_redo() {
        let (_dir, store) = setup().await;
        let (run, mode) = store.begin_tournament(10, "Ten").await.unwrap();
        assert_eq!(mode, BeginMode::Start);
        run.save_teams(&[team(5, 1, 1500.0)]).await.unwrap();
        run.record_match(100, 5, 6, 5).await.unwrap();
        run.mark_announced(100, 5).await.unwrap();
        run.ignore_match(101).await.unwrap();
        run.set_channel(5, ChannelId::new(77)).await.unwrap();
        assert!(store.begin_tournament(11, "Eleven").await.is_err());

        store.close().await;
        let store = Store::open(store.path).await.unwrap();
        let (run, mode) = store.begin_tournament(10, "Ten").await.unwrap();
        assert_eq!(mode, BeginMode::Resume);
        let state = run.live_state().await.unwrap();
        assert_eq!(state.completed_matches, HashMap::from([(100, 5)]));
        assert_eq!(state.announced, HashSet::from([(100, 5)]));
        assert_eq!(state.ignored_matches, HashSet::from([101]));
        // The seed given the first time is kept
        let teams = run.save_teams(&[team(5, 1, 1700.0)]).await.unwrap();
        assert_eq!(teams[&5].seed_rating, 1500.0);
        assert_eq!(teams[&5].channel_id, Some(ChannelId::new(77)));

        let finalized = [(1, 1650.0), (2, 1350.0)];
        run.finalize(&database(&finalized)).await.unwrap();
        assert!(run.finalize(&database(&[])).await.is_err());
        assert_eq!(ratings(&store.latest().await.unwrap()), finalized);

        let (run, mode) = store.begin_tournament(10, "Ten").await.unwrap();
        assert_eq!(mode, BeginMode::Redo);
        let state = run.live_state().await.unwrap();
        assert!(state.completed_matches.is_empty());
        assert!(state.announced.is_empty());
        assert!(state.ignored_matches.is_empty());
        assert_eq!(ratings(&run.base().await.unwrap()), BASE);
        let teams = run.save_teams(&[team(5, 1, 1700.0)]).await.unwrap();
        assert_eq!(teams[&5].seed_rating, 1500.0);
        assert_eq!(teams[&5].channel_id, None);

        // An interrupted redo doesn't lose the old results
        assert!(store.abandon_tournament(10).await.unwrap());
        assert_eq!(ratings(&store.latest().await.unwrap()), finalized);

        let (run, _) = store.begin_tournament(10, "Ten").await.unwrap();
        run.finalize(&database(&[(1, 1610.0)])).await.unwrap();
        let (before, after) = store.before_and_after(Some(10)).await.unwrap();
        assert_eq!(ratings(&before.unwrap()), BASE);
        assert_eq!(ratings(&after), [(1, 1610.0)]);
    }

    #[tokio::test]
    async fn only_latest_can_be_redone() {
        let (_dir, store) = setup().await;
        for id in [10, 11] {
            let (run, _) = store.begin_tournament(id, "Name").await.unwrap();
            run.finalize(&database(&[(1, 1650.0)])).await.unwrap();
        }
        assert!(store.begin_tournament(10, "Name").await.is_err());
        store.check_no_ongoing().await.unwrap();
        let (_, mode) = store.begin_tournament(11, "Name").await.unwrap();
        assert_eq!(mode, BeginMode::Redo);
        assert!(store.check_no_ongoing().await.is_err());
    }

    #[tokio::test]
    async fn abandon() {
        let (_dir, store) = setup().await;
        let (run, _) = store.begin_tournament(10, "Ten").await.unwrap();
        run.save_teams(&[team(5, 3, 1500.0)]).await.unwrap();
        run.record_match(100, 5, 6, 5).await.unwrap();
        assert!(store.abandon_tournament(11).await.is_err());
        assert!(!store.abandon_tournament(10).await.unwrap());
        let (run, mode) = store.begin_tournament(10, "Ten").await.unwrap();
        assert_eq!(mode, BeginMode::Start);
        assert!(run.live_state().await.unwrap().completed_matches.is_empty());
    }

    #[tokio::test]
    async fn failed_finalize_changes_nothing() {
        let (_dir, store) = setup().await;
        let (run, _) = store.begin_tournament(10, "Ten").await.unwrap();
        // Player 99 was never saved
        let db = database(&[(1, 1650.0), (99, 1.0)]);
        assert!(run.finalize(&db).await.is_err());
        let (_, mode) = store.begin_tournament(10, "Ten").await.unwrap();
        assert_eq!(mode, BeginMode::Resume);
        assert_eq!(ratings(&store.latest().await.unwrap()), BASE);
    }

    #[tokio::test]
    async fn reopened_and_ignored_matches() {
        let (_dir, store) = setup().await;
        let (run, _) = store.begin_tournament(10, "Ten").await.unwrap();
        for id in [100, 101] {
            run.record_match(id, 5, 6, 5).await.unwrap();
            run.mark_announced(id, 5).await.unwrap();
        }
        // Correcting the winner doesn't announce the match again
        run.record_match(100, 5, 6, 6).await.unwrap();
        let state = run.live_state().await.unwrap();
        assert_eq!(state.completed_matches[&100], 6);
        assert!(state.announced.contains(&(100, 5)));

        run.reopen_match(100).await.unwrap();
        run.ignore_match(101).await.unwrap();
        // Finished sending too late
        run.mark_announced(100, 6).await.unwrap();
        let state = run.live_state().await.unwrap();
        assert!(state.completed_matches.is_empty());
        assert!(state.announced.is_empty());
        assert_eq!(state.ignored_matches, HashSet::from([101]));
    }

    #[tokio::test]
    async fn languages() {
        let (_dir, store) = setup().await;
        let (run, _) = store.begin_tournament(10, "Ten").await.unwrap();
        let teams = [team(5, 3, 1500.0)];
        assert!(run.save_teams(&teams).await.unwrap()[&5].language.is_none());
        run.try_set_language(3, Language::German).await.unwrap();
        store
            .set_language(UserId::new(1003), Language::Dutch)
            .await
            .unwrap();
        run.try_set_language(3, Language::German).await.unwrap();
        let language = run.save_teams(&teams).await.unwrap()[&5].language;
        assert!(language == Some(Language::Dutch));
        // Finalizing with data from when the tournament started doesn't revert the language
        run.finalize(&database(&[(3, 1500.0)])).await.unwrap();
        assert!(store.latest().await.unwrap().players[0].language == Some(Language::Dutch));
    }

    #[tokio::test]
    async fn rename() {
        let dir = TempDir::new().unwrap();
        let store = Store::create(dir.path().join("db.db")).await.unwrap();
        let mut db = database(&BASE);
        db.players[1].id = PlayerId::LegacyName("Legacy".into());
        store.import(&[("base".into(), db)]).await.unwrap();
        for (id, expected) in [(1, false), (2, true)] {
            let renamed = store
                .rename_legacy_player("Legacy", &PlayerId::Sendou(id), Some("New"))
                .await
                .unwrap();
            assert_eq!(renamed, expected);
        }
        assert_eq!(ratings(&store.latest().await.unwrap()), BASE);
    }

    #[tokio::test]
    async fn backup() {
        let (dir, store) = setup().await;
        assert!(store.backup(&store.path).await.is_err());
        let backup_dir = dir.path().join("backup");
        let backup_path = backup_dir.join("backup.db");
        for _ in 0..2 {
            store.backup(&backup_path).await.unwrap();
        }
        let files = fs::read_dir(&backup_dir)
            .unwrap()
            .map(|x| x.unwrap().file_name())
            .collect::<Vec<_>>();
        assert_eq!(files, ["backup.db"]);
        assert!(!with_suffix(&store.path, ".backup").exists());
        let backup = Store::open(backup_path).await.unwrap();
        assert_eq!(ratings(&backup.latest().await.unwrap()), BASE);
    }
}
