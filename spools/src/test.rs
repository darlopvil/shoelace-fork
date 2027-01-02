use crate::{
    fake::{Fake, FILE_SIZE},
    MediaKind, Quote, SearchKind, SpoolsError, Subpost, Tab, Threads,
};
use reqwest::Url;

async fn start() -> (Fake, Threads) {
    let fake = Fake::start().await;
    let threads = Threads::with_options(fake.options()).unwrap();
    (fake, threads)
}

fn codes(posts: &[Subpost]) -> String {
    let codes: Vec<_> = posts
        .iter()
        .map(|post| post.code.replacen("Post0", "", 1))
        .collect();
    codes.join(" ")
}

#[tokio::test]
async fn reads_profiles() {
    let (_fake, threads) = start().await;
    let user = threads.fetch_user("Ana").await.unwrap();

    assert_eq!((user.id, user.followers), (314, 1000));
    assert_eq!(user.name, "Ana & <co>");
    assert!(user.verified && !user.private);
    assert!(user.pfp.contains("/ana.jpg"), "{}", user.pfp);

    // The ones of the page and the first ones of the query. One can't be read, and another repeats
    assert_eq!(
        codes(&user.posts),
        "DAna01 DAna02 DAna03 DAna04 DAna05 DAna06 DAna08 DAna09"
    );
    assert_eq!(user.next.as_deref(), Some("Q2"));

    let [text, pictures, video, poll, card, quote, _, linked] = &user.posts[..] else {
        panic!()
    };
    assert_eq!((text.likes, text.reply_count, text.reposts), (1000, 2, 1));
    assert_eq!(text.topic.as_deref(), Some("Cat Threads"));
    assert_eq!(pictures.media.len(), 2);
    assert!(pictures.media[0].thumbnail.contains("small"));
    assert!(pictures.media[0].content.contains("large"));
    assert_eq!(pictures.media[1].alt.as_deref(), Some("A \"cat\""));
    assert!(matches!(video.media[0].kind, MediaKind::Video));
    assert!(video.media[0].content.contains("cat.mp4"));
    assert_eq!(poll.poll.as_ref().unwrap().votes, 4);
    assert_eq!(card.card.as_ref().unwrap().url, "https://example.org/news");
    assert!(matches!(&quote.quote, Some(Quote::Post(post)) if post.author.username == "leo"));
    assert_eq!(linked.media.len(), 1);

    let private = threads.fetch_user("private").await.unwrap();
    assert!(private.private && private.posts.is_empty());
}

#[tokio::test]
async fn reads_every_tab() {
    let (_fake, threads) = start().await;

    for (tab, expected) in [
        (Tab::Replies, "DLeo02 DAna11"),
        (Tab::Media, "DAna02"),
        (Tab::Reposts, "DEva01"),
    ] {
        let user = threads.fetch_tab("ana", tab).await.unwrap();
        assert_eq!(codes(&user.posts), expected);
        assert!(user.next.is_none());

        let last = user.posts.last().unwrap();
        assert_eq!(last.reply_to.is_some(), tab == Tab::Replies);
        assert_eq!(last.reposted_by.is_some(), tab == Tab::Reposts);
    }
}

#[tokio::test]
async fn scrolls_down() {
    let (fake, threads) = start().await;
    threads.fetch_user("ana").await.unwrap();

    // The profile is still open, so it's only the query
    let older = threads.fetch_older("ana", "Q2").await.unwrap();
    assert_eq!(codes(&older.posts), "DAna10");
    assert!(older.next.is_none());

    let requests = fake.requests();
    assert_eq!(requests.len(), 3);

    // As the page would do it, with what the page said
    let query = &requests[2];
    assert_eq!(query.method.as_deref(), Some("POST"));
    assert_eq!(
        query.header("Referer"),
        Some("https://www.threads.com/@ana")
    );
    assert_eq!(query.header("Cookie"), Some("csrftoken=cookie"));
    assert_eq!(query.header("X-CSRFToken"), Some("cookie"));
    assert_eq!(query.header("X-FB-LSD"), Some("abc"));
    assert_eq!(query.field("lsd").as_deref(), Some("abc"));
    assert!(query
        .field("variables")
        .unwrap()
        .contains("\"userID\":\"7\""));

    // Threads says no, and the profile has to be opened again the next time
    let error = threads.fetch_older("ana", "Q9").await.unwrap_err();
    assert!(matches!(error, SpoolsError::RateLimited));
    assert!(!threads.is_open("ana"));
}

#[tokio::test]
async fn leaves_older_posts_alone_when_limited() {
    let (fake, threads) = start().await;
    let queries = || {
        let requests = fake.requests();
        let queries = requests.iter().filter(|request| request.body.is_some());
        (requests.len(), queries.count())
    };

    // Profiles are still useful, and Threads only gets the query once
    for visits in 1..=5 {
        let user = threads.fetch_user("busy").await.unwrap();
        assert_eq!(user.posts.len(), 6);
        assert_eq!(user.next.as_deref(), Some("Q9"));
        assert!(
            matches!(user.older, Some(Err(error)) if matches!(*error, SpoolsError::RateLimited))
        );
        assert_eq!(queries(), (visits + 1, 1));
    }

    // For everyone, and without opening the profile
    let error = threads.fetch_older("ana", "Q2").await.unwrap_err();
    assert!(matches!(error, SpoolsError::RateLimited));
    assert_eq!(queries(), (6, 1));

    // Until some time has passed
    threads.rest();
    let user = threads.fetch_user("ana").await.unwrap();
    assert!(matches!(user.older, Some(Ok(()))));
    assert_eq!((user.posts.len(), queries()), (8, (8, 2)));
}

#[tokio::test]
async fn reads_conversations() {
    let (_fake, threads) = start().await;
    let post = threads.fetch_post("DAnaPost001").await.unwrap();

    assert_eq!(post.author.username, "ana");
    assert_eq!((post.likes, post.reply_count), (1000, 40));
    assert!(post.more_replies);
    assert_eq!(codes(&post.parents), "DLeo04");
    // Other posts that the page suggests aren't part of it
    assert_eq!(codes(&post.replies), "DAna13 DEva03 DLeo05");
    assert_eq!(codes(&post.replies[1].replies), "DAna14");
}

#[tokio::test]
async fn searches() {
    let (_fake, threads) = start().await;

    for (query, kind, expected) in [
        ("cats", SearchKind::Default, "DEva02 DLeo03"),
        (" Cat Threads ", SearchKind::Tags, "DEva02 DLeo03"),
        ("nothing", SearchKind::Default, ""),
    ] {
        let found = threads.search(query, kind).await.unwrap();
        assert_eq!(codes(&found.posts), expected, "{query}");
    }
}

#[tokio::test]
async fn tells_errors_apart() {
    let (fake, threads) = start().await;

    for name in ["missing", "MISSING"] {
        let error = threads.fetch_user(name).await.unwrap_err();
        assert!(matches!(error, SpoolsError::NotFound(_)), "{error}");
    }
    let error = threads.fetch_user("limited").await.unwrap_err();
    assert!(matches!(error, SpoolsError::RateLimited), "{error}");
    for name in ["changed", "loop", "away"] {
        let error = threads.fetch_user(name).await.unwrap_err();
        assert!(matches!(error, SpoolsError::InvalidResponse), "{error}");
    }
    let error = threads.fetch_post("DAnaPost099").await.unwrap_err();
    assert!(matches!(error, SpoolsError::NotFound(_)), "{error}");

    // Nobody can have these, so Threads doesn't hear about them
    let before = fake.requests().len();
    for name in ["cant-have-dashes", "", "a/b"] {
        assert!(threads.fetch_user(name).await.is_err());
    }
    assert!(threads.fetch_post("foo").await.is_err());
    assert_eq!(fake.requests().len(), before);

    // Nobody listens there
    let mut options = fake.options();
    options.sidecar = Some(String::from("http://127.0.0.1:9"));
    let threads = Threads::with_options(options).unwrap();
    let error = threads.fetch_user("ana").await.unwrap_err();
    assert!(matches!(error, SpoolsError::RequestError(_)), "{error}");
}

#[tokio::test]
async fn fetches_files() {
    let (fake, threads) = start().await;
    let cdn = Url::parse("https://scontent.cdninstagram.com").unwrap();

    for (file, kind, range, status, size) in [
        ("one.jpg?oe=1", MediaKind::Image, None, 200, FILE_SIZE),
        ("cat.mp4", MediaKind::Video, None, 206, FILE_SIZE),
        ("cat.mp4", MediaKind::Video, Some("bytes=990-"), 206, 10),
    ] {
        let url = cdn.join(file).unwrap();
        let mut answer = threads.fetch_file(&url, kind, range).await.unwrap();
        assert_eq!(answer.status(), status);
        assert_eq!(answer.size(), Some(size as u64));

        let mut received = 0;
        while let Some(chunk) = answer.chunk().await.unwrap() {
            received += chunk.len();
        }
        assert_eq!(received, size);
        assert_eq!(fake.requests().last().unwrap().url, url.as_str());
    }
}
