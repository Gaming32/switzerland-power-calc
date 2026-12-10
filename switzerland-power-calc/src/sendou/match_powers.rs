use crate::db::SwitzerlandPlayer;
use crate::format_player_simply;
use crate::sendou::SendouId;
use itertools::Itertools;
use serenity::all::{CommandOptionType, CreateCommand, CreateCommandOption, Permissions};
use std::collections::HashMap;
use std::num::NonZeroU32;

pub const POWERS_BEFORE_COMMAND: &str = "powers-before";
pub const POWER_CHANGES_COMMAND: &str = "power-changes";

pub type MatchPowersMap = HashMap<SendouId, MatchPowers>;

/// The powers of the players in a match. The players' ranks are their estimated ranks, and are only
/// present if they should be shown.
#[derive(Clone, Debug)]
pub struct MatchPowers {
    pub before: [SwitzerlandPlayer; 2],
    /// [`None`] if the match doesn't have a result that counts (yet)
    pub changes: Option<[PowerChange; 2]>,
}

#[derive(Clone, Debug)]
pub struct PowerChange {
    pub old_player: SwitzerlandPlayer,
    pub new_player: SwitzerlandPlayer,
}

impl PowerChange {
    /// `rank_change` should only be specified if it should be shown
    pub fn new(
        old_player: &SwitzerlandPlayer,
        new_player: &SwitzerlandPlayer,
        rank_change: Option<(usize, usize)>,
    ) -> Self {
        Self {
            old_player: with_estimated_rank(old_player, rank_change.map(|(old, _)| old)),
            new_player: with_estimated_rank(new_player, rank_change.map(|(_, new)| new)),
        }
    }
}

pub fn create_match_power_commands() -> [CreateCommand; 2] {
    [
        (
            POWERS_BEFORE_COMMAND,
            "Shows the powers of both players before a match",
        ),
        (
            POWER_CHANGES_COMMAND,
            "Shows how the powers of both players changed from a match",
        ),
    ]
    .map(|(name, description)| {
        CreateCommand::new(name)
            .description(description)
            .default_member_permissions(Permissions::ADMINISTRATOR)
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    "match-id",
                    "The sendou.ink ID of the match",
                )
                .min_int_value(1)
                .required(true),
            )
    })
}

/// Responds to one of the commands, or returns [`None`] if it's some other command
pub fn match_power_response(
    command: &str,
    match_id: Option<SendouId>,
    powers: &MatchPowersMap,
) -> Option<String> {
    if command != POWERS_BEFORE_COMMAND && command != POWER_CHANGES_COMMAND {
        return None;
    }
    let Some(powers) = match_id.and_then(|id| powers.get(&id)) else {
        return Some(
            "That isn't a match in this tournament, its players aren't known yet, or it's being ignored."
                .into(),
        );
    };
    Some(if command == POWERS_BEFORE_COMMAND {
        powers.before.iter().map(format_power_before).join("\n")
    } else if let Some(changes) = &powers.changes {
        changes.iter().map(format_power_change).join("\n")
    } else {
        "That match doesn't have a result yet.".into()
    })
}

fn format_power_before(player: &SwitzerlandPlayer) -> String {
    if !player.calced {
        return format!("- {}: uncalced", player.display_name());
    }
    format_player_simply(None, player, true, false)
}

fn format_power_change(change: &PowerChange) -> String {
    let PowerChange {
        old_player,
        new_player,
    } = change;
    if !new_player.calced {
        return format!("- {}: still uncalced", new_player.display_name());
    }
    format_player_simply(Some(old_player), new_player, true, false)
}

/// Replaces the rank, which is otherwise from before the tournament. `rank` should only be
/// specified if it should be shown.
pub fn with_estimated_rank(player: &SwitzerlandPlayer, rank: Option<usize>) -> SwitzerlandPlayer {
    SwitzerlandPlayer {
        rank: rank
            .and_then(|rank| u32::try_from(rank).ok())
            .and_then(NonZeroU32::new),
        ..player.clone()
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use skillratings::glicko2::Glicko2Rating;

    fn player(rating: f64, calced: bool) -> SwitzerlandPlayer {
        SwitzerlandPlayer {
            display_name: Some("Player".into()),
            calced,
            rank: NonZeroU32::new(99), // Should never be used
            rating: Glicko2Rating {
                rating,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn before() {
        let format =
            |calced, rank| format_power_before(&with_estimated_rank(&player(1600.0, calced), rank));
        assert_eq!(format(false, Some(1)), "- Player: uncalced");
        assert_eq!(format(true, None), "- Player: 1600.0 SP");
        assert_eq!(format(true, Some(3)), "- Player: 1600.0 SP; #3");
    }

    #[test]
    fn changes() {
        let format = |old_calced, new_calced, rank_change| {
            format_power_change(&PowerChange::new(
                &player(1600.0, old_calced),
                &player(1612.5, new_calced),
                rank_change,
            ))
        };
        assert_eq!(
            format(false, false, Some((2, 1))),
            "- Player: still uncalced"
        );
        assert_eq!(
            format(false, true, Some((u32::MAX as usize, 4))),
            "- Player: 1612.5 SP; #4"
        );
        assert_eq!(
            format(true, true, None),
            "- Player: 1600.0 SP → 1612.5 SP (+12.5)"
        );
        assert_eq!(
            format(true, true, Some((3, 2))),
            "- Player: 1600.0 SP → 1612.5 SP (+12.5); #3 → #2 ⇑"
        );
    }

    #[test]
    fn responses() {
        let uncalced = player(1600.0, false);
        let calced = with_estimated_rank(&player(1600.0, true), None);
        let powers = HashMap::from([
            (
                5,
                MatchPowers {
                    before: [uncalced.clone(), calced.clone()],
                    changes: None,
                },
            ),
            (
                6,
                MatchPowers {
                    before: [uncalced.clone(), calced.clone()],
                    changes: Some([
                        PowerChange::new(&uncalced, &uncalced, None),
                        PowerChange::new(&calced, &calced, None),
                    ]),
                },
            ),
        ]);
        let respond = |command, id| match_power_response(command, id, &powers);
        assert_eq!(respond("language", Some(5)), None);
        assert_eq!(
            respond(POWERS_BEFORE_COMMAND, Some(5)).unwrap(),
            "- Player: uncalced\n- Player: 1600.0 SP"
        );
        assert!(
            respond(POWER_CHANGES_COMMAND, Some(5))
                .unwrap()
                .contains("result yet")
        );
        assert_eq!(
            respond(POWER_CHANGES_COMMAND, Some(6)).unwrap(),
            "- Player: still uncalced\n- Player: 1600.0 SP → 1600.0 SP (+0.0)"
        );
        assert!(
            respond(POWERS_BEFORE_COMMAND, Some(7))
                .unwrap()
                .contains("isn't a match")
        );
    }
}
