//! Reading of the CBOR databases that predate SQLite

use crate::MAXIMUM_CALCED_RD;
use crate::db::{SwitzerlandPlayer, TournamentRatingSnapshot};
use crate::error::Result;
use serde::Deserialize;
use serde_repr::Deserialize_repr;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

#[derive(Deserialize)]
struct CborDatabase {
    players: Vec<SwitzerlandPlayer>,
    #[serde(default)]
    version: DbVersion,
}

#[derive(Deserialize_repr, Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Default)]
#[repr(u32)]
enum DbVersion {
    #[default]
    Old,
    AddedCalced,
}

pub fn read_cbor(file: &Path) -> Result<TournamentRatingSnapshot> {
    read_cbor_from(BufReader::new(File::open(file)?))
}

fn read_cbor_from(reader: impl Read) -> Result<TournamentRatingSnapshot> {
    let CborDatabase {
        mut players,
        version,
    } = serde_cbor::from_reader(reader)?;
    if version < DbVersion::AddedCalced {
        for player in &mut players {
            if player.rating.deviation <= MAXIMUM_CALCED_RD {
                player.calced = true;
            }
        }
    }
    let mut result = TournamentRatingSnapshot { players };
    result.sort();
    Ok(result)
}

#[cfg(test)]
mod test {
    use super::read_cbor_from;
    use crate::db::{PlayerId, TournamentRatingSnapshot};
    use serde_json::{Value, json};
    use std::num::NonZeroU32;

    fn read(value: Value) -> TournamentRatingSnapshot {
        read_cbor_from(&serde_cbor::to_vec(&value).unwrap()[..]).unwrap()
    }

    #[test]
    fn migrates_pre_calced_database() {
        let db = read(json!({"players": [
            {"name": "Legacy", "rating": 1400.0, "deviation": 100.0, "volatility": 0.06},
            {"id": 5, "display_name": "Five", "language": "fr-FR",
             "rating": 1600.0, "deviation": 200.0, "volatility": 0.05},
        ]}));
        assert_eq!(db.players[0].id, PlayerId::Sendou(5));
        assert!(!db.players[0].calced);
        assert_eq!(db.players[0].rank, None);
        assert_eq!(db.players[1].id, PlayerId::LegacyName("Legacy".into()));
        assert!(db.players[1].calced);
        assert_eq!(db.players[1].rank, NonZeroU32::new(1));
    }

    #[test]
    fn keeps_calced_of_current_database() {
        let db = read(json!({"version": 1, "players": [
            {"id": 5, "calced": false, "since_played": 3,
             "rating": 1600.0, "deviation": 100.0, "volatility": 0.05},
        ]}));
        assert!(!db.players[0].calced);
        assert_eq!(db.players[0].since_played, 3);
    }
}
