//! Decides what belongs to the scanned website, and which of its addresses are dangerous.

use crate::net::is_local_name;
use crate::text::{entries, regex};
use anyhow::{Context, Result, bail};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::LazyLock;
use url::Url;

/// How is a host related to the scanned website?
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Relation {
    Website,
    /// For example `images.example.com`
    Subdomain,
    ThirdParty,
}

/// The result of checking a link.
#[derive(Debug, PartialEq)]
pub(crate) enum Target {
    /// A page of the website, in its normal form
    Page(Url),
    /// A link of the website that we do not open as a precaution, like a logout
    Dangerous(Url),
    /// A file of the website that is not a page, like an image
    Asset,
    External,
}

/// Links that could change something just by being opened.
static DANGEROUS: LazyLock<HashSet<&str>> =
    LazyLock::new(|| entries(include_str!("../data/dangerous-links.txt")).collect());

/// The scanned website receives no data at addresses that sound like an order, an account
/// or a message. Everything else may pass, otherwise content and trackers would be missing.
static SENSITIVE: LazyLock<Vec<&str>> =
    LazyLock::new(|| entries(include_str!("../data/sensitive-targets.txt")).collect());

/// A part of an address with more words than this is a headline and not a command:
/// `/blog/how-to-delete-your-cookies`
const MAX_COMMAND_WORDS: usize = 4;

/// File extensions that are never an HTML page.
static ASSET: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\.(jpe?g|png|gif|webp|avif|svg|ico|bmp|css|m?js|map|json|xml|rss|atom|txt|pdf|docx?|xlsx?|pptx?|zip|gz|rar|7z|mp[34]|m4[av]|webm|og[gv]|wav|mov|avi|woff2?|ttf|otf|eot|ics|vcf|exe|dmg|apk)$",
    )
});

/// Parameters that do not change the content. With them, every page would exist many times.
fn is_noise_param(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("utm_")
        || matches!(
            name.as_str(),
            "gclid"
                | "fbclid"
                | "msclkid"
                | "mc_cid"
                | "mc_eid"
                | "phpsessid"
                | "sid"
                | "jsessionid"
        )
}

fn without_www(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

/// The part after the host, for example `/search?q=tea`.
pub(crate) fn path_and_query(url: &Url) -> &str {
    url.as_str()
        .get(url.origin().ascii_serialization().len()..)
        .unwrap_or_default()
}

/// Brings all spellings to the one used in `data/`:
/// `/addToCart?do=Log%20Out` becomes `/add-to-cart?do=log-out`
fn simplify(address: &str) -> String {
    let decoded = percent_decode_str(address).decode_utf8_lossy();
    let mut out = String::with_capacity(decoded.len());
    let mut after_lowercase = false;
    for c in decoded.chars() {
        if c.is_uppercase() && after_lowercase {
            out.push('-');
        }
        after_lowercase = c.is_lowercase();
        if matches!(c, '_' | '+' | ' ') {
            out.push('-');
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

fn is_dangerous(url: &Url) -> bool {
    // Payment services send their customers back like this.
    if url.query_pairs().any(|(name, _)| name == "payment") {
        return true;
    }
    simplify(path_and_query(url))
        .split(['/', '?', '&', '=', '.', ':', ';', ',', '[', ']'])
        .any(|part| {
            let words: Vec<&str> = part.split('-').filter(|word| !word.is_empty()).collect();
            let is_listed = |term: &[&str]| DANGEROUS.contains(term.join("-").as_str());
            words.len() <= MAX_COMMAND_WORDS
                && (DANGEROUS.contains(format!("={part}").as_str())
                    || (1..=words.len()).any(|size| words.windows(size).any(is_listed)))
        })
}

#[derive(Debug, Clone)]
pub(crate) struct Scope {
    base: Url,
    /// All hosts that stand for the website, without `www.`
    hosts: Vec<String>,
}

impl Scope {
    /// `aliases` are further domains of the same website. When scanning a local copy, the
    /// live domain belongs here: links to it are then rewritten to the copy instead of
    /// scanning the live website.
    pub(crate) fn new(start: &str, aliases: &[String]) -> Result<Self> {
        let with_scheme = if start.contains("://") {
            start.to_owned()
        } else {
            format!("https://{start}")
        };
        let base = Url::parse(&with_scheme).with_context(|| format!("invalid address: {start}"))?;
        if !matches!(base.scheme(), "http" | "https") {
            bail!("only http and https are supported: {start}");
        }
        if !base.username().is_empty() || base.password().is_some() {
            bail!("credentials in the address would end up in the report, please remove them");
        }
        let host = base.host_str().context("the address has no host")?;

        let mut hosts = vec![without_www(host).to_owned()];
        for alias in aliases {
            let alias = alias.trim().to_ascii_lowercase();
            let alias = alias.split("://").last().unwrap_or_default();
            let alias = without_www(alias.split('/').next().unwrap_or_default());
            if !alias.is_empty() {
                hosts.push(alias.to_owned());
            }
        }
        Ok(Self { base, hosts })
    }

    pub(crate) fn base(&self) -> &Url {
        &self.base
    }

    /// The same website with the actual scheme and host after a redirect.
    pub(crate) fn with_base(self, base: Url) -> Self {
        Self { base, ..self }
    }

    /// Same host as the start address, with or without `www.`?
    /// Aliases do not count on purpose: a local copy must not lead to the live website.
    pub(crate) fn is_same_site(&self, url: &Url) -> bool {
        let host = |url: &Url| url.host_str().map(|host| without_www(host).to_owned());
        matches!(url.scheme(), "http" | "https") && host(url) == host(&self.base)
    }

    /// Is the website in the own network, like `shop.local`?
    pub(crate) fn is_local(&self) -> bool {
        self.base.host().is_some_and(|host| is_local_name(&host))
    }

    /// May the browser send data to this address while a page loads?
    pub(crate) fn may_receive_data(&self, url: &Url) -> bool {
        if self.relation(url.host_str().unwrap_or_default()) == Relation::ThirdParty {
            return true;
        }
        let address = simplify(path_and_query(url));
        !is_dangerous(url) && !SENSITIVE.iter().any(|term| address.contains(term))
    }

    pub(crate) fn relation(&self, host: &str) -> Relation {
        let host = without_www(host);
        if self.hosts.iter().any(|own| own == host) {
            Relation::Website
        } else if self.hosts.iter().any(|own| {
            host.strip_suffix(own.as_str())
                .is_some_and(|rest| rest.ends_with('.'))
        }) {
            Relation::Subdomain
        } else {
            Relation::ThirdParty
        }
    }

    /// Resolves a link relative to `from` and classifies it.
    pub(crate) fn classify(&self, from: &Url, href: &str) -> Target {
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return Target::Asset;
        }
        let Ok(url) = from.join(href) else {
            return Target::Asset;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Target::Asset; // mailto:, tel:, javascript:, ...
        }
        let Some(host) = url.host_str() else {
            return Target::Asset;
        };
        if self.relation(host) != Relation::Website {
            return Target::External;
        }

        let url = self.normalize(&url);
        if ASSET.is_match(url.path()) {
            return Target::Asset;
        }
        if is_dangerous(&url) {
            return Target::Dangerous(url);
        }
        Target::Page(url)
    }

    /// Brings different spellings of the same address into one form.
    pub(crate) fn normalize(&self, url: &Url) -> Url {
        // Scheme, host and port always come from the start address.
        let mut out = self.base.clone();
        out.set_path(url.path());
        out.set_fragment(None);

        let mut params: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| !is_noise_param(name))
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        params.sort();
        if params.is_empty() {
            out.set_query(None);
        } else {
            out.query_pairs_mut().clear().extend_pairs(params);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope::new("http://shop.local", &["shop.example".into()]).unwrap()
    }

    fn page(href: &str) -> Target {
        let scope = scope();
        scope.classify(scope.base(), href)
    }

    #[test]
    fn live_domain_is_mapped_to_local_copy() {
        let want = Target::Page(Url::parse("http://shop.local/terms").unwrap());
        assert_eq!(page("https://shop.example/terms"), want);
        assert_eq!(page("https://www.shop.example/terms#top"), want);
        assert_eq!(page("/terms?utm_source=x"), want);
    }

    #[test]
    fn parameter_order_does_not_matter() {
        assert_eq!(page("/p?b=2&a=1"), page("/p?a=1&b=2"));
    }

    #[test]
    fn foreign_and_similar_hosts_are_external() {
        assert_eq!(page("https://example.com/"), Target::External);
        assert_eq!(page("https://evil-shop.example/"), Target::External);
        assert_eq!(page("//cdn.example.com/x"), Target::External);
    }

    #[test]
    fn dangerous_links_are_recognised_in_every_language_and_spelling() {
        for href in [
            "/account/logout",
            "/user/logOut.php",
            "/index.php?route=account/logout",
            "/?add-to-cart=12",
            "/cart/addToCart/5",
            "/basket?remove_item=abc",
            "/checkout?payment=cancel",
            "/konto/abmelden",
            "/mon-compte/d%C3%A9connexion",
            "/deconnexion",
            "/panier?action=supprimer",
            "/cerrar-sesion",
            "/carrinho/remover/5",
            "/konto/wyloguj",
            "/sepete-ekle?id=1",
            "/%D0%B2%D1%8B%D1%85%D0%BE%D0%B4",
            "/%E3%83%AD%E3%82%B0%E3%82%A2%E3%82%A6%E3%83%88",
        ] {
            assert!(matches!(page(href), Target::Dangerous(_)), "{href}");
        }
        for href in [
            "/products/stain-remover",
            "/blog/how-to-delete-your-cookies",
            "/cancellation-policy",
            "/payment",
            "/salires",
        ] {
            assert!(matches!(page(href), Target::Page(_)), "{href}");
        }
    }

    #[test]
    fn own_sensitive_addresses_receive_no_data() {
        let may = |url: &str| scope().may_receive_data(&Url::parse(url).unwrap());
        assert!(may("https://tracker.test/collect") && may("https://pay.test/checkout"));
        assert!(may("http://shop.local/graphql") && may("http://shop.local/api/products"));
        assert!(may("http://shop.local/matomo.php?action_name=x"));
        for path in [
            "/warenkorb/add",
            "/passer-commande",
            "/signUp",
            "/%D0%B7%D0%B0%D0%BA%D0%B0%D0%B7",
        ] {
            assert!(!may(&format!("http://shop.local{path}")), "{path}");
        }
        assert!(!may("https://api.shop.example/order"));
    }

    #[test]
    fn the_lists_contain_only_terms_that_can_match() {
        for term in DANGEROUS.iter().chain(SENSITIVE.iter()) {
            assert_eq!(*term, simplify(term), "{term}");
        }
        for term in DANGEROUS.iter() {
            assert!(term.split('-').count() <= MAX_COMMAND_WORDS, "{term}");
        }
    }

    #[test]
    fn relations() {
        let scope = scope();
        assert_eq!(scope.relation("www.shop.example"), Relation::Website);
        assert_eq!(scope.relation("images.shop.example"), Relation::Subdomain);
        assert_eq!(scope.relation("evil-shop.example"), Relation::ThirdParty);
    }

    #[test]
    fn redirect_to_live_site_is_not_same_site() {
        let same = |url: &str| scope().is_same_site(&Url::parse(url).unwrap());
        assert!(same("https://www.shop.local/"));
        assert!(!same("https://shop.example/") && !same("file://shop.local/etc/passwd"));
    }

    #[test]
    fn credentials_are_rejected() {
        assert!(Scope::new("https://user:pass@shop.example", &[]).is_err());
        assert!(Scope::new("ftp://shop.example", &[]).is_err());
    }

    #[test]
    fn path_and_query_keeps_everything_after_the_host() {
        let url = Url::parse("http://shop.local:8080/a/b?c=1").unwrap();
        assert_eq!(path_and_query(&url), "/a/b?c=1");
    }
}
