use crate::{
    data::PoiseContext,
    starboard::starboarded_channel,
    utils::{GetRelativeTimestamp, format_duration, parse_duration},
};
use color_eyre::eyre::{OptionExt, Result};
use itertools::Itertools;
use jiff::Timestamp;
use poise::serenity_prelude::{
    ChannelId, ChannelType, GetMessages, Guild, GuildChannel, Member, Message, Permissions, UserId,
};
use rustc_hash::FxHashMap;
use std::{cmp::Reverse, fmt::Write, time::Duration};
use tokio::{sync::Mutex, time::Instant};

const DEFAULT_WINDOW: Duration = Duration::from_secs(60 * 60 * 24 * 30);
/// The most messages Discord returns per request.
const PAGE_SIZE: u8 = 100;
/// How many requests one command may spend on reading history, shared by all starboards.
/// A starboard post is about three messages, so this covers roughly 3,300 posts.
const MAX_PAGES: usize = 100;
/// How long one command may spend on reading history, shared by all starboards. Keeps rate limits
/// from stalling the reply past the 15 minutes that an interaction lasts.
const MAX_SCAN_TIME: Duration = Duration::from_secs(3 * 60);
/// How many channels missing from the cache (mostly archived threads) one command may look up.
const MAX_CHANNEL_LOOKUPS: usize = 25;
/// Keeps the reply well below Discord's 2,000 character limit.
const MAX_LISTED_CHANNELS: usize = 25;

/// Held while reading history. Discord's rate limit on a channel's messages is shared with posting
/// to it, so parallel scans would delay new starboard posts.
static SCAN_LOCK: Mutex<()> = Mutex::const_new(());

/// Show how many starboard messages came from each channel
#[poise::command(slash_command, ephemeral = true, guild_only)]
pub async fn highlights(
    ctx: PoiseContext<'_>,
    #[description = "How far back to look, like '7d' or '12h' (default: 30d)"] time: Option<String>,
) -> Result<()> {
    let Some((window, cutoff)) = parse_window(time.as_deref(), Timestamp::now()) else {
        ctx.say("That time doesn't work! Say something like '7d' or '12h'")
            .await?;
        return Ok(());
    };

    let member = ctx
        .author_member()
        .await
        .ok_or_eyre("Couldn't get member")?;

    // Starboards the caller can't read are skipped, their totals are private too.
    let starboard_ids: Vec<_> = {
        let config = ctx.data().config();
        let guild = ctx.guild().ok_or_eyre("Couldn't get guild")?;
        config
            .starboards
            .iter()
            .map(|starboard| starboard.channel_id)
            .unique()
            .filter(|channel_id| {
                guild
                    .channels
                    .get(channel_id)
                    .is_some_and(|channel| can_read_history(&guild, channel, &member))
            })
            .collect()
    };

    if starboard_ids.is_empty() {
        ctx.say("There's no starboard here that you can read.")
            .await?;
        return Ok(());
    }

    let Ok(scan_guard) = SCAN_LOCK.try_lock() else {
        ctx.say("Someone's already looking through the starboard, try again in a bit.")
            .await?;
        return Ok(());
    };

    // Reading the history can take a while.
    ctx.defer_ephemeral().await?;

    let scan = scan_starboards(ctx, &starboard_ids, cutoff).await;
    drop(scan_guard);

    let scan = match scan {
        Ok(scan) => scan,
        Err(error) => {
            ctx.say("I couldn't read the starboard, please try again later.")
                .await?;
            return Err(error);
        }
    };

    let sources = find_visible_sources(ctx, &scan.counts, &member).await?;
    let highlights = Highlights::new(&scan.counts, |channel_id| sources.get(&channel_id).copied());

    ctx.say(highlights.format(window, scan.incomplete_before))
        .await?;

    Ok(())
}

/// Returns the window and the time it starts at, or `None` if the input makes no sense.
fn parse_window(input: Option<&str>, now: Timestamp) -> Option<(Duration, Timestamp)> {
    let window = match input {
        Some(input) => parse_duration(input)?,
        None => DEFAULT_WINDOW,
    };
    if window < Duration::from_secs(1) {
        return None;
    }

    Some((window, now.checked_sub(window).ok()?))
}

#[derive(Default)]
struct Scan {
    /// How many starboard posts came from each channel or thread.
    counts: FxHashMap<ChannelId, u64>,
    /// Set if a limit was hit, in which case posts older than this may be missing.
    incomplete_before: Option<Timestamp>,
}

impl Scan {
    /// Counts the posts in one page of history, newest message first.
    ///
    /// Returns whether the page reached past the cutoff.
    fn add_page(&mut self, page: &[Message], bot_id: UserId, cutoff: Timestamp) -> bool {
        for message in page {
            if message.timestamp.unix_timestamp() < cutoff.as_second() {
                return true;
            }
            if let Some(channel_id) = starboarded_channel(message, bot_id) {
                *self.counts.entry(channel_id).or_default() += 1;
            }
        }

        false
    }

    fn mark_incomplete(&mut self, before: Timestamp) {
        self.incomplete_before = self.incomplete_before.max(Some(before));
    }
}

async fn scan_starboards(
    ctx: PoiseContext<'_>,
    starboard_ids: &[ChannelId],
    cutoff: Timestamp,
) -> Result<Scan> {
    let bot_id = ctx.framework().bot_id();
    let starboard_count = starboard_ids.len();
    let max_pages = (MAX_PAGES / starboard_count).max(1);
    let max_time = MAX_SCAN_TIME / u32::try_from(starboard_count)?;
    let mut scan = Scan::default();

    for starboard_id in starboard_ids {
        let deadline = Instant::now() + max_time;
        let mut request = GetMessages::new().limit(PAGE_SIZE);
        let mut reached = Timestamp::now();
        let mut complete = false;

        for _ in 0..max_pages {
            let page = starboard_id.messages(ctx.http(), request);
            let Ok(page) = tokio::time::timeout_at(deadline, page).await else {
                break;
            };
            let page = page?;

            let reached_cutoff = scan.add_page(&page, bot_id, cutoff);
            let Some(oldest) = page.last().filter(|_| !reached_cutoff) else {
                complete = true;
                break;
            };
            if page.len() < usize::from(PAGE_SIZE) {
                complete = true;
                break;
            }

            reached = Timestamp::from_second(oldest.timestamp.unix_timestamp())?;
            request = GetMessages::new().limit(PAGE_SIZE).before(oldest.id);
        }

        if !complete {
            scan.mark_incomplete(reached);
        }
    }

    Ok(scan)
}

/// Maps every counted channel that `member` may know about to the channel it is listed as.
///
/// Whatever is missing from the result (private, deleted or in another server) must not be named.
async fn find_visible_sources(
    ctx: PoiseContext<'_>,
    counts: &FxHashMap<ChannelId, u64>,
    member: &Member,
) -> Result<FxHashMap<ChannelId, ChannelId>> {
    let mut sources = FxHashMap::default();
    let mut uncached = Vec::new();

    {
        let guild = ctx.guild().ok_or_eyre("Couldn't get guild")?;
        for (&channel_id, &count) in counts {
            let cached = guild
                .channels
                .get(&channel_id)
                .or_else(|| guild.threads.iter().find(|thread| thread.id == channel_id));

            match cached {
                Some(channel) => {
                    if let Some(source) = visible_source(&guild, channel, member) {
                        sources.insert(channel_id, source);
                    }
                }
                None => uncached.push((count, channel_id)),
            }
        }
    }

    uncached.sort_unstable_by_key(|&(count, channel_id)| (Reverse(count), channel_id));
    for (_, channel_id) in uncached.into_iter().take(MAX_CHANNEL_LOOKUPS) {
        // This fails for deleted channels, which is expected.
        let Ok(channel) = channel_id.to_channel(ctx.http()).await else {
            continue;
        };
        let Some(channel) = channel.guild() else {
            continue;
        };

        let guild = ctx.guild().ok_or_eyre("Couldn't get guild")?;
        if let Some(source) = visible_source(&guild, &channel, member) {
            sources.insert(channel_id, source);
        }
    }

    Ok(sources)
}

/// Returns the channel to list `channel` as, or `None` if `member` can't see it.
///
/// Public threads and forum posts count towards the channel they are in. Private threads are never
/// visible, because knowing who is in them would take another request.
fn visible_source(guild: &Guild, channel: &GuildChannel, member: &Member) -> Option<ChannelId> {
    if channel.guild_id != guild.id {
        return None;
    }

    let source = match channel.kind {
        ChannelType::PrivateThread => return None,
        ChannelType::PublicThread | ChannelType::NewsThread => {
            guild.channels.get(&channel.parent_id?)?
        }
        _ => channel,
    };

    can_view(guild, source, member).then_some(source.id)
}

fn can_view(guild: &Guild, channel: &GuildChannel, member: &Member) -> bool {
    guild
        .user_permissions_in(channel, member)
        .contains(Permissions::VIEW_CHANNEL)
}

/// Returns whether `member` could count the posts in `channel` themselves.
fn can_read_history(guild: &Guild, channel: &GuildChannel, member: &Member) -> bool {
    guild
        .user_permissions_in(channel, member)
        .contains(Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY)
}

#[derive(Debug, PartialEq, Eq)]
struct Highlights {
    /// The channels to list, most posts first.
    channels: Vec<(ChannelId, u64)>,
    /// Posts from channels that can't be named or didn't make the list.
    other: u64,
    total: u64,
}

impl Highlights {
    /// `visible_as` returns the channel to list a source as, or `None` if it must not be named.
    fn new(
        counts: &FxHashMap<ChannelId, u64>,
        visible_as: impl Fn(ChannelId) -> Option<ChannelId>,
    ) -> Self {
        let mut visible = FxHashMap::<ChannelId, u64>::default();
        for (&channel_id, count) in counts {
            if let Some(channel_id) = visible_as(channel_id) {
                *visible.entry(channel_id).or_default() += count;
            }
        }

        let total = counts.values().sum();
        let channels: Vec<_> = visible
            .into_iter()
            .sorted_unstable_by_key(|&(channel_id, count)| (Reverse(count), channel_id))
            .take(MAX_LISTED_CHANNELS)
            .collect();
        let listed: u64 = channels.iter().map(|(_, count)| count).sum();

        Self {
            channels,
            other: total - listed,
            total,
        }
    }

    fn format(&self, window: Duration, incomplete_before: Option<Timestamp>) -> String {
        let window = format_duration(window);
        let mut text = if self.total == 0 {
            format!("Nothing made it to the starboard in the last {window}.")
        } else {
            format!("### Starboard highlights from the last {window}")
        };

        for (channel_id, count) in &self.channels {
            let _ = write!(text, "\n- <#{channel_id}>: {count}");
        }
        if self.other > 0 {
            let _ = write!(text, "\n- Other channels: {}", self.other);
        }
        if self.total > 0 {
            let _ = write!(text, "\n**Total: {}**", self.total);
        }
        if let Some(before) = incomplete_before {
            let _ = write!(
                text,
                "\n-# That's more history than I can read at once, anything starboarded before {} may be missing.",
                before.discord_relative_timestamp()
            );
        }

        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(counts: &[(u64, u64)]) -> FxHashMap<ChannelId, u64> {
        counts
            .iter()
            .map(|&(channel_id, count)| (ChannelId::new(channel_id), count))
            .collect()
    }

    fn message(author_id: u64, second: i64, content: &str) -> Message {
        let mut message = Message::default();
        message.author.id = UserId::new(author_id);
        message.timestamp =
            poise::serenity_prelude::Timestamp::from_unix_timestamp(second).unwrap();
        message.content = content.to_owned();
        message
    }

    /// A guild where @everyone sees channel 10, but channel 20 needs role 5. Reading history needs
    /// role 6.
    fn test_guild() -> Guild {
        let role = |id: &str, permissions: &str| {
            serde_json::json!({
                "id": id, "name": "role", "color": 0, "colors": { "primary_color": 0 },
                "hoist": false, "managed": false, "mentionable": false,
                "permissions": permissions, "position": 0,
            })
        };
        let view = Permissions::VIEW_CHANNEL.bits().to_string();
        let history = Permissions::READ_MESSAGE_HISTORY.bits().to_string();
        serde_json::from_value(serde_json::json!({
            "id": "1", "name": "guild", "owner_id": "2", "afk_timeout": 60,
            "verification_level": 0, "default_message_notifications": 0,
            "explicit_content_filter": 0, "mfa_level": 0, "system_channel_flags": 0,
            "premium_tier": 0, "preferred_locale": "en-US", "nsfw_level": 0,
            "premium_progress_bar_enabled": false, "joined_at": "2024-01-01T00:00:00Z",
            "large": false, "unavailable": false, "member_count": 1,
            "roles": [role("1", &view), role("5", "0"), role("6", &history)],
            "emojis": [], "features": [], "stickers": [], "voice_states": [], "members": [],
            "presences": [], "stage_instances": [], "guild_scheduled_events": [], "threads": [],
            "channels": [
                channel_json(10, 0, None, serde_json::json!([])),
                channel_json(20, 0, None, serde_json::json!([
                    { "id": "1", "type": 0, "allow": "0", "deny": view },
                    { "id": "5", "type": 0, "allow": view, "deny": "0" },
                ])),
            ],
        }))
        .unwrap()
    }

    fn channel_json(
        id: u64,
        kind: u8,
        parent_id: Option<u64>,
        overwrites: serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": id.to_string(), "guild_id": "1", "type": kind, "name": "channel",
            "position": 0, "parent_id": parent_id.map(|id| id.to_string()),
            "permission_overwrites": overwrites,
        })
    }

    fn test_member(roles: &[&str]) -> Member {
        serde_json::from_value(serde_json::json!({
            "guild_id": "1", "roles": roles, "deaf": false, "mute": false, "flags": 0,
            "joined_at": "2024-01-01T00:00:00Z",
            "user": { "id": "3", "username": "user", "discriminator": "0", "avatar": null },
        }))
        .unwrap()
    }

    #[test]
    fn window_defaults_and_rejects_nonsense() {
        let now = Timestamp::from_second(1_700_000_000).unwrap();

        assert_eq!(
            parse_window(None, now),
            Some((DEFAULT_WINDOW, now - DEFAULT_WINDOW))
        );
        let week = Duration::from_secs(7 * 86_400);
        assert_eq!(parse_window(Some("7d"), now), Some((week, now - week)));

        for input in ["", "soon", "-7d", "0s", "10ms", "999999w", "99999999999h"] {
            assert_eq!(parse_window(Some(input), now), None, "{input}");
        }
    }

    #[test]
    fn scan_counts_bot_headers_until_the_cutoff() {
        let cutoff = Timestamp::from_second(100).unwrap();
        let mut scan = Scan::default();

        assert!(!scan.add_page(
            &[
                message(9, 300, "⭐"),
                message(9, 299, ""),
                message(9, 298, "<@1> in <#10> (general)"),
                message(1, 200, "<@1> in <#10> (general)"),
                message(1, 199, "<#10>"),
            ],
            UserId::new(9),
            cutoff,
        ));
        assert!(scan.add_page(
            &[
                message(9, 150, "<@2> in <#10> (general)"),
                message(9, 100, "<@2> in <#20> (secret)"),
                message(9, 99, "<@2> in <#30> (too-old)"),
            ],
            UserId::new(9),
            cutoff,
        ));

        assert_eq!(scan.counts, counts(&[(10, 2), (20, 1)]));
    }

    #[test]
    fn scan_reports_the_latest_incomplete_time() {
        let at = |second| Timestamp::from_second(second).unwrap();
        let mut scan = Scan::default();
        scan.mark_incomplete(at(100));
        scan.mark_incomplete(at(300));
        scan.mark_incomplete(at(200));

        assert_eq!(scan.incomplete_before, Some(at(300)));
    }

    #[test]
    fn sources_respect_channel_permissions() {
        let guild = test_guild();
        let channel = |id, kind, parent_id| -> GuildChannel {
            serde_json::from_value(channel_json(id, kind, parent_id, serde_json::json!([])))
                .unwrap()
        };
        let source = |channel: &GuildChannel, roles: &[&str]| {
            visible_source(&guild, channel, &test_member(roles)).map(ChannelId::get)
        };

        let public = &guild.channels[&ChannelId::new(10)];
        let private = &guild.channels[&ChannelId::new(20)];
        assert_eq!(source(public, &[]), Some(10));
        assert_eq!(source(private, &[]), None);
        assert_eq!(source(private, &["5"]), Some(20));

        // Threads don't have overwrites, their parent decides.
        assert_eq!(source(&channel(11, 11, Some(10)), &[]), Some(10));
        assert_eq!(source(&channel(21, 11, Some(20)), &[]), None);
        assert_eq!(source(&channel(21, 11, Some(20)), &["5"]), Some(20));
        assert_eq!(source(&channel(31, 11, Some(30)), &[]), None);
        assert_eq!(source(&channel(12, 12, Some(10)), &["5"]), None);

        let mut elsewhere = channel(10, 0, None);
        elsewhere.guild_id = 7.into();
        assert_eq!(source(&elsewhere, &[]), None);
    }

    #[test]
    fn starboards_need_view_and_history_permissions() {
        let guild = test_guild();
        let can_read = |channel: &GuildChannel, roles: &[&str]| {
            can_read_history(&guild, channel, &test_member(roles))
        };

        let public = &guild.channels[&ChannelId::new(10)];
        assert!(can_view(&guild, public, &test_member(&[])));
        assert!(!can_read(public, &[]), "seeing the channel isn't enough");
        assert!(can_read(public, &["6"]));

        let private = &guild.channels[&ChannelId::new(20)];
        assert!(!can_read(private, &["6"]), "history without view");
        assert!(can_read(private, &["5", "6"]));

        // The server allows reading history, but this channel denies it.
        let history = Permissions::READ_MESSAGE_HISTORY.bits().to_string();
        let no_history: GuildChannel = serde_json::from_value(channel_json(
            30,
            0,
            None,
            serde_json::json!([{ "id": "1", "type": 0, "allow": "0", "deny": history }]),
        ))
        .unwrap();
        assert!(can_view(&guild, &no_history, &test_member(&["6"])));
        assert!(!can_read(&no_history, &["6"]));
    }

    #[test]
    fn highlights_are_sorted_merged_and_hide_private_channels() {
        let highlights = Highlights::new(
            &counts(&[(10, 2), (11, 3), (20, 9), (30, 7), (40, 5)]),
            |channel_id| match channel_id.get() {
                // A thread in channel 10.
                11 => Some(ChannelId::new(10)),
                20 => None,
                _ => Some(channel_id),
            },
        );

        assert_eq!(
            highlights.format(DEFAULT_WINDOW, None),
            "### Starboard highlights from the last 30d\n\
             - <#30>: 7\n\
             - <#10>: 5\n\
             - <#40>: 5\n\
             - Other channels: 9\n\
             **Total: 26**"
        );
    }

    #[test]
    fn empty_highlights_say_so() {
        let highlights = Highlights::new(&counts(&[]), Some);

        assert_eq!(
            highlights.format(Duration::from_secs(7 * 86_400), None),
            "Nothing made it to the starboard in the last 7d."
        );
        assert!(
            highlights
                .format(DEFAULT_WINDOW, Some(Timestamp::from_second(100).unwrap()))
                .contains("before <t:100:R> may be missing")
        );
    }

    #[test]
    fn long_highlights_fit_in_one_message() {
        let many: FxHashMap<_, _> = (0..500)
            .map(|index| (ChannelId::new(u64::MAX - 1 - index), 1_000_000_000))
            .collect();
        let highlights = Highlights::new(&many, Some);

        assert_eq!(highlights.channels.len(), MAX_LISTED_CHANNELS);
        assert_eq!(highlights.other, 475 * 1_000_000_000);
        let text = highlights.format(
            Duration::from_secs(u64::from(u32::MAX)),
            Some(Timestamp::MAX),
        );
        assert!(text.chars().count() < 2_000, "{}", text.chars().count());
    }
}
