//! Data as Threads sends it. Its internal API can change at any time, so only the fields that a
//! post or a user can't do without are required. Any other field that is missing, or that comes in
//! a shape we don't know, is left empty.

use crate::{
    media::{Card, Media, MediaKind, Poll, PollOption},
    post::{Quote, Subpost},
    user::Author,
};
use reqwest::Url;
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use serde_json::Value;
use tracing::warn;

/// Reads a field, or leaves it empty if it isn't what we expected
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(
    deserializer: D,
) -> Result<T, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).unwrap_or_default())
}

/// Reads a list one by one, leaving out what can't be read
fn read_all<T: DeserializeOwned>(kind: &str, values: Vec<Value>) -> Vec<T> {
    values
        .into_iter()
        .filter_map(|value| {
            serde_json::from_value(value)
                .map_err(|err| warn!("Skipped a {kind}: {err}"))
                .ok()
        })
        .collect()
}

/// Space that a thumbnail should be able to fill
const THUMBNAIL: (f64, f64) = (600.0, 500.0);

#[derive(Debug, Default, Deserialize)]
struct Image {
    url: String,
    #[serde(default, deserialize_with = "lenient")]
    width: f64,
    #[serde(default, deserialize_with = "lenient")]
    height: f64,
}

impl Image {
    fn ratio(&self) -> f64 {
        (self.width / self.height * 10.0).round()
    }
}

#[derive(Debug, Default, Deserialize)]
struct Images {
    #[serde(default, deserialize_with = "lenient")]
    candidates: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct Link {
    url: String,
}

#[derive(Debug, Default, Deserialize)]
struct RawMedia {
    #[serde(default, deserialize_with = "lenient")]
    image_versions2: Images,
    #[serde(default, deserialize_with = "lenient")]
    video_versions: Vec<Value>,
    #[serde(default, deserialize_with = "lenient")]
    accessibility_caption: Option<String>,
}

impl RawMedia {
    /// Whether there's anything attached
    fn is_empty(&self) -> bool {
        self.image_versions2.candidates.is_empty() && self.video_versions.is_empty()
    }

    fn into_media(self) -> Option<Media> {
        let images: Vec<Image> = read_all("picture size", self.image_versions2.candidates);
        let video = read_all::<Link>("video version", self.video_versions)
            .into_iter()
            .next();

        // The first image has the highest quality. Videos have one too, as their cover
        let Some(main) = images.first() else {
            warn!("Skipped an attachment: it has no pictures");
            return None;
        };

        // Finds the smallest image that is big enough, and that isn't cropped
        let scale = (THUMBNAIL.0 / main.width).min(THUMBNAIL.1 / main.height);
        let thumbnail = images
            .iter()
            .filter(|image| image.ratio() == main.ratio() && image.width >= main.width * scale)
            .min_by(|a, b| a.width.total_cmp(&b.width))
            .unwrap_or(main);

        Some(Media {
            kind: match video {
                Some(_) => MediaKind::Video,
                None => MediaKind::Image,
            },
            alt: self.accessibility_caption,
            thumbnail: thumbnail.url.clone(),
            width: main.width as u32,
            height: main.height as u32,
            content: match video {
                Some(video) => video.url,
                None => main.url.clone(),
            },
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawAuthor {
    username: String,
    #[serde(default, deserialize_with = "lenient")]
    profile_pic_url: String,
    #[serde(default, deserialize_with = "lenient")]
    is_verified: bool,
}

#[derive(Debug, Default, Deserialize)]
struct Caption {
    #[serde(default, deserialize_with = "lenient")]
    text: String,
}

#[derive(Debug, Default, Deserialize)]
struct ShareInfo {
    #[serde(default, deserialize_with = "lenient")]
    quoted_post: Value,
    // Someone else's picture or video, without quoting the rest of the post
    #[serde(default, deserialize_with = "lenient")]
    quoted_attachment_post: Value,
    #[serde(default, deserialize_with = "lenient")]
    reposted_post: Value,
}

#[derive(Debug, Default, Deserialize)]
struct Topic {
    #[serde(default, deserialize_with = "lenient")]
    display_name: String,
}

#[derive(Debug, Default, Deserialize)]
struct LinkPreview {
    #[serde(default, deserialize_with = "lenient")]
    raw_url: String,
    // It goes through a page of Threads that knows who opens it
    #[serde(default, deserialize_with = "lenient")]
    url: String,
    #[serde(default, deserialize_with = "lenient")]
    title: String,
    #[serde(default, deserialize_with = "lenient")]
    display_url: String,
    #[serde(default, deserialize_with = "lenient")]
    image_url: String,
}

impl LinkPreview {
    fn into_card(self) -> Option<Card> {
        let url = [&self.raw_url, &self.url].into_iter().find_map(|url| {
            let url = Url::parse(url).ok()?;
            let url = match url.host_str()? {
                "l.threads.com" | "l.threads.net" | "l.instagram.com" => {
                    let (_, url) = url.query_pairs().find(|(name, _)| name == "u")?;
                    Url::parse(&url).ok()?
                }
                _ => url,
            };
            matches!(url.scheme(), "http" | "https").then_some(url)
        })?;
        let or = |text: String, other: &str| {
            if text.trim().is_empty() {
                other.to_string()
            } else {
                text
            }
        };
        let site = or(self.display_url, url.host_str().unwrap_or_default());

        Some(Card {
            title: or(self.title, &site),
            site,
            image: self.image_url,
            url: url.into(),
        })
    }
}

/// Post of Instagram attached to one of Threads
#[derive(Debug, Deserialize)]
struct Linked {
    user: RawAuthor,
    #[serde(default, deserialize_with = "lenient")]
    permalink: String,
    #[serde(default, deserialize_with = "lenient")]
    carousel_media: Vec<Value>,
    #[serde(flatten)]
    media: RawMedia,
}

impl Linked {
    fn card(&self) -> Option<Card> {
        let preview = LinkPreview {
            raw_url: self.permalink.clone(),
            title: format!("@{} on Instagram", self.user.username),
            display_url: String::from("instagram.com"),
            ..LinkPreview::default()
        };
        preview.into_card()
    }
}

#[derive(Debug, Default, Deserialize)]
struct PostInfo {
    #[serde(default, deserialize_with = "lenient")]
    direct_reply_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    repost_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    quote_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    reshare_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    share_info: ShareInfo,
    #[serde(default, deserialize_with = "lenient")]
    tag_header: Topic,
    #[serde(default, deserialize_with = "lenient")]
    reply_to_author: Option<RawAuthor>,
    #[serde(default, deserialize_with = "lenient")]
    link_preview_attachment: Option<LinkPreview>,
    #[serde(default, deserialize_with = "lenient")]
    linked_inline_media: Option<Linked>,
}

#[derive(Debug, Default, Deserialize)]
struct Tally {
    #[serde(default, deserialize_with = "lenient")]
    text: String,
    #[serde(default, deserialize_with = "lenient")]
    count: u64,
}

#[derive(Debug, Deserialize)]
struct RawPoll {
    tallies: Vec<Value>,
    #[serde(default, deserialize_with = "lenient")]
    expires_at: u64,
}

impl RawPoll {
    fn into_poll(self) -> Option<Poll> {
        let options: Vec<_> = read_all::<Tally>("poll option", self.tallies)
            .into_iter()
            .map(|tally| PollOption {
                text: tally.text,
                votes: tally.count,
            })
            .collect();

        (!options.is_empty()).then(|| Poll {
            votes: options
                .iter()
                .fold(0, |sum, option| sum.saturating_add(option.votes)),
            ends: self.expires_at,
            options,
        })
    }
}

/// Parts of a post that belong to someone else, or to another post
const FOREIGN: [&str; 3] = ["share_info", "linked_inline_media", "user"];

/// Finds the poll of a post, which is among its stickers, wherever Threads puts them
fn poll(value: &Value) -> Option<Poll> {
    match value {
        Value::Object(fields) => fields
            .get("poll")
            .and_then(|poll| RawPoll::deserialize(poll).ok()?.into_poll())
            .or_else(|| {
                fields
                    .iter()
                    .filter(|(name, _)| !FOREIGN.contains(&name.as_str()))
                    .find_map(|(_, value)| poll(value))
            }),
        Value::Array(items) => items.iter().find_map(poll),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
struct RawPost {
    code: String,
    user: RawAuthor,
    // Seconds since 1970
    taken_at: u32,
    #[serde(default, deserialize_with = "lenient")]
    caption: Caption,
    #[serde(default, deserialize_with = "lenient")]
    like_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    carousel_media: Vec<Value>,
    #[serde(default, deserialize_with = "lenient")]
    text_post_app_info: PostInfo,
    #[serde(skip)]
    poll: Option<Poll>,
    #[serde(flatten)]
    media: RawMedia,
}

impl RawPost {
    fn read(value: &Value) -> serde_json::Result<RawPost> {
        let mut post = RawPost::deserialize(value)?;
        post.poll = poll(value);

        Ok(post)
    }
}

/// Reads a post, along with the one it quotes. If it's a repost, it's the original one
fn with_quote(mut post: RawPost) -> Subpost {
    let shared = std::mem::take(&mut post.text_post_app_info.share_info);

    if !shared.reposted_post.is_null() {
        match RawPost::read(&shared.reposted_post) {
            Ok(mut original) => {
                // Only the first one counts, so this can't go on forever
                original.text_post_app_info.share_info.reposted_post = Value::Null;
                let mut original = with_quote(original);
                original.reposted_by = Some(post.user.username);
                return original;
            }
            Err(err) => warn!("Couldn't read a reposted post: {err}"),
        }
    }

    let mut post = Subpost::from(post);
    post.quote = quote(shared.quoted_post).or_else(|| {
        let mut attachment = shared.quoted_attachment_post;
        // It comes without a date
        if let Some(fields) = attachment.as_object_mut() {
            fields.entry("taken_at").or_insert(Value::from(0));
        }
        quote(attachment)
    });

    post
}

/// Reads a quoted post. The ones that visitors can't see come with little more than an ID
fn quote(post: Value) -> Option<Quote> {
    if post.is_null() {
        return None;
    }

    Some(match RawPost::read(&post) {
        Ok(post) => Quote::Post(Box::new(post.into())),
        Err(_) => Quote::Unavailable,
    })
}

/// Reads the attachments of a post, which come as a list only when there are many
fn attachments(list: Vec<Value>, single: RawMedia) -> Vec<Media> {
    let attached = if !list.is_empty() {
        read_all("attachment", list)
    } else if !single.is_empty() {
        vec![single]
    } else {
        vec![]
    };

    attached
        .into_iter()
        .filter_map(RawMedia::into_media)
        .collect()
}

impl From<RawPost> for Subpost {
    fn from(post: RawPost) -> Self {
        let info = post.text_post_app_info;
        let reply_to = info
            .reply_to_author
            .map(|author| author.username)
            .filter(|name| *name != post.user.username);
        let mut media = attachments(post.carousel_media, post.media);
        let mut card = info
            .link_preview_attachment
            .and_then(LinkPreview::into_card);

        if let Some(linked) = info.linked_inline_media {
            card = card.or_else(|| linked.card());
            if media.is_empty() {
                media = attachments(linked.carousel_media, linked.media);
                // It would be the same picture again
                if let (Some(card), false) = (&mut card, media.is_empty()) {
                    card.image.clear();
                }
            }
        }

        Subpost {
            code: post.code,
            author: Author {
                username: post.user.username,
                pfp: post.user.profile_pic_url,
                verified: post.user.is_verified,
            },
            date: post.taken_at.into(),
            body: post.caption.text,
            media,
            quote: None,
            topic: Some(info.tag_header.display_name).filter(|name| !name.trim().is_empty()),
            reply_to,
            reposted_by: None,
            card,
            poll: post.poll,
            likes: post.like_count,
            reposts: info.repost_count,
            quotes: info.quote_count,
            shares: info.reshare_count,
            reply_count: info.direct_reply_count,
            replies: vec![],
        }
    }
}

/// Reads a list of posts, which are at the given place of each item
fn posts_at(items: &Value, pointer: &str) -> Vec<Subpost> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.pointer(pointer))
        .filter_map(post)
        .collect()
}

/// Reads a single post
pub(crate) fn post(post: &Value) -> Option<Subpost> {
    RawPost::read(post)
        .map_err(|err| warn!("Skipped a post: {err}"))
        .ok()
        .map(with_quote)
}

/// Reads the posts of a profile. They come in threads, with the ones that go before a reply
pub(crate) fn feed(edges: &Value) -> Vec<Subpost> {
    edges
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|edge| {
            // The results of a search are a bit deeper
            edge.pointer("/node/thread_items")
                .or_else(|| edge.pointer("/node/thread/thread_items"))
        })
        .flat_map(|items| posts_at(items, "/post"))
        .collect()
}

/// Reads the posts of a thread
pub(crate) fn thread(edges: &Value) -> Vec<Subpost> {
    posts_at(edges, "/node")
}

/// Reads the threads that answer a post. In each one, every post answers the one before
pub(crate) fn threads(edges: &Value) -> Vec<Vec<Subpost>> {
    edges
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|edge| edge.pointer("/node/posts/edges"))
        .map(thread)
        .collect()
}

#[derive(Debug, Deserialize)]
pub(crate) struct RawUser {
    pub(crate) id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) full_name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) biography: String,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) is_verified: bool,
    #[serde(default, deserialize_with = "lenient")]
    text_post_app_is_private: Option<bool>,
    // For Instagram, which can be different
    #[serde(default, deserialize_with = "lenient")]
    is_private: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub(crate) follower_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    profile_pic_url: String,
    #[serde(default, deserialize_with = "lenient")]
    hd_profile_pic_versions: Vec<Value>,
    #[serde(default, deserialize_with = "lenient")]
    bio_links: Vec<Value>,
}

impl RawUser {
    pub(crate) fn is_private(&self) -> bool {
        self.text_post_app_is_private.unwrap_or(self.is_private)
    }

    /// The profile picture with the highest quality, which is the last one
    pub(crate) fn pfp(&mut self) -> String {
        let versions = std::mem::take(&mut self.hd_profile_pic_versions);

        match read_all::<Link>("profile picture", versions).pop() {
            Some(picture) => picture.url,
            None => std::mem::take(&mut self.profile_pic_url),
        }
    }

    pub(crate) fn links(&mut self) -> Vec<String> {
        read_all::<Link>("profile link", std::mem::take(&mut self.bio_links))
            .into_iter()
            .map(|link| link.url)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn picture(name: &str, width: u32, height: u32) -> Value {
        json!({ "url": name, "width": width, "height": height })
    }

    // A post with everything, changed with the given fields
    fn item(changes: Value) -> Value {
        let mut post = json!({
            "code": "abc",
            "user": { "username": "ana", "profile_pic_url": "pfp", "is_verified": true },
            "taken_at": 1,
            "caption": { "text": "hi" },
            "like_count": 5,
            "carousel_media": null,
            "image_versions2": { "candidates": [] },
            "video_versions": null,
            "accessibility_caption": null,
            "text_post_app_info": { "direct_reply_count": 7 },
        });
        for (key, value) in changes.as_object().unwrap() {
            post[key] = value.clone();
        }

        json!({ "post": post })
    }

    fn read(items: Vec<Value>) -> Vec<Subpost> {
        feed(&json!([{ "node": { "thread_items": items } }]))
    }

    #[test]
    fn reads_a_whole_post() {
        let post = read(vec![item(json!({}))]).remove(0);

        assert_eq!((post.code.as_str(), post.body.as_str()), ("abc", "hi"));
        assert_eq!((post.date, post.likes, post.reply_count), (1, 5, 7));
        assert_eq!(post.author.username, "ana");
        assert_eq!(post.author.pfp, "pfp");
        assert!(post.author.verified && post.media.is_empty());
    }

    #[test]
    fn odd_posts_do_not_affect_the_rest() {
        let good = item(json!({ "code": "good" }));
        let posts = read(vec![
            json!(null),
            json!({}),
            json!({ "post": { "code": "x" } }),
            item(json!({ "user": null })),
            item(json!({ "taken_at": "yesterday" })),
            item(json!({ "taken_at": u64::MAX })),
            good,
        ]);

        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].code, "good");
        for edges in [json!(null), json!({}), json!([{}, null, { "node": null }])] {
            assert!(feed(&edges).is_empty());
            assert!(thread(&edges).is_empty());
            assert!(threads(&edges).is_empty());
        }
    }

    #[test]
    fn odd_fields_are_left_empty() {
        for odd in [json!(null), json!("x"), json!(7), json!([1]), json!({})] {
            let fields = json!({
                "caption": odd, "like_count": odd, "carousel_media": odd, "image_versions2": odd,
                "video_versions": odd, "accessibility_caption": odd, "text_post_app_info": odd,
                "user": { "username": "ana", "profile_pic_url": odd, "is_verified": odd },
            });
            assert_eq!(read(vec![item(fields)]).len(), 1, "{odd}");
        }
    }

    #[test]
    fn picks_media() {
        let sizes = json!({ "candidates": [
            picture("big", 1000, 500), picture("crop", 700, 700),
            picture("mid", 600, 300), picture("small", 200, 100),
        ]});
        let carousel = json!([
            { "image_versions2": sizes, "accessibility_caption": "a cat" },
            { "image_versions2": { "candidates": [] } },
            { "image_versions2": sizes, "video_versions": [{ "url": "video" }] },
            { "image_versions2": { "candidates": [{ "url": "no size" }] } },
            null,
        ]);
        let media = read(vec![item(json!({ "carousel_media": carousel }))])
            .remove(0)
            .media;
        let found: Vec<_> = media
            .iter()
            .map(|m| (m.content.as_str(), m.thumbnail.as_str(), m.alt.as_deref()))
            .collect();

        assert_eq!(
            found,
            [
                ("big", "mid", Some("a cat")),
                ("video", "mid", None),
                ("no size", "no size", None),
            ]
        );
        assert!(matches!(media[1].kind, MediaKind::Video));
        assert_eq!((media[0].width, media[0].height), (1000, 500));
        assert_eq!((media[2].width, media[2].height), (0, 0));

        let single = read(vec![item(json!({ "image_versions2": sizes }))]).remove(0);
        assert_eq!(single.media.len(), 1);
    }

    #[test]
    fn reads_cards() {
        let card = |preview: Value| {
            let info = json!({ "link_preview_attachment": preview });
            read(vec![item(json!({ "text_post_app_info": info }))])
                .remove(0)
                .card
        };

        let tracked = "https://l.threads.com/?u=https%3A%2F%2Fexample.org%2Fa%3Fb%3D1&e=AT0";
        for (preview, url, title, site) in [
            (
                json!({ "raw_url": "https://example.org/a", "url": tracked, "title": "A",
                        "display_url": "Example" }),
                "https://example.org/a",
                "A",
                "Example",
            ),
            (
                json!({ "raw_url": null, "url": tracked, "title": " ", "display_url": null }),
                "https://example.org/a?b=1",
                "example.org",
                "example.org",
            ),
        ] {
            let card = card(preview).unwrap();
            assert_eq!((&*card.url, &*card.title, &*card.site), (url, title, site));
        }

        for odd in [
            json!(null),
            json!({}),
            json!({ "raw_url": "javascript:alert(1)", "title": "A" }),
            json!({ "url": "https://l.threads.com/?u=javascript%3Aalert(1)" }),
            json!({ "url": "https://l.threads.com/" }),
        ] {
            assert_eq!(card(odd.clone()), None, "{odd}");
        }
    }

    #[test]
    fn reads_reposts_and_replies() {
        let original = item(json!({
            "code": "original", "user": { "username": "eva" },
            "text_post_app_info": { "share_info": {
                "quoted_post": item(json!({ "code": "quoted" }))["post"],
                "reposted_post": item(json!({ "code": "loop" }))["post"],
            }},
        }));
        let info = json!({ "share_info": { "reposted_post": original["post"] } });
        let post = read(vec![item(json!({ "text_post_app_info": info }))]).remove(0);
        assert_eq!(post.code, "original");
        assert_eq!(post.author.username, "eva");
        assert_eq!(post.reposted_by.as_deref(), Some("ana"));
        assert!(matches!(post.quote, Some(Quote::Post(quoted)) if quoted.code == "quoted"));

        let info = json!({ "tag_header": { "display_name": "Gaming Threads" } });
        let post = read(vec![item(json!({ "text_post_app_info": info }))]).remove(0);
        assert_eq!(post.topic.as_deref(), Some("Gaming Threads"));

        // Better the empty post than nothing
        let info = json!({ "share_info": { "reposted_post": { "code": 7 } } });
        let post = read(vec![item(json!({ "text_post_app_info": info }))]).remove(0);
        assert_eq!(
            (&*post.code, post.reposted_by, post.topic),
            ("abc", None, None)
        );

        for (author, expected) in [
            (json!({ "username": "eva" }), Some("eva")),
            (json!({ "username": "ana" }), None),
            (json!(null), None),
        ] {
            let info = json!({ "reply_to_author": author });
            let post = read(vec![item(json!({ "text_post_app_info": info }))]).remove(0);
            assert_eq!(post.reply_to.as_deref(), expected);
        }
    }

    #[test]
    fn reads_polls() {
        let sticker = |tallies: Value| {
            json!([{ "poll": {
                "__typename": "XDTPollSticker", "expires_at": 9, "poll_id": "1", "tallies": tallies,
            }}])
        };
        let tallies = json!([{ "count": 76, "text": "yes" }, { "count": null, "text": "no" }]);

        let post = read(vec![item(json!({ "stickers": sticker(tallies.clone()) }))]).remove(0);
        let poll = post.poll.unwrap();
        assert_eq!((poll.votes, poll.ends, poll.options.len()), (76, 9, 2));
        assert_eq!((&*poll.options[1].text, poll.options[1].votes), ("no", 0));

        for changes in [
            json!({ "stickers": sticker(json!([])) }),
            json!({ "stickers": sticker(json!(null)) }),
            json!({ "poll": 7 }),
            // The one of another post
            json!({ "text_post_app_info": { "share_info": { "quoted_post": {
                "stickers": sticker(tallies)
            }}}}),
        ] {
            assert_eq!(read(vec![item(changes)]).remove(0).poll, None);
        }
    }

    #[test]
    fn reads_what_comes_from_elsewhere() {
        let media = json!({ "candidates": [picture("photo", 600, 300)] });
        let linked = json!({
            "user": { "username": "eva" }, "code": "x", "image_versions2": media,
            "permalink": "https://www.instagram.com/p/x/",
        });
        let info = json!({ "linked_inline_media": linked, "repost_count": 1, "quote_count": 2,
                           "reshare_count": 3 });
        let post = read(vec![item(json!({ "text_post_app_info": info }))]).remove(0);
        assert_eq!(post.media[0].content, "photo");
        assert_eq!((post.reposts, post.quotes, post.shares), (1, 2, 3));
        let card = post.card.unwrap();
        assert_eq!(card.title, "@eva on Instagram");
        assert_eq!(card.url, "https://www.instagram.com/p/x/");

        // Only the picture of another post
        let mut other = item(json!({ "code": "other", "image_versions2": media }));
        other["post"].as_object_mut().unwrap().remove("taken_at");
        let info = json!({ "share_info": { "quoted_attachment_post": other["post"] } });
        let post = read(vec![item(json!({ "text_post_app_info": info }))]).remove(0);
        let Some(Quote::Post(quoted)) = post.quote else {
            panic!("the other post is missing");
        };
        assert_eq!((&*quoted.code, quoted.date), ("other", 0));
        assert_eq!(quoted.media.len(), 1);
    }

    #[test]
    fn reads_quotes() {
        let quoting = |quoted: Value| {
            let info = json!({ "share_info": { "quoted_post": quoted } });
            let changes = json!({ "caption": null, "text_post_app_info": info });
            read(vec![item(changes)]).remove(0).quote
        };

        let inner = json!({ "share_info": { "quoted_post": item(json!({}))["post"] } });
        let quoted = item(json!({ "code": "quoted", "text_post_app_info": inner }));
        let Some(Quote::Post(quoted)) = quoting(quoted["post"].clone()) else {
            panic!("the quoted post is missing");
        };
        assert_eq!(
            (quoted.code.as_str(), quoted.body.as_str()),
            ("quoted", "hi")
        );
        assert!(quoted.quote.is_none());

        assert!(quoting(json!(null)).is_none());
        let deleted = json!({ "id": "1", "pk": "1", "text_post_app_info": {} });
        assert!(matches!(quoting(deleted), Some(Quote::Unavailable)));
    }

    #[test]
    fn reads_users() {
        let mut user: RawUser = serde_json::from_value(json!({
            "id": "1", "full_name": null, "hd_profile_pic_versions": [],
            "profile_pic_url": "small",
        }))
        .unwrap();
        assert_eq!(user.pfp(), "small");

        for (threads, instagram, expected) in [
            (None, false, false),
            (None, true, true),
            (Some(false), true, false),
            (Some(true), false, true),
        ] {
            user.text_post_app_is_private = threads;
            user.is_private = instagram;
            assert_eq!(user.is_private(), expected);
        }

        user.hd_profile_pic_versions = vec![json!({ "url": "a" }), json!({ "url": "b" })];
        assert_eq!(user.pfp(), "b");
        assert!(user.links().is_empty());
        user.bio_links = vec![json!({ "url": "a" }), json!({}), json!(null)];
        assert_eq!(user.links(), ["a"]);
    }
}
