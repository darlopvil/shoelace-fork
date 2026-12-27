use reqwest::Url;
use spools::{is_shortcode, is_username};

// Finds the page of this instance that shows the same as a path of Threads
pub(crate) fn from_path(path: &str) -> Option<String> {
    let user = |segment: &str| {
        // Some applications encode the "@"
        let name = segment
            .strip_prefix('@')
            .or_else(|| segment.strip_prefix("%40"))?;
        is_username(name).then(|| format!("/@{}", name.to_lowercase()))
    };
    let post = |code: &str| is_shortcode(code).then(|| format!("/t/{code}"));

    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segments[..] {
        [name] => user(name),
        [name, tab @ ("replies" | "media" | "reposts")] => {
            user(name).map(|user| format!("{user}/{tab}"))
        }
        [name, "post", code] | [name, "post", code, "media" | "embed"] => {
            user(name).and_then(|_| post(code))
        }
        ["t" | "post", code] | ["t" | "post", code, "media" | "embed"] => post(code),
        _ => None,
    }
}

pub(crate) fn from_url(url: &Url) -> Option<String> {
    let host = url.host_str()?;
    let host = host.strip_prefix("www.").unwrap_or(host);

    matches!(host, "threads.com" | "threads.net")
        .then(|| from_path(url.path()))
        .flatten()
}

// Finds the page for what someone writes in the search box: a username, a mention, or a link, either
// from Threads or from this instance
pub(crate) fn from_search(text: &str, base_url: &str) -> Option<String> {
    let text = text.trim();

    if text.is_empty() {
        return Some(String::from("/"));
    }
    if text.starts_with(['@', '/']) {
        return from_path(text);
    }
    if is_username(text) {
        return from_path(&format!("@{text}"));
    }

    let url = match text.split_once("://") {
        Some(("http" | "https", _)) => Url::parse(text),
        Some(_) => return None,
        None => Url::parse(&format!("https://{text}")),
    }
    .ok()?;
    let instance = Url::parse(base_url).ok()?;

    if url.host_str() == instance.host_str() {
        from_path(url.path())
    } else {
        from_url(&url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POST: &str = "/t/DZaExc0ESvs";

    #[test]
    fn knows_the_paths_of_threads() {
        for (path, expected) in [
            ("/@zuck", "/@zuck"),
            ("/@Zuck/", "/@zuck"),
            ("/%40zuck", "/@zuck"),
            ("/@Zuck/replies", "/@zuck/replies"),
            ("/@zuck/media/", "/@zuck/media"),
            ("/@zuck/post/DZaExc0ESvs", POST),
            ("/@zuck/post/DZaExc0ESvs/", POST),
            ("/@zuck/post/DZaExc0ESvs/embed", POST),
            ("/post/DZaExc0ESvs", POST),
            ("/t/DZaExc0ESvs/", POST),
            ("/t/DZaExc0ESvs/embed/", POST),
        ] {
            assert_eq!(from_path(path).as_deref(), Some(expected), "{path}");
        }

        for path in [
            "/",
            "/zuck",
            "/@",
            "/@a-b",
            "/@zuck/followers",
            "/@zuck/post/",
            "/@zuck/post/foo",
            "/@a-b/post/DZaExc0ESvs",
            "/t/",
            "/t/foo",
            "/legal",
            "/@zuck/../t/DZaExc0ESvs",
            "//example.org/@zuck",
        ] {
            assert_eq!(from_path(path), None, "{path}");
        }
    }

    #[test]
    fn understands_searches() {
        for (text, expected) in [
            ("", "/"),
            ("  Zuck ", "/@zuck"),
            ("@zuck", "/@zuck"),
            ("brian.pacheco.s", "/@brian.pacheco.s"),
            ("@zuck/post/DZaExc0ESvs", POST),
            ("threads.com/@zuck", "/@zuck"),
            ("www.threads.net/@zuck", "/@zuck"),
            ("https://www.threads.com/@zuck?hl=es", "/@zuck"),
            (
                "https://www.threads.com/@zuck/post/DZaExc0ESvs?xmt=AQF0#x",
                POST,
            ),
            ("https://shoelace.example/t/DZaExc0ESvs", POST),
        ] {
            let found = from_search(text, "https://shoelace.example");
            assert_eq!(found.as_deref(), Some(expected), "{text}");
        }

        for text in [
            "mark zuckerberg",
            "@",
            "a-b",
            "//example.org",
            "https://example.org/@zuck",
            "https://threads.com.example.org/@zuck",
            "https://threads.com@example.org/@zuck",
            "javascript://threads.com/@zuck",
            "https://www.threads.com/legal",
        ] {
            let found = from_search(text, "https://shoelace.example");
            assert_eq!(found, None, "{text}");
        }
    }
}
