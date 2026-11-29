use crate::{
    courses::{Course, CourseCatalog, CourseIdent, CourseStatus},
    data::PoiseContext,
    utils::SendReplyEphemeral,
};
use color_eyre::eyre::Result;
use itertools::Itertools;
use poise::{CreateReply, serenity_prelude as serenity};

/// Enter the course id of a course you want to see the catalog for.
///
/// If prefix is ommitted, it will assume it's CS.
#[poise::command(slash_command)]
pub async fn catalog(
    ctx: PoiseContext<'_>,
    #[description = "The course identifier (auto adds \"CS\" if unspecified)"] course_id: String,
) -> Result<()> {
    let catalog = &ctx.data().courses;
    let Ok(course) = CourseIdent::parse(course_id.as_str(), catalog) else {
        ctx.reply_ephemeral(format!("Please provide a valid course, got `{course_id}`"))
            .await?;
        return Ok(());
    };

    let Some(course) = catalog.get(&course) else {
        ctx.reply_ephemeral(format!("Could not find a course with id `{course_id}`"))
            .await?;
        return Ok(());
    };

    ctx.send(get_or_cache_course_reply(catalog, &course))
        .await?;

    Ok(())
}

fn make_course_reply(course: &Course) -> CreateReply {
    CreateReply::default()
        .embed(
            serenity::CreateEmbed::new()
                .title(format!(
                    "{}{} - {}{}",
                    course.course_id,
                    match course.status {
                        CourseStatus::Active => "",
                        CourseStatus::Inactive => " (Inactive)",
                        _ => " (Unknown Status)",
                    },
                    course.long_name.clone(),
                    if course.are_there_duplicates {
                        " Note: maybe a duplicate, the U has bad APIs"
                    } else {
                        ""
                    }
                ))
                .description(course.description.clone())
                .url(if let Some(url) = &course.url_override {
                    url.clone()
                } else {
                    format!(
                        "https://catalog.utah.edu/courses/{}",
                        course.course_group_id.clone().unwrap_or_default()
                    )
                }),
        )
        .reply(true)
}

/// Return a cached reply for the course if present, otherwise build & cache it.
fn get_or_cache_course_reply(catalog: &CourseCatalog, course: &Course) -> CreateReply {
    if let Some(message) = &course.cached_message {
        return message.clone();
    }

    let message = make_course_reply(course);
    catalog.cache_reply(&course.course_id, message.clone());
    message
}

/// Searches the U of U course catalog based on a search string
///
/// Searches the course code, title, and description
#[poise::command(slash_command)]
pub async fn search_catalog(ctx: PoiseContext<'_>, search_string: String) -> Result<()> {
    if search_string.is_empty() {
        ctx.reply("Please provide a valid search string").await?;
        return Ok(());
    }

    let catalog = &ctx.data().courses;
    let courses = catalog.search(&search_string, 20);
    let course_count = courses.len();

    let reply = match course_count {
        0 => CreateReply::default()
            .content(format!("No courses found for \"{search_string}\""))
            .reply(true)
            .ephemeral(true),
        1 => get_or_cache_course_reply(catalog, &courses[0]),
        _ => CreateReply::default()
            .content(format!(
                "Found (at least) {} courses for \"{}\"\n{}",
                course_count,
                search_string,
                courses
                    .iter()
                    .map(|course| format!("`{}`", course.course_id))
                    .join(" ")
            ))
            .reply(true)
            .ephemeral(true),
    };

    ctx.send(reply).await?;

    Ok(())
}

/// Posts a link for course requests
#[poise::command(slash_command)]
pub async fn course_request(ctx: PoiseContext<'_>) -> Result<()> {
    ctx.send(
        CreateReply::default()
            .content("<https://www.cs.utah.edu/undergraduate/current-students/permission-codes/>")
            .reply(false),
    )
    .await?;

    Ok(())
}
