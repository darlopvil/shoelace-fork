use crate::common::address;
use reqwest::Url;
use spools::{is_query, search_path, SearchKind};
use std::collections::HashMap;
use tera::{Filter, Value};

// Longest username that Threads allows
const MAX_USERNAME: usize = 30;

// Escapes text, so it can be placed inside an element or a quoted attribute
fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\n' => out.push_str("<br>"),
            '\r' => {}
            _ => out.push(c),
        }
    }
}

pub(crate) fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape(text, &mut out);
    out
}

// Appends a hyperlink. The ones to other sites open in a new tab
fn link(href: &str, text: &str, outside: bool, out: &mut String) {
    out.push_str("<a href=\"");
    escape(href, out);
    out.push_str(if outside {
        "\" target=\"_blank\" rel=\"noopener\">"
    } else {
        "\">"
    });
    escape(text, out);
    out.push_str("</a>");
}

fn is_username_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

// Reads the username at the start of the text, without any final dots
fn username(text: &str) -> Option<&str> {
    let end = text
        .find(|c: char| !is_username_char(c))
        .unwrap_or(text.len());
    let name = text[..end].trim_end_matches('.');

    (!name.is_empty() && name.len() <= MAX_USERNAME).then_some(name)
}

// Reads the hashtag at the start of the text. Those with only numbers are something else
fn hashtag(text: &str) -> Option<&str> {
    let end = text
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(text.len());
    let tag = &text[..end];

    (tag.contains(char::is_alphabetic) && is_query(tag)).then_some(tag)
}

// Reads the URL at the start of the text, leaving out the punctuation that follows it
fn url(text: &str) -> Option<(&str, Url)> {
    let scheme = ["https://", "http://"].into_iter().find(|scheme| {
        text.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })?;

    let end = text
        .find(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"'))
        .unwrap_or(text.len());
    let mut found = &text[..end];

    while let Some(last) = found.chars().next_back() {
        let extra = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '…' | '’' | '”' | '»' => true,
            // A closing bracket only belongs to the URL if it was opened inside it
            ')' => found.matches(')').count() > found.matches('(').count(),
            ']' => found.matches(']').count() > found.matches('[').count(),
            '}' => found.matches('}').count() > found.matches('{').count(),
            _ => false,
        };

        if !extra {
            break;
        }
        found = &found[..found.len() - last.len_utf8()];
    }

    if found.len() <= scheme.len() {
        return None;
    }

    let parsed = Url::parse(found).ok()?;
    parsed.has_host().then_some((found, parsed))
}

// Turns text written by a Threads user into HTML. Everything is escaped, and the only markup in
// the result is the line breaks and links added here. Links to this instance start with base_url,
// which can be empty in pages, but not in feeds.
pub(crate) fn to_html(text: &str, base_url: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut previous: Option<char> = None;
    let mut rest = text;

    while let Some(c) = rest.chars().next() {
        let after_word = previous.is_some_and(char::is_alphanumeric);
        let mut read = c.len_utf8();

        if matches!(c, 'h' | 'H') && !after_word {
            if let Some((found, parsed)) = url(rest) {
                let (href, outside) = match address::from_url(&parsed) {
                    Some(path) => (format!("{base_url}{path}"), false),
                    None => (parsed.to_string(), true),
                };
                let shown = &found[found.find("://").map_or(0, |i| i + 3)..];
                let shown = shown.strip_prefix("www.").unwrap_or(shown);

                link(&href, shown, outside, &mut out);
                read = found.len();
            }
        } else if c == '@' && !after_word && !matches!(previous, Some('@' | '_' | '.' | '/')) {
            if let Some(name) = username(&rest[1..]) {
                // Addresses such as @name@example.org belong to other networks
                if !rest[1 + name.len()..].starts_with('@') {
                    let at = &rest[..1 + name.len()];

                    let href = format!("{base_url}/{}", at.to_lowercase());
                    link(&href, at, false, &mut out);
                    read = at.len();
                }
            }
        } else if c == '#' && !after_word && !matches!(previous, Some('#' | '&' | '_' | '/')) {
            if let Some(tag) = hashtag(&rest[1..]) {
                let href = format!("{base_url}{}", search_path(tag, SearchKind::Tags));
                let shown = &rest[..1 + tag.len()];

                link(&href, shown, false, &mut out);
                read = shown.len();
            }
        }

        // Nothing to link here
        if read == c.len_utf8() {
            escape(&rest[..read], &mut out);
        }

        previous = rest[..read].chars().next_back();
        rest = &rest[read..];
    }

    out
}

// Template filter for text written by Threads users
pub(crate) struct RichText;

impl Filter for RichText {
    fn filter(&self, value: &Value, _: &HashMap<String, Value>) -> tera::Result<Value> {
        let text = value
            .as_str()
            .ok_or_else(|| tera::Error::msg("rich_text only works with text"))?;

        Ok(Value::String(to_html(text, "")))
    }

    // Tells the template engine that the result is already escaped
    fn is_safe(&self) -> bool {
        true
    }
}

// Most space that an attachment can take in a post, alone and next to others
const ALONE: (f64, f64) = (600.0, 500.0);
const TOGETHER: (f64, f64) = (400.0, 300.0);

// Writes the size of an attachment as HTML attributes, so that it's never bigger than the original,
// and so that the page doesn't move while it loads
pub(crate) struct Fit;

impl Filter for Fit {
    fn filter(&self, media: &Value, args: &HashMap<String, Value>) -> tera::Result<Value> {
        let side = |name: &str| media[name].as_f64().filter(|side| *side > 0.0);
        let (Some(width), Some(height)) = (side("width"), side("height")) else {
            return Ok(Value::String(String::new()));
        };

        let alone = args.get("count").and_then(Value::as_u64) == Some(1);
        let (max_width, max_height) = if alone { ALONE } else { TOGETHER };
        let scale = (max_width / width).min(max_height / height).min(1.0);

        Ok(Value::String(format!(
            "width=\"{:.0}\" height=\"{:.0}\"",
            (width * scale).max(1.0),
            (height * scale).max(1.0)
        )))
    }

    fn is_safe(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{to_html, Fit};
    use crate::TEMPLATES;
    use serde_json::json;
    use std::collections::HashMap;
    use tera::Filter;

    const HOSTILE: [&str; 6] = [
        "<script>alert(1)</script>",
        "<svg/onload=alert(1)>",
        "\"><img src=x onerror=alert(1)>",
        "https://example.org/\"onmouseover=\"alert(1)",
        "https://example.org/'onmouseover='alert(1)",
        "@name\"onmouseover=\"alert(1)",
    ];

    #[test]
    fn escapes_everything() {
        assert_eq!(
            to_html("a < b && \"c\" > 'd'", ""),
            "a &lt; b &amp;&amp; &quot;c&quot; &gt; &#39;d&#39;"
        );
        assert_eq!(to_html("one\r\ntwo\nthree", ""), "one<br>two<br>three");

        // Without the links and line breaks added on purpose, no markup can be left
        for text in HOSTILE {
            let html = to_html(text, "");
            let mut left = html
                .replace("<br>", "")
                .replace("</a>", "")
                .replace("\" target=\"_blank\" rel=\"noopener\">", "\">");
            while let Some(start) = left.find("<a href=\"") {
                let end = start + 9 + left[start + 9..].find("\">").unwrap() + 2;
                assert!(!left[start + 9..end - 2].contains(['"', '\'', '<', '>', ' ']));
                left.replace_range(start..end, "");
            }
            assert!(!left.contains(['<', '>', '"', '\'']), "{text} -> {html}");
        }
    }

    #[test]
    fn only_links_web_urls() {
        for text in [
            "javascript:alert(1)",
            "javascript://example.org/%0aalert(1)",
            "data:text/html,x",
            "https://",
            "http://.",
            "xhttps://example.org",
        ] {
            assert!(!to_html(text, "").contains("<a"), "{text}");
        }
    }

    #[test]
    fn links_urls() {
        let a = "<a href=\"https://example.org/a\" target=\"_blank\" rel=\"noopener\">example.org/a</a>";
        for (text, html) in [
            ("https://example.org/a\nnext", format!("{a}<br>next")),
            ("(https://example.org/a).", format!("({a}).")),
            ("see https://www.example.org/a, ok?", {
                "see <a href=\"https://www.example.org/a\" target=\"_blank\" rel=\"noopener\">example.org/a</a>, ok?".into()
            }),
            ("https://example.org/a_(b)", {
                "<a href=\"https://example.org/a_(b)\" target=\"_blank\" rel=\"noopener\">example.org/a_(b)</a>".into()
            }),
            ("https://example.org/?a=1&b=2", {
                "<a href=\"https://example.org/?a=1&amp;b=2\" target=\"_blank\" rel=\"noopener\">example.org/?a=1&amp;b=2</a>".into()
            }),
            ("👉https://example.org/a", format!("👉{a}")),
        ] {
            assert_eq!(to_html(text, ""), html);
        }
    }

    #[test]
    fn links_hashtags() {
        let to = |tag: &str, shown: &str| {
            format!("<a href=\"/search?q={tag}&amp;serp_type=tags\">{shown}</a>")
        };
        for (text, expected) in [
            ("#Music!", format!("{}!", to("Music", "#Music"))),
            (
                "(#a_1) #ñu",
                format!("({}) {}", to("a_1", "#a_1"), to("%C3%B1u", "#ñu")),
            ),
            ("#2026, #, ##a, a#b", String::from("#2026, #, ##a, a#b")),
            ("#️⃣", String::from("#️⃣")),
        ] {
            assert_eq!(to_html(text, ""), expected, "{text}");
        }
        assert!(to_html("#a", "https://shoelace.example")
            .starts_with("<a href=\"https://shoelace.example/search?q=a"));
    }

    #[test]
    fn links_mentions() {
        let zuck = "<a href=\"/@zuck\">@zuck</a>";
        for (text, html) in [
            ("@zuck", zuck.to_string()),
            ("hi @zuck, (@zuck) \"@zuck\"", {
                format!("hi {zuck}, ({zuck}) &quot;{zuck}&quot;")
            }),
            ("@zuck.\nnext", format!("{zuck}.<br>next")),
            ("@a.b_1!", "<a href=\"/@a.b_1\">@a.b_1</a>!".into()),
            ("@Zuck", "<a href=\"/@zuck\">@Zuck</a>".into()),
            ("me@example.org", "me@example.org".into()),
            ("@me@example.org", "@me@example.org".into()),
            ("example.org/@me", "example.org/@me".into()),
            ("@ @. @ñ", "@ @. @ñ".into()),
        ] {
            assert_eq!(to_html(text, ""), html);
        }
    }

    #[test]
    fn keeps_threads_links_in_the_instance() {
        for (text, path) in [
            ("https://www.threads.com/@zuck", "/@zuck"),
            (
                "https://threads.net/@zuck/post/DZaExc0ESvs?x=1",
                "/t/DZaExc0ESvs",
            ),
        ] {
            let html = to_html(text, "https://shoelace.example");
            let href = format!("<a href=\"https://shoelace.example{path}\">");
            assert!(html.starts_with(&href), "{html}");
        }
        for text in [
            "https://www.threads.com/legal",
            "https://threads.com.example.org/@zuck",
            "https://www.threads.com/@a%22b",
        ] {
            assert!(
                to_html(text, "").starts_with("<a href=\"https://"),
                "{text}"
            );
        }
    }

    #[test]
    fn attachments_fit() {
        let fit = |width, height, count| {
            let args = HashMap::from([(String::from("count"), json!(count))]);
            let media = json!({ "width": width, "height": height });
            Fit.filter(&media, &args).unwrap()
        };

        for (width, height, count, expected) in [
            (1080, 1350, 1, "width=\"400\" height=\"500\""),
            (1920, 1080, 1, "width=\"600\" height=\"338\""),
            (1080, 1350, 3, "width=\"240\" height=\"300\""),
            // Small pictures stay as they are
            (320, 240, 1, "width=\"320\" height=\"240\""),
            (9000, 1, 1, "width=\"600\" height=\"1\""),
            (0, 0, 1, ""),
        ] {
            assert_eq!(fit(width, height, count), expected);
        }

        let hostile = json!({ "width": "1\" onload=\"x", "height": 5 });
        assert_eq!(Fit.filter(&hostile, &HashMap::new()).unwrap(), "");
    }

    #[test]
    fn pages_contain_no_foreign_markup() {
        let hostile = HOSTILE.join("\n");
        let author = json!({ "username": hostile, "pfp": hostile, "verified": false });
        let media = json!([{
            "kind": "Image", "alt": hostile, "content": hostile, "thumbnail": hostile
        }]);
        let mut post = json!({
            "id": "1", "code": hostile, "author": author, "date": 1, "body": hostile,
            "media": media, "quote": null, "likes": 1, "parents": [], "replies": [],
            "reply_count": 5, "more_replies": true,
            "reposts": 1, "quotes": 2, "shares": 0,
            "poll": { "options": [{ "text": hostile, "votes": 1 }], "votes": 1, "ends": 1 },
            "card": { "url": hostile, "title": hostile, "site": hostile, "image": hostile },
            "reposted_by": hostile, "reply_to": hostile, "topic": hostile,
        });
        post["quote"] = json!({ "Post": post.clone() });
        post["replies"] = json!([post.clone()]);
        post["replies"] = json!([post.clone()]);
        let user = json!({
            "id": 1, "name": hostile, "pfp": hostile, "verified": false, "bio": hostile,
            "followers": 1, "posts": [post], "next": hostile,
            "links": ["javascript:alert(1)", "https://example.org/", hostile],
        });

        for (template, response) in [
            ("user.html", json!({ "User": user })),
            (
                "search.html",
                json!({ "Search": { "posts": [post], "tags": true } }),
            ),
            (
                "older.html",
                json!({ "Older": { "posts": [post], "next": hostile } }),
            ),
            ("post.html", json!({ "Post": post })),
        ] {
            let context = tera::Context::from_value(json!({
                "request": hostile, "response": response, "time": 1, "rev": "x",
                "base_url": "https://shoelace.example", "rss": true, "tab": "replies",
            }))
            .unwrap();
            let html = TEMPLATES.render(template, &context).unwrap();

            for markup in [
                "<script",
                "<svg",
                "<img src=x",
                "\"onmouse",
                "'onmouse",
                "\"javascript:",
            ] {
                assert!(!html.contains(markup), "{markup} in {template}");
            }
            assert!(html.starts_with("<!DOCTYPE html>\n<html lang=\"en\">"));
            assert!(html.contains("&lt;script&gt;alert(1)&lt;"));
            assert!(html.contains("<blockquote"));
            let text = html.split_whitespace().collect::<Vec<_>>().join(" ");
            assert_eq!(text.contains("has 5 replies"), template == "post.html");
        }
    }

    // Writes what a macro of the pages returns
    fn written(call: &str, value: serde_json::Value) -> String {
        let mut tera = TEMPLATES.clone();
        let page = format!("{{% import \"common/macro.html\" as macro %}}{{{{ macro::{call} }}}}");
        tera.add_raw_template("test.html", &page).unwrap();
        let context = tera::Context::from_value(json!({ "value": value })).unwrap();
        tera.render("test.html", &context)
            .unwrap()
            .trim()
            .to_string()
    }

    #[test]
    fn numbers_are_short() {
        for (num, expected) in [
            (0, "0"),
            (999, "999"),
            (1000, "1k"),
            (1999, "1.9k"),
            (99_950, "99.9k"),
            (100_000, "100k"),
            (999_999, "999k"),
            (1_000_000, "1M"),
            (5_460_000, "5.4M"),
            (100_000_000, "100M"),
            (1_200_000_000, "1200M"),
        ] {
            assert_eq!(written("suffix(num=value)", json!(num)), expected);
        }
        for (num, expected) in [(0, "0ms"), (999, "999ms"), (1000, "1s"), (65_432, "65.43s")] {
            assert_eq!(written("time_suffix(num=value)", json!(num)), expected);
        }
    }

    #[test]
    fn dates_say_the_time() {
        assert_eq!(
            written("time(date=value)", json!(1_781_098_890)),
            "<time datetime=\"2026-06-10T13:41:30Z\">10 Jun 2026, 13:41 UTC</time>"
        );
    }

    #[test]
    fn attachments_are_described() {
        let describe = |object| written("describe(object=value, index=2, count=3)", object);
        assert_eq!(
            describe(json!({ "kind": "Image", "alt": null })),
            "alt=\"Picture 2 of 3\""
        );
        assert_eq!(
            describe(json!({ "kind": "Video", "alt": null })),
            "aria-label=\"Video 2 of 3\""
        );
        assert_eq!(
            describe(json!({ "kind": "Image", "alt": "A \"cat\"" })),
            "alt=\"A &quot;cat&quot;\" title=\"A &quot;cat&quot;\""
        );
    }
}
