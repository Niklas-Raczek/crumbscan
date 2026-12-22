//! Extracts links and external addresses from HTML, CSS and JavaScript.

use crate::text::regex;
use regex::Regex;
use scraper::{ElementRef, Html};
use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::LazyLock;

/// An address in the source code of a file to be loaded.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct StaticRef {
    pub(crate) url: String,
    pub(crate) kind: &'static str,
}

#[derive(Debug, Default)]
pub(crate) struct Extracted {
    pub(crate) base_href: Option<String>,
    /// Real links: `<a>`, `<area>`, `<iframe>`, GET forms, rel=next ...
    pub(crate) links: Vec<String>,
    /// Addresses from `data-href`, `onclick` and the like
    pub(crate) hints: Vec<String>,
    /// Strings in inline scripts that look like paths of the website
    pub(crate) code_paths: Vec<String>,
    pub(crate) refs: BTreeSet<StaticRef>,
    /// Same number = same scripts, styles and embedded content
    pub(crate) fingerprint: u64,
    pub(crate) title: String,
    /// Same number = same visible text (digits and white space do not count)
    pub(crate) text_hash: u64,
}

static CSS_URL: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"(?i)url\(\s*["']?([^"')\s]+)["']?\s*\)|@import\s+["']([^"']+)["']"#));
static CSS_COMMENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?s)/\*.*?\*/"));
static JS_URL: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"["'`]((?:https?:|wss?:)?//[a-zA-Z0-9][a-zA-Z0-9.-]*\.[a-zA-Z]{2,}[^"'`\s<>\\]*)"#)
});
static JS_PATH: LazyLock<Regex> = LazyLock::new(|| {
    regex(r#"["'`](/[a-zA-Z0-9][a-zA-Z0-9/_-]{1,120}(?:\.(?:html?|php|aspx?|jsp))?)["'`]"#)
});
static ONCLICK_URL: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?:location(?:\.href)?\s*=|location\.(?:assign|replace)\(|window\.open\()\s*["']([^"']+)["']"#,
    )
});

/// Embedded content with a different address on every page.
const PER_PAGE: &[&str] = &["image", "media"];

pub(crate) fn html(body: &str) -> Extracted {
    let document = Html::parse_document(body);
    let mut out = Extracted::default();
    let mut hasher = DefaultHasher::new();

    // A single run over all elements is faster than many selectors.
    let elements = document.tree.root().descendants();
    for element in elements.filter_map(ElementRef::wrap) {
        out.read_element(element, &mut hasher);
        out.read_attributes(element);
    }

    for reference in &out.refs {
        if PER_PAGE.contains(&reference.kind) {
            host_of(&reference.url).hash(&mut hasher);
        } else {
            reference.url.hash(&mut hasher);
        }
    }
    out.fingerprint = hasher.finish();
    out.text_hash = text_hash(&document);
    out
}

impl Extracted {
    fn add_ref(&mut self, url: Option<&str>, kind: &'static str) {
        if let Some(url) = url.map(str::trim).filter(|url| !url.is_empty()) {
            self.refs.insert(StaticRef {
                url: url.to_owned(),
                kind,
            });
        }
    }

    fn read_element(&mut self, element: ElementRef<'_>, hasher: &mut DefaultHasher) {
        let attr = |name: &str| element.value().attr(name);
        match element.value().name() {
            "base" if self.base_href.is_none() => {
                self.base_href = attr("href").map(String::from);
            }
            "title" if self.title.is_empty() => {
                self.title = element.text().collect::<String>().trim().into();
            }
            "a" | "area" => self.links.extend(attr("href").map(String::from)),
            // Only GET forms, and only their target without any input.
            "form" if !attr("method").is_some_and(|m| m.eq_ignore_ascii_case("post")) => {
                self.links.extend(attr("action").map(String::from));
            }
            "iframe" | "frame" => {
                self.add_ref(attr("src"), "iframe");
                self.links.extend(attr("src").map(String::from));
            }
            "script" => {
                if let Some(src) = attr("src") {
                    self.add_ref(Some(src), "script");
                } else {
                    let code: String = element.text().collect();
                    code.hash(hasher);
                    self.code_paths.extend(js_paths(&code));
                    for url in js_urls(&code) {
                        self.add_ref(Some(&url), "js-text");
                    }
                }
            }
            "style" => {
                let css: String = element.text().collect();
                for url in css_urls(&css) {
                    self.add_ref(Some(&url), "css");
                }
            }
            "link" => self.read_link_element(attr("rel").unwrap_or_default(), attr("href")),
            "img" | "input" => self.add_ref(attr("src"), "image"),
            "video" | "audio" | "source" | "track" | "embed" => {
                self.add_ref(attr("src"), "media");
            }
            "object" => self.add_ref(attr("data"), "media"),
            _ => {}
        }
    }

    fn read_link_element(&mut self, rel: &str, href: Option<&str>) {
        for rel in rel.to_ascii_lowercase().split_whitespace() {
            match rel {
                "stylesheet" => self.add_ref(href, "css"),
                "preconnect" => self.add_ref(href, "preconnect"),
                "dns-prefetch" => self.add_ref(href, "dns-prefetch"),
                "preload" | "modulepreload" | "prefetch" => self.add_ref(href, "preload"),
                "icon" | "apple-touch-icon" | "manifest" => self.add_ref(href, "image"),
                "next" | "prev" | "alternate" | "canonical" => {
                    self.links.extend(href.map(String::from));
                }
                _ => {}
            }
        }
    }

    /// Attributes every element can have.
    fn read_attributes(&mut self, element: ElementRef<'_>) {
        for (name, value) in element.value().attrs() {
            match name {
                "srcset" => {
                    for candidate in value.split(", ") {
                        self.add_ref(candidate.split_whitespace().next(), "image");
                    }
                }
                "style" => {
                    for url in css_urls(value) {
                        self.add_ref(Some(&url), "image");
                    }
                }
                "data-href" | "data-url" | "data-link" => self.hints.push(value.to_owned()),
                "onclick" => self.hints.extend(captures(&ONCLICK_URL, value)),
                _ => {}
            }
        }
    }
}

/// The content of the first group of every match.
fn captures(regex: &Regex, text: &str) -> Vec<String> {
    regex
        .captures_iter(text)
        .filter_map(|found| found.get(1))
        .map(|part| part.as_str().to_owned())
        .collect()
}

fn text_hash(document: &Html) -> u64 {
    let mut hasher = DefaultHasher::new();
    for node in document.tree.nodes() {
        let Some(text) = node.value().as_text() else {
            continue;
        };
        let in_code = node
            .parent()
            .and_then(|parent| parent.value().as_element())
            .is_some_and(|element| matches!(element.name(), "script" | "style"));
        if !in_code {
            text.chars()
                .filter(|c| !c.is_whitespace() && !c.is_ascii_digit())
                .for_each(|c| c.hash(&mut hasher));
        }
    }
    hasher.finish()
}

fn host_of(url: &str) -> Option<&str> {
    url.split_once("//")?.1.split('/').next()
}

pub(crate) fn css_urls(css: &str) -> Vec<String> {
    let css = CSS_COMMENT.replace_all(css, "");
    CSS_URL
        .captures_iter(&css)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_owned())
        .filter(|url| !url.starts_with("data:") && !url.starts_with('#'))
        .collect()
}

/// Absolute addresses in JavaScript strings. These are mere hints: the code does not tell
/// for sure whether they are ever called.
pub(crate) fn js_urls(js: &str) -> Vec<String> {
    captures(&JS_URL, js)
}

/// Strings in JavaScript that look like paths of the website, for example "/products".
pub(crate) fn js_paths(js: &str) -> Vec<String> {
    captures(&JS_PATH, js)
}

/// Addresses from a sitemap or a sitemap index.
pub(crate) fn sitemap_locs(xml: &str) -> Vec<String> {
    static LOC: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"(?is)<(?:\w+:)?loc>\s*(?:<!\[CDATA\[)?\s*(.*?)\s*(?:\]\]>)?\s*</(?:\w+:)?loc>")
    });
    captures(&LOC, xml)
        .iter()
        .map(|url| url.replace("&amp;", "&"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_files_from_html() {
        let page = html(
            r#"<link rel="preconnect" href="https://fonts.gstatic.com">
               <a href="/a">A</a><form action="/search"></form><form method="POST" action="/buy"></form>
               <button onclick="location.href='/hidden'"></button>
               <div style="background:url('https://cdn.test/x.png')"></div>
               <script src="https://tracker.test/t.js"></script>"#,
        );
        assert_eq!(page.links, ["/a", "/search"]);
        assert_eq!(page.hints, ["/hidden"]);
        let urls: Vec<_> = page.refs.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://cdn.test/x.png",
                "https://fonts.gstatic.com",
                "https://tracker.test/t.js"
            ]
        );
    }

    #[test]
    fn css_import_and_comments() {
        let css = r#"@import "https://fonts.test/a.css"; /* url(https://old.test/x) */ a{background:url( 'b.png' )} b{src:url(data:abc)}"#;
        assert_eq!(css_urls(css), ["https://fonts.test/a.css", "b.png"]);
    }

    #[test]
    fn js_urls_and_paths() {
        let js =
            r#"fetch("https://api.test/v1"); go('/products'); s.src="//cdn.test/a.js"; x="a//b""#;
        assert_eq!(js_urls(js), ["https://api.test/v1", "//cdn.test/a.js"]);
        assert_eq!(js_paths(js), ["/products"]);
    }

    #[test]
    fn fingerprint_ignores_single_images() {
        let a = html(r#"<img src="https://b.test/1.png"><script src="/a.js"></script>"#);
        let b = html(r#"<img src="https://b.test/2.png"><script src="/a.js"></script>"#);
        let c = html(r#"<img src="https://b.test/2.png"><script src="/b.js"></script>"#);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_ne!(b.fingerprint, c.fingerprint);
    }

    #[test]
    fn sitemap() {
        let xml = "<urlset><url><loc> https://a.test/x?a=1&amp;b=2 </loc></url><url><loc><![CDATA[https://a.test/y]]></loc></url></urlset>";
        assert_eq!(
            sitemap_locs(xml),
            ["https://a.test/x?a=1&b=2", "https://a.test/y"]
        );
    }
}
