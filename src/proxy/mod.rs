pub(crate) mod error;
pub(crate) mod keystore;

pub(crate) use error::Error;
pub(crate) use keystore::{Backends, Keystore};

use crate::ShoelaceData;
use actix_web::{
    body::SizedStream,
    get,
    http::header,
    web::{Data, Path},
    HttpRequest, HttpResponse,
};
use base64::{engine::general_purpose::URL_SAFE, Engine as _};
use blake2::{Blake2s256, Digest};
use futures::stream::try_unfold;
use reqwest::{Client, Response, StatusCode};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};
use tracing::info;

// Threads doesn't accept files bigger than 1 GB
const MAX_SIZE: u64 = 1024 * 1024 * 1024;

// Files sent at the same time. The rest wait for their turn
const MAX_DOWNLOADS: usize = 64;

lazy_static! {
    static ref DOWNLOADS: Arc<Semaphore> = Arc::new(Semaphore::new(MAX_DOWNLOADS));

    // With HTTP/1.1 every file has its own connection, so one that a visitor reads slowly doesn't
    // hold back the others
    static ref CLIENT: Client = Client::builder()
        .http1_only()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .build()
        .expect("Couldn't build the media client");
}

// Stores media URLs
#[tracing::instrument(err(Display), skip(url, data))]
pub(crate) async fn store(url: &str, data: Data<ShoelaceData>) -> Result<String, Error> {
    // Some users have no picture
    if url.is_empty() {
        return Ok(String::new());
    }

    // Generates hash for URL in CDN
    let hash = Blake2s256::digest(url.as_bytes());
    let hashstring = URL_SAFE.encode(hash).to_string();
    let hash_url = format!("{}/proxy/{}", data.base_url, hashstring.clone());

    // Find which keystore is being used
    let result = match &data.store {
        // Internal keystore
        Keystore::Internal(store) => {
            let mut lock = store.lock().await;
            lock.insert(hashstring.clone(), url.to_string());
            Ok(hash_url)
        }
        Keystore::None => Ok(url.to_string()),
    };

    if !matches!(&data.store, Keystore::None) {
        info!(
            "Spawned hash {}{}",
            &hashstring,
            if data.log_cdn {
                format!(" -> {}", url)
            } else {
                String::from("")
            }
        );
    }

    result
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

// Sends a file as it arrives, without ever having it whole in memory
async fn stream(url: &str, range: Option<&str>) -> Result<HttpResponse, Error> {
    let turn = timeout(Duration::from_secs(30), DOWNLOADS.clone().acquire_owned())
        .await
        .map_err(|_| Error::Busy)?
        .map_err(|_| Error::Busy)?;

    // Pipes request to CDN
    let mut request = CLIENT.get(url);
    if let Some(range) = range {
        request = request.header(reqwest::header::RANGE, range);
    }

    // Errors leave out the URL, since visitors and logs would see it
    let media = request.send().await.map_err(reqwest::Error::without_url)?;
    let from_cdn = |name: &str| media.headers().get(name)?.to_str().ok().map(String::from);
    let content_range = from_cdn("content-range");

    if media.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        let mut response = HttpResponse::RangeNotSatisfiable();
        if let Some(value) = content_range {
            response.insert_header((header::CONTENT_RANGE, value));
        }
        return Ok(response.finish());
    }

    let content_type = from_cdn("content-type").unwrap_or_default();
    let cache_control = from_cdn("cache-control");
    let media = media
        .error_for_status()
        .map_err(reqwest::Error::without_url)?;

    if !is_media(&content_type) {
        return Err(Error::NotMedia);
    }

    let size = media.content_length();
    if size.is_some_and(|size| size > MAX_SIZE) {
        return Err(Error::TooLarge);
    }

    let mut response = match content_range {
        Some(value) if media.status() == StatusCode::PARTIAL_CONTENT => {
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
        |(mut media, turn, sent): (Response, _, u64)| async move {
            let chunk = media.chunk().await.map_err(reqwest::Error::without_url)?;

            Ok::<_, Error>(match chunk {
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
#[get("/{image}")]
pub(crate) async fn serve(
    req: HttpRequest,
    path: Path<String>,
    data: Data<ShoelaceData>,
) -> Result<HttpResponse, Error> {
    let url: String = match &data.store {
        Keystore::Internal(store) => {
            // Lock hash map
            let lock = store.lock().await;

            match lock.get(&path.into_inner()) {
                Some(object) => object.to_owned(),
                None => return Err(Error::ObjectNotFound),
            }
        }
        Keystore::None => return Err(Error::NoProxy),
    };

    stream(&url, range(&req)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{body::to_bytes, rt, test::TestRequest, web, App, HttpServer};

    // Pretends to be the CDN, with a 1000 byte file for each path
    async fn cdn(req: HttpRequest, path: Path<String>) -> HttpResponse {
        let file: Vec<u8> = (0..1000).map(|n| (n % 251) as u8).collect();

        match path.as_str() {
            "photo" => HttpResponse::Ok()
                .content_type("image/jpeg")
                .insert_header(("Cache-Control", "max-age=1209600"))
                .body(file),
            "video" if req.headers().get("Range").unwrap() == "bytes=990-" => {
                HttpResponse::PartialContent()
                    .content_type("video/mp4")
                    .insert_header(("Content-Range", "bytes 990-999/1000"))
                    .body(file[990..].to_vec())
            }
            "video" => HttpResponse::RangeNotSatisfiable()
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
            _ => HttpResponse::NotFound().finish(),
        }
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

        let photo = stream(&format!("{cdn}/photo"), None).await.unwrap();
        assert_eq!(photo.status(), 200);
        for (name, value) in [
            ("content-type", "image/jpeg"),
            ("cache-control", "max-age=1209600"),
            ("x-content-type-options", "nosniff"),
        ] {
            assert_eq!(photo.headers().get(name).unwrap(), value);
        }
        assert_eq!(to_bytes(photo.into_body()).await.unwrap().len(), 1000);

        let part = stream(&format!("{cdn}/video"), Some("bytes=990-")).await;
        let part = part.unwrap();
        assert_eq!(part.status(), 206);
        assert_eq!(
            part.headers().get("content-range").unwrap(),
            "bytes 990-999/1000"
        );
        assert_eq!(to_bytes(part.into_body()).await.unwrap().len(), 10);

        let outside = stream(&format!("{cdn}/video"), Some("bytes=5000-")).await;
        assert_eq!(outside.unwrap().status(), 416);
    }

    #[actix_web::test]
    async fn rejects_everything_else() {
        let cdn = start_cdn();

        for file in ["page", "drawing"] {
            let error = stream(&format!("{cdn}/{file}"), None).await.unwrap_err();
            assert!(matches!(error, Error::NotMedia), "{file}");
        }
        let error = stream(&format!("{cdn}/huge"), None).await.unwrap_err();
        assert!(matches!(error, Error::TooLarge));

        // The address of the CDN stays private
        let error = stream(&format!("{cdn}/missing"), None).await.unwrap_err();
        assert!(!error.to_string().contains("127.0.0.1"), "{error}");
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
