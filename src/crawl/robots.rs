//! Reads robots.txt: what is off limits, and where are the sitemaps?

#[derive(Debug, Default, Clone)]
pub(super) struct Robots {
    rules: Vec<Rule>,
    pub(super) sitemaps: Vec<String>,
}

#[derive(Debug, Clone)]
struct Rule {
    allow: bool,
    pattern: String,
}

impl Robots {
    pub(super) fn parse(text: &str) -> Self {
        let mut star = Vec::new();
        let mut own = Vec::new();
        let mut sitemaps = Vec::new();

        // Which group do the following rules belong to?
        let (mut in_star, mut in_own) = (false, false);
        let mut last_was_agent = false;

        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());

            match key.as_str() {
                "user-agent" => {
                    // Several user-agent lines in a row form one group.
                    if !last_was_agent {
                        (in_star, in_own) = (false, false);
                    }
                    in_star |= value == "*";
                    in_own |= value.eq_ignore_ascii_case("crumbscan");
                    last_was_agent = true;
                    continue;
                }
                "allow" | "disallow" if !value.is_empty() => {
                    let rule = Rule {
                        allow: key == "allow",
                        pattern: value.to_string(),
                    };
                    if in_own {
                        own.push(rule.clone());
                    }
                    if in_star {
                        star.push(rule);
                    }
                }
                "sitemap" => sitemaps.push(value.to_string()),
                _ => {}
            }
            last_was_agent = false;
        }

        Self {
            rules: if own.is_empty() { star } else { own },
            sitemaps,
        }
    }

    /// The longest matching rule wins, `Allow` in case of a tie.
    pub(super) fn allows(&self, path: &str) -> bool {
        self.rules
            .iter()
            .filter(|rule| matches(&rule.pattern, path))
            .max_by_key(|rule| (rule.pattern.len(), rule.allow))
            .is_none_or(|rule| rule.allow)
    }

    /// Forbidden paths often reveal pages that are linked nowhere else.
    pub(super) fn disallowed_paths(&self) -> impl Iterator<Item = &str> {
        self.rules
            .iter()
            .filter(|rule| !rule.allow && !rule.pattern.contains(['*', '$']))
            .map(|rule| rule.pattern.as_str())
    }
}

/// `*` stands for any characters, `$` at the end for the end of the path.
fn matches(pattern: &str, path: &str) -> bool {
    let (pattern, anchored) = match pattern.strip_suffix('$') {
        Some(rest) => (rest, true),
        None => (pattern, false),
    };
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = path.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    for (index, part) in parts.iter().enumerate() {
        if anchored && index == parts.len() - 1 {
            return rest.ends_with(part);
        }
        match rest.find(part) {
            Some(position) => rest = &rest[position + part.len()..],
            None => return false,
        }
    }
    !anchored || rest.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_rule_wins() {
        let robots = Robots::parse(
            "User-agent: *\nAllow: /\nDisallow: /account # private\nAllow: /account/login\nSitemap: https://a.test/s.xml",
        );
        assert!(robots.allows("/terms"));
        assert!(!robots.allows("/account/profile"));
        assert!(robots.allows("/account/login"));
        assert_eq!(robots.sitemaps, ["https://a.test/s.xml"]);
    }

    #[test]
    fn other_groups_are_ignored() {
        let robots =
            Robots::parse("User-agent: GPTBot\nDisallow: /\n\nUser-agent: *\nDisallow: /x");
        assert!(robots.allows("/"));
        assert!(!robots.allows("/x"));
    }

    #[test]
    fn wildcards() {
        assert!(matches("/*.pdf$", "/a/b.pdf"));
        assert!(!matches("/*.pdf$", "/a/b.pdf?x"));
        assert!(matches("/a*b", "/axxb/more"));
        assert!(!matches("/exact$", "/exactly"));
    }
}
