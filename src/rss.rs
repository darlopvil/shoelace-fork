use crate::{
    common::{limit::Client, text::to_html},
    req, ShoelaceData,
};
use actix_web::{
    get,
    http::header::ContentType,
    web::{self, Data},
    HttpResponse, Responder, Result,
};
use chrono::{TimeZone, Utc};
use rss::{ChannelBuilder, ImageBuilder, Item, ItemBuilder};
use spools::{Quote, Subpost, Tab};

// Text of a post, followed by the post it quotes
fn description(post: &Subpost, base_url: &str) -> String {
    let body = to_html(&post.body, base_url);

    match &post.quote {
        Some(Quote::Post(quoted)) => {
            let author = to_html(&format!("@{}", quoted.author.username), base_url);
            let quoted = to_html(&quoted.body, base_url);
            format!("{body}<blockquote><p>{author}</p>{quoted}</blockquote>")
        }
        Some(Quote::Unavailable) => {
            format!("{body}<blockquote>This post is not available</blockquote>")
        }
        None => body,
    }
}

// Build an RSS feed for a profile
#[get("/{user}")]
pub(crate) async fn user(
    user: web::Path<String>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<impl Responder> {
    // Fetch user
    let request = req::user(user.clone(), Tab::Threads, client, store.to_owned()).await;

    match request {
        Ok(response) => {
            // Serialize posts
            let items: Vec<Item> = response
                .posts
                .iter()
                .map(|post| {
                    let date = Utc.timestamp_opt(post.date as i64, 0).unwrap();

                    ItemBuilder::default()
                        .title(format!(
                            "Post by {} on {}",
                            response.name,
                            date.format("%Y-%m-%d")
                        ))
                        .link(format!("{}/t/{}", store.base_url, post.code))
                        .description(description(post, &store.base_url))
                        .author(format!("@{}", post.author.username))
                        .pub_date(date.to_rfc2822())
                        .build()
                })
                .collect();

            // Include profile picture
            let pfp = ImageBuilder::default()
                .title(format!("@{}'s profile picture", user.clone()))
                .url(response.pfp.clone())
                .build();

            // Build channel
            let channel = ChannelBuilder::default()
                .title(format!("{} (@{})", response.name, user.clone()))
                .link(format!("{}/@{}", store.base_url, user.clone()))
                .description(to_html(&response.bio, &store.base_url))
                .image(pfp)
                .items(items)
                .build();

            // Return feed
            Ok(HttpResponse::Ok()
                .content_type(ContentType::xml())
                .body(channel.to_string()))
        }
        Err(error) => Err(error.into_plaintext()),
    }
}
