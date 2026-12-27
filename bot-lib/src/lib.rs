//! Welcome to Kingfisher's internals.
//!
//! It's not all documented yet, but, damn it, it probably will never be.
//! :thum:

pub mod commands;
pub mod config;
pub(crate) mod courses;
pub mod data;
pub mod db;
pub(crate) mod economy;
pub mod event_handler;
mod handle_starboards;
pub mod health;
mod lang;
pub(crate) mod message_limit;
mod starboard;
mod text_detection;
mod timeout_leaderboard;
pub mod utils;

pub use courses::update_course_list;
pub use utils::ForwardRefToTracing;
