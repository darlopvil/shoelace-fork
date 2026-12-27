use crate::{
    common::{limit::Client, text},
    req, ShoelaceData,
};
use actix_web::{
    get,
    web::{self, Data},
    HttpResponse, Responder, Result,
};
use chrono::{TimeZone, Utc};
use rss::{
    extension::{dublincore::DublinCoreExtension, Extension},
    Category, Channel, ChannelBuilder, Guid, ImageBuilder, Item, ItemBuilder,
};
use spools::{Media, MediaKind, Quote, Subpost, Tab, User};
use std::collections::BTreeMap;

// Longest title of a post, in characters
const MAX_TITLE: usize = 100;

// Minutes that readers should wait before asking again
const WAIT: &str = "60";

const ATOM: &str = "http://www.w3.org/2005/Atom";

// Start of a post, or what's in it if there's no text
fn title(post: &Subpost, name: &str) -> String {
    // In a single line. The first one isn't enough, as it can be the same in many posts
    let text = post.body.split_whitespace().collect::<Vec<_>>().join(" ");

    let title = match text {
        text if text.chars().count() > MAX_TITLE => {
            let cut: String = text.chars().take(MAX_TITLE).collect();
            // Without half a word at the end, unless it's a really long one
            let words = cut.rsplit_once(char::is_whitespace);
            format!("{}…", words.map_or(cut.as_str(), |(words, _)| words))
        }
        text if !text.is_empty() => text,
        _ => String::from(match (&post.poll, post.media.first(), &post.card) {
            (Some(_), _, _) => "Poll",
            (_, Some(media), _) if matches!(media.kind, MediaKind::Video) => "Video",
            (_, Some(_), _) => "Picture",
            (_, _, Some(card)) => &card.title,
            _ if post.quote.is_some() => "Quote",
            _ => "Post",
        }),
    };

    if post.author.username.eq_ignore_ascii_case(name) {
        title
    } else {
        format!("@{}: {title}", post.author.username)
    }
}

// Most readers don't play videos, so they are a cover that leads to them
fn media(media: &[Media]) -> String {
    media
        .iter()
        .map(|media| {
            let content = text::escaped(&media.content);
            let alt = text::escaped(media.alt.as_deref().unwrap_or_default());
            match media.kind {
                MediaKind::Image => format!("<p><img src=\"{content}\" alt=\"{alt}\"></p>"),
                MediaKind::Video if media.thumbnail.is_empty() => {
                    format!("<p><a href=\"{content}\">Watch the video</a></p>")
                }
                MediaKind::Video => format!(
                    "<p><a href=\"{content}\"><img src=\"{}\" alt=\"{alt}\"><br>Watch the video\
                    </a></p>",
                    text::escaped(&media.thumbnail)
                ),
            }
        })
        .collect()
}

// Everything in a post. Counters are left out, as readers would take each change as something new
fn description(post: &Subpost, base_url: &str) -> String {
    let mut html = text::to_html(&post.body, base_url);
    html.push_str(&media(&post.media));

    if let Some(poll) = &post.poll {
        html.push_str("<ul>");
        for option in &poll.options {
            html.push_str(&format!("<li>{}</li>", text::escaped(&option.text)));
        }
        html.push_str("</ul>");
    }
    if let Some(card) = &post.card {
        html.push_str(&format!(
            "<p><a href=\"{}\">{}</a></p>",
            text::escaped(&card.url),
            text::escaped(&card.title)
        ));
    }

    match &post.quote {
        Some(Quote::Post(quoted)) => {
            let author = text::to_html(&format!("@{}", quoted.author.username), base_url);
            // Nothing quotes a quote, so this ends here
            let quoted = description(quoted, base_url);
            html.push_str(&format!("<blockquote><p>{author}</p>{quoted}</blockquote>"));
        }
        Some(Quote::Unavailable) => {
            html.push_str("<blockquote>This post is not available</blockquote>");
        }
        None => {}
    }

    html
}

fn item(post: &Subpost, name: &str, base_url: &str) -> Item {
    let date = Utc.timestamp_opt(post.date as i64, 0).single();

    ItemBuilder::default()
        .title(title(post, name))
        .link(format!("{base_url}/t/{}", post.code))
        // It's the same in every instance, and it never changes
        .guid(Guid {
            value: format!("https://www.threads.com/t/{}", post.code),
            permalink: false,
        })
        .description(description(post, base_url))
        // The author of RSS has to be an email address
        .dublin_core_ext(DublinCoreExtension {
            creators: vec![format!("@{}", post.author.username)],
            ..Default::default()
        })
        .categories(
            post.topic
                .iter()
                .map(|topic| Category {
                    name: topic.clone(),
                    domain: None,
                })
                .collect::<Vec<_>>(),
        )
        .pub_date(date.filter(|_| post.date > 0).map(|date| date.to_rfc2822()))
        .build()
}

// Address of the feed itself, which some readers need
fn itself(name: &str, base_url: &str) -> Extension {
    Extension {
        name: String::from("atom:link"),
        attrs: BTreeMap::from([
            (String::from("href"), format!("{base_url}/rss/{name}")),
            (String::from("rel"), String::from("self")),
            (String::from("type"), String::from("application/rss+xml")),
        ]),
        ..Default::default()
    }
}

fn channel(name: &str, profile: &User, base_url: &str) -> Channel {
    let title = format!("{} (@{name})", profile.name);
    let link = format!("{base_url}/@{name}");

    let picture = (!profile.pfp.is_empty()).then(|| {
        ImageBuilder::default()
            .title(title.clone())
            .url(profile.pfp.clone())
            .link(link.clone())
            .build()
    });

    ChannelBuilder::default()
        .title(title)
        .link(link)
        .description(text::to_html(&profile.bio, base_url))
        .image(picture)
        .ttl(String::from(WAIT))
        .namespaces(BTreeMap::from([(String::from("atom"), String::from(ATOM))]))
        .extensions(BTreeMap::from([(
            String::from("atom"),
            BTreeMap::from([(String::from("link"), vec![itself(name, base_url)])]),
        )]))
        .items(
            profile
                .posts
                .iter()
                .map(|post| item(post, name, base_url))
                .collect::<Vec<_>>(),
        )
        .build()
}

// Leaves out the characters that XML can't have, not even escaped. One is enough to break a feed
fn valid(xml: &str) -> String {
    xml.chars()
        .filter(|c| {
            matches!(c, '\t' | '\n' | '\r') || (*c >= ' ' && !matches!(c, '\u{FFFE}' | '\u{FFFF}'))
        })
        .collect()
}

// Build an RSS feed for a profile
#[get("/{user}")]
pub(crate) async fn user(
    name: web::Path<String>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<impl Responder> {
    let profile = req::user(name.clone(), Tab::Threads, client, store.to_owned())
        .await
        .map_err(|error| error.into_plaintext())?;
    let feed = channel(&name, &profile, &store.base_url).to_string();

    Ok(HttpResponse::Ok()
        // Without the charset, some readers take it as ASCII
        .content_type("text/xml; charset=utf-8")
        .body(valid(&feed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const BASE: &str = "https://shoelace.example";

    fn post(changes: Value) -> Value {
        let mut post = json!({
            "code": "abc", "author": { "username": "ana", "pfp": "", "verified": false },
            "date": 1781098890, "body": "", "media": [], "quote": null, "likes": 0,
        });
        for (name, value) in changes.as_object().unwrap() {
            post[name] = value.clone();
        }
        post
    }

    // Writes a feed and reads it back
    fn read(posts: Value) -> Channel {
        let profile = json!({
            "id": 1, "name": "Ana\u{1}", "pfp": format!("{BASE}/proxy/a.jpg?b=1&c=2"),
            "verified": false, "private": false, "bio": "a < b", "links": [], "followers": 1,
            "posts": posts, "next": null,
        });
        let profile = serde_json::from_value(profile).unwrap();
        let xml = valid(&channel("ana", &profile, BASE).to_string());

        Channel::read_from(xml.as_bytes()).unwrap()
    }

    #[test]
    fn feeds_are_complete() {
        let feed = read(json!([post(json!({
            "body": "One\u{8} & <two>\nthree", "topic": "Music",
            "media": [
                { "kind": "Image", "alt": null, "content": "https://a/1?x=1&y=2", "thumbnail": "",
                  "width": 1, "height": 1 },
                { "kind": "Video", "alt": "\"b\"", "content": "https://a/2", "width": 1,
                  "thumbnail": "https://a/3", "height": 1 },
            ],
            "card": { "url": "https://example.org/", "title": "Card", "site": "", "image": "" },
            "poll": { "options": [{ "text": "yes", "votes": 7 }], "votes": 7, "ends": 0 },
            "quote": { "Post": post(json!({ "body": "quoted ]]> text" })) },
        }))]));

        assert_eq!(feed.title(), "Ana (@ana)");
        assert_eq!(feed.ttl(), Some(WAIT));
        assert_eq!(feed.image().unwrap().link(), format!("{BASE}/@ana"));
        let itself = &feed.extensions()["atom"]["link"][0];
        assert_eq!(itself.attrs["href"], format!("{BASE}/rss/ana"));

        let item = &feed.items()[0];
        assert_eq!(item.title(), Some("One & <two> three"));
        assert_eq!(item.link(), Some(&*format!("{BASE}/t/abc")));
        assert_eq!(
            item.guid().unwrap().value(),
            "https://www.threads.com/t/abc"
        );
        assert!(!item.guid().unwrap().is_permalink());
        assert_eq!(item.dublin_core_ext().unwrap().creators(), ["@ana"]);
        assert_eq!(item.categories()[0].name(), "Music");
        assert_eq!(item.pub_date(), Some("Wed, 10 Jun 2026 13:41:30 +0000"));

        let html = item.description().unwrap();
        for part in [
            "One &amp; &lt;two&gt;<br>three",
            "<img src=\"https://a/1?x=1&amp;y=2\" alt=\"\">",
            "<a href=\"https://a/2\"><img src=\"https://a/3\" alt=\"&quot;b&quot;\">",
            "<li>yes</li>",
            "<a href=\"https://example.org/\">Card</a>",
            "quoted ]]&gt; text</blockquote>",
        ] {
            assert!(html.contains(part), "{part} isn't in {html}");
        }
        assert!(!html.contains('7'));
    }

    #[test]
    fn titles_say_what_is_there() {
        let long = "word ".repeat(40);
        let video = json!([{ "kind": "Video", "alt": null, "content": "a", "thumbnail": "",
                             "width": 0, "height": 0 }]);
        let eva = json!({ "username": "eva", "pfp": "", "verified": false });
        for (changes, expected) in [
            (
                json!({ "body": "\n  Hi \nthere" }),
                String::from("Hi there"),
            ),
            (
                json!({ "body": long }),
                format!("{}…", ["word"; 20].join(" ")),
            ),
            (
                json!({ "body": "ñ".repeat(150) }),
                format!("{}…", "ñ".repeat(100)),
            ),
            (json!({ "media": video }), String::from("Video")),
            (json!({ "quote": "Unavailable" }), String::from("Quote")),
            (json!({}), String::from("Post")),
            (
                json!({ "body": "Hi", "author": eva }),
                String::from("@eva: Hi"),
            ),
        ] {
            let feed = read(json!([post(changes)]));
            assert_eq!(feed.items()[0].title(), Some(&*expected));
        }

        let feed = read(json!([post(json!({ "date": 0 }))]));
        assert_eq!(feed.items()[0].pub_date(), None);
    }
}
