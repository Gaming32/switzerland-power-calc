use crate::db::{PlayerId, Store, database_backup_path};
use crate::sendou::schema::{GetUserIdsResponse, GetUserResponse};
use crate::sendou::utils::sendou_read_token_headers;
use crate::{Result, query_json};
use ansi_term::Color;
use itertools::Itertools;
use reqwest::Client;
use std::io;
use std::io::Write;

#[derive(clap::ValueEnum, Copy, Clone, Debug)]
pub enum MigrationStyle {
    ToSendou,
    ChangeName,
}

pub async fn migration_cli(
    migration_style: MigrationStyle,
    store: &Store,
    query: Option<&Vec<String>>,
) -> Result<()> {
    store.check_no_ongoing().await?;
    let queried_players = store
        .latest()
        .await?
        .query(query, false)
        .into_iter()
        .filter(|x| matches!(x.id, PlayerId::LegacyName(_)))
        .collect_vec();
    if queried_players.is_empty() {
        println!("No players found!");
        return Ok(());
    }
    println!("{}", Color::Green.paint(format!(
        "Found {} players with legacy IDs. Please enter their {}, or enter a blank line if you don't know it.",
        queried_players.len(),
        match migration_style {
            MigrationStyle::ToSendou => "Sendou slug",
            MigrationStyle::ChangeName => "new ID/IGN",
        }
    )));

    let client = Client::builder()
        .default_headers(sendou_read_token_headers()?)
        .build()?;
    let mut player_name = String::new();

    for player in queried_players {
        let PlayerId::LegacyName(legacy_name) = &player.id else {
            unreachable!();
        };
        println!();
        let (new_id, new_display_name) = match migration_style {
            MigrationStyle::ToSendou => {
                println!("Legacy player ID: {}", legacy_name);
                let sendou = loop {
                    player_name.clear();
                    print!("sendou slug> ");
                    io::stdout().flush()?;
                    io::stdin().read_line(&mut player_name)?;
                    let player_slug = player_name.trim();
                    if player_slug.is_empty() {
                        break None;
                    }
                    match request_player_info(&client, player_slug).await {
                        Ok(user) => {
                            println!("Found player '{}' with ID {}", user.name, user.id);
                            break Some(user);
                        }
                        Err(e) => println!(
                            "{}",
                            Color::Red.paint(format!("Couldn't find player {player_slug}: {e}"))
                        ),
                    }
                };
                let Some(sendou) = sendou else {
                    continue;
                };
                (PlayerId::Sendou(sendou.id), Some(sendou.name))
            }
            MigrationStyle::ChangeName => {
                println!("Current player ID: {}", legacy_name);
                player_name.clear();
                print!("new name> ");
                io::stdout().flush()?;
                io::stdin().read_line(&mut player_name)?;
                let real_name = player_name.trim_end();
                if real_name.is_empty() {
                    continue;
                }
                (PlayerId::LegacyName(real_name.to_string()), None)
            }
        };
        if !store
            .rename_legacy_player(legacy_name, &new_id, new_display_name.as_deref())
            .await?
        {
            println!(
                "{}",
                Color::Red.paint("There's already a player with that ID. Skipping.")
            );
        }
    }

    store
        .backup_or_warn(database_backup_path()?.as_deref())
        .await;
    Ok(())
}

async fn request_player_info(client: &Client, slug: &str) -> Result<GetUserResponse> {
    let ids: GetUserIdsResponse = query_json!(client, "/api/user/{}/ids", slug);
    Ok(query_json!(client, "/api/user/{}", ids.id))
}
