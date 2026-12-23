use super::*;
#[test]
fn safe_markdown_handles_all_active_paths() {
    let rendered = render_safe("<script>x</script>\n\n[bad](JaVaScRiPt:bad) [bad](jav&#97;script:bad) [good](https://example.org)\n\n![*alt* <x>](https://example.org/image)\n\n```html\n<b>\n```");
    assert!(!rendered.contains("<script>"));
    assert!(!rendered.contains("<img"));
    assert!(!rendered.contains("href=\"JaVa"));
    assert!(!rendered.contains("href=\"java"));
    assert!(rendered.contains("rel=\"noopener noreferrer\""));
    assert!(rendered.contains("&lt;b&gt;"));
    assert!(rendered.contains("alt"));
}
#[test]
fn links_refuse_browser_normalization_tricks() {
    for url in [
        "//evil",
        "\\evil",
        "javascript:x",
        "data:x",
        "vbscript:x",
        "java\nscript:x",
        " https://example.org",
        "jav&colon;x",
    ] {
        assert!(!safe_link(url), "{url}");
    }
    for url in [
        "/safe",
        "#part",
        "../relative",
        "https://example.org",
        "http://example.org",
        "mailto:x@example.org",
        "a/b?x=1&y=2",
    ] {
        assert!(safe_link(url), "{url}");
    }
}

#[test]
fn chat_file_links_give_the_line_that_they_cite() {
    let source =
        "[a](src/a.rs:24:3) [b](src/b.rs#L12-L20) [c](src/c.rs#L7) [d](file:///tmp/d.txt) \
                  [e](src/e.rs:99999999) src/f.rs:5 `src/g.rs:6` [h](src/h.rs:12-20) \
                  src/i.rs:12-20 `src/j.rs:12–20` src/k.rs:1-2-3";
    let rendered = render_chat_bounded(source, 4096).unwrap();
    for link in [
        r#"data-file-path="src/a.rs" data-file-line="24">a<"#,
        r#"data-file-path="src/b.rs" data-file-line="12">b<"#,
        r#"data-file-path="src/c.rs" data-file-line="7">c<"#,
        r#"data-file-path="/tmp/d.txt">d<"#,
        r#"data-file-path="src/e.rs">e<"#,
        r#"data-file-path="src/f.rs" data-file-line="5">src/f.rs:5<"#,
        r#"data-file-path="src/g.rs" data-file-line="6"><code>src/g.rs:6<"#,
        r#"data-file-path="src/h.rs" data-file-line="12">h<"#,
        r#"data-file-path="src/i.rs" data-file-line="12">src/i.rs:12-20<"#,
        r#"data-file-path="src/j.rs" data-file-line="12"><code>src/j.rs:12–20<"#,
        // Not a location, so it stays part of the name.
        r#"data-file-path="src/k.rs:1-2-3">src/k.rs:1-2-3<"#,
    ] {
        assert!(rendered.contains(link), "{link} is missing from {rendered}");
    }
}

#[test]
fn chat_marks_local_file_references_without_changing_web_links_or_code_blocks() {
    let source = "\
See docs/intro.md, `src/main.rs:12:3`, `docs/draft#2.md#L7`, [guide](docs/guide%20%26%20notes.md#L4-L6),
[file](file:///tmp/report.txt), [web](https://example.org/docs/readme.md), [hash](#part),
[help](/help), [ordinary guide](docs/guide.md), [page](../guide.html?lang=en#part),
[heading](docs/index.md#License), [source](src/lib.rs:24:3), [absolute source](/tmp/code.rs#L12),
[unsafe](javascript:42), [remote](file://other-host/tmp/report.txt), and [`src/lib.rs`](https://example.org).

```text
/tmp/just-an-example.txt
```";
    let rendered = render_chat_bounded(source, 4096).unwrap();
    for path in [
        "docs/intro.md",
        "src/main.rs",
        "docs/draft#2.md",
        "docs/guide &amp; notes.md",
        "/tmp/report.txt",
        "src/lib.rs",
        "/tmp/code.rs",
    ] {
        assert!(
            rendered.contains(&format!(r#"data-file-path="{path}""#)),
            "{rendered}"
        );
    }
    assert_eq!(rendered.matches("data-file-path=").count(), 7, "{rendered}");
    for href in [
        "https://example.org/docs/readme.md",
        "#part",
        "/help",
        "docs/guide.md",
        "../guide.html?lang=en#part",
        "docs/index.md#License",
    ] {
        assert!(
            rendered.contains(&format!(r#"href="{href}""#)),
            "{rendered}"
        );
    }
    assert!(!rendered.contains("javascript:"));
    assert!(rendered.contains("<code class=\"language-text\">/tmp/just-an-example.txt"));
    assert!(!render_safe(source).contains("data-file-path="));
    assert!(render_chat_bounded(source, 30).is_none());
}

fn web_link(href: &str, text: &str) -> String {
    format!(r#"<a href="{href}" target="_blank" rel="noopener noreferrer">{text}</a>"#)
}

#[test]
fn chat_links_bare_web_urls_in_new_tabs() {
    for (source, expected) in [
        (
            "See https://example.org/pull/12 now",
            format!(
                "<p>See {} now</p>\n",
                web_link("https://example.org/pull/12", "https://example.org/pull/12")
            ),
        ),
        (
            "HTTP://Example.org/a. Then www.example.org/page.html, done",
            format!(
                "<p>{}. Then {}, done</p>\n",
                web_link("HTTP://Example.org/a", "HTTP://Example.org/a"),
                web_link("https://www.example.org/page.html", "www.example.org/page.html")
            ),
        ),
        (
            "(see https://x.org/a) and https://en.wikipedia.org/wiki/Foo_(bar)!",
            format!(
                "<p>(see {}) and {}!</p>\n",
                web_link("https://x.org/a", "https://x.org/a"),
                web_link(
                    "https://en.wikipedia.org/wiki/Foo_(bar)",
                    "https://en.wikipedia.org/wiki/Foo_(bar)"
                )
            ),
        ),
        (
            "\"https://x.org/?q=1&r=2\" and [https://x.org/b]",
            format!(
                "<p>&quot;{}&quot; and [{}]</p>\n",
                web_link("https://x.org/?q=1&amp;r=2", "https://x.org/?q=1&amp;r=2"),
                web_link("https://x.org/b", "https://x.org/b")
            ),
        ),
        (
            "Read https://x.org/readme.md and docs/guide.md:3.",
            format!(
                "<p>Read {} and <a href=\"#\" data-file-path=\"docs/guide.md\" data-file-line=\"3\">docs/guide.md:3</a>.</p>\n",
                web_link("https://x.org/readme.md", "https://x.org/readme.md")
            ),
        ),
        (
            "`https://x.org/code` but not `see https://x.org`",
            format!(
                "<p>{} but not <code>see https://x.org</code></p>\n",
                web_link("https://x.org/code", "<code>https://x.org/code</code>")
            ),
        ),
    ] {
        assert_eq!(render_chat_bounded(source, 4096).unwrap(), expected, "{source}");
    }
}

#[test]
fn chat_links_web_urls_in_every_text_block() {
    let source = "\
# Docs at https://x.org/h

- item https://x.org/li

| Link |
| --- |
| https://x.org/td |

```text
https://x.org/fenced
```";
    let rendered = render_chat_bounded(source, 4096).unwrap();
    for path in ["h", "li", "td"] {
        let url = format!("https://x.org/{path}");
        assert!(rendered.contains(&web_link(&url, &url)), "{rendered}");
    }
    assert!(rendered.contains("<code class=\"language-text\">https://x.org/fenced\n</code>"));
    assert_eq!(rendered.matches("<a ").count(), 3, "{rendered}");
}

#[test]
fn chat_refuses_incomplete_or_unsafe_web_urls() {
    for source in [
        "https:// alone",
        "www. alone",
        "https://.x.org",
        "http://)",
        "javascript:alert(1)",
        "xhttps://x.org",
        "nothttps://x.org",
        "awww.x.org",
    ] {
        let rendered = render_chat_bounded(source, 4096).unwrap();
        assert!(!rendered.contains("<a "), "{source}: {rendered}");
    }
    // A long run of closers trims in linear time and leaves only the URL linked.
    let closers = format!("https://x.org/a{}", ")".repeat(100_000));
    let rendered = render_chat_bounded(&closers, 1 << 20).unwrap();
    assert!(rendered.starts_with(&format!(
        "<p>{})",
        web_link("https://x.org/a", "https://x.org/a")
    )));
}

#[test]
fn chat_leaves_truncated_web_urls_as_text() {
    for (source, expected) in [
        (
            "https://example.org/doc/part…",
            "<p>https://example.org/doc/part…</p>\n",
        ),
        ("www.example.org/page…", "<p>www.example.org/page…</p>\n"),
        (
            "(www.example.org/readme.md…).",
            "<p>(www.example.org/readme.md…).</p>\n",
        ),
        (
            "`www.example.org/readme.md…`",
            "<p><code>www.example.org/readme.md…</code></p>\n",
        ),
        (
            "`(www.example.org/readme.md…).`",
            "<p><code>(www.example.org/readme.md…).</code></p>\n",
        ),
        (
            "**https://example.org/doc/part**…",
            "<p><strong>https://example.org/doc/part</strong>…</p>\n",
        ),
    ] {
        assert_eq!(
            render_chat_bounded(source, 4096).as_deref(),
            Some(expected),
            "{source}"
        );
    }
}

#[test]
fn chat_validates_web_authorities_and_keeps_file_fallback() {
    for url in [
        "http://[::1]:7419/path",
        "http://[2001:db8::1]",
        "https://example.org:8080/path",
        "http://localhost:65535/",
        "https://bücher.example./path",
        "https://bücher.example/path",
        "https://bu\u{0308}cher.example/path",
    ] {
        assert_eq!(
            render_chat_bounded(&format!("({url})."), 4096).unwrap(),
            format!("<p>({}).</p>\n", web_link(url, url)),
        );
    }
    for url in [
        "https://example.org:99999/path",
        "https://example.org:+80/path",
        "https://example.org:/path",
        "https://example.org:80:12/path",
        "https://-example.org/path",
        "https://example-.org/path",
        "https://example..org/path",
        "https://example!.org/path",
        "http://[not-ipv6]:7419/path",
        "http://[::1:7419/path",
        "http://[::1]extra/path",
        "http://[::1]:65536/path",
        "http://::1/path",
    ] {
        assert_eq!(
            render_chat_bounded(url, 4096).unwrap(),
            format!("<p>{url}</p>\n"),
        );
    }
    assert_eq!(
        render_chat_bounded("`www.test.js:12:3` and www.docs-/guide.md:3", 4096).unwrap(),
        "<p><a href=\"#\" data-file-path=\"www.test.js\" data-file-line=\"12\"><code>www.test.js:12:3</code></a> \
         and <a href=\"#\" data-file-path=\"www.docs-/guide.md\" data-file-line=\"3\">www.docs-/guide.md:3</a></p>\n",
    );
}

#[test]
fn chat_leaves_web_urls_split_by_inline_markup_unlinked() {
    for source in [
        "See https://github.com/o/r/blob/main/pkg/__init__.py now",
        "https://x.org/search?q=a*b*",
        "www.x.org/a.`b`",
        "https://x.org/a[b](c)",
        "https://x.org/a![b](c)",
    ] {
        let rendered = render_chat_bounded(source, 4096).unwrap();
        assert!(!rendered.contains("target="), "{source}: {rendered}");
    }
    // Markup after whitespace or after the URL's emphasis leaves the URL whole.
    assert_eq!(
        render_chat_bounded("https://x.org/a *b* and *see https://x.org/c*", 4096).unwrap(),
        format!(
            "<p>{} <em>b</em> and <em>see {}</em></p>\n",
            web_link("https://x.org/a", "https://x.org/a"),
            web_link("https://x.org/c", "https://x.org/c")
        )
    );
}

#[test]
fn chat_keeps_split_url_suffixes_unlinked_across_formatting() {
    for (source, expected) in [
        (
            "**https://example**.**org**/guide.md",
            "<p><strong>https://example</strong>.<strong>org</strong>/guide.md</p>\n",
        ),
        (
            "~~**https://example**.~~**org**/guide.md",
            "<p><del><strong>https://example</strong>.</del><strong>org</strong>/guide.md</p>\n",
        ),
        (
            "**https://example.org/api**/v2",
            "<p><strong>https://example.org/api</strong>/v2</p>\n",
        ),
        (
            "~~**https://example.org/api**~~/v2.md",
            "<p><del><strong>https://example.org/api</strong></del>/v2.md</p>\n",
        ),
        (
            "**https://example.org/wiki/Foo_(bar**).",
            "<p><strong>https://example.org/wiki/Foo_(bar</strong>).</p>\n",
        ),
        (
            "https://example.org/*api*/docs/readme.md",
            "<p>https://example.org/<em>api</em>/docs/readme.md</p>\n",
        ),
        (
            "**https://example.org/api**`/v2.md`",
            "<p><strong>https://example.org/api</strong><code>/v2.md</code></p>\n",
        ),
        (
            "`https://example.org/api`/v2.md",
            "<p><code>https://example.org/api</code>/v2.md</p>\n",
        ),
        (
            "https://example.org/[release](/help)/v2.md",
            "<p>https://example.org/<a href=\"/help\" rel=\"noopener noreferrer\" title=\"\">release</a>/v2.md</p>\n",
        ),
    ] {
        assert_eq!(render_chat_bounded(source, 4096).as_deref(), Some(expected), "{source}");
    }
}

#[test]
fn chat_links_complete_urls_inside_or_after_formatting() {
    let url = "https://example.org/api";
    let link = web_link(url, url);
    assert_eq!(
        render_chat_bounded("**https://example.org/api**. Next", 4096).unwrap(),
        format!("<p><strong>{link}</strong>. Next</p>\n"),
    );
    assert_eq!(
        render_chat_bounded("**https://example.org/api**", 4096).unwrap(),
        format!("<p><strong>{link}</strong></p>\n"),
    );
    assert_eq!(
        render_chat_bounded("(~~*https://example.org/api*~~).", 4096).unwrap(),
        format!("<p>(<del><em>{link}</em></del>).</p>\n"),
    );
    assert_eq!(
        render_chat_bounded(
            "**https://example**.**org**/guide.md https://example.org/api docs/readme.md\n\n\
             **https://example.org/api**`/v2.md`\n\nhttps://example.org/api",
            4096,
        )
        .unwrap(),
        format!(
            "<p><strong>https://example</strong>.<strong>org</strong>/guide.md {link} <a href=\"#\" data-file-path=\"docs/readme.md\">docs/readme.md</a></p>\n\
             <p><strong>{url}</strong><code>/v2.md</code></p>\n<p>{link}</p>\n",
        ),
    );
}

#[test]
fn chat_opens_absolute_markdown_links_in_new_tabs() {
    let source = "[web](https://x.org \"Title\") <https://x.org/auto> [help](/help) \
                  [https://x.org/inner](https://x.org/outer)";
    let rendered = render_chat_bounded(source, 4096).unwrap();
    assert!(rendered.contains(
        r#"<a href="https://x.org" target="_blank" rel="noopener noreferrer" title="Title">web</a>"#
    ));
    assert!(rendered.contains(
        r#"<a href="https://x.org/auto" target="_blank" rel="noopener noreferrer" title="">"#
    ));
    assert!(rendered.contains(r#"<a href="/help" rel="noopener noreferrer" title="">help</a>"#));
    assert!(rendered.contains(
        r#"<a href="https://x.org/outer" target="_blank" rel="noopener noreferrer" title="">https://x.org/inner</a>"#
    ));
    assert_eq!(rendered.matches("<a ").count(), 4, "{rendered}");
    // The general renderer keeps same-window links and does not autolink.
    let safe = render_safe(&format!("{source} https://x.org/bare"));
    assert!(!safe.contains("target="), "{safe}");
    assert!(!safe.contains("href=\"https://x.org/bare\""), "{safe}");
}

#[test]
fn chat_links_complete_file_paths_across_text_events() {
    let rendered =
        render_chat_bounded(r"See docs/guide.md&#46;bak and docs/other.md\#draft.", 4096).unwrap();
    assert_eq!(
        rendered,
        "<p>See <a href=\"#\" data-file-path=\"docs/guide.md.bak\">docs/guide.md.bak</a> \
         and <a href=\"#\" data-file-path=\"docs/other.md#draft\">docs/other.md#draft</a>.</p>\n"
    );
}

#[test]
fn chat_requires_path_evidence_in_inline_code() {
    let rendered = render_chat_bounded(
        "`console.log`, `1.5`, `true/false`, `127.0.0.1:8080`, `docs/guide.md`, `./Makefile`, \
         `../README`, `/tmp/report`, `guide.md:3`, `file:///tmp/notes.txt`",
        4096,
    )
    .unwrap();
    assert!(rendered.contains(
        "<code>console.log</code>, <code>1.5</code>, <code>true/false</code>, \
         <code>127.0.0.1:8080</code>,"
    ));
    for path in [
        "docs/guide.md",
        "./Makefile",
        "../README",
        "/tmp/report",
        "guide.md",
        "/tmp/notes.txt",
    ] {
        assert!(
            rendered.contains(&format!(r#"data-file-path="{path}""#)),
            "{rendered}"
        );
    }
    assert_eq!(rendered.matches("data-file-path=").count(), 6, "{rendered}");
}

#[test]
fn safe_markdown_renders_tables_with_csp_safe_alignment_classes() {
    let source = "\
| Default | Left | Center | Right |
| --- | :--- | :---: | ---: |
| **bold** | `code` | ~~old~~ | 42 |
| [ok](https://example.org) | a \\| b | *em* | |
";
    let rendered = render_safe(source);
    assert!(!rendered.contains("style="), "{rendered}");
    assert!(
        rendered.starts_with("<div class=\"table-wrap\"><table>\n"),
        "{rendered}"
    );
    assert!(rendered.ends_with("</table></div>\n"), "{rendered}");
    assert!(
        rendered.contains(
            "<thead><tr>\
             <th scope=\"col\">Default</th>\
             <th scope=\"col\" class=\"align-left\">Left</th>\
             <th scope=\"col\" class=\"align-center\">Center</th>\
             <th scope=\"col\" class=\"align-right\">Right</th>\
             </tr></thead>\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "<tbody>\n\
             <tr>\
             <td><strong>bold</strong></td>\
             <td class=\"align-left\"><code>code</code></td>\
             <td class=\"align-center\"><del>old</del></td>\
             <td class=\"align-right\">42</td>\
             </tr>\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "<tr>\
             <td><a href=\"https://example.org\" rel=\"noopener noreferrer\" title=\"\">ok</a></td>\
             <td class=\"align-left\">a | b</td>\
             <td class=\"align-center\"><em>em</em></td>\
             <td class=\"align-right\"></td>\
             </tr>\n\
             </tbody>\n"
        ),
        "{rendered}"
    );
}

#[test]
fn safe_markdown_header_only_table_omits_empty_tbody() {
    let rendered = render_safe("| A | B |\n| --- | ---: |\n");
    assert!(rendered.contains("<thead><tr><th scope=\"col\">A</th><th scope=\"col\" class=\"align-right\">B</th></tr></thead>"));
    assert!(!rendered.contains("<tbody>"), "{rendered}");
    assert!(!rendered.contains("style="), "{rendered}");
}

#[test]
fn safe_markdown_sanitizes_hostile_content_inside_table_cells() {
    let source = "\
| Col 1 | Col 2 | Col 3 |
| --- | --- | --- |
| <script>alert(1)</script> | [bad](javascript:alert(1)) | ![*alt* <x>](https://example.org/img.png) |
| </td><script>x</script> | <img src=x onerror=alert(1)> | ok |
";
    let rendered = render_safe(source);
    assert!(!rendered.contains("<script>"), "{rendered}");
    assert!(!rendered.contains("<img"), "{rendered}");
    assert!(!rendered.contains("href="), "{rendered}");
    assert!(!rendered.contains("style="), "{rendered}");
    assert!(
        rendered.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{rendered}"
    );
    assert!(
        rendered.contains("&lt;/td&gt;&lt;script&gt;x&lt;/script&gt;"),
        "{rendered}"
    );
    assert!(rendered.contains("<td>bad</td>"), "{rendered}");
    assert!(rendered.contains("<td>alt &lt;x&gt;</td>"), "{rendered}");
}

#[test]
fn safe_markdown_renders_tables_nested_in_blockquotes_and_lists() {
    let source = "\
> | Q | A |
> | --- | ---: |
> | 1 | 2 |

- | K | V |
  | :--- | --- |
  | x | y |
";
    let rendered = render_safe(source);
    assert!(
        rendered.contains("<blockquote>\n<div class=\"table-wrap\"><table>\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("<li><div class=\"table-wrap\"><table>\n"),
        "{rendered}"
    );
    assert!(!rendered.contains("style="), "{rendered}");
}

fn wide_table_block(cols: usize, rows: usize) -> String {
    let mut table = String::new();
    for _ in 0..cols {
        table.push_str("|a");
    }
    table.push_str("|\n");
    for _ in 0..cols {
        table.push_str("|:-");
    }
    table.push_str("|\n");
    for _ in 0..rows {
        table.push_str("x\n");
    }
    table
}

#[test]
fn render_safe_bounded_enforces_exact_limit_and_rejects_table_amplification() {
    let simple = "| A | B |\n| --- | ---: |\n| 1 | 2 |\n# After\n";
    let expected = render_safe(simple);
    assert_eq!(
        render_safe_bounded(simple, expected.len()),
        Some(expected.clone())
    );
    assert_eq!(render_safe_bounded(simple, expected.len() - 1), None);

    // Non-table expansion (`<` -> `&lt;`) stops at the byte budget.
    assert_eq!(render_safe_bounded(&"<".repeat(200), 256), None);

    // Single ~3.6 KiB wide table expands past 4 MiB (~7.3 MiB of aligned cells).
    let one_table = wide_table_block(512, 512);
    assert!(one_table.len() < 4096, "len = {}", one_table.len());
    assert_eq!(render_safe_bounded(&one_table, 4 * 1024 * 1024), None);

    // Multi-table < 1 MiB bomb (including an HTML comment + code-fence decoy)
    // is rejected before pulldown-cmark's first-pass table auto-completion.
    let mut bomb = String::from("<!--\n```\n-->\n");
    for _ in 0..200 {
        bomb.push_str(&one_table);
        bomb.push('\n');
    }
    assert!(bomb.len() < 1024 * 1024, "len = {}", bomb.len());
    assert_eq!(render_safe_bounded(&bomb, 4 * 1024 * 1024), None);
}

#[test]
fn render_safe_bounded_allows_non_table_delimiter_lines() {
    // Delimiter line not preceded by a piped header line is ordinary prose, not a table.
    let mut source = String::from("plain text without pipes\n");
    for _ in 0..512 {
        source.push_str("|:-");
    }
    source.push_str("|\n");
    for _ in 0..600 {
        source.push_str("x\n");
    }
    let rendered = render_safe_bounded(&source, 4 * 1024 * 1024)
        .expect("non-table prose should stay within budget");
    assert!(!rendered.contains("<table>"), "{rendered}");
}

#[test]
fn render_safe_bounded_handles_bare_cr_line_endings() {
    let small_cr = "| A | B |\r| --- | ---: |\r| 1 | 2 |\r";
    let rendered = render_safe_bounded(small_cr, 4096).expect("small CR table fits in budget");
    assert!(
        rendered.contains("<td class=\"align-right\">2</td>"),
        "{rendered}"
    );

    let one_cr_table = wide_table_block(512, 512).replace('\n', "\r");
    assert!(!table_html_within_budget(&one_cr_table, 4 * 1024 * 1024));
    assert_eq!(render_safe_bounded(&one_cr_table, 4 * 1024 * 1024), None);

    let mut cr_bomb = String::new();
    for _ in 0..200 {
        cr_bomb.push_str(&one_cr_table);
        cr_bomb.push('\r');
    }
    assert!(cr_bomb.len() < 1024 * 1024, "len = {}", cr_bomb.len());
    assert!(!table_html_within_budget(&cr_bomb, 4 * 1024 * 1024));
    assert_eq!(render_safe_bounded(&cr_bomb, 4 * 1024 * 1024), None);
}

#[test]
fn render_safe_bounded_respects_fenced_code_and_block_boundaries() {
    // Fenced code containing a wide table-shaped example must not be charged as
    // rendered table cells; content that fits a 2 KiB budget must still render.
    let mut fenced = String::from("```markdown\n");
    fenced.push_str(&wide_table_block(200, 120));
    fenced.push_str("```\n");
    let expected_fenced = render_safe(&fenced);
    assert!(
        expected_fenced.len() < 2048,
        "fenced HTML len = {}",
        expected_fenced.len()
    );
    assert_eq!(
        render_safe_bounded(&fenced, 2048),
        Some(expected_fenced.clone())
    );
    assert!(!expected_fenced.contains("<table>"), "{expected_fenced}");

    // Tilde-fenced and indented code blocks also never count as tables.
    let tilde_fenced = format!("~~~\n{}~~~\n", wide_table_block(200, 120));
    let expected_tilde = render_safe(&tilde_fenced);
    assert!(expected_tilde.len() < 2048);
    assert_eq!(
        render_safe_bounded(&tilde_fenced, 2048),
        Some(expected_tilde)
    );

    let indented: String = wide_table_block(200, 120)
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect();
    let expected_indented = render_safe(&indented);
    assert!(expected_indented.len() < 4096);
    assert_eq!(
        render_safe_bounded(&indented, 4096),
        Some(expected_indented)
    );

    // Real tables interrupted without a blank line by another block must stop
    // charging rows at the block boundary.
    let small_table = format!("{}|\n{}|\n", "|a".repeat(25), "|:-".repeat(25));
    let tail_lines = "x\n".repeat(150);
    for (label, separator, closing) in [
        ("atx_heading", "# After\n", ""),
        ("code_fence", "```\n", "```\n"),
        ("thematic_break", "---\n", ""),
        ("blockquote", "> quote\n", ""),
        ("unordered_list", "- item\n", ""),
        ("ordered_list", "2. item\n", ""),
        ("html_block", "<div>\n", "</div>\n"),
    ] {
        let source = format!("{small_table}{separator}{tail_lines}{closing}");
        let expected = render_safe(&source);
        assert!(
            expected.len() < 2048,
            "{label}: expected HTML len = {}",
            expected.len()
        );
        assert_eq!(
            render_safe_bounded(&source, 2048),
            Some(expected),
            "{label} should fit within 2 KiB budget"
        );
    }

    // Blockquote table ended by lazy drop of `>` must not charge following lines.
    let quoted_table = format!("> {}|\n> {}|\n", "|a".repeat(25), "|:-".repeat(25));
    let lazy_source = format!("{quoted_table}{tail_lines}");
    let expected_lazy = render_safe(&lazy_source);
    assert!(
        expected_lazy.len() < 2048,
        "lazy HTML len = {}",
        expected_lazy.len()
    );
    assert_eq!(render_safe_bounded(&lazy_source, 2048), Some(expected_lazy));
}

#[test]
fn render_safe_bounded_still_rejects_smuggled_table_bombs() {
    let one_table = wide_table_block(512, 512);

    // Unclosed code fences inside blockquotes or lists end with their container,
    // so a table bomb immediately after them is a real table and must be rejected.
    for prefix in ["> ```\n", "- ```\n", "<!--\n```\n-->\n", "```foo`bar\n"] {
        let mut bomb = String::from(prefix);
        for _ in 0..200 {
            bomb.push_str(&one_table);
            bomb.push('\n');
        }
        assert!(bomb.len() < 1024 * 1024);
        assert!(
            !table_html_within_budget(&bomb, 4 * 1024 * 1024),
            "prefix {prefix:?} must not hide a table bomb"
        );
        assert_eq!(render_safe_bounded(&bomb, 4 * 1024 * 1024), None);
    }

    // Table bomb inside a tight list item must be caught.
    let tight_item_table: String = one_table
        .lines()
        .enumerate()
        .map(|(i, line)| {
            if i == 0 {
                format!("- {line}\n")
            } else {
                format!("  {line}\n")
            }
        })
        .collect();
    assert!(!table_html_within_budget(
        &tight_item_table,
        4 * 1024 * 1024
    ));
    assert_eq!(
        render_safe_bounded(&tight_item_table, 4 * 1024 * 1024),
        None
    );

    // `===` after a table stays a table row (becomes setext H1 without ENABLE_TABLES),
    // so a table bomb terminated by `===` must still be rejected.
    let setext_bomb = format!("{one_table}===\n");
    assert!(!table_html_within_budget(&setext_bomb, 4 * 1024 * 1024));
    assert_eq!(render_safe_bounded(&setext_bomb, 4 * 1024 * 1024), None);

    // Four-space indented `2. x` lines do not start a list and stay table rows.
    let mut indented_rows_bomb = format!("{}|\n{}|\n", "|a".repeat(512), "|:-".repeat(512));
    for _ in 0..512 {
        indented_rows_bomb.push_str("    2. x\n");
    }
    assert!(!table_html_within_budget(
        &indented_rows_bomb,
        4 * 1024 * 1024
    ));
    assert_eq!(
        render_safe_bounded(&indented_rows_bomb, 4 * 1024 * 1024),
        None
    );
}
