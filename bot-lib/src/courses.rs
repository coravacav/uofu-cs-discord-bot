//! The U of U course catalog, fetched from Coursedog and cached in `debug.json`.

use crate::data::State;
use color_eyre::eyre::{Context, Result, eyre};
use parking_lot::RwLock;
use poise::CreateReply;
use serde::Deserialize;
use std::{collections::HashMap, sync::Arc, time::Duration};

const COURSE_CACHE_FILE: &str = "debug.json";
const COURSE_CACHE_MAX_AGE_SECS: u64 = 345_600;
const COURSE_REFRESH_INTERVAL: Duration = Duration::from_secs(604_800);

pub struct CourseIdent(String);

impl CourseIdent {
    pub fn parse(value: &str, catalog: &CourseCatalog) -> Result<Self, String> {
        let mut value = value
            .to_uppercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>();

        if value.chars().next().is_some_and(|c| c.is_numeric()) {
            value.insert_str(0, "CS");
        }

        if value.is_empty() {
            return Err("Invalid course identifier".to_string());
        }

        if !catalog.contains(value.as_str()) {
            return Err(format!("Course with id `{}` does not exist", value));
        }

        Ok(CourseIdent(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn pieces(&self) -> (&str, &str) {
        let split = self
            .0
            .char_indices()
            .find(|(_, c)| !c.is_alphabetic())
            .map_or(self.0.len(), |(idx, _)| idx);
        self.0.split_at(split)
    }

    pub fn number(&self) -> &str {
        let (_, number) = self.pieces();
        number
    }

    pub fn spaced_string_starts_with(&self, other: &str) -> bool {
        let spaced = self.get_spaced();
        other == spaced
            || other
                .strip_prefix(&spaced)
                .is_some_and(|rest| rest.starts_with(" - ") || rest.starts_with(' '))
    }

    pub fn get_spaced(&self) -> String {
        let (code, number) = self.pieces();
        format!("{} {}", code, number)
    }
}

/// In-memory course catalog loaded from the U of U Coursedog API or local cache.
#[derive(Default)]
pub struct CourseCatalog {
    courses: RwLock<HashMap<Arc<str>, Course>>,
}

impl CourseCatalog {
    pub fn contains(&self, course_id: &str) -> bool {
        self.courses.read().contains_key(course_id)
    }

    pub fn get(&self, course_id: &CourseIdent) -> Option<Course> {
        self.courses.read().get(course_id.as_str()).cloned()
    }

    pub fn cache_reply(&self, course_id: &Arc<str>, reply: CreateReply) {
        let mut handle = self.courses.write();
        if let Some(course) = handle.get_mut(&**course_id)
            && course.cached_message.is_none()
        {
            course.cached_message = Some(reply);
        }
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<Course> {
        let upper_query = query.to_uppercase();
        self.courses
            .read()
            .values()
            .filter(|course| {
                [
                    &*course.course_id as &str,
                    course.long_name.as_str(),
                    course.description.as_str(),
                ]
                .iter()
                .any(|field| field.to_uppercase().contains(&upper_query))
            })
            .take(limit)
            .cloned()
            .collect()
    }

    fn replace_from_file(&self, file: File) {
        let mut courses: HashMap<Arc<str>, Course> = HashMap::new();

        for mut course in file.data {
            let course_id = Arc::clone(&course.course_id);
            let current = courses.remove(&course_id);

            let saved_course = if let Some(current) = current {
                if course.status == CourseStatus::Active {
                    if current.status == CourseStatus::Active {
                        course.are_there_duplicates = true;
                    }
                    course
                } else {
                    current
                }
            } else {
                course
            };

            courses.insert(course_id, saved_course);
        }

        // Add the "easter egg" one.
        courses.insert(
            "CS7777".into(),
            Course {
                course_id: "CS7777".to_string().into(),
                long_name: "Intro to Showering".to_string(),
                description: "This semester, we're tackling the age-old problem: the unwashed masses of Comp Sci. From the basics of soap application to advanced techniques for hiding B.O., we'll cover it all. By the end of this course, you'll be able to shower without needing a Hazmat suit. And honestly, that's all we can ask for. Bonus points if you make it through the semester without forgetting your toothbrush.".to_string(),
                url_override: Some("https://heeeeeeeey.com/".to_string()),
                course_group_id: None,
                are_there_duplicates: false,
                cached_message: None,
                status: CourseStatus::Active,
            },
        );

        *self.courses.write() = courses;
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
struct File {
    data: Vec<Course>,
}

#[derive(Deserialize, Clone, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub enum CourseStatus {
    Active,
    Inactive,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Course {
    /// The course code, eg. CS2420
    #[serde(rename = "code", deserialize_with = "trim_course_id")]
    pub course_id: Arc<str>,
    /// The long name of the course, eg. Introduction to Computer Science
    pub long_name: String,
    /// The description of the course
    pub description: String,
    /// Some arbitrary number the U gave
    pub course_group_id: Option<String>,
    /// URL override :)
    pub url_override: Option<String>,
    /// Whether or not there are duplicates. The U has a bad API.
    #[serde(skip)]
    pub are_there_duplicates: bool,
    /// The status of the course, eg. Active, Inactive
    pub status: CourseStatus,
    #[serde(skip)]
    /// A cached message for the course
    pub cached_message: Option<CreateReply>,
}

fn trim_course_id<'de, D>(deserializer: D) -> Result<Arc<str>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let course_id: String = Deserialize::deserialize(deserializer)?;
    Ok(Arc::from(
        course_id
            .to_uppercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>(),
    ))
}

pub fn update_course_list(state: State) {
    tokio::spawn(async move {
        let mut pause = tokio::time::interval(COURSE_REFRESH_INTERVAL);

        loop {
            pause.tick().await;
            timing_and_error_wrapper(&state).await;
        }
    });
}

async fn timing_and_error_wrapper(state: &State) {
    let start = std::time::Instant::now();
    let result = fetch_and_update(state).await;
    let elapsed = start.elapsed();
    if let Err(e) = result {
        tracing::error!("Error updating course list: {}", e);
    } else {
        tracing::info!(
            "Successfully updated course list in {}.{:03} seconds",
            elapsed.as_secs(),
            elapsed.subsec_millis()
        );
    }
}

async fn try_load_cached_catalog() -> Result<Option<File>> {
    let Ok(metadata) = tokio::fs::metadata(COURSE_CACHE_FILE).await else {
        return Ok(None);
    };

    let age_secs = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .map(|elapsed| elapsed.as_secs());

    if age_secs.is_none_or(|secs| secs >= COURSE_CACHE_MAX_AGE_SECS) {
        return Ok(None);
    }

    let bytes = tokio::fs::read(COURSE_CACHE_FILE).await?;
    let parsed =
        tokio::task::spawn_blocking(move || serde_json::from_slice::<File>(&bytes)).await??;
    Ok(Some(parsed))
}

async fn fetch_and_update(state: &State) -> Result<()> {
    if let Some(json) = try_load_cached_catalog().await? {
        state.courses.replace_from_file(json);
        return Ok(());
    }

    let base = "https://app.coursedog.com/api/v1/cm/utah_peoplesoft\
/courses/search/$filters";

    let columns = [
        "code",
        "courseTypicallyOffered",
        "description",
        "longName",
        "status",
    ]
    .join(",");

    let params = [
        ("formatDependents", "false"),
        ("includeRelatedData", "true"),
        ("includeCrosslisted", "true"),
        ("limit", "100000"),
        ("includeCourseEquivalencies", "true"),
        ("returnResultsWithTotalCount", "false"),
        ("doNotDisplayAllMappedRevisionsAsDependencies", "true"),
        ("columns", &columns),
    ];

    let url = reqwest::Url::parse_with_params(base, &params)?;

    let resp = state
        .http
        .get(url)
        // Replicate browser headers from observed curl to reduce chance of server rejecting request.
        .header("Accept", "application/json, text/plain, */*")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Origin", "https://catalog.utah.edu")
        .header("Priority", "u=1, i")
        .header("Referer", "https://catalog.utah.edu/")
        .header(
            "Sec-CH-UA",
            "\"Not)A;Brand\";v=\"8\", \"Chromium\";v=\"138\", \"Google Chrome\";v=\"138\"",
        )
        .header("Sec-CH-UA-Mobile", "?0")
        .header("Sec-CH-UA-Platform", "\"macOS\"")
        .header("Sec-Fetch-Dest", "empty")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Site", "cross-site")
        .header(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/138.0.0.0 Safari/537.36",
        )
        .header("X-Requested-With", "catalog")
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        tracing::warn!(%status, body = %body.chars().take(500).collect::<String>(), "Course catalog request failed");
        return Err(eyre!("Failed to fetch courses (HTTP {status})"));
    }

    let json_text = resp.text().await.wrap_err("Failed to get text")?;
    let json_bytes = json_text.into_bytes();
    let parse_bytes = json_bytes.clone();
    let json: File =
        tokio::task::spawn_blocking(move || serde_json::from_slice::<File>(&parse_bytes)).await??;

    state.courses.replace_from_file(json);

    tokio::fs::write(COURSE_CACHE_FILE, json_bytes).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CourseIdent;

    #[test]
    fn spaced_string_starts_with_is_bounds_safe() {
        let ident = CourseIdent("CS2420".to_owned());
        assert!(ident.spaced_string_starts_with("CS 2420"));
        assert!(ident.spaced_string_starts_with("CS 2420 - Algorithms"));
        assert!(!ident.spaced_string_starts_with("CS 24200"));
        assert!(!ident.spaced_string_starts_with(""));
        assert!(!ident.spaced_string_starts_with("🦀"));
    }
}
