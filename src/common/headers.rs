use crate::proxy::HOSTS;
use actix_web::{
    http::header::{CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS},
    middleware::DefaultHeaders,
    HttpResponse,
};
use reqwest::Url;

// Headers for every response. They keep browsers from running or loading anything that isn't ours,
// even if something slips into a page, and from telling other sites where a visitor comes from. They
// also ask search engines to leave this instance out, even if another site links to it
pub(crate) fn security(proxy: bool, base_url: &str) -> DefaultHeaders {
    DefaultHeaders::new()
        .add((CONTENT_SECURITY_POLICY, policy(proxy, base_url)))
        .add((REFERRER_POLICY, "no-referrer"))
        .add((X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .add(("X-Robots-Tag", "noindex, nofollow"))
}

// Asks crawlers to stay out. Each page that they open is a request to Threads
pub(crate) async fn robots() -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/plain; charset=utf-8")
        .body("User-agent: *\nDisallow: /\n")
}

fn policy(proxy: bool, base_url: &str) -> String {
    // Links to media start with the base URL, which can be different from the address in use
    let mut media = String::from("'self'");
    if let Ok(url) = Url::parse(base_url) {
        media.push(' ');
        media.push_str(&url.origin().ascii_serialization());
    }

    // Without the proxy, pages load media directly from Threads
    if !proxy {
        for host in HOSTS {
            media.push_str(&format!(" https://*{host}"));
        }
    }

    format!(
        "default-src 'none'; style-src 'self'; img-src {media}; media-src {media}; \
        form-action 'self'; base-uri 'none'; frame-ancestors 'none'"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::error::not_found;
    use actix_web::{test, web, App};

    #[test]
    async fn every_response_has_them() {
        let app = test::init_service(
            App::new()
                .wrap(security(true, "https://shoelace.example/"))
                .default_service(web::to(|req| not_found(req, true)))
                .route("/", web::get().to(|| async { "hi" })),
        )
        .await;

        // A page, an error and a redirection
        for path in ["/", "/nothing", "/@zuck/"] {
            let req = test::TestRequest::get().uri(path).to_request();
            let resp = test::call_service(&app, req).await;
            let header = |name| resp.headers().get(name).unwrap().to_str().unwrap();

            let policy = header("Content-Security-Policy");
            assert!(policy.starts_with("default-src 'none'; "), "{path}");
            assert!(!policy.contains("unsafe") && !policy.contains("script"));
            assert_eq!(header("Referrer-Policy"), "no-referrer");
            assert_eq!(header("X-Content-Type-Options"), "nosniff");
            assert_eq!(header("X-Robots-Tag"), "noindex, nofollow");
        }
    }

    #[test]
    async fn crawlers_stay_out() {
        let app = test::init_service(App::new().route("/robots.txt", web::get().to(robots))).await;
        let req = test::TestRequest::get().uri("/robots.txt").to_request();
        let body = test::call_and_read_body(&app, req).await;
        assert_eq!(body, "User-agent: *\nDisallow: /\n");
    }

    #[test]
    async fn only_allows_threads_without_the_proxy() {
        let with = policy(true, "https://shoelace.example/x");
        assert!(with.contains("img-src 'self' https://shoelace.example;"));
        assert!(!with.contains("cdninstagram"));

        let without = policy(false, "https://shoelace.example");
        assert!(without.contains("https://*.cdninstagram.com https://*.fbcdn.net; media-src"));
    }
}
