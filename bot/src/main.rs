use std::{path::PathBuf, sync::Arc};

use bot_lib::{
    commands::*,
    config,
    data::{RawAppState, State},
    db::Database,
    event_handler::event_handler,
    health,
};
use clap::Parser;
use color_eyre::eyre::{Result, WrapErr, eyre};
use dotenvy::dotenv;
use poise::serenity_prelude as serenity;
use tracing_subscriber::prelude::*;

mod error_notifications;

/// The CLI arguments for the bot
///
/// In general, not used very often, but, can be nice for testing.
#[derive(Parser)]
#[command(author, version, about, long_about = None)]
pub struct Args {
    /// Don't start the discord bot, do all setup checks.
    #[arg(short, long, default_value = "false")]
    pub dry_run: bool,

    /// Path to the config file. If omitted, the bot searches parent dirs for config.toml.
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Exit successfully if the running bot reported itself healthy recently.
    /// Used as the container healthcheck.
    #[arg(long)]
    pub healthcheck: bool,
}

const DEFAULT_CONFIG_FILENAME: &str = "config.toml";

#[tokio::main]
async fn main() -> Result<()> {
    let Args {
        dry_run,
        config,
        healthcheck,
    } = Args::parse();

    if healthcheck {
        match health::check_heartbeat() {
            Ok(age) => {
                println!("healthy: last heartbeat {}s ago", age.as_secs());
                return Ok(());
            }
            Err(error) => {
                println!("unhealthy: {error:#}");
                std::process::exit(1);
            }
        }
    }

    health::reset();

    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .map_err(|_| eyre!("A rustls crypto provider was already installed"))?;

    let _ = dotenv();
    color_eyre::install()?;

    let (error_notification_layer, error_notification_worker) = error_notifications::new();
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().compact().with_filter(
            tracing_subscriber::filter::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::filter::EnvFilter::new(
                    "serenity::gateway::shard=off,serenity=warn,bot=info,bot_lib=info",
                )
            }),
        ))
        .with(error_notification_layer)
        .init();

    let config_path = resolve_config_path(config)?;

    let token =
        std::env::var("DISCORD_TOKEN").wrap_err("Expected a discord token environment variable")?;
    let config = config::Config::create_from_file(&config_path).wrap_err(format!(
        "Failed to load config from {}",
        config_path.display()
    ))?;

    let db = Database::open_default().wrap_err("Failed to open SQLite database")?;
    let state = Arc::new(RawAppState::new(config, config_path, db)?);

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let setup_state = Arc::clone(&state);
    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: vec![
                add_bot_role(),
                add_class_role(),
                add_dog_role(),
                admin(),
                am_i_stefan(),
                anon_notify(),
                aur_search(),
                backup_and_nuke_channel(),
                backup_current_channel(),
                bank_admin(),
                bank(),
                catalog(),
                clip_that(),
                coinflip(),
                course_request(),
                create_class_category(),
                debug_force_starboard(),
                debug_sql(),
                debug_print_channel_names(),
                delete_class_category(),
                extract_all_class_channels(),
                extract_current_channel(),
                healthcheck_classes(),
                help(),
                highlights(),
                list_classes(),
                message_limit(),
                mod_abuse(),
                my_classes(),
                parry(),
                remove_bot_role(),
                remove_class_role(),
                remove_dog_role(),
                reroll_reply(),
                reset_all_class_categories(),
                reset_class_category(),
                reset_current_channel(),
                sathya(),
                search_catalog(),
                send_feedback(),
                status(),
                timeout(),
                timeout_leaderboard(),
                yeet_leaderboard(),
                yeet(),
                fastest_yeets(),
                yoink(),
                track_flight(),
                plane_details(),
                xkcd(),
            ],
            event_handler: |framework, event| {
                Box::pin(event_handler(
                    framework.serenity_context,
                    event,
                    framework.user_data.clone(),
                ))
            },
            on_error: |error| {
                use poise::FrameworkError;
                async fn on_error(error: FrameworkError<'_, State, color_eyre::eyre::Error>) {
                    // Don't care.
                    if let FrameworkError::CommandCheckFailed { .. }
                    | FrameworkError::MissingUserPermissions { .. } = error
                    {
                        return;
                    }

                    if let FrameworkError::Command { ctx, error, .. } = &error {
                        tracing::error!(
                            "Error in command `{}{}`: {:?}",
                            ctx.prefix(),
                            ctx.command().qualified_name,
                            error
                        );
                    } else {
                        tracing::error!("{}", error.to_string());
                    }
                }

                Box::pin(on_error(error))
            },
            ..Default::default()
        })
        .setup(move |ctx, _ready, framework| {
            let state = Arc::clone(&setup_state);
            let shard_manager = Arc::clone(framework.shard_manager());
            let http = Arc::clone(&ctx.http);

            Box::pin(async move {
                // Register in guild is faster - but, makes testing and other things harder.
                // Restarting discord for new commands is plenty fine (or just waiting for the cache bust).
                poise::builtins::register_globally(ctx, &framework.options().commands).await?;

                #[cfg(not(debug_assertions))]
                bot_lib::update_course_list(Arc::clone(&state));

                tokio::spawn(update_interval(Arc::clone(&state)));
                tokio::spawn(health::run_heartbeat(
                    shard_manager,
                    state.db.clone(),
                    shutdown_rx,
                ));
                tokio::spawn(error_notification_worker.run(http, Arc::clone(&state)));

                Ok(state)
            })
        });

    let mut client = serenity::ClientBuilder::new(
        token,
        serenity::GatewayIntents::non_privileged()
            | serenity::GatewayIntents::MESSAGE_CONTENT
            | serenity::GatewayIntents::GUILD_MEMBERS
            | serenity::GatewayIntents::GUILD_MESSAGE_REACTIONS
            | serenity::GatewayIntents::GUILD_MESSAGES,
    )
    .framework(framework.build())
    .await
    .wrap_err("Failed to build Discord client (serenity)")?;

    if dry_run {
        println!("Bot setup worked, dry run enabled, exiting");
        state.db.checkpoint_truncate();
        return Ok(());
    }

    let shard_manager = Arc::clone(&client.shard_manager);
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("Shutdown signal received, closing gateway shards...");
        let _ = shutdown_tx.send(true);
        shard_manager.shutdown_all().await;
    });

    tracing::info!("Starting bot");

    let run_result = client
        .start()
        .await
        .wrap_err("Failed to start bot (startup / runtime)");

    state.db.checkpoint_truncate();
    health::reset();

    run_result
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(?error, "Failed to install Ctrl-C signal handler");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::warn!(?error, "Failed to install SIGTERM signal handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn resolve_config_path(cli_path: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = cli_path {
        validate_config_path(path)
    } else {
        search_parent_dirs_for_config()
    }
}

fn validate_config_path(path: PathBuf) -> Result<PathBuf> {
    if path.is_file() {
        return Ok(path);
    }

    Err(eyre!(
        "Config file not found at {}. Pass a valid path via --config.",
        path.display()
    ))
}

fn search_parent_dirs_for_config() -> Result<PathBuf> {
    let mut current_dir = std::env::current_dir()
        .wrap_err("Failed to determine the current working directory for config lookup")?;
    let starting_dir = current_dir.clone();

    loop {
        let candidate = current_dir.join(DEFAULT_CONFIG_FILENAME);
        if candidate.is_file() {
            return Ok(candidate);
        }

        if !current_dir.pop() {
            break;
        }
    }

    Err(eyre!(
        "Could not find `{}` starting from `{}` and walking up parent directories. Pass --config <FILE> to specify a path.",
        DEFAULT_CONFIG_FILENAME,
        starting_dir.display()
    ))
}
