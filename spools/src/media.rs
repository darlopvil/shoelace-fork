use serde::{Deserialize, Serialize};

/// Whether media is image or video
#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum MediaKind {
    Image,
    Video,
}

/// Media location and metadata
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Media {
    pub kind: MediaKind,
    pub alt: Option<String>,
    pub content: String,
    /// Smaller version, or the cover of a video
    pub thumbnail: String,
    /// Size of the original picture, or of the cover. Zero when it isn't known
    pub width: u32,
    pub height: u32,
}

/// Page that a post links to
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Card {
    pub url: String,
    pub title: String,
    /// Name of the site, such as "example.org"
    pub site: String,
    /// Picture of the page. Empty if it has none
    pub image: String,
}

/// Poll of a post
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Poll {
    pub options: Vec<PollOption>,
    /// Votes of every option
    pub votes: u64,
    /// Seconds since 1970. Zero when it isn't known
    pub ends: u64,
}

/// Something that can be voted in a poll
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct PollOption {
    pub text: String,
    pub votes: u64,
}
