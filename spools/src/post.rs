use crate::error::SpoolsError;
use crate::{
    media::{Card, Media, Poll},
    user::Author,
    Threads,
};
use serde::{Deserialize, Serialize};

/// Post contents, metadata, media and interactions
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Post {
    pub id: String,
    pub author: Author,
    /// Seconds since 1970. Zero when it isn't known
    pub date: u64,
    pub body: String,
    pub media: Vec<Media>,
    pub quote: Option<Quote>,
    /// Topic that the author chose, which works as a hashtag
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<Poll>,
    pub likes: u64,
    #[serde(default)]
    pub reposts: u64,
    #[serde(default)]
    pub quotes: u64,
    /// Times that someone sent it to others
    #[serde(default)]
    pub shares: u64,
    /// How many replies it has, which can be more than the ones in `replies`
    #[serde(default)]
    pub reply_count: u64,
    /// Whether Threads left replies out. Visitors without an account only get the first ones
    #[serde(default)]
    pub more_replies: bool,
    /// Posts above this one, from the first of the conversation
    pub parents: Vec<Subpost>,
    pub replies: Vec<Subpost>,
}

/// Post embedded within object
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Subpost {
    pub code: String,
    pub author: Author,
    /// Seconds since 1970. Zero when it isn't known
    pub date: u64,
    pub body: String,
    pub media: Vec<Media>,
    pub quote: Option<Quote>,
    /// Topic that the author chose, which works as a hashtag
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Who it answers to, unless it's its own author
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Who shared it in their own profile, if it's there because of that
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reposted_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll: Option<Poll>,
    pub likes: u64,
    #[serde(default)]
    pub reposts: u64,
    #[serde(default)]
    pub quotes: u64,
    /// Times that someone sent it to others
    #[serde(default)]
    pub shares: u64,
    #[serde(default)]
    pub reply_count: u64,
    /// Rest of the conversation that follows a reply. Each post answers the one before
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<Subpost>,
}

/// Post quoted by another one
#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Quote {
    Post(Box<Subpost>),
    /// It was deleted, or it isn't public
    Unavailable,
}

impl Subpost {
    /// Convert a subpost into its detailed counterpart
    pub async fn to_post(&self) -> Result<Post, SpoolsError> {
        let client = Threads::new()?;
        let post = client.fetch_post(&self.code).await?;

        Ok(post)
    }
}
