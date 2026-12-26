//! Requests as Firefox sends them for a visitor without an account: the same headers in the same
//! order, and the cookies that Threads gave before.

use crate::{error::SpoolsError, media::MediaKind};
use bytes::Bytes;
use reqwest::{Client, Response, Url};
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tracing::warn;

/// Longest wait for a request
const TIMEOUT: Duration = Duration::from_secs(10);

/// Longest wait for a piece of a file. The sidecar gives up a bit before
const MEDIA_TIMEOUT: Duration = Duration::from_secs(40);

/// Redirections that are followed, one by one
const MAX_REDIRECTS: usize = 3;

/// What Threads answered. The body arrives little by little, so nothing keeps a large file whole
#[derive(Debug)]
pub struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    response: Response,
}

impl Answer {
    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Size of the body, if it's known
    pub fn size(&self) -> Option<u64> {
        self.response.content_length()
    }

    /// Next piece of the body, or none at its end
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, SpoolsError> {
        self.response.chunk().await.map_err(SpoolsError::from_body)
    }

    async fn text(self) -> Result<String, SpoolsError> {
        let body = self.response.bytes().await;

        Ok(String::from_utf8_lossy(&body.map_err(SpoolsError::from_body)?).into_owned())
    }
}

/// Where a visit ended
#[derive(Debug)]
pub(crate) enum Visit {
    /// Address and HTML of a page
    Page(String, String),
    /// Threads goes to its home page, or asks to log in, when there's nothing to show
    Missing,
}

/// Cookies in the order in which Threads gave them
#[derive(Debug, Default)]
struct Cookies(Vec<(String, String)>);

impl Cookies {
    fn update(&mut self, header: &str) {
        let mut parts = header.split(';').map(str::trim);
        let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
            return;
        };
        let expired = parts.any(|part| {
            part.to_lowercase()
                .strip_prefix("max-age=")
                .is_some_and(|age| age.parse::<i64>().is_ok_and(|age| age <= 0))
        });

        let known = self.0.iter().position(|(known, _)| known == name);
        match known {
            Some(index) if expired => {
                self.0.remove(index);
            }
            Some(index) => self.0[index].1 = value.to_string(),
            None if expired => {}
            None => self.0.push((name.to_string(), value.to_string())),
        }
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(known, _)| known == name)
            .map(|(_, value)| value.as_str())
    }

    fn header(&self) -> String {
        let pairs: Vec<_> = self
            .0
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        pairs.join("; ")
    }
}

/// A browser window where every visit happens
#[derive(Debug)]
pub(crate) struct Browser {
    client: Client,
    /// For pictures and videos, which can take as long as they need
    media: Client,
    url: Url,
    sidecar: Option<String>,
    user_agent: String,
    language: String,
    cookies: Mutex<Cookies>,
}

impl Browser {
    pub(crate) fn new(
        url: Url,
        sidecar: Option<String>,
        user_agent: String,
        language: String,
    ) -> Result<Browser, SpoolsError> {
        let builder = || {
            let client = Client::builder()
                .connect_timeout(Duration::from_secs(5))
                // Each address decides something, so they are read one by one
                .redirect(reqwest::redirect::Policy::none());
            if sidecar.is_some() {
                // It's in the same machine or network
                client.no_proxy()
            } else {
                client
            }
        };

        Ok(Browser {
            client: builder()
                .timeout(TIMEOUT)
                .build()
                .map_err(|_| SpoolsError::ClientError)?,
            // With HTTP/1.1 every file has its own connection, so one that a visitor reads slowly
            // doesn't hold back the others
            media: builder()
                .http1_only()
                .read_timeout(MEDIA_TIMEOUT)
                .build()
                .map_err(|_| SpoolsError::ClientError)?,
            url,
            sidecar,
            user_agent,
            language,
            cookies: Mutex::default(),
        })
    }

    /// Opens a page, as someone who types its address
    pub(crate) async fn visit(&self, path: &str) -> Result<Visit, SpoolsError> {
        let mut url = self.join(path)?;

        for _ in 0..=MAX_REDIRECTS {
            let answer = self.send("GET", &url, self.page_headers(), None).await?;

            match answer.status {
                200 => return Ok(Visit::Page(url.into(), answer.text().await?)),
                404 | 410 => return Ok(Visit::Missing),
                429 => return Err(SpoolsError::RateLimited),
                300..=399 => {}
                status => {
                    warn!("Threads answered a visit with a {status}");
                    return Err(SpoolsError::InvalidResponse);
                }
            }

            let next = answer.header("location").and_then(|to| url.join(to).ok());
            let Some(next) = next.filter(|next| next.origin() == self.url.origin()) else {
                warn!("Threads sent a visit to another site");
                return Err(SpoolsError::InvalidResponse);
            };

            if next.path() == "/" {
                return Ok(Visit::Missing);
            }
            if next.path().trim_end_matches('/').ends_with("/login") {
                // Instagram says this when an address makes too many visits
                if next.query().is_some_and(|query| query.contains("rle")) {
                    return Err(SpoolsError::RateLimited);
                }
                return Ok(Visit::Missing);
            }
            url = next;
        }

        warn!("Threads redirected a visit too many times");
        Err(SpoolsError::InvalidResponse)
    }

    /// Sends a GraphQL query, as the page at `referer` does
    pub(crate) async fn query(
        &self,
        referer: &str,
        name: &str,
        tokens: &[(&'static str, String)],
        fields: &[(&'static str, String)],
    ) -> Result<Value, SpoolsError> {
        let url = self.join("/api/graphql")?;

        // It turns the fields into a form, and nothing is sent to that address
        let form = Url::parse_with_params("https://threads.invalid", fields)
            .map_err(|_| SpoolsError::InvalidResponse)?;
        let body = form.query().unwrap_or_default().to_string();

        let answer = self
            .send(
                "POST",
                &url,
                self.query_headers(referer, name, tokens),
                Some(body),
            )
            .await?;

        if answer.status == 429 {
            return Err(SpoolsError::RateLimited);
        }
        let status = answer.status;
        serde_json::from_str(&answer.text().await?).map_err(|_| {
            warn!("The {name} query got no JSON, but a {status}");
            SpoolsError::InvalidResponse
        })
    }

    /// Asks for a picture or a video, as a page of Threads does
    pub(crate) async fn open(
        &self,
        url: &Url,
        kind: MediaKind,
        range: Option<&str>,
    ) -> Result<Answer, SpoolsError> {
        let headers = self.media_headers(&kind, range);

        match &self.sidecar {
            Some(sidecar) => {
                let request = json!({
                    "url": url.as_str(), "headers": headers, "client": "media",
                    "stream": matches!(kind, MediaKind::Video),
                });
                relay(&self.media, sidecar, &request).await
            }
            None => ask(&self.media, "GET", url, headers, None).await,
        }
    }

    fn join(&self, path: &str) -> Result<Url, SpoolsError> {
        self.url
            .join(path)
            .map_err(|_| SpoolsError::InvalidOption("url"))
    }

    fn common_headers(&self, accept: &str) -> Vec<(&'static str, String)> {
        let mut headers = vec![
            ("User-Agent", self.user_agent.clone()),
            ("Accept", accept.to_string()),
            ("Accept-Language", self.language.clone()),
        ];
        // Only the sidecar can decompress what it gets
        if self.sidecar.is_some() {
            headers.push(("Accept-Encoding", String::from("gzip, deflate, br, zstd")));
        }

        headers
    }

    fn cookie_header(&self) -> Option<(&'static str, String)> {
        let cookies = self.cookies.lock().ok()?.header();
        (!cookies.is_empty()).then_some(("Cookie", cookies))
    }

    fn page_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers =
            self.common_headers("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
        headers.extend(self.cookie_header());
        headers.extend(
            [
                ("Upgrade-Insecure-Requests", "1"),
                ("Sec-Fetch-Dest", "document"),
                ("Sec-Fetch-Mode", "navigate"),
                ("Sec-Fetch-Site", "none"),
                ("Sec-Fetch-User", "?1"),
                ("Priority", "u=0, i"),
                ("TE", "trailers"),
            ]
            .map(|(name, value)| (name, value.to_string())),
        );

        headers
    }

    fn query_headers(
        &self,
        referer: &str,
        name: &str,
        tokens: &[(&'static str, String)],
    ) -> Vec<(&'static str, String)> {
        let csrf = self
            .cookies
            .lock()
            .ok()
            .and_then(|cookies| cookies.get("csrftoken").map(String::from));

        let mut headers = self.common_headers("*/*");
        headers.extend([
            ("Referer", referer.to_string()),
            (
                "Content-Type",
                String::from("application/x-www-form-urlencoded"),
            ),
            ("X-FB-Friendly-Name", name.to_string()),
            ("X-CSRFToken", csrf.unwrap_or_default()),
            // The site of Threads
            ("X-IG-App-ID", String::from("238260118697367")),
        ]);
        headers.extend(tokens.iter().cloned());
        headers.push(("Origin", self.url.origin().ascii_serialization()));
        headers.extend(self.cookie_header());
        headers.extend(
            [
                ("Sec-Fetch-Dest", "empty"),
                ("Sec-Fetch-Mode", "cors"),
                ("Sec-Fetch-Site", "same-origin"),
                ("TE", "trailers"),
            ]
            .map(|(name, value)| (name, value.to_string())),
        );

        headers
    }

    fn media_headers(&self, kind: &MediaKind, range: Option<&str>) -> Vec<(&'static str, String)> {
        let video = matches!(kind, MediaKind::Video);

        let mut headers = self.common_headers(if video {
            "video/webm,video/ogg,video/*;q=0.9,application/ogg;q=0.7,audio/*;q=0.6,*/*;q=0.5"
        } else {
            "image/avif,image/jxl,image/webp,image/png,image/svg+xml,image/*;q=0.8,*/*;q=0.5"
        });
        if video {
            // They are never compressed, and Firefox says it further down
            headers.retain(|(name, _)| *name != "Accept-Encoding");
            headers.push(("Range", range.unwrap_or("bytes=0-").to_string()));
        }
        headers.extend([
            ("Sec-Fetch-Storage-Access", String::from("none")),
            (
                "Referer",
                format!("{}/", self.url.origin().ascii_serialization()),
            ),
            (
                "Sec-Fetch-Dest",
                String::from(if video { "video" } else { "image" }),
            ),
            ("Sec-Fetch-Mode", String::from("no-cors")),
            ("Sec-Fetch-Site", String::from("cross-site")),
        ]);
        if video {
            headers.push(("Accept-Encoding", String::from("identity")));
        }
        headers.extend([
            (
                "Priority",
                String::from(if video { "u=4" } else { "u=5, i" }),
            ),
            ("TE", String::from("trailers")),
        ]);

        headers
    }

    async fn send(
        &self,
        method: &'static str,
        url: &Url,
        headers: Vec<(&'static str, String)>,
        body: Option<String>,
    ) -> Result<Answer, SpoolsError> {
        let answer = match &self.sidecar {
            Some(sidecar) => {
                let request = json!({
                    "url": url.as_str(), "method": method, "headers": headers, "body": body,
                    "client": "visitor",
                });
                relay(&self.client, sidecar, &request).await?
            }
            None => ask(&self.client, method, url, headers, body).await?,
        };

        if let Ok(mut cookies) = self.cookies.lock() {
            for (name, value) in &answer.headers {
                if name.eq_ignore_ascii_case("set-cookie") {
                    cookies.update(value);
                }
            }
        }

        Ok(answer)
    }
}

/// Sends a request on its own
async fn ask(
    client: &Client,
    method: &'static str,
    url: &Url,
    headers: Vec<(&'static str, String)>,
    body: Option<String>,
) -> Result<Answer, SpoolsError> {
    let mut request = match method {
        "POST" => client.post(url.clone()),
        _ => client.get(url.clone()),
    };
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        request = request.body(body);
    }

    let response = request.send().await.map_err(SpoolsError::from_request)?;
    Ok(Answer {
        status: response.status().as_u16(),
        headers: response
            .headers()
            .iter()
            .map(|(name, value)| {
                let value = String::from_utf8_lossy(value.as_bytes());
                (name.to_string(), value.into_owned())
            })
            .collect(),
        response,
    })
}

/// Sends a request through the sidecar
async fn relay(client: &Client, sidecar: &str, request: &Value) -> Result<Answer, SpoolsError> {
    let response = client
        .post(sidecar)
        .body(request.to_string())
        .send()
        .await
        .map_err(SpoolsError::from_request)?;

    let header = |name: &str| response.headers().get(name)?.to_str().ok();
    let status = header("fetch-status").and_then(|status| status.parse().ok());
    let headers = header("fetch-headers").and_then(|list| serde_json::from_str(list).ok());

    if let (Some(status), Some(headers)) = (status, headers) {
        return Ok(Answer {
            status,
            headers,
            response,
        });
    }

    let reason = response.text().await.map_err(SpoolsError::from_body)?;
    warn!("The sidecar couldn't reach Threads: {reason}");
    Err(if reason.contains("Timeout") {
        SpoolsError::Timeout
    } else {
        SpoolsError::SidecarError
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(sidecar: bool) -> Browser {
        Browser::new(
            Url::parse("https://www.threads.com").unwrap(),
            sidecar.then(|| String::from("http://sidecar")),
            String::from("Firefox"),
            String::from("es"),
        )
        .unwrap()
    }

    #[test]
    fn keeps_cookies_as_a_browser() {
        let mut cookies = Cookies::default();
        for header in [
            "csrftoken=a; path=/; secure",
            "ig_did=b=; Max-Age=10",
            "gone=c; Max-Age=0",
            "nonsense",
            "csrftoken=d; Max-Age=5",
        ] {
            cookies.update(header);
        }
        assert_eq!(cookies.header(), "csrftoken=d; ig_did=b=");
        assert_eq!(cookies.get("csrftoken"), Some("d"));

        cookies.update("csrftoken=; expires=Thu, 01-Jan-1970 00:00:01 GMT; Max-Age=-5");
        assert_eq!(cookies.header(), "ig_did=b=");
    }

    // The order is the one that Firefox 162 uses
    #[test]
    fn headers_are_the_ones_of_firefox() {
        let names = |headers: Vec<(&'static str, String)>| {
            let names: Vec<_> = headers.into_iter().map(|(name, _)| name).collect();
            names.join(" ")
        };

        let first = browser(true);
        assert!(!names(first.page_headers()).contains("Cookie"));

        first.cookies.lock().unwrap().update("csrftoken=a");
        assert_eq!(
            names(first.page_headers()),
            "User-Agent Accept Accept-Language Accept-Encoding Cookie Upgrade-Insecure-Requests \
            Sec-Fetch-Dest Sec-Fetch-Mode Sec-Fetch-Site Sec-Fetch-User Priority TE"
        );

        let headers = first.query_headers("page", "name", &[("X-FB-LSD", String::from("b"))]);
        assert!(headers.contains(&("X-CSRFToken", String::from("a"))));
        assert!(headers.contains(&("Origin", String::from("https://www.threads.com"))));
        assert_eq!(
            names(headers),
            "User-Agent Accept Accept-Language Accept-Encoding Referer Content-Type \
            X-FB-Friendly-Name X-CSRFToken X-IG-App-ID X-FB-LSD Origin Cookie Sec-Fetch-Dest \
            Sec-Fetch-Mode Sec-Fetch-Site TE"
        );

        let image = first.media_headers(&MediaKind::Image, Some("bytes=5-"));
        assert!(image.contains(&("Referer", String::from("https://www.threads.com/"))));
        assert_eq!(
            names(image),
            "User-Agent Accept Accept-Language Accept-Encoding Sec-Fetch-Storage-Access Referer \
            Sec-Fetch-Dest Sec-Fetch-Mode Sec-Fetch-Site Priority TE"
        );

        for (range, sent) in [(None, "bytes=0-"), (Some("bytes=5-"), "bytes=5-")] {
            let video = first.media_headers(&MediaKind::Video, range);
            assert!(video.contains(&("Range", sent.to_string())));
            assert_eq!(
                names(video),
                "User-Agent Accept Accept-Language Range Sec-Fetch-Storage-Access Referer \
                Sec-Fetch-Dest Sec-Fetch-Mode Sec-Fetch-Site Accept-Encoding Priority TE"
            );
        }

        // Nothing could read a compressed answer
        assert!(!names(browser(false).page_headers()).contains("Accept-Encoding"));
    }
}
