//! Makes webtools read a whole page. It converts one element: the first `<article>`, else
//! `<main>`, else the largest `<div>`. A page of several articles then loses all but one, and a
//! page with its text outside any `<div>` (a table, a plain form) loses that text, with nothing
//! that says so. The page is marked up here so that the element it takes holds them all.

/// `html` with its content in one element that webtools takes. A page with one article or a
/// `<main>` comes back as it is.
pub(crate) fn whole(html: String) -> String {
    // ASCII case only, so byte offsets hold for both.
    let mut lower = html.to_ascii_lowercase();
    let mut html = html;
    if opening_tags(&lower, "article").nth(1).is_some() {
        html = without_articles(&html, &lower);
        lower = html.to_ascii_lowercase();
    }
    let has_root = opening_tags(&lower, "article").next().is_some()
        || opening_tags(&lower, "main").next().is_some()
        || lower.contains("role=\"main\"")
        || lower.contains("role='main'")
        || lower.contains("role=main");
    if !has_root {
        html.insert_str(body_start(&lower), "<main>");
    }
    html
}

/// The offsets of the opening tags `<name ...>`.
fn opening_tags<'a>(lower: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    lower.match_indices('<').filter_map(move |(at, _)| {
        let rest = lower.get(at + 1..)?.strip_prefix(name)?;
        rest.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '/'))
            .then_some(at)
    })
}

/// The page with each `<article>` as a `<div>`, so none of them is taken for the whole content.
fn without_articles(html: &str, lower: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut from = 0;
    for (at, _) in lower.match_indices("article") {
        let before = lower.get(..at).unwrap_or_default();
        if !before.ends_with('<') && !before.ends_with("</") {
            continue;
        }
        out.push_str(html.get(from..at).unwrap_or_default());
        out.push_str("div");
        from = at + "article".len();
    }
    out.push_str(html.get(from..).unwrap_or_default());
    out
}

/// Where the body's content starts: after the body's own tag, else after the head's last part.
fn body_start(lower: &str) -> usize {
    if let Some(at) = opening_tags(lower, "body").next() {
        let mut quote = None;
        for (i, c) in lower.get(at..).unwrap_or_default().char_indices() {
            match (quote, c) {
                (None, '>') => return at + i + 1,
                (None, '"' | '\'') => quote = Some(c),
                (Some(open), _) if open == c => quote = None,
                _ => {}
            }
        }
        return lower.len();
    }
    ["</head>", "</title>"]
        .iter()
        .find_map(|end| lower.find(end).map(|at| at + end.len()))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use webfetch::types::{ContentType, FetchOptions};

    fn read(html: &str) -> String {
        let options = FetchOptions {
            content_type: ContentType::Text,
            ..Default::default()
        };
        webfetch::convert_html(&whole(html.to_owned()), "https://x.test/", &options)
            .expect("converts")
            .content
    }

    #[test]
    fn text_outside_every_div_is_read() {
        let form = "<!doctype html><title>T</title><h1>Order</h1><form><label>Name <input></label>\
                    <button>Send</button></form><div><button>Small</button></div>";
        let text = read(form);
        for part in ["Order", "Name", "Small"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let table = "<html><head><title>T</title></head><BODY class='a>b'><table><tr><td>First \
                     story</td></tr></table><div>more</div></BODY></html>";
        let text = read(table);
        assert!(
            text.contains("First story") && text.contains("more"),
            "{text}"
        );
    }

    #[test]
    fn every_article_of_a_list_is_read() {
        let list = "<title>T</title><body><main><h2>News</h2><p>All of it</p><article>One</article><ARTICLE class=x>Two</ARTICLE>\
                    </main><footer>foot</footer></body>";
        let text = read(list);
        assert!(
            text.contains("News") && text.contains("All of it"),
            "{text}"
        );
        assert!(text.contains("One") && text.contains("Two"), "{text}");
        assert!(!text.contains("foot"), "the rest stays out: {text}");
    }

    #[test]
    fn a_page_with_a_root_stays_as_it_is() {
        for html in [
            "<body><nav>n</nav><article>A</article></body>",
            "<body><main>A</main></body>",
            "<body><div role=\"main\">A</div></body>",
        ] {
            assert_eq!(whole(html.to_owned()), html);
        }
    }
}
