//! Loading and validating `config.toml`.
//!
//! The file is reloaded while the bot runs, so anything here can change between two events.

use crate::lang::ruleset_combinator::RulesetCombinator;
use crate::starboard::Starboard;
use color_eyre::eyre::{Result, WrapErr};
use parking_lot::Mutex;
use poise::serenity_prelude::{ChannelId, RoleId, UserId};
use rand::prelude::*;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde_with::{DurationSeconds, serde_as};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn default_mod_role_id() -> RoleId {
    RoleId::new(1192863993883279532)
}

fn default_owner_user_id() -> UserId {
    UserId::new(216767618923757568)
}

fn default_sathya_user_id() -> UserId {
    UserId::new(444895960577998860)
}

fn default_anon_notify_channel_id() -> ChannelId {
    ChannelId::new(1274560000102236282)
}

fn default_wordle_bot_id() -> UserId {
    UserId::new(1211781489931452447)
}

fn default_wordle_channel_id() -> ChannelId {
    ChannelId::new(1397342642617978920)
}

fn default_politics_channel_id() -> ChannelId {
    ChannelId::new(1283207974751309914)
}

fn default_course_request_channel_id() -> ChannelId {
    ChannelId::new(1144767401481736374)
}

fn default_protected_class_categories() -> Vec<ChannelId> {
    vec![
        ChannelId::new(1105656100856025138),
        ChannelId::new(1105654574175502376),
        ChannelId::new(1105657058424016926),
        ChannelId::new(1281025666694910086),
        ChannelId::new(1200645054436491356),
        ChannelId::new(1105659164119801907),
    ]
}

#[derive(Deserialize)]
pub struct Ids {
    /// The role id of the bot react role.
    pub bot_react_role_id: RoleId,
    /// The role id of the woof react role.
    pub dog_react_role_id: RoleId,
    /// The moderator role granted view access to newly created class categories.
    #[serde(default = "default_mod_role_id")]
    pub mod_role_id: RoleId,
    /// The user that receives application error notifications over Discord DMs.
    ///
    /// Error notifications are disabled when this is not configured.
    #[serde(default)]
    pub error_notification_user_id: Option<UserId>,
    /// The bot owner (Stefan) permitted to run owner-only commands.
    #[serde(default = "default_owner_user_id")]
    pub owner_user_id: UserId,
    /// The user permitted to run `/sathya`.
    #[serde(default = "default_sathya_user_id")]
    pub sathya_user_id: UserId,
    /// Channel receiving `/anon_notify` reports and channel backup completion notices.
    #[serde(default = "default_anon_notify_channel_id")]
    pub anon_notify_channel_id: ChannelId,
    /// Wordle bot user ID restricted to `wordle_channel_id`.
    #[serde(default = "default_wordle_bot_id")]
    pub wordle_bot_id: UserId,
    /// Channel where the Wordle bot is allowed to post.
    #[serde(default = "default_wordle_channel_id")]
    pub wordle_channel_id: ChannelId,
    /// Politics channel where automated owner pings are suppressed.
    #[serde(default = "default_politics_channel_id")]
    pub politics_channel_id: ChannelId,
    /// Channel suggested when a user tries to join a nonexistent class role.
    #[serde(default = "default_course_request_channel_id")]
    pub course_request_channel_id: ChannelId,
    /// Category IDs excluded from automated class-channel extraction and reset.
    #[serde(default = "default_protected_class_categories")]
    pub protected_class_categories: Vec<ChannelId>,
}

/// Raw config deserialized directly from `config.toml`.
#[derive(Deserialize)]
pub struct RawConfig {
    pub default_text_detect_cooldown: u64,
    pub starboards: Vec<Arc<Starboard>>,
    #[serde(flatten)]
    pub ids: Ids,
    pub help_text: Option<Arc<String>>,
    pub responses: Vec<RawRegisteredResponse>,
    pub default_hit_rate: f64,
    pub skip_hit_rate_text: String,
    pub skip_duration_text: String,
}

impl RawConfig {
    /// Fetches the config from the given path.
    pub fn create_from_file(config_path: impl AsRef<Path>) -> Result<Self> {
        let file = std::fs::read_to_string(config_path).wrap_err("Could not read config file")?;

        toml::from_str(&file).wrap_err("Could not parse config file")
    }
}

/// Immutable snapshot of bot configuration loaded from `config.toml`.
///
/// Runtime state such as reply cooldowns and starboard locks lives on `RawAppState`
/// so hot-reloading `Config` never wipes live state or blocks async tasks.
pub struct Config {
    /// The default cooldown for text detection.
    ///
    /// This can be overridden by the `cooldown` field in a response.
    pub default_text_detect_cooldown: Duration,
    /// The starboards that kingfisher will listen for / update.
    pub starboards: Vec<Arc<Starboard>>,
    /// Contains special server/user/channel/role IDs.
    pub ids: Ids,
    /// The help text for the bot. `/help`
    pub help_text: Option<Arc<String>>,
    /// What possible replies kingfisher can make.
    pub responses: FxHashMap<Arc<str>, AutomatedKingfisherReplyConfig>,
    /// The ruleset combinator
    pub ruleset_combinator: RulesetCombinator,
    /// How often kingfisher replies to a message.
    pub default_hit_rate: f64,
    /// Verbatim text to skip the hit rate check.
    /// Intentionally only a single string to prevent having to check a lot of different strings.
    pub skip_hit_rate_text: String,
    /// Verbatim text to skip the duration check.
    /// Intentionally only a single string to prevent having to check a lot of different strings.
    pub skip_duration_text: String,
}

impl Config {
    pub fn new(raw_config: RawConfig) -> Result<Self> {
        let unparsed_rulesets = raw_config
            .responses
            .iter()
            .map(|response| response.unparsed_ruleset.as_str().try_into())
            .collect::<Result<Vec<_>>>()?;

        let ruleset_combinator = RulesetCombinator::new(
            raw_config
                .responses
                .iter()
                .map(|response| response.name.clone())
                .zip(unparsed_rulesets)
                .map(|a| a.into()),
        )?;

        let responses = FxHashMap::from_iter(raw_config.responses.into_iter().map(|response| {
            (
                response.name.clone(),
                AutomatedKingfisherReplyConfig {
                    hit_rate: response.hit_rate.unwrap_or(raw_config.default_hit_rate),
                    message_response: response.message_response,
                    cooldown: response.cooldown,
                    unskippable: response.unskippable,
                },
            )
        }));

        Ok(Self {
            default_text_detect_cooldown: Duration::from_secs(
                raw_config.default_text_detect_cooldown,
            ),
            starboards: raw_config.starboards,
            skip_duration_text: raw_config.skip_duration_text,
            help_text: raw_config.help_text,
            responses,
            ruleset_combinator,
            default_hit_rate: raw_config.default_hit_rate,
            skip_hit_rate_text: raw_config.skip_hit_rate_text,
            ids: raw_config.ids,
        })
    }

    /// Fetches and compiles the config from the given path.
    pub fn create_from_file(config_path: impl AsRef<Path>) -> Result<Config> {
        let raw_config = RawConfig::create_from_file(config_path)?;
        Self::new(raw_config)
    }

    /// Returns true if a class category may be automated (extracted / reset).
    pub fn is_category_automatable(&self, category_id: ChannelId) -> bool {
        !self.ids.protected_class_categories.contains(&category_id)
    }
}

/// Tracks per-response cooldown timestamps separately from immutable `Config` snapshots.
#[derive(Default)]
pub struct ReplyCooldowns {
    last_triggered: Mutex<FxHashMap<Arc<str>, Instant>>,
}

impl ReplyCooldowns {
    /// Checks cooldown and hit rate atomically per response name, recording a trigger on success.
    pub fn try_trigger(
        &self,
        name: &Arc<str>,
        reply_config: &AutomatedKingfisherReplyConfig,
        input: &str,
        config: &Config,
    ) -> Option<Arc<ResponseKind>> {
        let mut guard = self.last_triggered.lock();
        let cooldown = reply_config
            .cooldown
            .unwrap_or(config.default_text_detect_cooldown);
        let allowed = guard.get(name).is_none_or(|last| last.elapsed() > cooldown);
        let blocked = !input.contains(&config.skip_duration_text);

        if !allowed && blocked {
            return None;
        }

        let miss = rand::random::<f64>() > reply_config.hit_rate;
        let blocked = reply_config.unskippable || !input.contains(&config.skip_hit_rate_text);

        if miss && blocked {
            return None;
        }

        guard.insert(Arc::clone(name), Instant::now());

        Some(Arc::clone(&reply_config.message_response))
    }

    /// Drops entries for responses no longer present in `config` so reloads never leak keys.
    pub fn retain_configured(&self, config: &Config) {
        self.last_triggered
            .lock()
            .retain(|name, _| config.responses.contains_key(name));
    }
}

/// All different ways for a message detection to reply.
///
/// Future plans include something like images or embeds, but, that's not implemented yet.
#[derive(Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(untagged)]
pub enum ResponseKind {
    /// There is no response.
    #[default]
    None,
    /// A text response.
    Text { content: Arc<str> },
    /// A random text response.
    RandomText { content: Vec<Arc<str>> },
}

impl ResponseKind {
    pub fn get_reply_text(&self) -> Option<Arc<str>> {
        match self {
            ResponseKind::Text { content } => Some(content.clone()),
            ResponseKind::RandomText { content } => {
                content.choose(&mut rand::rng()).map(Arc::clone)
            }
            ResponseKind::None => None,
        }
    }
}

/// Configuration for a single automated text-detection response.
pub struct AutomatedKingfisherReplyConfig {
    /// The chance that the response will be triggered.
    ///
    /// This is set to the global hit rate if not set.
    hit_rate: f64,
    /// The reply payload.
    message_response: Arc<ResponseKind>,
    /// Cooldown override in seconds.
    cooldown: Option<Duration>,
    /// Whether or not the response can be skipped via the `skip_hit_rate_text` config option.
    unskippable: bool,
}

#[serde_as]
#[derive(Deserialize)]
pub struct RawRegisteredResponse {
    /// The name of the response. Used only for logging.
    name: Arc<str>,
    /// The chance that the response will be triggered.
    ///
    /// Overrides the default hit rate.
    hit_rate: Option<f64>,
    /// Under what rules the response should be triggered.
    #[serde(rename = "ruleset")]
    unparsed_ruleset: String,
    /// This makes it so it pretends the attributes of the enum are attributes of the struct
    #[serde(flatten)]
    message_response: Arc<ResponseKind>,
    /// Cooldown in seconds.
    ///
    /// Overrides the default cooldown.
    #[serde_as(as = "Option<DurationSeconds<u64>>")]
    cooldown: Option<Duration>,
    /// Whether or not the response can be skipped via the `skip_hit_rate_text` config option.
    #[serde(default)]
    unskippable: bool,
}

#[cfg(test)]
mod tests {
    use super::{Ids, ReplyCooldowns};
    use poise::serenity_prelude::{ChannelId, RoleId, UserId};
    use std::sync::Arc;

    #[test]
    fn error_notification_recipient_is_optional_and_ids_have_defaults() {
        let ids: Ids = toml::from_str(
            "bot_react_role_id = 1\n\
             dog_react_role_id = 2\n",
        )
        .unwrap();
        assert_eq!(ids.bot_react_role_id, RoleId::new(1));
        assert_eq!(ids.dog_react_role_id, RoleId::new(2));
        assert_eq!(ids.error_notification_user_id, None);
        assert_eq!(ids.owner_user_id, UserId::new(216767618923757568));
        assert_eq!(ids.protected_class_categories.len(), 6);

        let ids: Ids = toml::from_str(
            "bot_react_role_id = 1\n\
             dog_react_role_id = 2\n\
             error_notification_user_id = 216767618923757568\n\
             protected_class_categories = [42]\n",
        )
        .unwrap();
        assert_eq!(
            ids.error_notification_user_id,
            Some(UserId::new(216767618923757568))
        );
        assert_eq!(ids.protected_class_categories, vec![ChannelId::new(42)]);
    }

    #[test]
    fn reply_cooldowns_survive_config_reload_and_prune_removed_keys() {
        let raw_toml = r#"
default_text_detect_cooldown = 60
bot_react_role_id = 1
dog_react_role_id = 2
default_hit_rate = 1.0
skip_hit_rate_text = "PLEASE"
skip_duration_text = "NOW"
starboards = []

[[responses]]
name = "rust"
ruleset = "r rust"
content = "crab"
"#;
        let config = super::Config::new(toml::from_str(raw_toml).unwrap()).unwrap();
        let cooldowns = ReplyCooldowns::default();
        let key: Arc<str> = Arc::from("rust");
        let reply_cfg = config.responses.get(&key).unwrap();

        assert!(
            cooldowns
                .try_trigger(&key, reply_cfg, "rust", &config)
                .is_some()
        );
        assert!(
            cooldowns
                .try_trigger(&key, reply_cfg, "rust", &config)
                .is_none()
        );
        assert!(
            cooldowns
                .try_trigger(&key, reply_cfg, "rust NOW", &config)
                .is_some()
        );

        // Reloading config with same response keeps the cooldown intact.
        let reloaded = super::Config::new(toml::from_str(raw_toml).unwrap()).unwrap();
        cooldowns.retain_configured(&reloaded);
        assert!(
            cooldowns
                .try_trigger(
                    &key,
                    reloaded.responses.get(&key).unwrap(),
                    "rust",
                    &reloaded
                )
                .is_none()
        );
    }

    #[test]
    fn repo_config_toml_parses_cleanly() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../config.toml");
        let config = super::Config::create_from_file(path).unwrap();
        assert!(!config.responses.is_empty());
        assert!(!config.starboards.is_empty());
        assert!(!config.ids.protected_class_categories.is_empty());
        // Discord's embed description limit, which `/help` has to fit in.
        assert!(config.help_text.unwrap().chars().count() <= 4096);
    }
}
