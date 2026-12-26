//! Requests as Firefox sends them for a visitor without an account: the same headers in the same
//! order, and the cookies that Threads gave before.

use crate::error::SpoolsError;
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tracing::warn;

/// Longest wait for a request
const TIMEOUT: Duration = Duration::from_secs(10);

/// Redirections that are followed, one by one
const MAX_REDIRECTS: usize = 3;

/// What Threads answered
#[derive(Debug, Default)]
struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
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
        let mut client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(TIMEOUT)
            // Each address decides something, so they are read here
            .redirect(reqwest::redirect::Policy::none());
        if sidecar.is_some() {
            // It's in the same machine or network
            client = client.no_proxy();
        }

        Ok(Browser {
            client: client.build().map_err(|_| SpoolsError::ClientError)?,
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
                200 => return Ok(Visit::Page(url.into(), answer.body)),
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
        serde_json::from_str(&answer.body).map_err(|_| {
            warn!(
                "The {name} query got no JSON, but a {status}",
                status = answer.status
            );
            SpoolsError::InvalidResponse
        })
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

    async fn send(
        &self,
        method: &'static str,
        url: &Url,
        headers: Vec<(&'static str, String)>,
        body: Option<String>,
    ) -> Result<Answer, SpoolsError> {
        let answer = match &self.sidecar {
            Some(sidecar) => {
                self.send_through(sidecar, method, url, headers, body)
                    .await?
            }
            None => self.send_directly(method, url, headers, body).await?,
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

    async fn send_directly(
        &self,
        method: &'static str,
        url: &Url,
        headers: Vec<(&'static str, String)>,
        body: Option<String>,
    ) -> Result<Answer, SpoolsError> {
        let mut request = match method {
            "POST" => self.client.post(url.clone()),
            _ => self.client.get(url.clone()),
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
            body: read(response).await?,
        })
    }

    async fn send_through(
        &self,
        sidecar: &str,
        method: &'static str,
        url: &Url,
        headers: Vec<(&'static str, String)>,
        body: Option<String>,
    ) -> Result<Answer, SpoolsError> {
        let request = json!({
            "url": url.as_str(), "method": method, "headers": headers, "body": body,
            "client": "visitor",
        });
        let response = self
            .client
            .post(sidecar)
            .body(request.to_string())
            .send()
            .await
            .map_err(SpoolsError::from_request)?;

        let header = |name: &str| response.headers().get(name)?.to_str().ok();
        let status = header("fetch-status").and_then(|status| status.parse().ok());
        let headers = header("fetch-headers").and_then(|list| serde_json::from_str(list).ok());

        if let (Some(status), Some(headers)) = (status, headers) {
            let body = read(response).await?;
            return Ok(Answer {
                status,
                headers,
                body,
            });
        }

        let reason = read(response).await?;
        warn!("The sidecar couldn't reach Threads: {reason}");
        Err(if reason.contains("Timeout") {
            SpoolsError::Timeout
        } else {
            SpoolsError::SidecarError
        })
    }
}

async fn read(response: reqwest::Response) -> Result<String, SpoolsError> {
    let body = response.bytes().await.map_err(SpoolsError::from_body)?;

    Ok(String::from_utf8_lossy(&body).into_owned())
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

        // Nothing could read a compressed answer
        assert!(!names(browser(false).page_headers()).contains("Accept-Encoding"));
    }
}
