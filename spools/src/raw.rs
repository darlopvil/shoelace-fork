//! Data as Threads sends it. Its internal API can change at any time, so only the fields that a
//! post or a user can't do without are required. Any other field that is missing, or that comes in
//! a shape we don't know, is left empty.

use crate::{
    media::{Media, MediaKind},
    post::{Quote, Subpost},
    user::Author,
};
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
}

#[derive(Debug, Default, Deserialize)]
struct PostInfo {
    #[serde(default, deserialize_with = "lenient")]
    direct_reply_count: u64,
    #[serde(default, deserialize_with = "lenient")]
    share_info: ShareInfo,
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
    #[serde(flatten)]
    media: RawMedia,
}

/// Reads a post, along with the one it quotes
fn with_quote(mut post: RawPost) -> Subpost {
    let quoted = std::mem::take(&mut post.text_post_app_info.share_info.quoted_post);

    let mut post = Subpost::from(post);
    post.quote = quote(quoted);

    post
}

/// Reads a quoted post. The ones that visitors can't see come with little more than an ID
fn quote(post: Value) -> Option<Quote> {
    if post.is_null() {
        return None;
    }

    Some(match serde_json::from_value::<RawPost>(post) {
        Ok(post) => Quote::Post(Box::new(post.into())),
        Err(_) => Quote::Unavailable,
    })
}

impl From<RawPost> for Subpost {
    fn from(post: RawPost) -> Self {
        let attached: Vec<RawMedia> = if !post.carousel_media.is_empty() {
            read_all("attachment", post.carousel_media)
        } else if !post.media.is_empty() {
            vec![post.media]
        } else {
            vec![]
        };

        Subpost {
            code: post.code,
            author: Author {
                username: post.user.username,
                pfp: post.user.profile_pic_url,
                verified: post.user.is_verified,
            },
            date: post.taken_at.into(),
            body: post.caption.text,
            media: attached
                .into_iter()
                .filter_map(RawMedia::into_media)
                .collect(),
            quote: None,
            likes: post.like_count,
            reply_count: post.text_post_app_info.direct_reply_count,
            replies: vec![],
        }
    }
}

/// Reads a list of posts, which are at the given place of each item
fn posts_at(items: &Value, pointer: &str) -> Vec<Subpost> {
    let posts = items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.pointer(pointer).cloned())
        .collect();

    read_all::<RawPost>("post", posts)
        .into_iter()
        .map(with_quote)
        .collect()
}

/// Reads a single post
pub(crate) fn post(post: &Value) -> Option<Subpost> {
    serde_json::from_value(post.clone())
        .map_err(|err| warn!("Couldn't read a post: {err}"))
        .ok()
        .map(with_quote)
}

/// Reads the posts of a profile. They come in threads, with the ones that go before a reply
pub(crate) fn feed(edges: &Value) -> Vec<Subpost> {
    edges
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|edge| edge.pointer("/node/thread_items"))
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
