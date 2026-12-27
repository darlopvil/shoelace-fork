use super::config::Logging;
use actix_web::{dev::ServiceResponse, middleware::Logger};

// Sets characters depending on web server response code
fn log_err(res: &ServiceResponse) -> String {
    let status = res.status().as_u16();

    if status == 404 {
        "??".to_string()
    } else if status >= 400 {
        "!!".to_string()
    } else {
        "<3".to_string()
    }
}

// What was visited, such as "/@{user}", without saying whose page it was
fn route(res: &ServiceResponse) -> String {
    let path = res.request().path();

    // These are the same for everyone
    if path.starts_with("/static/") {
        return path.to_string();
    }

    res.request()
        .match_pattern()
        .unwrap_or_else(|| String::from("(no such page)"))
}

// Writes a line for each request
pub(crate) fn requests(config: &Logging) -> Logger {
    let ip = if config.log_ips { "%{r}a " } else { "" };
    let path = if config.log_paths { "%U" } else { "%{ROUTE}xo" };

    Logger::new(&format!("%{{ERROR_STATUS}}xo %s {ip}{path} %Dms"))
        .custom_response_replace("ERROR_STATUS", log_err)
        .custom_response_replace("ROUTE", route)
        .log_target("shoelace::web")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{api, common::error::not_found, front, proxy, rss};
    use actix_web::{test, web, App};

    #[test]
    async fn routes_say_nothing_about_visits() {
        // Without its data every page fails, but that's after finding which one it is
        let app = test::init_service(
            App::new()
                .default_service(web::to(|req| not_found(req, true)))
                .service(web::scope("/proxy").service(proxy::serve))
                .service(front::user)
                .service(front::profile_tab)
                .service(front::post)
                .service(front::home)
                .service(front::find)
                .service(front::search)
                .service(web::scope("/api").service(api::user))
                .service(web::scope("/rss").service(rss::user)),
        )
        .await;

        for (path, expected) in [
            ("/", "/"),
            ("/@zuck", "/@{user}"),
            ("/@zuck?after=zuck", "/@{user}"),
            ("/%40zuck", "(no such page)"),
            ("/@zuck/media", "/@{user}/{tab:replies|media|reposts}"),
            ("/t/zuck", "/t/{post}"),
            ("/search?q=zuck", "/search"),
            ("/find?value=zuck", "/find"),
            ("/api/user/zuck", "/api/user/{user}"),
            ("/rss/zuck", "/rss/{user}"),
            ("/proxy/a.cdninstagram.com/zuck.jpg", "/proxy/{file:.*}"),
            ("/zuck", "(no such page)"),
            ("/zuck/post/zuck", "(no such page)"),
            ("/static/css/main.css", "/static/css/main.css"),
        ] {
            let req = test::TestRequest::get().uri(path).to_request();
            let resp = test::call_service(&app, req).await;
            assert_eq!(route(&resp), expected, "{path}");
        }
    }
}
