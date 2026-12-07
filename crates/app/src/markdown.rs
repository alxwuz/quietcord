//! Discord markdown -> the CommonMark subset Slint's `StyledText` renders.
//!
//! Message text is untrusted input. This is a tokenizer, not a regex rewrite: every literal run is
//! backslash-escaped (CommonMark allows escaping any ASCII punctuation), and the only markup ever
//! emitted is `**`, `*`, `~~`, `` ` `` spans, `<u>`, hard breaks and `[url](url)` links for plain
//! http(s) URLs. A message containing `<font color=red>` therefore renders as literal text.
//! Masked links `[text](url)` are never made clickable (phishing); they show as `text (url)`.

/// What a mention refers to; the caller resolves ids to names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    User,
    Channel,
    Role,
}

const MAX_INPUT_CHARS: usize = 4000;
const MAX_DEPTH: u8 = 6;

pub fn render(content: &str, names: &dyn Fn(Kind, u64) -> Option<String>) -> String {
    let mut chars: Vec<char> = content.chars().take(MAX_INPUT_CHARS + 1).collect();
    let truncated = chars.len() > MAX_INPUT_CHARS;
    chars.truncate(MAX_INPUT_CHARS);
    let mut out = String::new();
    let mut i = 0;
    let mut first = true;
    // Split into text and fenced code blocks first: a block spans lines, so lines cannot be handled before this.
    while i <= chars.len() {
        let rest = &chars[i.min(chars.len())..];
        let (text_end, block) = match find(rest, &['`', '`', '`'], 0) {
            Some(open) => match find(rest, &['`', '`', '`'], open + 3) {
                Some(close) => (open, Some((open + 3, close))),
                None => (rest.len(), None), // unclosed fence stays literal
            },
            None => (rest.len(), None),
        };
        let text = &rest[..text_end];
        if !text.is_empty() {
            sep(&mut out, &mut first);
            out.push_str(&lines(text, names));
        }
        match block {
            Some((s, e)) => {
                sep(&mut out, &mut first);
                out.push_str(&code_block(&rest[s..e]));
                i += e + 3;
            }
            None => break,
        }
    }
    if truncated {
        out.push_str("…");
    }
    out
}

/// Plain-text fallback: the same message with nothing interpreted.
pub fn plain(content: &str) -> String {
    content
        .chars()
        .take(MAX_INPUT_CHARS)
        .map(|c| esc(c))
        .collect::<String>()
        .replace('\n', "\\\n")
}

fn sep(out: &mut String, first: &mut bool) {
    if !*first {
        out.push_str("\\\n");
    }
    *first = false;
}

fn find(hay: &[char], needle: &[char], from: usize) -> Option<usize> {
    (from..hay.len().saturating_sub(needle.len() - 1)).find(|&i| hay[i..].starts_with(needle))
}

/// One literal char, escaped when it is ASCII punctuation (the only characters CommonMark lets us escape).
/// A whole line of literal text in italics (system messages): every punctuation character is
/// escaped, so names cannot inject markup.
pub fn italic(text: &str) -> String {
    let body: String = text.chars().take(MAX_INPUT_CHARS).map(esc).collect();
    format!("*{body}*")
}

fn esc(c: char) -> String {
    if c.is_ascii_punctuation() {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

fn lines(text: &[char], names: &dyn Fn(Kind, u64) -> Option<String>) -> String {
    let mut out: Vec<String> = vec![];
    let mut quote_rest = false;
    for (n, line) in text.split(|&c| c == '\n').enumerate() {
        let mut l = line;
        if n == 0 && l.starts_with(&['>', '>', '>', ' ']) {
            quote_rest = true;
            l = &l[4..];
        }
        let mut prefix = String::new();
        let mut bold = false;
        if quote_rest || l.starts_with(&['>', ' ']) {
            prefix.push_str("▎ ");
            if !quote_rest {
                l = &l[2..];
            }
        }
        if l.starts_with(&['#', ' '])
            || l.starts_with(&['#', '#', ' '])
            || l.starts_with(&['#', '#', '#', ' '])
        {
            l = &l[l.iter().position(|&c| c == ' ').unwrap() + 1..];
            bold = true;
        } else if l.starts_with(&['-', ' ']) || l.starts_with(&['*', ' ']) {
            prefix.push_str("• ");
            l = &l[2..];
        }
        let body = inline(l, 0, names);
        out.push(if bold && !body.is_empty() {
            format!("{prefix}**{body}**")
        } else {
            format!("{prefix}{body}")
        });
    }
    out.join("\\\n")
}

/// A fenced block: each line becomes its own code span, so nothing inside is interpreted.
fn code_block(body: &[char]) -> String {
    let s: String = body.iter().collect();
    // Drop an optional language tag line (```rust\n...).
    let s = match s.split_once('\n') {
        Some((first, rest)) if !first.trim().is_empty() && !first.contains(char::is_whitespace) => {
            rest.to_owned()
        }
        _ => s,
    };
    s.trim_matches('\n')
        .split('\n')
        .map(code_span)
        .collect::<Vec<_>>()
        .join("\\\n")
}

/// A code span that survives any content: the fence is one backtick longer than the longest run inside.
fn code_span(s: &str) -> String {
    if s.is_empty() {
        return "\u{a0}".into();
    }
    let longest = s.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    format!("{fence} {s} {fence}")
}

fn inline(s: &[char], depth: u8, names: &dyn Fn(Kind, u64) -> Option<String>) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        // backslash escape
        if c == '\\' && i + 1 < s.len() && s[i + 1].is_ascii_punctuation() {
            out.push_str(&esc(s[i + 1]));
            i += 2;
            continue;
        }
        if c == '<' {
            if let Some((text, len)) = angle(&s[i..], names) {
                out.push_str(&text);
                i += len;
                continue;
            }
        }
        if (c == 'h' || c == 'H') && boundary_before(s, i) {
            if let Some((link, len)) = url(&s[i..]) {
                out.push_str(&link);
                i += len;
                continue;
            }
        }
        if c == '[' {
            if let Some((text, len)) = masked_link(&s[i..]) {
                out.push_str(&text);
                i += len;
                continue;
            }
        }
        if c == '`' {
            let run = s[i..].iter().take_while(|&&x| x == '`').count();
            let fence = vec!['`'; run];
            if let Some(end) = find(s, &fence, i + run) {
                let body: String = s[i + run..end].iter().collect();
                out.push_str(&code_span(body.trim()));
                i = end + run;
                continue;
            }
        }
        if depth < MAX_DEPTH {
            if let Some((wrapped, len)) = emphasis(&s[i..], s, i, depth, names) {
                out.push_str(&wrapped);
                i += len;
                continue;
            }
        }
        out.push_str(&esc(c));
        i += 1;
    }
    out
}

fn boundary_before(s: &[char], i: usize) -> bool {
    i == 0 || !s[i - 1].is_alphanumeric()
}

/// `**bold**`, `*it*`, `_it_`, `__underline__`, `~~strike~~`, `||spoiler||`.
fn emphasis(
    at: &[char],
    whole: &[char],
    pos: usize,
    depth: u8,
    names: &dyn Fn(Kind, u64) -> Option<String>,
) -> Option<(String, usize)> {
    const DELIMS: [&str; 7] = ["***", "**", "__", "~~", "||", "*", "_"];
    for d in DELIMS {
        let dc: Vec<char> = d.chars().collect();
        if !at.starts_with(&dc) {
            continue;
        }
        let close = (dc.len()..at.len()).find(|&j| {
            at[j..].starts_with(&dc)
                && j > dc.len()
                && !at[j - 1].is_whitespace()
                && !at[dc.len()].is_whitespace()
                && at[j - 1] != '\\'
        })?;
        let single_underscore = d == "_";
        if single_underscore
            && (!boundary_before(whole, pos)
                || at.get(close + 1).is_some_and(|c| c.is_alphanumeric()))
        {
            continue; // snake_case_words are not italics
        }
        let inner = inline(&at[dc.len()..close], depth + 1, names);
        let wrapped = match d {
            "***" => format!("***{inner}***"),
            "**" => format!("**{inner}**"),
            "*" | "_" => format!("*{inner}*"),
            "__" => format!("<u>{inner}</u>"),
            "~~" => format!("~~{inner}~~"),
            _ => "‹spoiler›".to_owned(), // revealing needs interaction; hidden for now
        };
        return Some((wrapped, close + dc.len()));
    }
    None
}

/// `<@id>`, `<@!id>`, `<@&id>`, `<#id>`, `<:name:id>`, `<a:name:id>`, `<t:unix:style>`.
fn angle(at: &[char], names: &dyn Fn(Kind, u64) -> Option<String>) -> Option<(String, usize)> {
    let end = at.iter().take(80).position(|&c| c == '>')?;
    let inner: String = at[1..end].iter().collect();
    let digits = |s: &str| s.parse::<u64>().ok();
    let text = if let Some(r) = inner.strip_prefix("@&") {
        format!(
            "@{}",
            names(Kind::Role, digits(r)?).unwrap_or_else(|| "role".into())
        )
    } else if let Some(r) = inner.strip_prefix("@!").or_else(|| inner.strip_prefix('@')) {
        format!(
            "@{}",
            names(Kind::User, digits(r)?).unwrap_or_else(|| "unknown-user".into())
        )
    } else if let Some(r) = inner.strip_prefix('#') {
        format!(
            "#{}",
            names(Kind::Channel, digits(r)?).unwrap_or_else(|| "unknown-channel".into())
        )
    } else if let Some(r) = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':')) {
        let (name, id) = r.split_once(':')?;
        digits(id)?;
        format!(":{name}:")
    } else if let Some(r) = inner.strip_prefix("t:") {
        digits(r.split(':').next()?)?;
        "‹time›".to_owned()
    } else {
        return None;
    };
    Some((text.chars().map(esc).collect(), end + 1))
}

/// A plain http(s) URL becomes a link; anything odd is left as literal text.
fn url(at: &[char]) -> Option<(String, usize)> {
    let s: String = at.iter().take(2048).collect();
    let lower = s.to_ascii_lowercase();
    let scheme = if lower.starts_with("https://") {
        8
    } else if lower.starts_with("http://") {
        7
    } else {
        return None;
    };
    let mut len = s
        .find(|c: char| c.is_whitespace() || c == '<' || c == '>' || c == '|')
        .unwrap_or(s.len());
    while len > scheme && ".,;:!?)'\"".contains(&s[..len][len - 1..]) {
        len -= 1;
    }
    let u = &s[..len];
    if len <= scheme
        || u.chars()
            .any(|c| c.is_control() || matches!(c, '\\' | '"' | '(' | ')' | '[' | ']'))
    {
        return None; // parentheses would break the link syntax; show literally rather than guess
    }
    let shown: String = u.chars().map(esc).collect();
    Some((format!("[{shown}]({u})"), u.chars().count()))
}

/// `[text](url)`: never clickable; show both so the real target is visible.
fn masked_link(at: &[char]) -> Option<(String, usize)> {
    let close = at.iter().take(300).position(|&c| c == ']')?;
    if at.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = close + 2 + at[close + 2..].iter().take(2048).position(|&c| c == ')')?;
    let text: String = at[1..close].iter().collect();
    let target: String = at[close + 2..end].iter().collect();
    Some((
        format!(
            "{} ({})",
            text.chars().map(esc).collect::<String>(),
            target.chars().map(esc).collect::<String>()
        ),
        end + 1,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        render(s, &|k, id| Some(format!("{k:?}{id}")))
    }

    /// Anything that is not our own markup must be escaped: no raw `<` except `<u>`/`</u>`.
    fn assert_no_raw_html(out: &str) {
        let stripped = out.replace("<u>", "").replace("</u>", "");
        let mut prev = ' ';
        for c in stripped.chars() {
            assert!(!(c == '<' && prev != '\\'), "raw '<' in {out:?}");
            prev = if prev == '\\' && c == '\\' { ' ' } else { c };
        }
    }

    #[test]
    fn basic_styles() {
        assert_eq!(
            r("**b** *i* _i2_ __u__ ~~s~~"),
            "**b** *i* *i2* <u>u</u> ~~s~~"
        );
        assert_eq!(r("***bi***"), "***bi***");
        assert_eq!(
            r("plain, with punctuation!"),
            "plain\\, with punctuation\\!"
        );
    }

    #[test]
    fn html_and_markdown_injection_is_literal() {
        let out = r(
            r#"<font color="red">hi</font> <u>x</u> <script>alert(1)</script> ![i](http://x/y.png) # not heading?"#,
        );
        assert_no_raw_html(&out);
        assert!(
            out.contains("\\<font") && out.contains("\\<script"),
            "{out}"
        );
        assert!(!out.contains("!["), "images are never produced: {out}");
    }

    #[test]
    fn unclosed_and_nested_delimiters_degrade_to_text() {
        for bad in [
            "**unclosed",
            "*a **b* c**",
            "||nested ||x|| spoiler||",
            "__ __",
            "2 * 3 * 4",
            "snake_case_name",
            "~~",
            "``",
            "```",
            "`a",
            "<@",
            "<@abc>",
            "[a](",
            "[](x)",
        ] {
            let out = r(bad);
            assert_no_raw_html(&out);
        }
        assert_eq!(r("snake_case_name"), "snake\\_case\\_name");
        assert_eq!(r("2 * 3 * 4"), "2 \\* 3 \\* 4");
        assert_eq!(r("**unclosed"), "\\*\\*unclosed");
    }

    #[test]
    fn code_is_never_interpreted() {
        assert_eq!(r("`**not bold**`"), "` **not bold** `");
        let block = r("```rust\nlet <b> = **x**;\n``` after");
        assert!(block.contains("` let <b> = **x**; `"), "{block}");
        assert!(r("`a``b`").contains('`'));
        // a backtick inside content must not close the span early
        assert_eq!(code_span("a`b"), "`` a`b ``");
    }

    #[test]
    fn links_only_for_plain_http_and_masked_links_are_exposed() {
        assert_eq!(
            r("see https://example.com/a?b=1."),
            "see [https\\:\\/\\/example\\.com\\/a\\?b\\=1](https://example.com/a?b=1)\\."
        );
        let js = r("javascript:alert(1) [click](javascript:alert(1))");
        assert!(!js.contains("](javascript"), "{js}");
        assert!(r("[click](https://evil.example)").contains("https\\:\\/\\/evil\\.example"));
        assert!(
            !r("[click](https://evil.example)").contains("](https"),
            "masked link must not be clickable"
        );
        assert!(
            !r("http://a/(b)").contains("]("),
            "ambiguous urls stay literal"
        );
    }

    #[test]
    fn mentions_emoji_and_timestamps() {
        assert_eq!(
            r("<@5> <@!5> <@&7> <#9>"),
            "\\@User5 \\@User5 \\@Role7 \\#Channel9"
        );
        assert_eq!(
            r("<:wave:123> <a:dance:456> <t:1700000000:R>"),
            "\\:wave\\: \\:dance\\: ‹time›"
        );
        assert_no_raw_html(&r("<@&1><@2>"));
    }

    #[test]
    fn block_prefixes() {
        assert_eq!(r("> quoted"), "▎ quoted");
        assert_eq!(r(">>> a\nb"), "▎ a\\\n▎ b");
        assert_eq!(r("# Title"), "**Title**");
        assert_eq!(r("- item\n* two"), "• item\\\n• two");
    }

    #[test]
    fn huge_and_hostile_input_is_bounded_and_fast() {
        let t = std::time::Instant::now();
        for s in [
            "*a ".repeat(3000),
            "**_~~||".repeat(700),
            "<@1>".repeat(1500),
            "`".repeat(5000),
            "[a](http://x) ".repeat(500),
            "http://".repeat(500),
        ] {
            let out = r(&s);
            assert_no_raw_html(&out);
            assert!(out.chars().count() < 50_000);
        }
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "took {:?}",
            t.elapsed()
        );
        assert!(r(&"x".repeat(5000)).ends_with('…'));
    }

    #[test]
    fn plain_fallback_interprets_nothing() {
        assert_eq!(plain("**a**\n<b>"), "\\*\\*a\\*\\*\\\n\\<b\\>");
    }
}

#[cfg(test)]
mod dump {
    #[test]
    #[ignore]
    fn print_samples() {
        let names = |k: super::Kind, id: u64| {
            (k == super::Kind::User && id == 7).then(|| "Alice".to_string())
        };
        for s in [
            "see https://example.com/a_b_c?x=1&y=2 now",
            "hi <@7> and snake_case_word *it* **b**",
            "[click](https://evil.example) end",
            "a.b: c! (d)",
        ] {
            println!("IN : {s}\nOUT: {:?}", super::render(s, &names));
        }
    }
}
