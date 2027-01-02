use crate::{
    common::{
        config::{Endpoint, Limits},
        limit::{Limiter, Queries},
    },
    routes, ShoelaceData,
};
use actix_web::{body::MessageBody, dev::ServiceResponse, test, web, App};
use serde_json::Value;
use spools::{fake::Fake, Options, Threads};
use std::time::Duration;

const INSTANCE: &str = "https://shoelace.example";

// Settings for tests, without a cache or limits. Nobody listens at the address of the sidecar, so a
// test that needs Threads fails instead of reaching it
pub(crate) fn data(proxy: bool) -> ShoelaceData {
    with_threads(
        proxy,
        Options {
            sidecar: Some(String::from("http://127.0.0.1:9")),
            ..Options::default()
        },
    )
}

fn with_threads(proxy: bool, options: Options) -> ShoelaceData {
    ShoelaceData {
        proxy,
        base_url: String::new(),
        rss: false,
        max_age: Duration::ZERO,
        queries: Queries::new(&Limits {
            queries: 0,
            queries_per_hour: 0,
            all_queries: 0,
            all_queries_per_hour: 0,
            files: 0,
            files_per_minute: 0,
        }),
        files: Limiter::new(0, 0.0),
        health: Default::default(),
        threads: Threads::with_options(options).unwrap(),
    }
}

struct Page {
    status: u16,
    location: String,
    kind: String,
    body: Vec<u8>,
}

impl Page {
    async fn read<B: MessageBody>(response: ServiceResponse<B>) -> Page {
        let header = |name: &str| {
            let value = response.headers().get(name);
            value.map_or_else(String::new, |value| value.to_str().unwrap().into())
        };

        Page {
            status: response.status().as_u16(),
            location: header("location"),
            kind: header("content-type"),
            body: test::read_body(response).await.to_vec(),
        }
    }

    fn text(&self) -> String {
        // Slashes are escaped in attributes
        String::from_utf8_lossy(&self.body).replace("&#x2F;", "/")
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

// Opens some addresses of an instance with everything enabled, one after another
async fn open(paths: &[&str]) -> Vec<Page> {
    let fake = Fake::start().await;
    let mut data = with_threads(true, fake.options());
    data.base_url = String::from(INSTANCE);
    data.rss = true;

    let app = test::init_service(App::new().app_data(web::Data::new(data)).configure(routes(
        &Endpoint {
            frontend: true,
            api: true,
            rss: true,
        },
    )))
    .await;

    let mut pages = vec![];
    for path in paths {
        let request = test::TestRequest::get().uri(path).to_request();
        pages.push(Page::read(test::call_service(&app, request).await).await);
    }
    pages
}

// Addresses of everything that a page loads by itself
fn loaded(html: &str) -> Vec<&str> {
    ["src=\"", "poster=\"", "<link rel=\"stylesheet\" href=\""]
        .iter()
        .flat_map(|start| html.split(start).skip(1))
        .map(|rest| rest.split('"').next().unwrap())
        .collect()
}

#[actix_web::test]
async fn pages_show_what_threads_says() {
    for (path, expected) in [
        (
            "/@ana",
            &[
                "Ana &amp; &lt;co&gt;",
                "1k followers",
                "Hello &lt;b&gt;world&lt;/b&gt; &amp; all<br>See",
                "<a href=\"/@leo\">@leo</a>",
                "<a href=\"/search?q=Music&amp;serp_type=tags\">#Music</a>",
                "10 Jun 2026, 13:41 UTC",
                "alt=\"Picture 1 of 2\"",
                "alt=\"A &quot;cat&quot;\"",
                "aria-label=\"Video\"",
                "<span>75%</span>",
                "News about cats",
                "The post of leo",
                "An older post",
                "/@ana?after=Q2\"",
                "/rss/ana\"",
            ][..],
        ),
        ("/@ana?after=Q2", &["Older posts by", "The first post"]),
        ("/@ana/replies", &["Is it a cat?", "Replying to"]),
        ("/@ana/media", &["Two pictures"]),
        ("/@ana/reposts", &["Reposted by @ana", "The post of eva"]),
        ("/@private", &["This account is private"]),
        (
            "/t/DAnaPost001",
            &[
                "The post above",
                "And another thing",
                "An answer to the reply",
                "This post has 40 replies",
            ],
        ),
        ("/search?q=cats", &["Cats &amp; dogs", "Only cats"]),
        ("/search?q=nothing", &["Threads found nothing"]),
        ("/", &["an alternative frontend for Threads"]),
        (
            "/about",
            &[
                "modified since December 2026",
                "Threads doesn't know who is reading",
            ],
        ),
    ] {
        let page = &open(&[path]).await[0];
        let html = page.text();
        assert_eq!(page.status, 200, "{path}");
        assert!(page.kind.starts_with("text/html"), "{path}");
        for text in expected {
            assert!(html.contains(text), "{text} in {path}");
        }

        // Whoever uses it can find this code, and the original
        for link in [
            "https://github.com/darlopvil/shoelace-fork",
            "https://sr.ht/~nixgoat/shoelace",
        ] {
            assert!(html.contains(&format!("<a href=\"{link}\"")), "{path}");
        }

        // The visitor never contacts Threads
        for address in loaded(&html) {
            assert!(
                address.starts_with("/static/")
                    || address.starts_with(&format!("{INSTANCE}/proxy/")),
                "{address} in {path}"
            );
        }
        assert!(!html.contains("<b>") && !html.contains("javascript:"));
    }
}

#[actix_web::test]
async fn errors_say_what_happened() {
    for (path, status, link) in [
        ("/@missing", 404, "https://www.threads.com/@missing"),
        ("/@limited", 503, "https://www.threads.com/@limited"),
        ("/@changed", 502, "https://www.threads.com/@changed"),
        (
            "/t/DAnaPost099",
            404,
            "https://www.threads.com/t/DAnaPost099",
        ),
        ("/@ana?after=Q9", 503, "https://www.threads.com/@ana"),
        ("/no/such/page", 404, ""),
        ("/search?q=", 400, ""),
    ] {
        let page = &open(&[path]).await[0];
        let html = page.text();
        assert_eq!(page.status, status, "{path}");
        assert!(html.contains(&format!(">{status}</h1>")), "{path}");
        assert_eq!(html.contains("Open it on Threads"), !link.is_empty());
        assert!(html.contains(link), "{link} in {path}");
    }

    let page = &open(&["/api/user/missing"]).await[0];
    assert_eq!(
        (page.status, page.json()["status"].as_u64()),
        (404, Some(404))
    );
}

#[actix_web::test]
async fn the_search_box_leads_to_pages() {
    for (path, location) in [
        ("/find?value=ana", "/@ana"),
        (
            "/find?value=two+words",
            "/search?q=two%20words&serp_type=default",
        ),
        (
            "/find?value=ana&search=Search",
            "/search?q=ana&serp_type=default",
        ),
        ("/@ana/post/DAnaPost001", "/t/DAnaPost001"),
    ] {
        let page = &open(&[path]).await[0];
        assert_eq!((page.status, &*page.location), (307, location), "{path}");
    }
}

#[actix_web::test]
async fn api_says_the_same() {
    let pages = open(&[
        "/api/user/ana",
        "/api/user/ana?after=Q2",
        "/api/user/ana/reposts",
        "/api/post/DAnaPost001",
        "/api/search?q=cats",
    ])
    .await;
    assert!(pages.iter().all(|page| page.status == 200));
    let answers: Vec<_> = pages.iter().map(Page::json).collect();

    assert_eq!(answers[0]["followers"], 1000);
    assert_eq!(answers[0]["posts"][0]["code"], "DAnaPost001");
    assert_eq!(answers[1]["posts"][0]["body"], "The first post");
    assert_eq!(answers[2]["posts"][0]["reposted_by"], "ana");
    assert_eq!(
        answers[3]["replies"][1]["replies"][0]["code"],
        "DAnaPost014"
    );
    assert_eq!(answers[4]["posts"][1]["body"], "Only cats");
}

#[actix_web::test]
async fn feeds_can_be_read() {
    let page = &open(&["/rss/ana"]).await[0];
    let feed = rss::Channel::read_from(&page.body[..]).unwrap();

    assert_eq!((page.status, feed.items().len()), (200, 8));
    let first = &feed.items()[0];
    assert_eq!(first.link(), Some("https://shoelace.example/t/DAnaPost001"));
    assert!(first.title().unwrap().starts_with("Hello <b>world</b>"));
    assert!(!first.description().unwrap().contains("<b>"));
}

#[actix_web::test]
async fn media_goes_through_the_instance() {
    let html = open(&["/@ana"]).await[0].text();
    let file = |name: &str| {
        let found = loaded(&html).into_iter().find(|url| url.contains(name));
        found
            .unwrap()
            .replacen(INSTANCE, "", 1)
            .replace("&amp;", "&")
    };
    let cdn = "/proxy/scontent.cdninstagram.com";

    for (path, status, kind) in [
        (file("one.jpg"), 200, "image/jpeg"),
        (file("cat.mp4"), 200, "video/mp4"),
        (format!("{cdn}/missing.jpg"), 404, ""),
        (format!("{cdn}/moved.jpg"), 502, ""),
        (format!("{cdn}/page.jpg"), 502, ""),
        (String::from("/proxy/example.org/cat.jpg"), 404, ""),
    ] {
        let page = &open(&[&path]).await[0];
        assert_eq!(page.status, status, "{path}");
        if status == 200 {
            assert_eq!((&*page.kind, page.body.len()), (kind, 1000), "{path}");
        }
    }
}

#[actix_web::test]
async fn health_follows_the_visits() {
    let pages = open(&["/health", "/@ana", "/health", "/@limited", "/health"]).await;
    let state = |page: &Page| (page.status, page.json()["status"].to_string());

    assert_eq!(pages[2].status, 200);
    assert_eq!(pages[2].json()["status"], "ok");
    assert_eq!(state(&pages[4]), (503, String::from("\"failing\"")));
    assert_eq!(pages[0].status, 200);
}

#[actix_web::test]
async fn health_notices_limited_older_posts() {
    let pages = open(&["/@busy", "/health", "/@busy?after=Q9"]).await;

    assert_eq!(pages[0].status, 200);
    assert!(pages[0].text().contains("Two pictures"));
    let health = pages[1].json();
    assert_eq!(
        (pages[1].status, &health["profiles"]["status"]),
        (503, &"ok".into())
    );
    assert!(health["reason"]
        .as_str()
        .unwrap()
        .starts_with("older posts: "));
    assert_eq!(pages[2].status, 503);
}
