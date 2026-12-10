mod counts;
mod db;
mod error;
mod migration;
mod sendou;

use crate::db::{Store, SwitzerlandPlayer, SwitzerlandPlayerMap};
use crate::migration::MigrationStyle;
use crate::sendou::leaderboard::generate_leaderboard_messages;
use crate::sendou::{SendouId, migration_cli, sendou_cli};
use clap::Parser;
use error::{Error, Result};
use itertools::Itertools;
use skillratings::glicko2::Glicko2Rating;
use std::backtrace::BacktraceStatus;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;
use std::process::exit;
use switzerland_power_animated::{
    AnimationGenerator, AnimationLanguage, MatchOutcome, PowerStatus,
};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;

#[derive(clap::Parser, Debug)]
struct Args {
    #[command(subcommand)]
    command: Commands,
}

#[derive(clap::Subcommand, Debug)]
enum Commands {
    /// Initialize the power database
    Init,
    /// Create the power database from old CBOR databases
    Import {
        /// The paths to the CBOR databases, ordered from oldest to newest
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Query the database
    Query {
        /// The users to query. If none specified, query all
        query: Option<Vec<String>>,
        /// Output powers to more decimal places, as well as outputting the deviation and volatility
        #[arg(short, long)]
        verbose: bool,
    },
    /// Summarizes the differences between tournaments
    Compare {
        /// The sendou.ink ID of the old tournament. Defaults to the one before the new tournament.
        #[arg(long)]
        from: Option<SendouId>,
        /// The sendou.ink ID of the new tournament. Defaults to the latest one.
        #[arg(long)]
        to: Option<SendouId>,
        /// The users to query. If none specified, query all
        query: Option<Vec<String>>,
    },
    /// Automatically process a tournament being run on sendou.ink. Resumes the tournament if it's
    /// ongoing, or redoes it if it's already finalized.
    Sendou {
        /// The ID of the tournament on sendou.ink
        tournament_id: SendouId,
    },
    /// Give up on an ongoing tournament. If it was being redone, its previous results are kept.
    Abandon {
        /// The ID of the tournament on sendou.ink
        tournament_id: SendouId,
    },
    /// Migrate old string IDs to new Sendou-based IDs or to other names
    MigrateNames {
        /// The style of migration to perform
        style: MigrationStyle,
        /// The users to migrate. If none specified, query all
        query: Option<Vec<String>>,
    },
    /// Generate an animation
    Animate {
        /// The WebP quality to use for the animation between 0 and 100. For lossy, 0 gives the
        /// smallest size and 100 the largest. For lossless, this parameter is the amount of effort
        /// put into the compression: 0 is the fastest but gives larger files compared to the
        /// slowest, but best, 100.
        #[arg(short, long, default_value = "50", value_parser = clap::value_parser!(u8).range(..=100))]
        quality: u8,
        /// Use lossless encoding
        #[arg(long)]
        lossless: bool,
        #[arg(short, long, default_value = "USen")]
        lang: AnimationLanguage,
        /// The path to output the animation to
        output_path: PathBuf,
        /// The animation to generate
        #[command(subcommand)]
        animation: ParsedPowerStatus,
    },
    /// Generate a leaderboard message for display in Discord
    Leaderboard {
        /// The sendou.ink ID of an old tournament to compare with. Defaults to the one before the
        /// latest.
        #[arg(short, long)]
        comparison: Option<SendouId>,
        /// Splits the leaderboard into parts so it doesn't go over this length.
        #[arg(short, long)]
        max_message_length: Option<NonZeroUsize>,
    },
}

#[derive(clap::Subcommand, Debug)]
#[clap(flatten_help = true)]
enum ParsedPowerStatus {
    /// Generate a progress calculating animation
    #[clap(disable_help_flag = true)]
    Calculating {
        /// The previous percentage (0-100) of calculation progress
        #[arg(value_parser = clap::value_parser!(f64))]
        old_calc_percent: f64,
        /// The new percentage (0-100) of calculation progress
        #[arg(value_parser = clap::value_parser!(f64))]
        new_calc_percent: f64,
    },
    /// Generate a calculation complete animation
    #[clap(disable_help_flag = true)]
    Calculated {
        /// The percentage (0-100) of calculation progress immediately before finishing calcs
        #[arg(value_parser = clap::value_parser!(f64))]
        prev_calc_percent: f64,
        /// The calculated Switzerland Power
        power: f64,
        /// The estimated player rank
        #[arg(value_parser = clap::value_parser!(u32).range(1..))]
        rank: Option<u32>,
        /// The rank required for a player to be considered "top"
        top_rank: Option<u32>,
    },
    /// Generate a set played complete animation
    #[clap(disable_help_flag = true)]
    SetPlayed {
        /// The previous Switzerland Power
        old_power: f64,
        /// The updated Switzerland Power
        new_power: f64,
        /// The previous estimated player rank, new estimated rank, and rank considered to be "top"
        #[arg(short, long, num_args = 3, value_parser = clap::value_parser!(u32).range(1..))]
        rank_change: Option<Vec<u32>>,
        /// The matches that are won or lost
        #[arg(value_enum, num_args(2..=5))]
        matches: Vec<ParsedMatchOutcome>,
    },
}

impl From<ParsedPowerStatus> for PowerStatus {
    fn from(val: ParsedPowerStatus) -> Self {
        match val {
            ParsedPowerStatus::Calculating {
                old_calc_percent,
                new_calc_percent,
            } => PowerStatus::Calculating {
                old_calc_percent: old_calc_percent / 100.0,
                new_calc_percent: new_calc_percent / 100.0,
            },
            ParsedPowerStatus::Calculated {
                prev_calc_percent,
                power,
                rank,
                top_rank,
            } => PowerStatus::Calculated {
                prev_calc_percent: prev_calc_percent / 100.0,
                power,
                rank,
                top_rank: top_rank.unwrap_or_default(),
            },
            ParsedPowerStatus::SetPlayed {
                old_power,
                new_power,
                rank_change,
                matches,
            } => PowerStatus::SetPlayed {
                matches: matches
                    .into_iter()
                    .map_into::<MatchOutcome>()
                    .pad_using(5, |_| MatchOutcome::Unplayed)
                    .collect_array()
                    .unwrap(),
                old_power,
                new_power,
                rank_change: rank_change.as_ref().map(|x| (x[0], x[1])),
                top_rank: rank_change.map(|x| x[2]).unwrap_or_default(),
            },
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, clap::ValueEnum)]
enum ParsedMatchOutcome {
    Win,
    Lose,
}

impl From<ParsedMatchOutcome> for MatchOutcome {
    fn from(val: ParsedMatchOutcome) -> Self {
        match val {
            ParsedMatchOutcome::Win => MatchOutcome::Win,
            ParsedMatchOutcome::Lose => MatchOutcome::Lose,
        }
    }
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    if let Err(e) = run(args).await {
        eprintln!("{e}");
        if e.backtrace.status() == BacktraceStatus::Captured {
            eprintln!("{}", e.backtrace);
        }
        exit(1);
    }
}

async fn run(args: Args) -> Result<()> {
    use Commands::*;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::builder()
                .with_default_directive(LevelFilter::WARN.into())
                .from_env()?,
        )
        .init();
    match args.command {
        Init => {
            let path = db::database_path()?;
            Store::create(path.clone()).await?.close().await;
            println!("Initialized DB at {}", path.display());
        }
        Import { files } => {
            let snapshots = files
                .iter()
                .map(|file| {
                    let db = db::read_cbor(file).map_err(|err| {
                        Error::from(format!("Failed to read {}: {err}", file.display()))
                    })?;
                    let name = file.file_stem().unwrap_or_default();
                    Ok((name.to_string_lossy().into_owned(), db))
                })
                .collect::<Result<Vec<_>>>()?;
            let path = db::database_path()?;
            let store = Store::open_or_create(path.clone()).await?;
            store.import(&snapshots).await?;
            println!(
                "Imported {} database(s) into {}",
                snapshots.len(),
                path.display()
            );
            store
                .backup_or_warn(db::database_backup_path()?.as_deref())
                .await;
            store.close().await;
        }
        Query { query, verbose } => {
            let store = open_store().await?;
            let results = store.latest().await?.query(query.as_ref(), true);
            println!("Found {} players:", results.len());
            for player in results {
                if !verbose {
                    print_player_simply(None, &player, true, true);
                } else {
                    println!(
                        "  #{} {}: {:?}",
                        player.rank.map_or(0, NonZeroU32::get),
                        player.display_name(),
                        player.rating
                    );
                }
            }
        }
        Compare { from, to, query } => {
            let store = open_store().await?;
            let (before, after) = store.before_and_after(to).await?;
            let old_results = match from {
                Some(from) => store.after(from).await?,
                None => before.unwrap_or_default(),
            }
            .into_map();
            let new_results = after.query(query.as_ref(), true);
            println!("Found {} players:", new_results.len());
            summarize_differences(&old_results, &new_results);
        }
        Sendou { tournament_id } => {
            let store = open_store().await?;
            sendou_cli(&store, tournament_id).await?;
            store.close().await;
        }
        Abandon { tournament_id } => {
            let store = open_store().await?;
            if store.abandon_tournament(tournament_id).await? {
                println!("Stopped redoing tournament {tournament_id}. Its old results were kept.");
            } else {
                println!("Abandoned tournament {tournament_id}");
            }
            store.close().await;
        }
        MigrateNames { style, query } => {
            let store = open_store().await?;
            migration_cli(style, &store, query.as_ref()).await?;
            store.close().await;
        }
        Animate {
            quality,
            lossless,
            lang,
            output_path,
            animation,
        } => {
            let mut animation_generator = AnimationGenerator::new()?;
            {
                let config = animation_generator.webp_config_mut();
                config.quality = quality as f32;
                config.lossless = lossless as core::ffi::c_int;
            }

            println!("Generating animation...");
            let animation = animation_generator.generate(animation.into(), lang)?;

            println!("Saving animation...");
            if let Some(parent) = output_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&output_path, &*animation)?;

            println!("Saved animation to {}", output_path.display());
        }
        Leaderboard {
            comparison,
            max_message_length,
        } => {
            let store = open_store().await?;
            let (before, db) = store.before_and_after(None).await?;
            let old_players = match comparison {
                Some(comparison) => Some(store.after(comparison).await?),
                None => before,
            }
            .unwrap_or_else(|| db.clone())
            .into_map();
            let max_message_length = max_message_length.map(NonZeroUsize::get);
            let messages = generate_leaderboard_messages(
                &old_players,
                &db,
                &HashMap::new(),
                max_message_length.unwrap_or(usize::MAX),
            );
            if max_message_length.is_some() {
                for (index, message) in messages.into_iter().enumerate() {
                    if index > 0 {
                        println!();
                    }
                    println!("Message #{}:", index + 1);
                    println!("{message}");
                }
            } else {
                for message in messages {
                    println!("{message}");
                }
            }
        }
    }
    Ok(())
}

async fn open_store() -> Result<Store> {
    Store::open(db::database_path()?).await
}

pub const MAXIMUM_CALCED_RD: f64 = 170.0;

pub fn summarize_differences(
    old_results: &SwitzerlandPlayerMap,
    new_results: &Vec<SwitzerlandPlayer>,
) {
    for new_player in new_results {
        let old_result = old_results.get(&new_player.id);
        if let Some(old_result) = old_result
            && old_result.rating == new_player.rating
        {
            continue;
        }
        print_player_simply(old_result, new_player, true, true);
    }
}

pub fn print_player_simply(
    old_player: Option<&SwitzerlandPlayer>,
    new_player: &SwitzerlandPlayer,
    show_rank: bool,
    show_rd: bool,
) {
    println!(
        "{}",
        format_player_simply(old_player, new_player, show_rank, show_rd)
    );
}

pub fn format_player_simply(
    old_player: Option<&SwitzerlandPlayer>,
    new_player: &SwitzerlandPlayer,
    show_rank: bool,
    show_rd: bool,
) -> String {
    format!(
        "- {}: {}",
        new_player.display_name(),
        format_player_rank_summary(old_player, new_player, show_rank, show_rd)
    )
}

pub fn format_player_rank_summary(
    old_player: Option<&SwitzerlandPlayer>,
    new_player: &SwitzerlandPlayer,
    show_rank: bool,
    show_rd: bool,
) -> String {
    if let Some(old_player) = old_player.filter(|p| show_rd || p.calced) {
        format!(
            "{} → {} ({:+.1}){}",
            format_sp(old_player.rating, show_rd),
            format_sp(new_player.rating, show_rd),
            new_player.rating.rating - old_player.rating.rating,
            if show_rank {
                match (old_player.rank, new_player.rank) {
                    (Some(old_rank), Some(new_rank)) => {
                        format!(
                            "; {}",
                            match new_rank.cmp(&old_rank) {
                                Ordering::Equal => format!("#{new_rank} ⇒"),
                                Ordering::Less => format!("#{old_rank} → #{new_rank} ⇑"),
                                Ordering::Greater => format!("#{old_rank} → #{new_rank} ⇓"),
                            }
                        )
                    }
                    (None, Some(new_rank)) => format!("; #{}", new_rank.get()),
                    (_, None) => "".to_string(),
                }
            } else {
                "".to_string()
            }
        )
    } else {
        format!(
            "{}{}",
            format_sp(new_player.rating, show_rd),
            if show_rank && let Some(rank) = new_player.rank {
                format!("; #{}", rank)
            } else {
                "".to_string()
            }
        )
    }
}

pub fn format_sp(rating: Glicko2Rating, show_rd: bool) -> String {
    let scaled_power = (rating.rating * 10.0).floor().abs() as u32;
    format!(
        "{}{}.{} SP{}",
        if rating.rating < 0.0 { "-" } else { "" },
        scaled_power / 10,
        scaled_power % 10,
        if show_rd {
            format!(" (RD {})", rating.deviation as i64)
        } else {
            "".to_string()
        },
    )
}
