use crate::{error::SpoolsError, post::Subpost, Threads};
use serde::{Deserialize, Serialize};

/// User information and statistics
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub pfp: String,
    pub verified: bool,
    /// Its posts can only be seen by its followers
    pub private: bool,
    pub bio: String,
    pub followers: u64,
    pub links: Vec<String>,
    pub posts: Vec<Subpost>,
    /// Where older posts begin, if there are any. See [`Threads::fetch_older`]
    pub next: Option<String>,
}

/// Some posts of a profile
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Feed {
    pub posts: Vec<Subpost>,
    /// Where older posts begin, if there are any
    pub next: Option<String>,
}

/// User embedded within object
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Author {
    pub username: String,
    pub pfp: String,
    pub verified: bool,
}

impl Author {
    /// Convert author into its detailed counterpart
    pub async fn to_user(&self) -> Result<User, SpoolsError> {
        let client = Threads::new()?;
        let user = client.fetch_user(&self.username).await?;

        Ok(user)
    }
}
