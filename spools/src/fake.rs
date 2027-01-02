//! A pretend sidecar with a small Threads behind it, for the tests.
//!
//! It answers from this computer, and always the same, so tests don't depend on Threads, and
//! Threads doesn't see them. The answers have the shape of the real ones, and invented contents.

use crate::Options;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// Size of its pictures and videos
pub const FILE_SIZE: usize = 1000;

/// A request that the sidecar would have sent to Threads
#[derive(Clone, Debug, Deserialize)]
pub struct Request {
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body: Option<String>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// Field of its form
    pub fn field(&self, name: &str) -> Option<String> {
        reqwest::Url::parse(&format!("form:?{}", self.body.as_deref()?))
            .ok()?
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }
}

/// Status, headers and body
type Response = (u16, Vec<(&'static str, String)>, Vec<u8>);

#[derive(Debug)]
pub struct Fake {
    address: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Fake {
    /// Starts it in a free port, until the test ends
    pub async fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/fetch", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(vec![]));

        let seen = requests.clone();
        tokio::spawn(async move {
            while let Ok((visitor, _)) = listener.accept().await {
                tokio::spawn(serve(visitor, seen.clone()));
            }
        });

        Fake { address, requests }
    }

    /// Options to use it. The address of Threads is the real one, so that a request that didn't go
    /// through the sidecar would be missing here
    pub fn options(&self) -> Options {
        Options {
            sidecar: Some(self.address.clone()),
            ..Options::default()
        }
    }

    /// What it was asked for until now
    pub fn requests(&self) -> Vec<Request> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

async fn serve(mut visitor: TcpStream, seen: Arc<Mutex<Vec<Request>>>) -> std::io::Result<()> {
    let mut received = vec![];
    let request: Request = loop {
        if visitor.read_buf(&mut received).await? == 0 {
            return Ok(());
        }
        // Nothing else is sent until this is answered, so it's whole once it can be read
        let text = String::from_utf8_lossy(&received);
        let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
        if let Ok(request) = serde_json::from_str(body) {
            break request;
        }
    };

    let (status, headers, body) = answer(&request);
    seen.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(request);

    let head = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nFetch-Status: {status}\r\n\
        Fetch-Headers: {}\r\n\r\n",
        body.len(),
        json!(headers)
    );
    visitor.write_all(head.as_bytes()).await?;
    visitor.write_all(&body).await
}

fn answer(request: &Request) -> Response {
    let address = &request.url;
    if let Some(file) = address.strip_prefix("https://scontent.cdninstagram.com/") {
        return media(file.split('?').next().unwrap_or(file), request);
    }

    let to = |place: &str| (302, vec![("location", String::from(place))], vec![]);
    let user = include_str!("../fixtures/user.json");

    match address
        .strip_prefix("https://www.threads.com")
        .unwrap_or("")
    {
        "/@ana" => page(&[user, include_str!("../fixtures/threads.json")]),
        "/@ana/replies" => page(&[user, include_str!("../fixtures/replies.json")]),
        "/@ana/media" => page(&[user, include_str!("../fixtures/media.json")]),
        "/@ana/reposts" => page(&[user, include_str!("../fixtures/reposts.json")]),
        "/@private" => page(&[include_str!("../fixtures/private.json")]),
        // Its first page is fine, and then Threads says that it's too much
        "/@busy" => {
            let posts = include_str!("../fixtures/threads.json").replace("Q1/+=", "Q9");
            page(&[user, &posts])
        }
        // Threads changed, and nothing is where it was
        "/@changed" => page(&["{}"]),
        "/@limited" => to("https://www.threads.com/login/?next=x&is_from_rle"),
        "/@loop" => to("/@loop"),
        "/@away" => to("https://example.org/"),
        "/api/graphql" => older(request),
        "/t/DAnaPost001" => to("/@ana/post/DAnaPost001"),
        "/@ana/post/DAnaPost001" => page(&[include_str!("../fixtures/post.json")]),
        "/search?q=cats&serp_type=default" | "/search?q=Cat%20Threads&serp_type=tags" => {
            page(&[include_str!("../fixtures/search.json")])
        }
        // These stay where they are, with nothing inside
        path if path.starts_with("/search?") || path.starts_with("/t/") => page(&[]),
        _ => to("https://www.threads.com/login/?next=x"),
    }
}

/// Posts that come after a cursor
fn older(request: &Request) -> Response {
    let variables = request.field("variables").unwrap_or_default();
    let variables: Value = serde_json::from_str(&variables).unwrap_or_default();

    let body = match variables["after"].as_str() {
        Some("Q1/+=") => include_str!("../fixtures/older.json"),
        Some("Q2") => include_str!("../fixtures/oldest.json"),
        _ => r#"{ "errors": [{ "message": "Rate limit exceeded", "code": 1675004 }] }"#,
    };
    (200, vec![], body.into())
}

/// A page with the results of some queries, in the way that Threads writes them
fn page(files: &[&str]) -> Response {
    let mut results = vec![];
    for file in files {
        match serde_json::from_str(file).expect("a sample isn't valid") {
            Value::Array(many) => results.extend(many),
            one => results.push(one),
        }
    }

    (
        200,
        vec![("set-cookie", String::from("csrftoken=cookie; path=/"))],
        html(&results).into(),
    )
}

pub(crate) fn html(results: &[Value]) -> String {
    let results: Vec<_> = results
        .iter()
        .map(|data| {
            let result = json!({ "__bbox": { "complete": true, "result": { "data": data } } });
            json!([
                "RelayPrefetchedStreamCache",
                "next",
                [],
                ["adp_SomeRelayPreloader_1", result]
            ])
        })
        .collect();
    let data =
        json!({ "require": [["S", "handle", null, [{ "__bbox": { "require": results } }]]] });
    let queries = json!({ "a": [{ "expectedPreloaders": [
        { "queryName": "OtherQuery", "queryID": "1", "variables": {} },
        { "queryName": "TheThreadsTabQuery", "queryID": "2", "variables": { "userID": "7" } },
        { "queryName": "TheSearchResultsWWWQuery", "queryID": "3", "variables": {} },
    ]}]});

    format!(
        "<html><script nonce=\"AbCd1234\">x</script>\
        <script type=\"application/json\" data-sjs>{data}</script>\
        <script type=\"application/json\">{queries}</script>\
        <script type=\"application/json\">broken RelayPreloader</script>\
        <script>[\"LSD\",[],{{\"token\":\"abc\"}},1],{{\"haste_session\":\"h.1\",\
        \"hsi\":\"99\",\"client_revision\":12,\"__spin_r\":13,\"__spin_b\":\"trunk\",\
        \"__spin_t\":14}}</script>"
    )
}

fn media(file: &str, request: &Request) -> Response {
    let body = vec![7; FILE_SIZE];
    let kind = |kind: &str| ("content-type", String::from(kind));

    match file {
        "moved.jpg" => {
            let away = String::from("https://example.org/cat.jpg");
            (302, vec![("location", away)], vec![])
        }
        "page.jpg" => (200, vec![kind("text/html")], body),
        "missing.jpg" => (404, vec![kind("text/plain")], vec![]),
        _ if file.ends_with(".jpg") => (200, vec![kind("image/jpeg")], body),
        // As far as the tests go, the end of a range doesn't matter
        _ => {
            let start = request
                .header("Range")
                .and_then(|range| {
                    range
                        .strip_prefix("bytes=")?
                        .split('-')
                        .next()?
                        .parse()
                        .ok()
                })
                .filter(|start| *start < FILE_SIZE)
                .unwrap_or(0);
            let range = format!("bytes {start}-{}/{FILE_SIZE}", FILE_SIZE - 1);
            (
                206,
                vec![kind("video/mp4"), ("content-range", range)],
                body[start..].to_vec(),
            )
        }
    }
}
