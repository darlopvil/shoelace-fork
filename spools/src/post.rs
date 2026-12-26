use crate::error::SpoolsError;
use crate::{media::Media, user::Author, Threads};
use serde::{Deserialize, Serialize};

/// Post contents, metadata, media and interactions
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Post {
    pub id: String,
    pub author: Author,
    pub date: u64,
    pub body: String,
    pub media: Vec<Media>,
    pub quote: Option<Quote>,
    pub likes: u64,
    /// Posts above this one, from the first of the conversation
    pub parents: Vec<Subpost>,
    pub replies: Vec<Subpost>,
}

/// Post embedded within object
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Subpost {
    pub code: String,
    pub author: Author,
    pub date: u64,
    pub body: String,
    pub media: Vec<Media>,
    pub quote: Option<Quote>,
    pub likes: u64,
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
