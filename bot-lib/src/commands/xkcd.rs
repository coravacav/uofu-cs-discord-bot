use crate::{data::PoiseContext, utils::SendReplyEphemeral};
use color_eyre::eyre::{Result, WrapErr};
use poise::{
    CreateReply,
    serenity_prelude::{CreateEmbed, CreateEmbedFooter},
};
use rand::{Rng, RngExt};
use reqwest::{Client, StatusCode};
use serde::Deserialize;

const BASE_XKCD_URL: &str = "https://xkcd.com";
/// Skipped by Randall as a joke, https://xkcd.com/404 is a real 404 page.
const MISSING_COMIC: u32 = 404;

#[derive(Debug, Deserialize)]
struct Comic {
    num: u32,
    /// The title without the HTML that `title` sometimes contains.
    safe_title: String,
    img: String,
    alt: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Selection {
    Latest,
    Random,
    Number(u32),
    /// A number that is known not to exist without asking xkcd.
    Missing(u32),
}

impl Selection {
    /// A specific number wins over `random`.
    fn new(number: Option<u32>, random: bool) -> Self {
        match number {
            Some(number @ (0 | MISSING_COMIC)) => Self::Missing(number),
            Some(number) => Self::Number(number),
            None if random => Self::Random,
            None => Self::Latest,
        }
    }
}

/// Picks a comic from 1 to `latest`, never the missing one.
fn random_number(latest: u32, rng: &mut impl Rng) -> u32 {
    if latest <= MISSING_COMIC {
        return rng.random_range(1..latest.clamp(2, MISSING_COMIC));
    }

    // Roll over one comic fewer, then shift the upper part past the gap.
    let roll = rng.random_range(1..latest);
    if roll >= MISSING_COMIC {
        roll + 1
    } else {
        roll
    }
}

fn comic_api_url(number: Option<u32>) -> String {
    match number {
        Some(number) => format!("{BASE_XKCD_URL}/{number}/info.0.json"),
        None => format!("{BASE_XKCD_URL}/info.0.json"),
    }
}

/// Fetches a comic, or the latest one without a `number`. `None` means it does not exist.
async fn fetch_comic(http: &Client, number: Option<u32>) -> Result<Option<Comic>> {
    let response = http.get(comic_api_url(number)).send().await?;

    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }

    let comic = response
        .error_for_status()?
        .json()
        .await
        .wrap_err("Couldn't parse xkcd response")?;

    Ok(Some(comic))
}

async fn fetch_random_comic(http: &Client) -> Result<Option<Comic>> {
    let Some(latest) = fetch_comic(http, None).await? else {
        return Ok(None);
    };

    let number = random_number(latest.num, &mut rand::rng());
    if number == latest.num {
        return Ok(Some(latest));
    }

    fetch_comic(http, Some(number)).await
}

fn missing_comic_message(number: Option<u32>) -> String {
    match number {
        Some(MISSING_COMIC) => {
            "xkcd 404 doesn't exist. No, really, Randall skipped it on purpose.".to_owned()
        }
        Some(number) => format!("There is no xkcd comic {number}."),
        None => "Couldn't find that xkcd comic.".to_owned(),
    }
}

fn make_comic_embed(comic: Comic) -> CreateEmbed {
    let mut embed = CreateEmbed::new()
        .title(format!("#{}: {}", comic.num, comic.safe_title))
        .url(format!("{BASE_XKCD_URL}/{}", comic.num));

    // Interactive comics like 1663 only link to the image directory.
    if !comic.img.ends_with('/') {
        embed = embed.image(comic.img);
    }

    if !comic.alt.is_empty() {
        embed = embed.footer(CreateEmbedFooter::new(comic.alt));
    }

    embed
}

/// Replies ephemerally even though the command was deferred publicly.
///
/// The first message after a public defer is always public, so drop the deferred one first.
async fn reply_error(ctx: PoiseContext<'_>, message: String) -> Result<()> {
    if let poise::Context::Application(ctx) = ctx {
        ctx.interaction
            .delete_response(ctx.serenity_context())
            .await
            .ok();
    }

    ctx.reply_ephemeral(message).await
}

/// Show an xkcd comic, the latest one by default
#[poise::command(slash_command)]
pub async fn xkcd(
    ctx: PoiseContext<'_>,
    #[description = "The number of the comic"]
    #[min = 1]
    number: Option<u32>,
    #[description = "Show a random comic, ignored if you give a number"] random: Option<bool>,
) -> Result<()> {
    let selection = Selection::new(number, random.unwrap_or_default());

    if let Selection::Missing(number) = selection {
        return ctx
            .reply_ephemeral(missing_comic_message(Some(number)))
            .await;
    }

    ctx.defer().await?;

    let http = &ctx.data().http;
    let comic = match selection {
        Selection::Random => fetch_random_comic(http).await,
        _ => fetch_comic(http, number).await,
    };

    match comic {
        Ok(Some(comic)) => {
            ctx.send(CreateReply::default().embed(make_comic_embed(comic)))
                .await?;
        }
        Ok(None) => reply_error(ctx, missing_comic_message(number)).await?,
        Err(error) => {
            tracing::warn!(?error, "Failed to fetch xkcd comic");
            reply_error(
                ctx,
                "Couldn't reach xkcd right now, try again later.".to_owned(),
            )
            .await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        Comic, MISSING_COMIC, Selection, comic_api_url, make_comic_embed, missing_comic_message,
        random_number,
    };
    use rand::{SeedableRng, rngs::StdRng};
    use serde_json::json;
    use std::collections::HashSet;

    fn comic(value: serde_json::Value) -> Comic {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn selects_latest_number_or_random() {
        assert_eq!(Selection::new(None, false), Selection::Latest);
        assert_eq!(Selection::new(None, true), Selection::Random);
        assert_eq!(Selection::new(Some(353), false), Selection::Number(353));
        assert_eq!(Selection::new(Some(353), true), Selection::Number(353));
        assert_eq!(Selection::new(Some(0), false), Selection::Missing(0));
        assert_eq!(Selection::new(Some(404), false), Selection::Missing(404));
    }

    #[test]
    fn random_covers_every_comic_except_404() {
        let mut rng = StdRng::seed_from_u64(0);
        let seen: HashSet<_> = (0..20_000).map(|_| random_number(410, &mut rng)).collect();
        let expected: HashSet<_> = (1..=410).filter(|n| *n != MISSING_COMIC).collect();
        assert_eq!(seen, expected);

        assert_eq!(random_number(0, &mut rng), 1);
        assert_eq!(random_number(1, &mut rng), 1);
    }

    #[test]
    fn builds_api_urls() {
        assert_eq!(comic_api_url(None), "https://xkcd.com/info.0.json");
        assert_eq!(comic_api_url(Some(353)), "https://xkcd.com/353/info.0.json");
    }

    #[test]
    fn explains_missing_comics() {
        assert!(missing_comic_message(Some(404)).contains("on purpose"));
        assert_eq!(
            missing_comic_message(Some(99999)),
            "There is no xkcd comic 99999."
        );
    }

    #[test]
    fn parses_api_response_into_embed() {
        let comic = comic(json!({
            "month": "9", "num": 472, "link": "", "year": "2008", "news": "", "day": "5",
            "safe_title": "House of Pancakes",
            "transcript": "",
            "alt": "Fuck it. I'm just going to Waffle House.",
            "img": "https://imgs.xkcd.com/comics/house_of_pancakes.png",
            "title": "<span style=\"color: #0000ff\">House</span> of Pancakes",
        }));

        let embed = serde_json::to_value(make_comic_embed(comic)).unwrap();
        assert_eq!(embed["title"], "#472: House of Pancakes");
        assert_eq!(embed["url"], "https://xkcd.com/472");
        assert_eq!(
            embed["image"]["url"],
            "https://imgs.xkcd.com/comics/house_of_pancakes.png"
        );
        assert_eq!(
            embed["footer"]["text"],
            "Fuck it. I'm just going to Waffle House."
        );
    }

    #[test]
    fn leaves_out_missing_image_and_alt_text() {
        let comic = comic(json!({
            "num": 1663,
            "safe_title": "Garden",
            "alt": "",
            "img": "https://imgs.xkcd.com/comics/",
        }));

        let embed = serde_json::to_value(make_comic_embed(comic)).unwrap();
        assert!(embed.get("image").is_none_or(|image| image.is_null()));
        assert!(embed.get("footer").is_none_or(|footer| footer.is_null()));
    }
}
