use crate::db::Database;
use color_eyre::eyre::Result;
use parking_lot::Mutex;
use poise::serenity_prelude::{
    self as serenity, ChannelId, Context, CreateAllowedMentions, CreateAttachment, CreateEmbed,
    CreateEmbedAuthor, CreateMessage, DiscordJsonError, GuildId, HttpError, Mentionable, Message,
    MessageFlags, MessageId, MessageReference, MessageReferenceKind, MessageType, Reaction,
    ReactionType, UserId,
};
use rustc_hash::FxHashMap;
use serde::Deserialize;
use std::sync::Arc;

const MAX_EMBED_DESCRIPTION_CHARS: usize = 4_096;

/// Serializes multi-message starboard posts per destination channel, independent of config reloads.
#[derive(Default)]
pub struct StarboardLocks {
    by_channel: Mutex<FxHashMap<ChannelId, Arc<tokio::sync::Mutex<()>>>>,
}

impl StarboardLocks {
    pub fn lock_for(&self, channel_id: ChannelId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.by_channel
                .lock()
                .entry(channel_id)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }
}

#[derive(Deserialize)]
pub struct Starboard {
    pub reaction_count: u64,
    /// Currently only supports unicode emojis.
    pub banned_reactions: Option<Vec<String>>,
    pub channel_id: ChannelId,
    pub ignored_channel_ids: Option<Vec<ChannelId>>,
}

impl Starboard {
    #[tracing::instrument(level = "trace", skip(self, message), fields(message_link = %message.link()))]
    /// Checks the reaction threshold and configured channel/reaction exclusions.
    pub fn does_starboard_apply(&self, message: &Message, reaction: &Reaction) -> bool {
        self.enough_reactions(message, reaction)
            && self.is_allowed_reaction(reaction)
            && self.is_channel_allowed(message.channel_id)
    }

    fn enough_reactions(&self, message: &Message, reaction: &Reaction) -> bool {
        let reaction_type = &reaction.emoji;
        let reaction_count = message
            .reactions
            .iter()
            .find(|reaction| reaction.reaction_type == *reaction_type)
            .map_or(0, |reaction| reaction.count);

        reaction_count >= self.reaction_count
    }

    fn is_allowed_reaction(&self, reaction: &Reaction) -> bool {
        if !matches!(reaction.emoji, ReactionType::Unicode(_)) {
            return true;
        }

        !self
            .banned_reactions
            .as_ref()
            .is_some_and(|banned_reactions| {
                banned_reactions
                    .iter()
                    .any(|banned_reaction| reaction.emoji.unicode_eq(banned_reaction))
            })
    }

    /// Atomically claims a message for the starboard.
    ///
    /// Returns `Ok(true)` if this call claimed the message, or `Ok(false)` if it was already claimed.
    pub async fn claim_recent_message(db: &Database, message_id: MessageId) -> Result<bool> {
        let message_id = u64::from(message_id);
        db.with(move |conn| {
            let inserted = conn.execute(
                "INSERT OR IGNORE INTO starboard_recent_message (message_id) VALUES (?1)",
                [message_id],
            )?;
            Ok(inserted == 1)
        })
        .await
    }

    #[cfg(test)]
    pub async fn has_recent_message(db: &Database, message_id: MessageId) -> Result<bool> {
        let message_id = u64::from(message_id);
        db.with(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM starboard_recent_message WHERE message_id = ?1)",
                [message_id],
                |row| row.get(0),
            )?)
        })
        .await
    }

    fn is_channel_allowed(&self, channel_id: ChannelId) -> bool {
        self.ignored_channel_ids
            .as_ref()
            .is_none_or(|ignored| !ignored.contains(&channel_id))
    }

    pub(crate) async fn reply(
        &self,
        ctx: &Context,
        locks: &StarboardLocks,
        message: &Message,
        guild_id: Option<GuildId>,
        reaction: &ReactionType,
    ) -> Result<()> {
        // Ensure that these messages are posted back to back in the starboard channel.
        let channel_lock = locks.lock_for(self.channel_id);
        let _lock = channel_lock.lock().await;

        let header_message = self
            .channel_id
            .send_message(
                ctx,
                CreateMessage::new()
                    .content(format_header(
                        message.author.id,
                        message.channel_id,
                        &message
                            .channel_id
                            .name(ctx)
                            .await
                            .unwrap_or("unknown".into()),
                    ))
                    .allowed_mentions(CreateAllowedMentions::new()),
            )
            .await?;

        let body_result = if can_forward_message(message) {
            match self
                .channel_id
                .send_message(
                    ctx,
                    CreateMessage::new().reference_message(
                        MessageReference::new(MessageReferenceKind::Forward, message.channel_id)
                            .message_id(message.id),
                    ),
                )
                .await
            {
                Ok(_) => Ok(()),
                Err(error) if is_unforwardable_message_error(&error) => {
                    tracing::info!(
                        kind = ?message.kind,
                        flags = ?message.flags,
                        has_poll = message.poll.is_some(),
                        "Discord rejected forwarding message to starboard; posting fallback embed"
                    );
                    let jump_link = resolve_message_link(ctx, message, guild_id).await;
                    self.channel_id
                        .send_message(ctx, build_fallback_message(message, &jump_link))
                        .await
                        .map(|_| ())
                }
                Err(error) => Err(error),
            }
        } else {
            let jump_link = resolve_message_link(ctx, message, guild_id).await;
            self.channel_id
                .send_message(ctx, build_fallback_message(message, &jump_link))
                .await
                .map(|_| ())
        };

        if let Err(error) = body_result {
            let _ = header_message.delete(ctx).await;
            return Err(error.into());
        }

        let emoji_message = CreateMessage::new();
        let mut send_emoji_message = true;
        let emoji_message = match &reaction {
            ReactionType::Unicode(emoji) => emoji_message.content(emoji),
            ReactionType::Custom { animated, id, .. } => emoji_message.add_file(
                CreateAttachment::url(
                    ctx,
                    &format!(
                        "https://cdn.discordapp.com/emojis/{}.{}",
                        id,
                        if *animated { "gif" } else { "png" }
                    ),
                )
                .await?,
            ),
            _ => {
                send_emoji_message = false;
                emoji_message
            }
        };

        if send_emoji_message {
            self.channel_id.send_message(ctx, emoji_message).await?;
        }

        Ok(())
    }
}

/// Writes the message that starts every starboard post.
///
/// `/highlights` reads these back, so [`parse_header`] must keep accepting every format that was
/// ever posted.
fn format_header(author_id: UserId, channel_id: ChannelId, channel_name: &str) -> String {
    format!(
        "{} in {} ({channel_name})",
        author_id.mention(),
        channel_id.mention()
    )
}

/// Reads the source channel back out of a header written by [`format_header`].
fn parse_header(content: &str) -> Option<ChannelId> {
    let (author_id, rest) = content.strip_prefix("<@")?.split_once("> in <#")?;
    let (channel_id, channel_name) = rest.split_once("> (")?;
    parse_id(author_id)?;

    (channel_name.ends_with(')') && !channel_name.contains('\n'))
        .then(|| parse_id(channel_id))
        .flatten()
        .map(ChannelId::new)
}

/// Reads the source channel out of an embed posted before messages were forwarded (August 2025).
///
/// Those descriptions are the copied message followed by a line with its link and, usually, the
/// channel name in parentheses. Only that last line was written by the bot.
fn parse_legacy_description(description: &str) -> Option<ChannelId> {
    let (_, last_line) = description.rsplit_once('\n').unwrap_or(("", description));
    let path = last_line.strip_prefix("https://discord.com/channels/")?;
    let (link, channel_name) = match path.split_once(' ') {
        Some((link, channel_name)) => (link, Some(channel_name)),
        None => (path, None),
    };
    if channel_name.is_some_and(|name| !(name.starts_with('(') && name.ends_with(')'))) {
        return None;
    }

    let mut segments = link.split('/');
    let guild_id = segments.next()?;
    let channel_id = parse_id(segments.next()?)?;
    parse_id(segments.next()?)?;
    if segments.next().is_some() || (guild_id != "@me" && parse_id(guild_id).is_none()) {
        return None;
    }

    Some(ChannelId::new(channel_id))
}

fn parse_id(id: &str) -> Option<u64> {
    id.parse().ok().filter(|id| *id != 0)
}

/// Returns the channel a starboard post came from, or `None` if `message` doesn't start one.
///
/// Every post has exactly one message for which this is `Some`. Messages from anyone but the bot
/// are ignored, since they can contain anything.
pub(crate) fn starboarded_channel(message: &Message, bot_id: UserId) -> Option<ChannelId> {
    if message.author.id != bot_id {
        return None;
    }

    parse_header(&message.content).or_else(|| {
        message
            .embeds
            .first()?
            .description
            .as_deref()
            .and_then(parse_legacy_description)
    })
}

fn can_forward_message(message: &Message) -> bool {
    let supported_kind = matches!(
        message.kind,
        MessageType::Regular
            | MessageType::InlineReply
            | MessageType::ChatInputCommand
            | MessageType::ContextMenuCommand
    );
    let is_voice_message = message
        .flags
        .is_some_and(|flags| flags.contains(MessageFlags::IS_VOICE_MESSAGE));

    supported_kind && message.poll.is_none() && !is_voice_message
}

fn is_unforwardable_message_error(error: &serenity::Error) -> bool {
    let serenity::Error::Http(HttpError::UnsuccessfulRequest(response)) = error else {
        return false;
    };

    is_unforwardable_discord_json_error(&response.error)
}

fn is_unforwardable_discord_json_error(error: &DiscordJsonError) -> bool {
    error.code == 50035
        && error.errors.iter().any(|field_error| {
            field_error.path == "message_reference"
                && field_error
                    .message
                    .to_ascii_lowercase()
                    .contains("cannot forward")
        })
}

async fn resolve_message_link(
    ctx: &Context,
    message: &Message,
    guild_id: Option<GuildId>,
) -> String {
    let guild_id = match guild_id.or(message.guild_id) {
        Some(guild_id) => Some(guild_id),
        None => message
            .channel_id
            .to_channel(ctx)
            .await
            .ok()
            .and_then(|channel| channel.guild())
            .map(|channel| channel.guild_id),
    };

    message.id.link(message.channel_id, guild_id)
}

fn build_fallback_message(message: &Message, jump_link: &str) -> CreateMessage {
    let mut embed = CreateEmbed::new()
        .author(
            CreateEmbedAuthor::new(message.author.display_name()).icon_url(message.author.face()),
        )
        .description(fallback_description(message, jump_link))
        .timestamp(message.timestamp);

    if let Some(image_attachment) = message.attachments.iter().find(|attachment| {
        attachment
            .content_type
            .as_deref()
            .is_some_and(|content_type| content_type.starts_with("image/"))
    }) {
        embed = embed.image(&image_attachment.url);
    }

    CreateMessage::new()
        .embed(embed)
        .allowed_mentions(CreateAllowedMentions::new())
}

fn fallback_description(message: &Message, jump_link: &str) -> String {
    let mut sections = Vec::new();

    if !message.content.is_empty() {
        sections.push(message.content.clone());
    }

    if let Some(poll) = &message.poll {
        let mut poll_text = match poll.question.text.as_deref() {
            Some(question) => format!("**Poll:** {question}"),
            None => "**Poll**".to_owned(),
        };
        for answer in &poll.answers {
            if let Some(text) = answer.poll_media.text.as_deref() {
                poll_text.push_str(&format!("\n- {text}"));
            }
        }
        sections.push(poll_text);
    } else if sections.is_empty()
        && let Some(embed_summary) = summarize_embeds(message)
    {
        sections.push(embed_summary);
    }

    if message
        .flags
        .is_some_and(|flags| flags.contains(MessageFlags::IS_VOICE_MESSAGE))
    {
        sections.push("*Voice message*".to_owned());
    }

    let first_image_id = message
        .attachments
        .iter()
        .find(|attachment| {
            attachment
                .content_type
                .as_deref()
                .is_some_and(|content_type| content_type.starts_with("image/"))
        })
        .map(|attachment| attachment.id);

    let extra_attachments: Vec<_> = message
        .attachments
        .iter()
        .filter(|attachment| Some(attachment.id) != first_image_id)
        .map(|attachment| format!("[{}]({})", attachment.filename, attachment.url))
        .collect();
    if !extra_attachments.is_empty() {
        sections.push(extra_attachments.join("\n"));
    }

    if sections.is_empty() && first_image_id.is_none() {
        let fallback_label = match message.kind {
            MessageType::PinsAdd => "*Pinned a message to this channel.*",
            MessageType::MemberJoin => "*Joined the server.*",
            MessageType::NitroBoost
            | MessageType::NitroTier1
            | MessageType::NitroTier2
            | MessageType::NitroTier3 => "*Boosted the server.*",
            MessageType::ThreadCreated => "*Started a thread.*",
            _ => "*This message type cannot be forwarded by Discord.*",
        };
        sections.push(fallback_label.to_owned());
    }

    let footer = format!("[Jump to message]({jump_link})");
    if sections.is_empty() {
        return footer;
    }

    let separator = "\n\n";
    let body = sections.join(separator);
    let max_body_chars = MAX_EMBED_DESCRIPTION_CHARS
        .saturating_sub(footer.chars().count() + separator.chars().count());
    let truncated_body = truncate_with_ellipsis(&body, max_body_chars);

    format!("{truncated_body}{separator}{footer}")
}

fn summarize_embeds(message: &Message) -> Option<String> {
    let embed = message.embeds.first()?;

    if embed.kind.as_deref() == Some("poll_result") {
        let field_value = |name: &str| {
            embed
                .fields
                .iter()
                .find(|field| field.name == name)
                .map(|field| field.value.as_str())
        };
        let question = field_value("poll_question_text");
        let winner = field_value("victor_answer_text");
        let total_votes = field_value("total_votes");

        let mut lines = Vec::new();
        match question {
            Some(question) => lines.push(format!("**Poll result:** {question}")),
            None => lines.push("**Poll result**".to_owned()),
        }
        if let Some(winner) = winner {
            lines.push(format!("Winner: {winner}"));
        }
        if let Some(total_votes) = total_votes {
            lines.push(format!("Total votes: {total_votes}"));
        }
        return Some(lines.join("\n"));
    }

    let mut parts = Vec::new();
    if let Some(title) = embed.title.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("**{title}**"));
    }
    if let Some(description) = embed.description.as_deref().filter(|s| !s.is_empty()) {
        parts.push(description.to_owned());
    }

    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }

    let keep = max_chars.saturating_sub(1);
    let prefix: String = text.chars().take(keep).collect();
    format!("{prefix}…")
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_EMBED_DESCRIPTION_CHARS, Starboard, can_forward_message, fallback_description,
        format_header, is_unforwardable_discord_json_error, is_unforwardable_message_error,
        parse_header, parse_legacy_description, starboarded_channel,
    };
    use crate::db::Database;
    use poise::serenity_prelude::{
        self as serenity, ChannelId, DiscordJsonError, Embed, HttpError, Message, MessageFlags,
        MessageId, MessageType, UserId,
    };

    fn test_message(kind: MessageType) -> Message {
        let mut message = Message::default();
        message.kind = kind;
        message
    }

    #[tokio::test]
    async fn claim_recent_message_is_atomic_and_idempotent() {
        let db = Database::open_in_memory().unwrap();

        assert!(
            Starboard::claim_recent_message(&db, MessageId::from(1))
                .await
                .unwrap()
        );
        assert!(
            !Starboard::claim_recent_message(&db, MessageId::from(1))
                .await
                .unwrap(),
            "a duplicate claim must return false without erroring"
        );
        assert!(
            Starboard::has_recent_message(&db, MessageId::from(1))
                .await
                .unwrap()
        );
        assert!(
            !Starboard::has_recent_message(&db, MessageId::from(2))
                .await
                .unwrap()
        );
    }

    #[test]
    fn forwardable_check_filters_system_voice_and_poll_messages() {
        assert!(can_forward_message(&test_message(MessageType::Regular)));
        assert!(can_forward_message(&test_message(MessageType::InlineReply)));
        assert!(can_forward_message(&test_message(
            MessageType::ChatInputCommand
        )));
        assert!(!can_forward_message(&test_message(MessageType::PinsAdd)));
        assert!(!can_forward_message(&test_message(MessageType::Unknown(
            46
        ))));

        let mut voice = test_message(MessageType::Regular);
        voice.flags = Some(MessageFlags::IS_VOICE_MESSAGE);
        assert!(!can_forward_message(&voice));
    }

    #[test]
    fn detects_discord_unforwardable_message_error() {
        let unforwardable: DiscordJsonError = serde_json::from_str(
            r#"{
                "code": 50035,
                "message": "Invalid Form Body",
                "errors": {
                    "message_reference": {
                        "_errors": [{
                            "code": "MESSAGE_FORWARD_INVALID_TYPE",
                            "message": "Cannot forward this message type"
                        }]
                    }
                }
            }"#,
        )
        .unwrap();
        assert!(is_unforwardable_discord_json_error(&unforwardable));

        let other_form_error: DiscordJsonError = serde_json::from_str(
            r#"{
                "code": 50035,
                "message": "Invalid Form Body",
                "errors": {
                    "content": {
                        "_errors": [{
                            "code": "BASE_TYPE_MAX_LENGTH",
                            "message": "Must be 2000 or fewer in length."
                        }]
                    }
                }
            }"#,
        )
        .unwrap();
        assert!(!is_unforwardable_discord_json_error(&other_form_error));

        let other = serenity::Error::Http(HttpError::InvalidWebhook);
        assert!(!is_unforwardable_message_error(&other));
    }

    #[test]
    fn fallback_description_bounds_length_and_preserves_jump_link() {
        let mut message = test_message(MessageType::PinsAdd);
        let link = "https://discord.com/channels/1/2/3";
        let description = fallback_description(&message, link);
        assert!(description.contains("Pinned a message"));
        assert!(description.ends_with(&format!("[Jump to message]({link})")));

        message.kind = MessageType::Regular;
        message.content = "x".repeat(5_000);
        let bounded = fallback_description(&message, link);
        assert!(bounded.chars().count() <= MAX_EMBED_DESCRIPTION_CHARS);
        assert!(bounded.ends_with(&format!("[Jump to message]({link})")));
    }

    #[test]
    fn header_round_trips() {
        for name in ["general", "unknown", "a (weird) thread> (name", ""] {
            let header = format_header(UserId::new(1), ChannelId::new(42), name);
            assert_eq!(parse_header(&header), Some(ChannelId::new(42)), "{header}");
        }

        // Pinned so that changing the format is noticed: old posts still have to parse.
        assert_eq!(
            format_header(UserId::new(1), ChannelId::new(42), "general"),
            "<@1> in <#42> (general)"
        );
    }

    #[test]
    fn header_parser_rejects_other_messages() {
        for content in [
            "",
            "⭐",
            "<#42>",
            "in <#42> (general)",
            "<@1> in <#42>",
            "<@1> in <#0> (general)",
            "<@1> in <#nope> (general)",
            "<@someone> in <#42> (general)",
            "look: <@1> in <#42> (general)",
            "<@1> in <#42> (general) wow",
            "<@1> in <#42> (general)\n(again)",
        ] {
            assert_eq!(parse_header(content), None, "{content}");
        }
    }

    #[test]
    fn legacy_description_uses_only_the_trailing_link() {
        let parse = |description: &str| parse_legacy_description(description).map(ChannelId::get);

        assert_eq!(
            parse("hi\nhttps://discord.com/channels/1/42/3 (general)"),
            Some(42)
        );
        assert_eq!(
            parse("https://discord.com/channels/@me/42/3 (a thread name)"),
            Some(42)
        );
        assert_eq!(parse("hi\nhttps://discord.com/channels/1/42/3"), Some(42));
        assert_eq!(
            parse(
                "https://discord.com/channels/1/7/3\nhttps://discord.com/channels/1/42/3 (general)"
            ),
            Some(42),
            "a link in the copied message must not win"
        );

        assert_eq!(parse("https://discord.com/channels/1/42/3\nhi"), None);
        assert_eq!(parse("https://discord.com/channels/1/42/3 hi"), None);
        assert_eq!(parse("https://discord.com/channels/1/42"), None);
        assert_eq!(parse("https://discord.com/channels/1/42/3/4"), None);
    }

    #[test]
    fn only_the_bot_can_start_a_starboard_post() {
        let bot_id = UserId::new(9);
        let mut message = test_message(MessageType::Regular);
        message.content = format_header(UserId::new(1), ChannelId::new(42), "general");

        message.author.id = UserId::new(1);
        assert_eq!(starboarded_channel(&message, bot_id), None);
        message.author.id = bot_id;
        assert_eq!(
            starboarded_channel(&message, bot_id),
            Some(ChannelId::new(42))
        );

        // Old posts have the reaction as their content and the rest in an embed.
        let mut embed = Embed::default();
        embed.description = Some("hi\nhttps://discord.com/channels/1/42/3 (general)".to_owned());
        message.content = "⭐".to_owned();
        message.embeds = vec![embed];
        assert_eq!(
            starboarded_channel(&message, bot_id),
            Some(ChannelId::new(42))
        );

        // The fallback embed follows a header, so it must not be counted a second time.
        message.embeds[0].description = Some(fallback_description(
            &test_message(MessageType::Regular),
            "https://discord.com/channels/1/42/3",
        ));
        assert_eq!(starboarded_channel(&message, bot_id), None);
    }
}
