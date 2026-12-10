mod cbor;
mod store;

use crate::error::{ErrorKind, Result};
use crate::sendou::SendouId;
use crate::sendou::lang::Language;
use hashlink::LinkedHashMap;
use itertools::Itertools;
use serde::Deserialize;
use skillratings::glicko2::Glicko2Rating;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::env::VarError;
use std::num::NonZeroU32;
use std::path::PathBuf;

pub use cbor::read_cbor;
pub use store::{BeginMode, LiveState, NewTeam, SavedTeam, Store, TournamentStore};

pub type SwitzerlandPlayerMap = LinkedHashMap<PlayerId, SwitzerlandPlayer>;

/// A snapshot of all players, sorted by rating
#[derive(Debug, Clone, Default)]
pub struct TournamentRatingSnapshot {
    pub players: Vec<SwitzerlandPlayer>,
}

#[derive(Deserialize, Debug, Clone, Default)]
pub struct SwitzerlandPlayer {
    #[serde(alias = "name")]
    pub id: PlayerId,
    pub display_name: Option<String>,
    pub language: Option<Language>,
    #[serde(default)]
    pub calced: bool,
    #[serde(default)]
    pub since_played: u32,
    #[serde(skip)]
    pub rank: Option<NonZeroU32>,
    #[serde(flatten)]
    pub rating: Glicko2Rating,
    #[serde(skip)]
    pub unrated: bool,
}

#[derive(Deserialize, Debug, Clone, Hash, Eq, PartialEq)]
#[serde(untagged)]
pub enum PlayerId {
    Sendou(SendouId),
    LegacyName(String),
}

impl SwitzerlandPlayer {
    pub fn sendou_id(&self) -> Option<SendouId> {
        if let PlayerId::Sendou(id) = self.id {
            Some(id)
        } else {
            None
        }
    }

    pub fn display_name(&self) -> Cow<'_, str> {
        self.display_name.as_deref().map_or_else(
            || match &self.id {
                PlayerId::Sendou(id) => Cow::Owned(id.to_string()),
                PlayerId::LegacyName(name) => Cow::Borrowed(name.as_str()),
            },
            Cow::Borrowed,
        )
    }

    pub fn show_rank(&self) -> bool {
        !self.unrated && self.calced
    }

    pub fn descending_rating_order_cmp(&self, other: &Self) -> Ordering {
        other.rating.rating.total_cmp(&self.rating.rating)
    }
}

impl PlayerId {
    pub fn unwrap_sendou(&self) -> SendouId {
        if let PlayerId::Sendou(id) = self
            && *id != 0
        {
            *id
        } else {
            panic!("Not a valid Sendou ID: {self:?}")
        }
    }
}

impl Default for PlayerId {
    fn default() -> Self {
        PlayerId::Sendou(0)
    }
}

impl TournamentRatingSnapshot {
    pub fn new_from_map(map: SwitzerlandPlayerMap) -> Self {
        let mut result = Self {
            players: map
                .into_iter()
                .map(|(_, v)| v)
                .filter(|x| !x.unrated)
                .collect(),
        };
        result.sort();
        result
    }

    pub fn sort(&mut self) {
        self.players
            .sort_by(SwitzerlandPlayer::descending_rating_order_cmp);
        self.init_rank();
    }

    fn init_rank(&mut self) {
        let mut rank = 1;
        for player in self.players.iter_mut() {
            if player.show_rank() {
                player.rank =
                    Some(NonZeroU32::new(rank).expect("Why are there 4 billion players?"));
                rank += 1;
            } else {
                player.rank = None;
            }
        }
    }

    pub fn into_map(self) -> SwitzerlandPlayerMap {
        self.players
            .into_iter()
            .map(|x| (x.id.clone(), x))
            .collect()
    }

    pub fn for_each_matching_mut(
        &mut self,
        queries: &Vec<String>,
        allow_sendou_id: bool,
        mut action: impl FnMut(&mut Self, usize),
    ) {
        for query in queries {
            let closest_match = allow_sendou_id
                .then(|| query.parse::<SendouId>().ok())
                .flatten()
                .and_then(|query| {
                    self.players
                        .iter()
                        .position(|x| x.sendou_id() == Some(query))
                })
                .or_else(|| {
                    let query = query.to_lowercase();
                    self.players.iter().position_max_by_key(|x| {
                        totally_ordered::TotallyOrdered(strsim::jaro_winkler(
                            &query,
                            &x.display_name().to_lowercase(),
                        ))
                    })
                });
            if let Some(index) = closest_match {
                action(self, index);
            }
        }
    }

    pub fn query(
        mut self,
        queries: Option<&Vec<String>>,
        allow_sendou_id: bool,
    ) -> Vec<SwitzerlandPlayer> {
        if self.players.is_empty() {
            return self.players;
        }
        let Some(queries) = queries else {
            return self.players;
        };

        let mut results = Vec::with_capacity(queries.len());
        self.for_each_matching_mut(queries, allow_sendou_id, |db, idx| {
            results.push(db.players.remove(idx))
        });
        results
    }
}

/// The path to the SQLite database
pub fn database_path() -> Result<PathBuf> {
    resolve_database_path(env_path("DATABASE_PATH")?, dirs::data_local_dir())
}

/// The path to back the SQLite database up to, if any
pub fn database_backup_path() -> Result<Option<PathBuf>> {
    env_path("DATABASE_BACKUP_PATH")
}

fn env_path(var: &str) -> Result<Option<PathBuf>> {
    match dotenvy::var(var) {
        Ok(path) => Ok(non_blank_path(&path)),
        Err(dotenvy::Error::EnvVar(VarError::NotPresent)) => Ok(None),
        Err(err) => Err(ErrorKind::InvalidEnv(var.to_string(), Box::new(err)).into()),
    }
}

fn non_blank_path(path: &str) -> Option<PathBuf> {
    (!path.trim().is_empty()).then(|| path.into())
}

fn resolve_database_path(
    database_path: Option<PathBuf>,
    data_dir: Option<PathBuf>,
) -> Result<PathBuf> {
    database_path
        .or_else(|| data_dir.map(|dir| dir.join("switzerland-power-calc").join("switzerland.db")))
        .ok_or_else(|| ErrorKind::MissingEnv("DATABASE_PATH".to_string()).into())
}

#[cfg(test)]
mod test {
    use super::{non_blank_path, resolve_database_path};
    use std::path::{Path, PathBuf};

    #[test]
    fn database_path() {
        let data_dir = || Some(PathBuf::from("data"));
        let default = Path::new("data/switzerland-power-calc/switzerland.db");
        assert_eq!(resolve_database_path(None, data_dir()).unwrap(), default);
        assert_eq!(
            resolve_database_path(non_blank_path(" "), data_dir()).unwrap(),
            default
        );
        let overridden = non_blank_path("some where/db.db");
        assert_eq!(
            resolve_database_path(overridden, data_dir()).unwrap(),
            Path::new("some where/db.db")
        );
        assert!(resolve_database_path(None, None).is_err());
    }
}
