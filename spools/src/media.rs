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
