//! State shared by all commands, event handlers and background tasks.

use crate::{
    commands::{BankIncomeState, ClipThatState, YeetState},
    config::{Config, ReplyCooldowns},
    courses::CourseCatalog,
    db::Database,
    message_limit::MessageLimitCache,
    starboard::StarboardLocks,
    text_detection::LastReplyStore,
};
use color_eyre::eyre::{Error, Result, WrapErr};
use parking_lot::RwLock;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// Shared application state accessible across commands, events, and background tasks.
pub type State = Arc<RawAppState>;

pub struct RawAppState {
    config: Arc<RwLock<Arc<Config>>>,
    pub db: Database,
    pub http: reqwest::Client,
    pub started_at: Instant,
    pub courses: CourseCatalog,
    pub reply_cooldowns: Arc<ReplyCooldowns>,
    pub last_reply_by_user: LastReplyStore,
    pub starboard_locks: StarboardLocks,
    pub yeet: YeetState,
    pub bank_income: BankIncomeState,
    pub clip_that: ClipThatState,
    pub message_limits: MessageLimitCache,
    /// Config file watcher that refreshes the config if it changes.
    /// Attached to `RawAppState` to keep the watcher alive.
    _watcher: notify::RecommendedWatcher,
    /// Path to the config file on disk.
    pub config_path: Box<Path>,
}

impl RawAppState {
    pub fn new(config: Config, config_path: PathBuf, db: Database) -> Result<RawAppState> {
        let http = reqwest::Client::builder()
            // The AUR serves an HTML bot check instead of JSON to clients without a user agent.
            .user_agent(concat!("discord-bot/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .wrap_err("Failed to build shared HTTP client")?;

        let message_limits = MessageLimitCache::load(&db)?;
        let config = Arc::new(RwLock::new(Arc::new(config)));
        let reply_cooldowns = Arc::new(ReplyCooldowns::default());

        use notify::{
            Event, EventKind, RecursiveMode, Watcher,
            event::{AccessKind, AccessMode, ModifyKind},
        };

        let config_clone = Arc::clone(&config);
        let cooldowns_clone = Arc::clone(&reply_cooldowns);
        let reload_config_path = config_path.clone();
        let config_path: Box<Path> = config_path.into_boxed_path();

        // Close(Write) is what Linux inotify reports for a local write, but
        // Docker Desktop bind mounts (and macOS FSEvents) only surface data
        // modifications, so reload on those too. Parse outside the lock so a
        // slow/failing reload never blocks readers.
        let mut watcher = notify::recommended_watcher(move |res| match res {
            Ok(Event {
                kind:
                    EventKind::Access(AccessKind::Close(AccessMode::Write))
                    | EventKind::Modify(ModifyKind::Data(_)),
                ..
            }) => {
                tracing::info!("config changed, reloading...");

                match Config::create_from_file(&reload_config_path) {
                    Ok(new_config) => {
                        cooldowns_clone.retain_configured(&new_config);
                        *config_clone.write() = Arc::new(new_config);
                        tracing::info!("config reloaded");
                    }
                    Err(error) => {
                        tracing::warn!(
                            ?error,
                            path = %reload_config_path.display(),
                            "Failed to reload config, keeping previous configuration"
                        );
                    }
                }
            }
            Err(e) => tracing::error!("watch error: {:?}", e),
            _ => {}
        })
        .wrap_err("Failed to create config file watcher")?;

        watcher
            .watch(&config_path, RecursiveMode::NonRecursive)
            .wrap_err("Failed to watch config file")?;

        Ok(RawAppState {
            config,
            db,
            http,
            started_at: Instant::now(),
            courses: CourseCatalog::default(),
            reply_cooldowns,
            last_reply_by_user: LastReplyStore::default(),
            starboard_locks: StarboardLocks::default(),
            yeet: YeetState::default(),
            bank_income: BankIncomeState::default(),
            clip_that: ClipThatState::default(),
            message_limits,
            _watcher: watcher,
            config_path,
        })
    }

    /// Returns a lock-free snapshot of the current configuration.
    pub fn config(&self) -> Arc<Config> {
        Arc::clone(&self.config.read())
    }
}

// User data, which is stored and accessible in all command invocations.
pub type PoiseContext<'a> = poise::Context<'a, State, Error>;
