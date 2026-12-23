//! HTML for untrusted Markdown. Raw markup is text; images never fetch resources.
use std::{borrow::Cow, collections::VecDeque, fmt, iter::Peekable, net::Ipv6Addr};

use percent_encoding::percent_decode_str;
use pulldown_cmark::{
    html, Alignment, CowStr, Event, Options, Parser, Tag, TagEnd, TextMergeStream,
};

/// Conservative browser URL policy. Entity-looking input, controls, whitespace,
/// backslashes and authority-relative URLs are refused rather than normalized twice.
pub fn safe_link(url: &str) -> bool {
    if url.is_empty()
        || url.starts_with("//")
        || url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return false;
    }
    let head = url.split(['/', '?', '#']).next().unwrap_or_default();
    if head.contains('&') {
        return false;
    }
    match head.split_once(':') {
        Some((scheme, _)) => matches!(
            scheme.to_ascii_lowercase().as_str(),
            "http" | "https" | "mailto"
        ),
        None => true,
    }
}

/// What separates the two lines of a range such as `a.rs:12-20`.
const LINE_RANGE: [char; 2] = ['-', '–'];

fn without_file_location(mut path: &str) -> &str {
    // Agents commonly append :line, :line:column or :line-line to a source path.
    for _ in 0..2 {
        if let Some((before, suffix)) = path.rsplit_once(':')
            && suffix.split(LINE_RANGE).take(3).count() <= 2
            && suffix.split(LINE_RANGE).all(line_number)
        {
            path = before;
        }
    }
    path
}

fn line_number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn line_fragment(value: &str) -> bool {
    let Some(lines) = value.strip_prefix('L') else {
        return false;
    };
    if let Some((start, end)) = lines.split_once('-') {
        line_number(start) && line_number(end.strip_prefix('L').unwrap_or(end))
    } else {
        line_number(lines)
    }
}

fn chat_file_path(reference: &str, destination: bool) -> Option<CowStr<'_>> {
    let file_url = reference
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"));
    let (before_fragment, fragment) = if destination || file_url {
        reference.split_once('#')
    } else {
        // A filename mentioned in text or code can itself contain a hash.
        reference.rsplit_once('#')
    }
    .unwrap_or((reference, ""));
    let has_line_fragment = line_fragment(fragment);
    let reference = if destination || file_url {
        if file_url {
            let local = before_fragment.get(7..)?;
            let local = local.strip_prefix("localhost").unwrap_or(local);
            if !local.starts_with('/') {
                return None;
            }
            local
        } else {
            before_fragment
        }
    } else if has_line_fragment {
        before_fragment
    } else {
        reference
    };
    let path = without_file_location(reference);
    // Ordinary Markdown destinations may be same-origin browser links.
    if destination && !file_url && !has_line_fragment && (path == reference || !fragment.is_empty())
    {
        return None;
    }
    if path.is_empty()
        || path.starts_with("//")
        || path.ends_with('/')
        || path.contains(['?', '\\'])
        || path.split('/').next()?.contains(':')
        || (path != reference && !path.contains(['/', '.']))
        // A stripped suffix after a numeric host such as `127.0.0.1:8080` is a port.
        || (path != reference && !path.contains('/') && path.split('.').all(line_number))
    {
        return None;
    }
    let path = if destination || file_url {
        percent_decode_str(path).decode_utf8().ok()?
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    let basename = path.rsplit('/').next()?;
    if path.len() > 4096
        || path.chars().any(char::is_control)
        || matches!(basename, "" | "." | "..")
        || (!destination && path.chars().any(char::is_whitespace))
        || (!destination && !path.contains('/') && !basename.contains('.'))
    {
        return None;
    }
    Some(path.into())
}

fn chat_inline_file_path(text: &str) -> Option<CowStr<'_>> {
    let path = chat_file_path(text, false)?;
    // The parser strips explicit locations and local file URL prefixes. Without
    // either, require path syntax that distinguishes filenames from code tokens.
    if &*path != text
        || path.starts_with('/')
        || path.starts_with("./")
        || path.starts_with("../")
        || path
            .rsplit_once('/')
            .is_some_and(|(_, name)| name.contains('.'))
    {
        Some(path)
    } else {
        None
    }
}

/// Open an anchor that previews the local file at `path`, at the line that `reference` cites.
fn push_file_link(output: &mut String, path: &str, reference: &str) {
    output.push_str("<a href=\"#\" data-file-path=\"");
    escape(output, path);
    if let Some(line) = cited_line(reference) {
        output.push_str("\" data-file-line=\"");
        escape(output, line);
    }
    output.push_str("\">");
}

/// The first line that a file reference cites, as in `a.rs:12:3`, `a.rs:12-20` or
/// `a.rs#L12-L20`.
fn cited_line(reference: &str) -> Option<&str> {
    let (_, fragment) = reference.rsplit_once('#').unwrap_or_default();
    let line = if line_fragment(fragment) {
        fragment.strip_prefix('L')?.split('-').next()?
    } else {
        let location = reference.strip_prefix(without_file_location(reference))?;
        let lines = location.strip_prefix(':')?.split(':').next()?;
        lines.split(LINE_RANGE).next()?
    };
    (line_number(line) && line.len() <= 7).then_some(line)
}

/// Whether a link destination is an absolute web URL, which chat opens in a new tab.
fn absolute_web_url(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

/// Open an anchor for a link that `safe_link` accepted. Chat sends absolute web
/// URLs to a new tab so following one never replaces the app.
fn push_link_open(output: &mut String, href: &str, title: Option<&str>, new_tab: bool) {
    output.push_str("<a href=\"");
    escape(output, href);
    output.push('"');
    if new_tab {
        output.push_str(" target=\"_blank\"");
    }
    output.push_str(" rel=\"noopener noreferrer\"");
    if let Some(title) = title {
        output.push_str(" title=\"");
        escape(output, title);
        output.push('"');
    }
    output.push('>');
}

const CHAT_TOKEN_OPENERS: [char; 5] = ['(', '[', '{', '"', '\''];

fn chat_url_end(text: &str, previous: &str) -> usize {
    let mut end = text
        .find(|c: char| c.is_whitespace() || c == '<')
        .unwrap_or(text.len());
    // Counted once so trimming a long run of closers stays linear.
    let count = |c: char| previous.matches(c).count() + text[..end].matches(c).count();
    let mut brackets = [
        ('(', ')', count('('), count(')')),
        ('[', ']', count('['), count(']')),
        ('{', '}', count('{'), count('}')),
    ];
    // Trailing punctuation ends the sentence, not the URL. A closing bracket
    // belongs to the URL only while it balances one opened inside it, as in
    // `https://en.wikipedia.org/wiki/Foo_(bar)`.
    while let Some(last) = text[..end].chars().next_back() {
        let trim = match last {
            '?' | '!' | '.' | ',' | ':' | ';' | '*' | '_' | '~' | '\'' | '"' => true,
            _ => match brackets.iter_mut().find(|(_, close, _, _)| *close == last) {
                Some((_, _, opened, closed)) if *closed > *opened => {
                    *closed -= 1;
                    true
                },
                _ => false,
            },
        };
        if !trim {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

/// The punctuation-trimmed URL candidate and its recognized prefix.
fn chat_web_candidate(text: &str) -> Option<(&str, &'static str)> {
    let prefix = ["https://", "http://", "www."].into_iter().find(|prefix| {
        text.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    })?;
    Some((&text[..chat_url_end(text, "")], prefix))
}

fn valid_web_authority(authority: &str) -> bool {
    let port = if let Some(ipv6) = authority.strip_prefix('[') {
        let Some((address, after_bracket)) = ipv6.split_once(']') else {
            return false;
        };
        if address.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        if after_bracket.is_empty() {
            return true;
        }
        let Some(port) = after_bracket.strip_prefix(':') else {
            return false;
        };
        Some(port)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        // Normalize only for validation. Keep the original spelling in the href and label.
        let host = if host.is_ascii() {
            Cow::Borrowed(host)
        } else if let Ok(domain) = idna::domain_to_ascii(host) {
            Cow::Owned(domain)
        } else {
            return false;
        };
        let host = host.strip_suffix('.').unwrap_or(&host);
        if !host.split('.').all(|label| {
            label.starts_with(char::is_alphanumeric)
                && label.ends_with(char::is_alphanumeric)
                && label.chars().all(|c| c.is_alphanumeric() || c == '-')
        }) {
            return false;
        }
        port
    };
    port.is_none_or(|port| line_number(port) && port.parse::<u16>().is_ok())
}

fn chat_web_href(url: &str, prefix: &str) -> Option<String> {
    let after_prefix = url.get(prefix.len()..)?;
    let www = prefix == "www.";
    if www && !after_prefix.starts_with(char::is_alphanumeric) {
        return None;
    }
    let authority = if www { url } else { after_prefix };
    let authority = authority.split(['/', '?', '#']).next()?;
    if !valid_web_authority(authority) {
        return None;
    }
    let href = if www {
        format!("https://{url}")
    } else {
        url.to_owned()
    };
    safe_link(&href).then_some(href)
}

fn linked_chat_text(
    text: &str,
    skip_first_word: bool,
    word_continues: bool,
    split_web_word: &mut bool,
) -> Option<String> {
    let mut output = String::new();
    let mut offset = 0;
    let mut written = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let word_start = offset;
        offset += word.len();
        if skip_first_word && word_start == 0 {
            continue;
        }
        let trimmed = word.trim_start_matches(CHAT_TOKEN_OPENERS);
        let start = offset - trimmed.len();
        if let Some((url, prefix)) = chat_web_candidate(trimmed) {
            if word_continues && offset == text.len() && !word.ends_with(char::is_whitespace) {
                *split_web_word = true;
                continue;
            }
            if url.ends_with('…') {
                continue;
            }
            if let Some(href) = chat_web_href(url, prefix) {
                escape(&mut output, &text[written..start]);
                push_link_open(&mut output, &href, None, true);
                escape(&mut output, url);
                output.push_str("</a>");
                written = start + url.len();
                continue;
            }
        }
        let token = trimmed.trim_end_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    ')' | ']' | '}' | '"' | '\'' | '.' | ',' | ';' | '!' | '?' | ':'
                )
        });
        if token.contains('/')
            && (token.starts_with(['/', '.']) || token.rsplit('/').next()?.contains('.'))
            && let Some(path) = chat_file_path(token, false)
        {
            escape(&mut output, &text[written..start]);
            push_file_link(&mut output, &path, token);
            escape(&mut output, token);
            output.push_str("</a>");
            written = start + token.len();
        }
    }
    if output.is_empty() {
        return None;
    }
    escape(&mut output, &text[written..]);
    Some(output)
}

struct TableState {
    alignments: Vec<Alignment>,
    in_head: bool,
    in_body: bool,
    col: usize,
}

fn table_cell_open(is_head: bool, alignment: Alignment) -> &'static str {
    match (is_head, alignment) {
        (true, Alignment::None) => "<th scope=\"col\">",
        (true, Alignment::Left) => "<th scope=\"col\" class=\"align-left\">",
        (true, Alignment::Center) => "<th scope=\"col\" class=\"align-center\">",
        (true, Alignment::Right) => "<th scope=\"col\" class=\"align-right\">",
        (false, Alignment::None) => "<td>",
        (false, Alignment::Left) => "<td class=\"align-left\">",
        (false, Alignment::Center) => "<td class=\"align-center\">",
        (false, Alignment::Right) => "<td class=\"align-right\">",
    }
}

/// Extra slack on the pre-parse table HTML lower bound so exact-budget callers
/// cannot trip on non-table lines that interrupt a table without a blank line,
/// while still capping `pulldown-cmark`'s eager first-pass tree allocation.
const TABLE_PRECHECK_SLACK_BYTES: usize = 64 * 1024;
const MARKDOWN_OPTIONS: Options = Options::ENABLE_STRIKETHROUGH.union(Options::ENABLE_TABLES);

fn min_cell_bytes(alignment: Alignment) -> usize {
    match alignment {
        Alignment::None => "<td></td>".len(),
        Alignment::Left => "<td class=\"align-left\"></td>".len(),
        Alignment::Center => "<td class=\"align-center\"></td>".len(),
        Alignment::Right => "<td class=\"align-right\"></td>".len(),
    }
}

fn strip_table_containers_with_depth(mut line: &[u8]) -> (usize, usize, &[u8]) {
    let mut quote_depth = 0usize;
    let mut spaces = 0usize;
    while let Some(&first) = line.first() {
        match first {
            b' ' => {
                spaces = spaces.saturating_add(1);
                line = &line[1..];
            },
            b'\t' => {
                spaces = spaces.saturating_add(4);
                line = &line[1..];
            },
            b'>' => {
                quote_depth = quote_depth.saturating_add(1);
                spaces = 0;
                line = &line[1..];
            },
            _ => break,
        }
    }
    (quote_depth, spaces, line)
}

fn starts_ordered_list_item(spaces: usize, content: &[u8]) -> bool {
    if spaces > 3 {
        return false;
    }
    let digits = content.iter().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=9).contains(&digits) {
        return false;
    }
    matches!(content.get(digits), Some(b'.' | b')'))
        && matches!(content.get(digits + 1), None | Some(b' ' | b'\t'))
}

fn is_thematic_break(spaces: usize, content: &[u8]) -> bool {
    if spaces > 3 {
        return false;
    }
    let Some(&marker) = content.first() else {
        return false;
    };
    if !matches!(marker, b'-' | b'*' | b'_') {
        return false;
    }
    let mut count = 0usize;
    for &byte in content {
        if byte == marker {
            count += 1;
        } else if !matches!(byte, b' ' | b'\t') {
            return false;
        }
    }
    count >= 3
}

/// Mirror `pulldown-cmark`'s `scan_table_head` grammar to count columns and the
/// minimum HTML bytes each row of the table must emit (`<tr></tr>\n` plus empty
/// cells with the column's alignment class).
fn scan_table_delimiter(line: &[u8]) -> Option<(usize, usize)> {
    let mut bytes = line;
    let mut cols = 0usize;
    let mut min_row_bytes = "<tr></tr>\n".len();
    let mut active_col = Alignment::None;
    let mut start_col = true;
    let mut found_pipe = false;
    let mut found_hyphen = false;
    let mut found_hyphen_in_col = false;
    if bytes.first() == Some(&b'|') {
        bytes = &bytes[1..];
        found_pipe = true;
    }
    for &byte in bytes {
        match byte {
            b' ' => {},
            b':' => {
                active_col = match (start_col, active_col) {
                    (true, Alignment::None) => Alignment::Left,
                    (false, Alignment::Left) => Alignment::Center,
                    (false, Alignment::None) => Alignment::Right,
                    _ => active_col,
                };
                start_col = false;
            },
            b'-' => {
                start_col = false;
                found_hyphen = true;
                found_hyphen_in_col = true;
            },
            b'|' => {
                if !found_hyphen_in_col {
                    return None;
                }
                start_col = true;
                found_pipe = true;
                cols = cols.saturating_add(1);
                min_row_bytes = min_row_bytes.saturating_add(min_cell_bytes(active_col));
                active_col = Alignment::None;
                found_hyphen_in_col = false;
            },
            _ => return None,
        }
    }
    if !start_col {
        cols = cols.saturating_add(1);
        min_row_bytes = min_row_bytes.saturating_add(min_cell_bytes(active_col));
    }
    if !found_pipe || !found_hyphen || cols == 0 {
        return None;
    }
    Some((cols, min_row_bytes))
}

/// Split bytes on all CommonMark line endings (`\r\n`, `\n`, and bare `\r`),
/// matching `pulldown-cmark`'s `scan_eol`.
fn commonmark_lines(mut bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if bytes.is_empty() {
            return None;
        }
        match bytes.iter().position(|&b| b == b'\n' || b == b'\r') {
            Some(i) => {
                let line = &bytes[..i];
                let eol = if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                bytes = &bytes[i + eol..];
                Some(line)
            },
            None => {
                let line = bytes;
                bytes = &[];
                Some(line)
            },
        }
    })
}

fn scan_block_tables(
    block: &[u8],
    respect_in_block_interrupts: bool,
    estimated_bytes: &mut usize,
    budget: usize,
) -> bool {
    let mut active_row_bytes = 0usize;
    let mut table_quote_depth = 0usize;
    let mut prev_pipes = 0usize;
    for line in commonmark_lines(block) {
        let (quote_depth, spaces, content) = strip_table_containers_with_depth(line);
        if content.is_empty() {
            active_row_bytes = 0;
            prev_pipes = 0;
            continue;
        }
        if respect_in_block_interrupts && active_row_bytes > 0 {
            if is_thematic_break(spaces, content) {
                active_row_bytes = 0;
                prev_pipes = 0;
                continue;
            }
            if quote_depth < table_quote_depth || starts_ordered_list_item(spaces, content) {
                active_row_bytes = 0;
                prev_pipes = content.iter().filter(|&&b| b == b'|').count();
                continue;
            }
        }
        if let Some((cols, min_row_bytes)) = scan_table_delimiter(content)
            && prev_pipes > 0
            && prev_pipes.saturating_add(1) >= cols
        {
            active_row_bytes = active_row_bytes.max(min_row_bytes);
            table_quote_depth = quote_depth;
            *estimated_bytes = estimated_bytes.saturating_add(active_row_bytes);
            if *estimated_bytes > budget {
                return false;
            }
        } else if active_row_bytes > 0 {
            *estimated_bytes = estimated_bytes.saturating_add(active_row_bytes);
            if *estimated_bytes > budget {
                return false;
            }
        }
        prev_pipes = content.iter().filter(|&&b| b == b'|').count();
    }
    true
}

/// Block-aware fallback used when the fast line scan sees a table-shaped region
/// that would exceed the budget. Parses CommonMark blocks with tables disabled
/// (no table-cell auto-completion allocation) so fenced/indented code blocks,
/// HTML blocks, headings, thematic breaks, blockquotes, and list items never
/// masquerade as table rows, while still catching real tables inside paragraphs,
/// setext-like headings (`===` after a table), and tight list items.
fn block_aware_table_html_within_budget(source: &str, budget: usize) -> bool {
    let bytes = source.as_bytes();
    let mut estimated_bytes = 0usize;
    let mut skip_depth = 0usize;
    let mut leaf_block_depth = 0usize;
    let mut tight_span: Option<(usize, usize)> = None;

    let flush_tight = |span: &mut Option<(usize, usize)>, est: &mut usize| -> bool {
        if let Some((start, end)) = span.take() {
            return scan_block_tables(&bytes[start..end], true, est, budget);
        }
        true
    };

    for (event, range) in Parser::new_ext(source, Options::empty()).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) => {
                if !flush_tight(&mut tight_span, &mut estimated_bytes) {
                    return false;
                }
                skip_depth += 1;
            },
            Event::End(TagEnd::CodeBlock | TagEnd::HtmlBlock) => {
                skip_depth = skip_depth.saturating_sub(1);
            },
            Event::Start(Tag::Paragraph | Tag::Heading { .. }) if skip_depth == 0 => {
                if !flush_tight(&mut tight_span, &mut estimated_bytes) {
                    return false;
                }
                leaf_block_depth += 1;
                if !scan_block_tables(&bytes[range], true, &mut estimated_bytes, budget) {
                    return false;
                }
            },
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_)) if skip_depth == 0 => {
                leaf_block_depth = leaf_block_depth.saturating_sub(1);
            },
            Event::Start(Tag::BlockQuote(_) | Tag::List(_) | Tag::Item)
            | Event::End(TagEnd::BlockQuote(_) | TagEnd::List(_) | TagEnd::Item)
            | Event::Rule
                if skip_depth == 0 =>
            {
                if !flush_tight(&mut tight_span, &mut estimated_bytes) {
                    return false;
                }
            },
            _ if skip_depth == 0
                && leaf_block_depth == 0
                && range.start < range.end
                && range.end <= bytes.len() =>
            {
                tight_span = Some(match tight_span {
                    Some((start, end)) => (start.min(range.start), end.max(range.end)),
                    None => (range.start, range.end),
                });
            },
            _ => {},
        }
    }
    flush_tight(&mut tight_span, &mut estimated_bytes)
}

/// Conservative pre-parse check run before `Parser::new_ext(..., MARKDOWN_OPTIONS)`
/// so `pulldown-cmark`'s eager first-pass table auto-completion (up to `1 << 18`
/// empty cells *per table*) cannot allocate unbounded tree memory on crafted
/// multi-table inputs, while respecting CommonMark block boundaries so fenced
/// code examples and blocks following a table without a blank line still render.
fn table_html_within_budget(source: &str, max_bytes: usize) -> bool {
    let budget = max_bytes.saturating_add(TABLE_PRECHECK_SLACK_BYTES);
    let mut fast_estimated = 0usize;
    if scan_block_tables(source.as_bytes(), false, &mut fast_estimated, budget) {
        return true;
    }
    block_aware_table_html_within_budget(source, budget)
}

struct SafeEvents<I: Iterator> {
    inner: Peekable<I>,
    pending: VecDeque<I::Item>,
    image_depth: usize,
    links: Vec<bool>,
    tables: Vec<TableState>,
    chat: bool,
    code_block: bool,
    split_web_word: bool,
}

impl<I: Iterator> SafeEvents<I> {
    fn new(inner: I, chat: bool) -> Self {
        Self {
            inner: inner.peekable(),
            pending: VecDeque::new(),
            image_depth: 0,
            links: Vec::new(),
            tables: Vec::new(),
            chat,
            code_block: false,
            split_web_word: false,
        }
    }
}

fn chat_inline_format(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough
    )
}

fn chat_inline_tag(tag: TagEnd) -> bool {
    chat_inline_format(tag) || matches!(tag, TagEnd::Link | TagEnd::Image)
}

impl<'a, I: Iterator<Item = Event<'a>>> SafeEvents<I> {
    fn chat_word_continues(&mut self, previous: &str) -> bool {
        // Only closing tags and punctuation are queued for replay. None
        // can start another URL, so don't look ahead again while replaying.
        if !self.pending.is_empty() {
            return false;
        }
        let previous_word = previous
            .rsplit(char::is_whitespace)
            .next()
            .unwrap_or_default()
            .trim_start_matches(CHAT_TOKEN_OPENERS);
        loop {
            match self.inner.peek() {
                Some(Event::End(tag)) if chat_inline_format(*tag) => {},
                Some(Event::Text(text)) => {
                    if chat_url_end(text, previous_word) > 0 {
                        return true;
                    }
                    // A dot between formatted labels may be part of the host.
                    if text.contains(|c: char| c.is_whitespace() || c == '<') {
                        return false;
                    }
                },
                Some(Event::Start(tag)) => return chat_inline_tag(tag.to_end()),
                Some(Event::Code(_)) => return true,
                _ => return false,
            }
            self.pending.extend(self.inner.next());
        }
    }
}

impl<'a, I: Iterator<Item = Event<'a>>> Iterator for SafeEvents<I> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(event) = self.pending.pop_front().or_else(|| self.inner.next()) {
            let skip_first_word = self.split_web_word;
            if skip_first_word {
                // A split URL can span several inline events. Whitespace or
                // the end of the block lets subsequent links render normally.
                self.split_web_word = match &event {
                    Event::Text(text) | Event::Code(text) => !text.contains(char::is_whitespace),
                    Event::Start(tag) => chat_inline_tag(tag.to_end()),
                    Event::End(tag) => chat_inline_tag(*tag),
                    _ => false,
                };
            }
            if self.image_depth > 0 {
                match event {
                    Event::Start(Tag::Image { .. }) => self.image_depth += 1,
                    Event::End(TagEnd::Image) => self.image_depth -= 1,
                    Event::Text(text)
                    | Event::Code(text)
                    | Event::Html(text)
                    | Event::InlineHtml(text) => return Some(Event::Text(text)),
                    Event::SoftBreak | Event::HardBreak => {
                        return Some(Event::Text(" ".into()));
                    },
                    _ => {},
                }
                continue;
            }
            match event {
                Event::Html(text) | Event::InlineHtml(text) => return Some(Event::Text(text)),
                Event::Start(Tag::Image { .. }) => self.image_depth = 1,
                Event::Start(Tag::Link {
                    dest_url, title, ..
                }) => {
                    if self.chat
                        && let Some(path) = chat_file_path(&dest_url, true)
                    {
                        self.links.push(true);
                        let mut opening = String::new();
                        push_file_link(&mut opening, &path, &dest_url);
                        return Some(Event::InlineHtml(CowStr::from(opening)));
                    }
                    let safe = safe_link(&dest_url);
                    self.links.push(safe);
                    if safe {
                        let mut opening = String::new();
                        let new_tab = self.chat && absolute_web_url(&dest_url);
                        push_link_open(&mut opening, &dest_url, Some(&title), new_tab);
                        return Some(Event::InlineHtml(CowStr::from(opening)));
                    }
                },
                Event::End(TagEnd::Link) => {
                    if self.links.pop() == Some(true) {
                        return Some(Event::InlineHtml("</a>".into()));
                    }
                },
                Event::Start(Tag::CodeBlock(_)) => {
                    self.code_block = true;
                    return Some(event);
                },
                Event::End(TagEnd::CodeBlock) => {
                    self.code_block = false;
                    return Some(event);
                },
                Event::Code(ref text) if self.chat && self.links.is_empty() => {
                    if skip_first_word {
                        return Some(event);
                    }
                    if let Some((url, prefix)) =
                        chat_web_candidate(text.trim_start_matches(CHAT_TOKEN_OPENERS))
                    {
                        if !text.contains(char::is_whitespace) && self.chat_word_continues(text) {
                            self.split_web_word = true;
                            return Some(event);
                        }
                        if url.ends_with('…') {
                            return Some(event);
                        }
                        if url.len() == text.len()
                            && let Some(href) = chat_web_href(url, prefix)
                        {
                            let mut output = String::new();
                            push_link_open(&mut output, &href, None, true);
                            output.push_str("<code>");
                            escape(&mut output, text);
                            output.push_str("</code></a>");
                            return Some(Event::InlineHtml(output.into()));
                        }
                    }
                    if let Some(path) = chat_inline_file_path(text) {
                        let mut output = String::new();
                        push_file_link(&mut output, &path, text);
                        output.push_str("<code>");
                        escape(&mut output, text);
                        output.push_str("</code></a>");
                        return Some(Event::InlineHtml(output.into()));
                    }
                    return Some(event);
                },
                Event::Text(ref text) if self.chat && self.links.is_empty() && !self.code_block => {
                    let word_continues =
                        !text.ends_with(char::is_whitespace) && self.chat_word_continues(text);
                    if let Some(output) = linked_chat_text(
                        text,
                        skip_first_word,
                        word_continues,
                        &mut self.split_web_word,
                    ) {
                        return Some(Event::InlineHtml(output.into()));
                    }
                    return Some(event);
                },
                Event::Start(Tag::Table(alignments)) => {
                    self.tables.push(TableState {
                        alignments,
                        in_head: false,
                        in_body: false,
                        col: 0,
                    });
                    return Some(Event::Html("<div class=\"table-wrap\"><table>\n".into()));
                },
                Event::End(TagEnd::Table) => {
                    if let Some(table) = self.tables.pop() {
                        let closing = if table.in_body {
                            "</tbody>\n</table></div>\n"
                        } else {
                            "</table></div>\n"
                        };
                        return Some(Event::Html(closing.into()));
                    }
                },
                Event::Start(Tag::TableHead) => {
                    if let Some(table) = self.tables.last_mut() {
                        table.in_head = true;
                        table.col = 0;
                    }
                    return Some(Event::Html("<thead><tr>".into()));
                },
                Event::End(TagEnd::TableHead) => {
                    if let Some(table) = self.tables.last_mut() {
                        table.in_head = false;
                    }
                    return Some(Event::Html("</tr></thead>\n".into()));
                },
                Event::Start(Tag::TableRow) => {
                    let opening = if let Some(table) = self.tables.last_mut() {
                        table.col = 0;
                        if !table.in_body {
                            table.in_body = true;
                            "<tbody>\n<tr>"
                        } else {
                            "<tr>"
                        }
                    } else {
                        "<tr>"
                    };
                    return Some(Event::Html(opening.into()));
                },
                Event::End(TagEnd::TableRow) => {
                    return Some(Event::Html("</tr>\n".into()));
                },
                Event::Start(Tag::TableCell) => {
                    let (is_head, alignment) =
                        self.tables
                            .last_mut()
                            .map_or((false, Alignment::None), |table| {
                                let alignment = table
                                    .alignments
                                    .get(table.col)
                                    .copied()
                                    .unwrap_or(Alignment::None);
                                table.col += 1;
                                (table.in_head, alignment)
                            });
                    return Some(Event::Html(table_cell_open(is_head, alignment).into()));
                },
                Event::End(TagEnd::TableCell) => {
                    let closing = if self.tables.last().is_some_and(|table| table.in_head) {
                        "</th>"
                    } else {
                        "</td>"
                    };
                    return Some(Event::Html(closing.into()));
                },
                other => return Some(other),
            }
        }
        None
    }
}

struct BoundedString {
    buf: String,
    limit: usize,
}

impl fmt::Write for BoundedString {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.buf.len().saturating_add(s.len()) > self.limit {
            return Err(fmt::Error);
        }
        self.buf.push_str(s);
        Ok(())
    }
}

/// Render CommonMark with GFM strikethrough and tables, without active raw HTML,
/// remote images, unsafe links, or inline `style` attributes.
/// Callers accepting untrusted input should prefer [`render_safe_bounded`].
pub fn render_safe(source: &str) -> String {
    let mut output = String::new();
    html::push_html(
        &mut output,
        SafeEvents::new(Parser::new_ext(source, MARKDOWN_OPTIONS), false),
    );
    output
}

/// Render CommonMark with GFM strikethrough and tables into at most `max_bytes`
/// of UTF-8 HTML, returning `None` if table expansion or streamed output would
/// exceed the budget.
pub fn render_safe_bounded(source: &str, max_bytes: usize) -> Option<String> {
    render_bounded(source, max_bytes, false)
}

/// Render agent chat with local file references marked for the web app.
pub fn render_chat_bounded(source: &str, max_bytes: usize) -> Option<String> {
    render_bounded(source, max_bytes, true)
}

fn render_bounded(source: &str, max_bytes: usize, chat: bool) -> Option<String> {
    if !table_html_within_budget(source, max_bytes) {
        return None;
    }
    let mut writer = BoundedString {
        buf: String::new(),
        limit: max_bytes,
    };
    let parser = Parser::new_ext(source, MARKDOWN_OPTIONS);
    if chat {
        html::write_html_fmt(
            &mut writer,
            SafeEvents::new(TextMergeStream::new(parser), true),
        )
    } else {
        html::write_html_fmt(&mut writer, SafeEvents::new(parser, false))
    }
    .ok()?;
    Some(writer.buf)
}
fn escape(output: &mut String, source: &str) {
    for c in source.chars() {
        match c {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#39;"),
            c => output.push(c),
        }
    }
}
#[cfg(test)]
#[path = "unit/html.rs"]
mod tests;
