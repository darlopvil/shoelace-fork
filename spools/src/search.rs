use serde::{Deserialize, Serialize};
use std::fmt::Write;

/// What to look for
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchKind {
    /// Posts with some words
    #[default]
    Default,
    /// Posts about a topic, or with a hashtag
    Tags,
}

/// Whether Threads could look for a text
pub fn is_query(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= 100 && !text.contains(char::is_control)
}

/// Address of a search in Threads, without its host
pub fn search_path(query: &str, kind: SearchKind) -> String {
    let mut path = String::from("/search?q=");
    for byte in query.trim().bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            path.push(byte.into());
        } else {
            // Writing to a string never fails
            let _ = write!(path, "%{byte:02X}");
        }
    }
    path.push_str(match kind {
        SearchKind::Default => "&serp_type=default",
        SearchKind::Tags => "&serp_type=tags",
    });

    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_addresses() {
        for (query, expected) in [
            (" summer game ", "/search?q=summer%20game&serp_type=default"),
            ("a&b=#c", "/search?q=a%26b%3D%23c&serp_type=default"),
            ("ñ", "/search?q=%C3%B1&serp_type=default"),
        ] {
            assert_eq!(search_path(query, SearchKind::Default), expected);
        }
        assert_eq!(
            search_path("a", SearchKind::Tags),
            "/search?q=a&serp_type=tags"
        );
    }

    #[test]
    fn checks_queries() {
        assert!(is_query("summer game fest"));
        assert!(is_query(&"ñ".repeat(100)));
        for text in ["", "  ", "a\nb", &"a".repeat(101)] {
            assert!(!is_query(text), "{text}");
        }
    }
}
