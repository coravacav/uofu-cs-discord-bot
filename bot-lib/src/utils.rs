use color_eyre::eyre::{Context, Result};
use itertools::Itertools;
use jiff::{Span, SpanRelativeTo, SpanRound, Timestamp, Unit};
use poise::{
    CreateReply,
    serenity_prelude::{CacheHttp, EditMember, GuildId, Member, Mentionable, UserId},
};
use std::{fmt::Debug, time::Duration};

use crate::data::PoiseContext;

/// Forwards `Result` errors to `tracing::error!` inline in call chains.
pub trait ForwardRefToTracing<T, E> {
    fn trace_err(self) -> Result<T, E>;
    fn trace_err_ok(self) -> Option<T>;
}

impl<T, E> ForwardRefToTracing<T, E> for Result<T, E>
where
    E: Debug,
{
    fn trace_err(self) -> Result<T, E> {
        self.map_err(|e| {
            tracing::error!("{:?}", e);
            e
        })
    }

    fn trace_err_ok(self) -> Option<T> {
        self.map_err(|e| {
            tracing::error!("{:?}", e);
            e
        })
        .ok()
    }
}

pub trait GetRelativeTimestamp {
    fn discord_relative_timestamp(&self) -> String;
}

impl GetRelativeTimestamp for Timestamp {
    fn discord_relative_timestamp(&self) -> String {
        format!("<t:{}:R>", self.as_second())
    }
}

/// Parses a human-friendly duration like `1h`, `3m`, `1h 30m` or `2 days`.
///
/// Days and weeks count as 24 hours and 7 days. Months and years, and negative
/// durations, are rejected.
pub fn parse_duration(input: &str) -> Option<Duration> {
    let span: Span = input.trim().parse().ok()?;
    span.to_duration(SpanRelativeTo::days_are_24_hours())
        .ok()?
        .try_into()
        .ok()
}

/// Formats a duration to whole seconds with days as the largest unit, like `1d 2h 3m 4s`.
pub fn format_duration(duration: Duration) -> String {
    let rounding = SpanRound::new()
        .largest(Unit::Day)
        .smallest(Unit::Second)
        .days_are_24_hours();
    Span::try_from(Duration::from_secs(duration.as_secs()))
        .and_then(|span| span.round(rounding))
        .map_or_else(
            |_| format!("{}s", duration.as_secs()),
            |span| format!("{span:#}"),
        )
}

pub trait SendReplyEphemeral {
    async fn reply_ephemeral(&self, content: impl Into<String>) -> Result<()>;
}

impl SendReplyEphemeral for PoiseContext<'_> {
    async fn reply_ephemeral(&self, content: impl Into<String>) -> Result<()> {
        let reply = CreateReply::default()
            .reply(true)
            .ephemeral(true)
            .content(content);

        self.send(reply).await?;

        Ok(())
    }
}

pub(crate) trait SayThenDelete {
    async fn say_then_delete(self, message: impl Into<String>) -> Result<()>;
}

impl SayThenDelete for PoiseContext<'_> {
    async fn say_then_delete(self, message: impl Into<String>) -> Result<()> {
        let message = self.say(message).await?.into_message().await?;

        let ctx = self.serenity_context().clone();

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            message.delete(ctx).await.ok();
        });

        Ok(())
    }
}

pub(crate) trait TimeoutExt {
    async fn timeout(
        &self,
        cache: impl CacheHttp,
        target: &UserId,
        duration: Duration,
    ) -> Result<(Member, Timestamp)>;

    async fn timeout_until(
        &self,
        cache: impl CacheHttp,
        target: &UserId,
        until: Timestamp,
    ) -> Result<Member>;
}

impl TimeoutExt for GuildId {
    async fn timeout(
        &self,
        cache: impl CacheHttp,
        target: &UserId,
        duration: Duration,
    ) -> Result<(Member, Timestamp)> {
        let timeout_end = Timestamp::now() + duration;
        let member = self.timeout_until(cache, target, timeout_end).await?;
        Ok((member, timeout_end))
    }

    async fn timeout_until(
        &self,
        cache: impl CacheHttp,
        target: &UserId,
        until: Timestamp,
    ) -> Result<Member> {
        self.edit_member(
            cache,
            target,
            EditMember::new().disable_communication_until(until.to_string()),
        )
        .await
        .wrap_err("Failed to edit member")
    }
}

pub(crate) trait MentionableExt {
    fn mention_all(&self) -> String;
}

impl<T: Mentionable> MentionableExt for [T] {
    fn mention_all(&self) -> String {
        self.iter().map(|item| item.mention().to_string()).join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::{format_duration, parse_duration};
    use std::time::Duration;

    #[test]
    fn parses_short_and_long_durations() {
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_duration("3m"), Some(Duration::from_secs(180)));
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("1h 30m"), Some(Duration::from_secs(5400)));
        assert_eq!(parse_duration("1h30m"), Some(Duration::from_secs(5400)));
        assert_eq!(
            parse_duration("2 days"),
            Some(Duration::from_secs(2 * 86400))
        );
        assert_eq!(parse_duration("1w"), Some(Duration::from_secs(7 * 86400)));
        assert_eq!(
            parse_duration(" 10 minutes "),
            Some(Duration::from_secs(600))
        );
    }

    #[test]
    fn rejects_invalid_durations() {
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("soon"), None);
        assert_eq!(parse_duration("1mo"), None);
        assert_eq!(parse_duration("-5m"), None);
    }

    #[test]
    fn formats_durations_up_to_days() {
        assert_eq!(format_duration(Duration::from_millis(4_500)), "4s");
        assert_eq!(
            format_duration(Duration::from_secs(86400 + 2 * 3600 + 3 * 60 + 4)),
            "1d 2h 3m 4s"
        );
    }
}
