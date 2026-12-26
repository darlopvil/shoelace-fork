//! Pages of Threads. They carry the data they show, which is what the queries of the page would get.

use serde_json::{Map, Value};
use std::sync::atomic::{AtomicU32, Ordering};

/// What a page needs to send more queries
#[derive(Debug, Default)]
pub(crate) struct Tokens {
    lsd: String,
    nonce: String,
    session: String,
    haste_session: String,
    hsi: String,
    revision: String,
    spin: [String; 3],
    /// Requests that the page has sent
    sent: AtomicU32,
}

impl Tokens {
    fn read(html: &str) -> Tokens {
        let text = |start: &str| between(html, start, '"');
        let number = |start: &str| {
            let rest = html.split_once(start).map_or("", |(_, rest)| rest);
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            rest[..digits].to_string()
        };

        Tokens {
            lsd: text("\"LSD\",[],{\"token\":\""),
            nonce: text("nonce=\""),
            // The page makes this one up. It has a part for the window, one for the tab, and one
            // for the page
            session: [(); 3].map(|_| random()).join(":"),
            haste_session: text("\"haste_session\":\""),
            hsi: text("\"hsi\":\""),
            revision: number("\"client_revision\":"),
            spin: [
                number("\"__spin_r\":"),
                text("\"__spin_b\":\""),
                number("\"__spin_t\":"),
            ],
            // Those of Firefox before someone scrolls down
            sent: AtomicU32::new(15),
        }
    }

    /// Headers of a query
    pub(crate) fn headers(&self) -> Vec<(&'static str, String)> {
        vec![
            ("X-Web-Session-ID", self.session.clone()),
            ("X-FB-LSD", self.lsd.clone()),
            ("X-ASBD-ID", String::from("359341")),
            ("X-FB-Entry-Nonce", self.nonce.clone()),
        ]
    }

    /// Form of a query, in the order that the site uses
    pub(crate) fn form(
        &self,
        name: &str,
        variables: String,
        doc_id: &str,
    ) -> Vec<(&'static str, String)> {
        // A checksum of the token
        let jazoest = format!("2{}", self.lsd.bytes().map(u32::from).sum::<u32>());
        let [spin_r, spin_b, spin_t] = &self.spin;
        let number = base36(self.sent.fetch_add(1, Ordering::Relaxed));

        [
            ("av", "0"),
            ("__user", "0"),
            ("__a", "1"),
            ("__req", &number),
            ("__hs", &self.haste_session),
            ("dpr", "1"),
            ("__ccg", "EXCELLENT"),
            ("__rev", &self.revision),
            ("__s", &self.session),
            ("__hsi", &self.hsi),
            ("__comet_req", "122"),
            ("lsd", &self.lsd),
            ("jazoest", &jazoest),
            ("__spin_r", spin_r),
            ("__spin_b", spin_b),
            ("__spin_t", spin_t),
            ("fb_api_caller_class", "RelayModern"),
            ("fb_api_req_friendly_name", name),
            ("server_timestamps", "true"),
            ("variables", &variables),
            ("doc_id", doc_id),
        ]
        .map(|(name, value)| (name, value.to_string()))
        .to_vec()
    }
}

fn base36(mut number: u32) -> String {
    let mut digits = vec![];
    loop {
        digits.extend(char::from_digit(number % 36, 36));
        number /= 36;
        if number == 0 {
            return digits.iter().rev().collect();
        }
    }
}

fn random() -> String {
    std::iter::repeat_with(|| fastrand::digit(36))
        .take(6)
        .collect()
}

fn between(text: &str, start: &str, end: char) -> String {
    text.split_once(start)
        .and_then(|(_, rest)| rest.split_once(end))
        .map_or_else(String::new, |(found, _)| found.to_string())
}

/// A page, once it's read
#[derive(Debug, Default)]
pub(crate) struct Page {
    results: Vec<Value>,
    queries: Vec<Map<String, Value>>,
    pub(crate) tokens: Tokens,
}

impl Page {
    pub(crate) fn read(html: &str) -> Page {
        let mut page = Page {
            tokens: Tokens::read(html),
            ..Page::default()
        };

        for script in scripts(html) {
            // The rest is about how the site works
            if script.contains("RelayPreloader") || script.contains("expectedPreloaders") {
                if let Ok(value) = serde_json::from_str(script) {
                    page.collect(value);
                }
            }
        }

        page
    }

    /// Finds the results of queries, and the queries themselves, wherever they are
    fn collect(&mut self, value: Value) {
        match value {
            Value::Array(items) => {
                let mut is_result = false;
                for mut item in items {
                    let is_name = item.as_str().is_some_and(|text| text.starts_with("adp_"));
                    match item.pointer_mut("/__bbox/result/data") {
                        Some(data) if is_result => self.results.push(data.take()),
                        _ => self.collect(item),
                    }
                    is_result = is_name;
                }
            }
            Value::Object(fields) => {
                if fields.contains_key("queryName") && fields.contains_key("variables") {
                    self.queries.push(fields);
                } else {
                    for (_, item) in fields {
                        self.collect(item);
                    }
                }
            }
            _ => {}
        }
    }

    /// Finds some data in the results. The names of the queries change more than what's inside
    pub(crate) fn find(&self, pointer: &str) -> Option<&Value> {
        self.find_where(pointer, |_| true)
    }

    /// Finds the data that meets a condition, since many results can have it at the same place
    pub(crate) fn find_where(
        &self,
        pointer: &str,
        condition: impl Fn(&Value) -> bool,
    ) -> Option<&Value> {
        self.results
            .iter()
            .filter_map(|result| result.pointer(pointer))
            .find(|value| !value.is_null() && condition(value))
    }

    /// Variables of a query that the page made, from a part of its name
    pub(crate) fn variables(&self, name: &str) -> Option<&Map<String, Value>> {
        self.queries
            .iter()
            .find(|query| {
                query["queryName"]
                    .as_str()
                    .is_some_and(|text| text.contains(name))
            })
            .and_then(|query| query["variables"].as_object())
    }
}

/// Finds the JSON documents inside a page
fn scripts(html: &str) -> impl Iterator<Item = &str> {
    html.split("<script").skip(1).filter_map(|script| {
        let (tag, rest) = script.split_once('>')?;
        let (content, _) = rest.split_once("</script>")?;
        tag.contains("application/json").then_some(content)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// Builds a page with the results of some queries, as Threads does
    pub(crate) fn page(results: &[Value]) -> Page {
        Page::read(&html(results))
    }

    fn html(results: &[Value]) -> String {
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

    #[test]
    fn finds_the_data() {
        let page = page(&[
            json!({ "viewer": { "user": null }, "media": null }),
            json!({ "media": { "code": "a" } }),
        ]);

        assert_eq!(page.find("/media/code").unwrap(), "a");
        assert!(page.find("/viewer/user").is_none());
        assert_eq!(page.variables("ThreadsTab").unwrap()["userID"], "7");
        assert!(page.variables("Missing").is_none());
    }

    #[test]
    fn finds_the_tokens() {
        let tokens = page(&[]).tokens;
        let form = tokens.form("name", String::from("{}"), "5");
        let field = |name: &str| {
            let field = form.iter().find(|(key, _)| *key == name);
            field.unwrap().1.as_str()
        };

        for (name, value) in [
            ("lsd", "abc"),
            ("jazoest", "2294"),
            ("__hs", "h.1"),
            ("__hsi", "99"),
            ("__req", "f"),
            ("__rev", "12"),
            ("__spin_r", "13"),
            ("__spin_b", "trunk"),
            ("__spin_t", "14"),
            ("doc_id", "5"),
        ] {
            assert_eq!(field(name), value, "{name}");
        }
        assert_eq!(field("__s").len(), 20);

        // The page counts what it sends
        let next = tokens.form("name", String::from("{}"), "5");
        assert!(next.contains(&("__req", String::from("g"))));
        assert_eq!([0, 35, 36, 71].map(base36), ["0", "z", "10", "1z"]);

        assert_eq!(
            tokens.headers()[3],
            ("X-FB-Entry-Nonce", String::from("AbCd1234"))
        );
    }

    #[test]
    fn odd_pages_are_empty() {
        for html in ["", "<script", "<script type=\"application/json\">", "ñ"] {
            let page = Page::read(html);
            assert!(page.results.is_empty() && page.queries.is_empty());
        }
    }
}
