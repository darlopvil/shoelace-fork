pub(crate) mod error;

pub(crate) use error::Error;

use crate::{common::limit::Client, ShoelaceData};
use actix_web::{body::SizedStream, get, http::header, web::Data, HttpRequest, HttpResponse};
use futures::stream::try_unfold;
use reqwest::Url;
use spools::{Answer, MediaKind, Threads};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};
use tracing::warn;

// Where Threads keeps its pictures and videos. Nothing else can be requested through the proxy
pub(crate) const HOSTS: [&str; 2] = [".cdninstagram.com", ".fbcdn.net"];

// Threads doesn't accept files bigger than 1 GB
const MAX_SIZE: u64 = 1024 * 1024 * 1024;

// Some videos are redirected to another host
const MAX_REDIRECTS: usize = 3;

// Files sent at the same time. The rest wait for their turn
const MAX_DOWNLOADS: usize = 64;

lazy_static! {
    static ref DOWNLOADS: Arc<Semaphore> = Arc::new(Semaphore::new(MAX_DOWNLOADS));
}

fn is_allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url
            .host_str()
            .is_some_and(|host| HOSTS.iter().any(|allowed| host.ends_with(allowed)))
}

// Turns the URL of a file into a link to this instance, which carries the whole URL. There's
// nothing to remember, so links work after a restart, and keeping the original path lets other
// software recognize pictures by their extension.
pub(crate) fn link(url: &str, data: &ShoelaceData) -> String {
    if url.is_empty() || !data.proxy {
        return url.to_string();
    }

    match Url::parse(url) {
        Ok(url) if is_allowed(&url) => {
            let query = url.query().map(|query| format!("?{query}"));

            format!(
                "{}/proxy/{}{}{}",
                data.base_url,
                url.host_str().unwrap_or_default(),
                url.path(),
                query.unwrap_or_default()
            )
        }
        // The visitor must never contact other sites without knowing
        other => {
            let host = other
                .ok()
                .and_then(|url| url.host_str().map(String::from))
                .unwrap_or_default();
            warn!("Left out a file from an unknown host: {host}");
            String::new()
        }
    }
}

// Finds the URL that a link carries
fn target(req: &HttpRequest) -> Option<Url> {
    let (_, file) = req.uri().path_and_query()?.as_str().split_once("/proxy/")?;

    Url::parse(&format!("https://{file}"))
        .ok()
        .filter(is_allowed)
}

// Reads the range that the visitor asked for. Only a single one is supported, as browsers do
fn range(req: &HttpRequest) -> Option<&str> {
    let value = req.headers().get(header::RANGE)?.to_str().ok()?;
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let number = |text: &str| text.bytes().all(|b| b.is_ascii_digit());

    (number(start) && number(end) && !(start.is_empty() && end.is_empty())).then_some(value)
}

// Only images and videos go through. SVG is left out because it can contain scripts
fn is_media(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or("").trim();

    (kind.starts_with("image/") || kind.starts_with("video/")) && !kind.contains("svg")
}

// Asks for a file, wherever it is among the hosts of Threads
async fn open(
    threads: &Threads,
    mut url: Url,
    kind: MediaKind,
    range: Option<&str>,
) -> Result<Answer, Error> {
    for _ in 0..=MAX_REDIRECTS {
        let answer = threads.fetch_file(&url, kind.clone(), range).await?;
        if !(300..=399).contains(&answer.status()) {
            return Ok(answer);
        }

        url = answer
            .header("location")
            .and_then(|to| url.join(to).ok())
            .filter(is_allowed)
            .ok_or(Error::Redirected)?;
    }

    Err(Error::Redirected)
}

// Sends a file as it arrives, without ever having it whole in memory
async fn stream(threads: &Threads, url: Url, range: Option<&str>) -> Result<HttpResponse, Error> {
    let turn = timeout(Duration::from_secs(30), DOWNLOADS.clone().acquire_owned())
        .await
        .map_err(|_| Error::Busy)?
        .map_err(|_| Error::Busy)?;

    let kind = if url.path().ends_with(".mp4") {
        MediaKind::Video
    } else {
        MediaKind::Image
    };
    let media = open(threads, url, kind, range).await?;
    let from_cdn = |name: &str| media.header(name).map(String::from);
    let content_range = from_cdn("content-range");

    let partial = match media.status() {
        200 => false,
        206 => true,
        416 => {
            let mut response = HttpResponse::RangeNotSatisfiable();
            if let Some(value) = content_range {
                response.insert_header((header::CONTENT_RANGE, value));
            }
            return Ok(response.finish());
        }
        status => return Err(Error::Refused(status)),
    };

    let content_type = from_cdn("content-type").unwrap_or_default();
    let cache_control = from_cdn("cache-control");

    if !is_media(&content_type) {
        return Err(Error::NotMedia);
    }

    let size = media.size();
    if size.is_some_and(|size| size > MAX_SIZE) {
        return Err(Error::TooLarge);
    }

    // Browsers always ask for videos with a range. Whoever didn't gets the same file, but whole
    let whole = |value: &str| {
        range.is_none() && size.is_some_and(|size| value.ends_with(&format!("/{size}")))
    };
    let mut response = match content_range {
        Some(value) if partial && !whole(&value) => {
            let mut response = HttpResponse::PartialContent();
            response.insert_header((header::CONTENT_RANGE, value));
            response
        }
        _ => HttpResponse::Ok(),
    };

    // Browsers can keep each file for as long as Threads lets them
    if let Some(value) = cache_control {
        response.insert_header((header::CACHE_CONTROL, value));
    }

    response
        .insert_header((header::CONTENT_TYPE, content_type))
        .insert_header((header::ACCEPT_RANGES, "bytes"))
        .insert_header((header::X_CONTENT_TYPE_OPTIONS, "nosniff"));

    // The turn is given back once the body ends or the visitor leaves
    let body = try_unfold(
        (media, turn, 0),
        |(mut media, turn, sent): (Answer, _, u64)| async move {
            Ok::<_, Error>(match media.chunk().await? {
                Some(chunk) => {
                    let sent = sent + chunk.len() as u64;
                    if sent > MAX_SIZE {
                        return Err(Error::TooLarge);
                    }
                    Some((chunk, (media, turn, sent)))
                }
                None => None,
            })
        },
    );

    Ok(match size {
        Some(size) => response.body(SizedStream::new(size, body)),
        None => response.streaming(body),
    })
}

// Proxies media from Threads
#[tracing::instrument(err(Display), skip_all)]
#[get("/{file:.*}")]
pub(crate) async fn serve(
    req: HttpRequest,
    client: Client,
    data: Data<ShoelaceData>,
) -> Result<HttpResponse, Error> {
    if !data.proxy {
        return Err(Error::NoProxy);
    }

    let url = target(&req).ok_or(Error::ObjectNotFound)?;
    data.files
        .spend(client, 1)
        .map_err(Error::TooManyRequests)?;

    let file = url.path().to_string();
    let answer = stream(&data.threads, url, range(&req)).await;
    data.health.media.note_file(&file, &answer);

    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{
        body::to_bytes,
        rt,
        test::TestRequest,
        web::{self, Path},
        App, HttpServer,
    };

    // Pretends to be the CDN, with a 1000 byte file for each path
    async fn cdn(req: HttpRequest, path: Path<String>) -> HttpResponse {
        let file: Vec<u8> = (0..1000).map(|n| (n % 251) as u8).collect();

        match path.as_str() {
            "photo" => HttpResponse::Ok()
                .content_type("image/jpeg")
                .insert_header(("Cache-Control", "max-age=1209600"))
                .body(file),
            "whole.mp4" if req.headers().get("Range").unwrap() == "bytes=0-" => {
                HttpResponse::PartialContent()
                    .content_type("video/mp4")
                    .insert_header(("Content-Range", "bytes 0-999/1000"))
                    .body(file)
            }
            "video.mp4" if req.headers().get("Range").unwrap() == "bytes=990-" => {
                HttpResponse::PartialContent()
                    .content_type("video/mp4")
                    .insert_header(("Content-Range", "bytes 990-999/1000"))
                    .body(file[990..].to_vec())
            }
            "video.mp4" => HttpResponse::RangeNotSatisfiable()
                .insert_header(("Content-Range", "bytes */1000"))
                .finish(),
            "page" => HttpResponse::Ok().content_type("text/html").body(file),
            "drawing" => HttpResponse::Ok().content_type("image/svg+xml").body(file),
            "huge" => HttpResponse::Ok()
                .content_type("video/mp4")
                .body(SizedStream::new(
                    MAX_SIZE + 1,
                    futures::stream::pending::<Result<web::Bytes, Error>>(),
                )),
            "moved" => HttpResponse::Found()
                .insert_header(("Location", "/photo"))
                .finish(),
            _ => HttpResponse::NotFound().finish(),
        }
    }

    // Asks the pretend CDN for a file
    async fn get(cdn: &str, file: &str, range: Option<&str>) -> Result<HttpResponse, Error> {
        let url = Url::parse(&format!("{cdn}/{file}")).unwrap();
        stream(&Threads::new().unwrap(), url, range).await
    }

    // Starts the pretend CDN and returns its address
    fn start_cdn() -> String {
        let server = HttpServer::new(|| App::new().route("/{file}", web::get().to(cdn)))
            .workers(1)
            .bind("127.0.0.1:0")
            .unwrap();
        let address = server.addrs()[0];
        rt::spawn(server.run());

        format!("http://{address}")
    }

    #[actix_web::test]
    async fn streams_media() {
        let cdn = start_cdn();

        let photo = get(&cdn, "photo", None).await.unwrap();
        assert_eq!(photo.status(), 200);
        for (name, value) in [
            ("content-type", "image/jpeg"),
            ("cache-control", "max-age=1209600"),
            ("x-content-type-options", "nosniff"),
        ] {
            assert_eq!(photo.headers().get(name).unwrap(), value);
        }
        assert_eq!(to_bytes(photo.into_body()).await.unwrap().len(), 1000);

        let part = get(&cdn, "video.mp4", Some("bytes=990-")).await;
        let part = part.unwrap();
        assert_eq!(part.status(), 206);
        assert_eq!(
            part.headers().get("content-range").unwrap(),
            "bytes 990-999/1000"
        );
        assert_eq!(to_bytes(part.into_body()).await.unwrap().len(), 10);

        // Without a range, nobody expects a part
        let whole = get(&cdn, "whole.mp4", None).await.unwrap();
        assert_eq!(whole.status(), 200);
        assert!(whole.headers().get("content-range").is_none());
        let asked = get(&cdn, "whole.mp4", Some("bytes=0-")).await.unwrap();
        assert_eq!(asked.status(), 206);

        let outside = get(&cdn, "video.mp4", Some("bytes=5000-")).await;
        assert_eq!(outside.unwrap().status(), 416);
    }

    #[actix_web::test]
    async fn rejects_everything_else() {
        let cdn = start_cdn();

        for file in ["page", "drawing"] {
            let error = get(&cdn, file, None).await.unwrap_err();
            assert!(matches!(error, Error::NotMedia), "{file}");
        }
        let error = get(&cdn, "huge", None).await.unwrap_err();
        assert!(matches!(error, Error::TooLarge));

        // Redirects can't leave Threads either
        let error = get(&cdn, "moved", None).await.unwrap_err();
        assert!(matches!(error, Error::Redirected));

        // The address of the CDN stays private
        let error = get(&cdn, "missing", None).await.unwrap_err();
        assert!(matches!(error, Error::Refused(404)));
        assert!(!error.to_string().contains("127.0.0.1"), "{error}");
    }

    #[test]
    fn links_carry_the_url() {
        let mut data = crate::test::data(true);
        data.base_url = String::from("https://shoelace.example");

        for url in [
            "https://scontent-mad2-1.cdninstagram.com/v/t51/1_n.jpg?stp=a_b&oh=00_Af&oe=6%3D",
            "https://video.fsvq2-1.fna.fbcdn.net/o1/v/AQ.mp4?efg=eyJ2Ijp9&a[]=1",
            "https://scontent.cdninstagram.com/plain.jpg",
        ] {
            let link = link(url, &data);
            assert!(link.starts_with("https://shoelace.example/proxy/"));

            let path = link.strip_prefix("https://shoelace.example").unwrap();
            let req = TestRequest::get().uri(path).to_http_request();
            assert_eq!(target(&req).unwrap().as_str(), url);
        }

        for url in [
            "",
            "nothing",
            "https://example.org/a.jpg",
            "http://a.cdninstagram.com/a.jpg",
        ] {
            assert_eq!(link(url, &data), "", "{url}");
        }

        data.proxy = false;
        assert_eq!(
            link("https://a.fbcdn.net/a", &data),
            "https://a.fbcdn.net/a"
        );
    }

    #[test]
    fn only_reaches_threads() {
        for path in [
            "/proxy/",
            "/proxy/AbC-_9=",
            "/proxy/example.org/a.jpg",
            "/proxy/cdninstagram.com.example.org/a.jpg",
            "/proxy/evilcdninstagram.com/a.jpg",
            "/proxy/example.org%23.cdninstagram.com/a.jpg",
            "/proxy/example.org%5C.cdninstagram.com/a.jpg",
            "/proxy/a:b@a.cdninstagram.com/a.jpg",
            "/proxy/a.cdninstagram.com@example.org/a.jpg",
            "/proxy/a.cdninstagram.com:22/a.jpg",
            "/proxy/127.0.0.1/a.jpg",
            "/proxy//a.cdninstagram.com/../../example.org/a.jpg",
            "/proxy/example.org/?.cdninstagram.com",
        ] {
            let req = TestRequest::get().uri(path).to_http_request();
            let found = target(&req);
            assert!(
                found.as_ref().is_none_or(|url| {
                    url.host_str() == Some("a.cdninstagram.com") && path.starts_with("/proxy//a.")
                }),
                "{path} -> {found:?}"
            );
        }
    }

    #[test]
    fn reads_ranges() {
        for (value, valid) in [
            ("bytes=0-", true),
            ("bytes=5-10", true),
            ("bytes=-500", true),
            ("bytes=-", false),
            ("bytes=0-1,5-6", false),
            ("bytes=a-b", false),
            ("items=0-1", false),
        ] {
            let req = TestRequest::get()
                .insert_header(("Range", value))
                .to_http_request();
            assert_eq!(range(&req).is_some(), valid, "{value}");
        }
    }
}
