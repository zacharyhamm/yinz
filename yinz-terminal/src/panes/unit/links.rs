use super::*;

/// The URLs found in `text`.
fn urls(text: &str) -> Vec<String> {
    let text: Vec<char> = text.chars().collect();
    find_urls(&text)
        .into_iter()
        .map(|url| text[url].iter().collect())
        .collect()
}

#[test]
fn urls_end_where_the_text_around_them_goes_on() {
    let url = "https://example.com/a?b=c&d=%20#e";
    for (before, after) in [
        ("", ""),
        ("see ", " for more"),
        ("see ", ". Next"),
        ("see ", ".,;:!?* next"),
        ("(", ")"),
        ("(", ")."),
        ("[text](", ")"),
        ("[", "]"),
        ("<", ">"),
        ("{", "}"),
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("“", "”"),
        ("**", "**"),
        ("│", "│"),
        ("▌", "▐"),
        ("url=", "⏎"),
        ("letters", "\tnext"),
        ("", "\u{a0}next"),
        ("", "(unclosed"),
        ("", "[1]"),
    ] {
        assert_eq!(
            urls(&format!("{before}{url}{after}")),
            [url],
            "between {before:?} and {after:?}"
        );
    }
}

#[test]
fn whole_urls_are_found() {
    for url in [
        "http://example.com",
        "https://sub.domain.example.com/path",
        "ftp://files.example.com",
        "mailto:user@example.com",
        "HTTPS://EXAMPLE.COM/A",
        "http://localhost",
        "http://localhost:3000/a",
        "http://devbox:8080",
        "http://[::1]:3000/a",
        "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        "https://web.archive.org/web/2024/https://example.com/a",
        "https://example.com/界",
    ] {
        assert_eq!(urls(&format!("({url}), next")), [url]);
    }
    assert_eq!(
        urls("https://a.com https://b.com,mailto:c@d.com"),
        ["https://a.com", "https://b.com,mailto:c@d.com"]
    );
}

#[test]
fn text_without_a_target_is_not_linked() {
    for text in [
        "",
        "short",
        "http://",
        "https://...",
        "ftp://",
        "mailto:",
        "mailto:notanemail",
        "http://nodot",
        "http://nodot:",
        "https:/example.com",
        "https//example.com",
        "error: example.com",
        ":",
    ] {
        assert_eq!(urls(text), Vec::<String>::new(), "{text:?}");
    }
}

#[test]
fn an_overlong_url_is_not_linked_and_does_not_hide_the_next_one() {
    let long = format!("https://example.com/{}", "é".repeat(MAX_URL_CELLS));
    assert_eq!(
        urls(&format!("{long} https://next.example")),
        ["https://next.example"]
    );
    let unclosed = "https://a.b/(".repeat(4_000);
    assert_eq!(urls(&unclosed), ["https://a.b/"; 4_000]);
}
