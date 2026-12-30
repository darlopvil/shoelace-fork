//! # spools
//! spools is a content scraping library for Instagram's [Threads](https://www.threads.com).
//! spools aims to provide a more comfortable interface than Threads' cumbersome and obfuscated
//! internal API, with the added bonus of not requiring an account.
//!
//! ## Making a client
//! In order to use any of the provided methods, creating a client is required.
//! User and post fetching by ID are provided through [`Threads`] methods.
//!
//! ```rust
//! # use spools;
//! #
//! # async fn run() -> Result<(), spools::SpoolsError> {
//! let client = spools::Threads::new()?;
//! let user = client.fetch_user("zuck").await?;
//! let post = client.fetch_post(&user.posts[0].code).await?;
//! #     Ok(())
//! # }
mod browser;
mod error;
#[cfg(any(test, feature = "fake"))]
pub mod fake;
mod media;
mod page;
mod post;
mod raw;
mod search;
mod threads;
mod user;

pub use browser::Answer;
pub use error::{SpoolsError, Types};
pub use media::{Card, Media, MediaKind, Poll, PollOption};
pub use post::{Post, Quote, Subpost};
pub use search::{is_query, search_path, SearchKind};
pub use threads::{is_cursor, is_shortcode, is_username, Options, Threads};
pub use user::{Author, Feed, Tab, User};

#[cfg(test)]
mod test;
