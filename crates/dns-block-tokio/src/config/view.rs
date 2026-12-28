//! The `[[view]]` tables of the config file: the file format of split-horizon views.
//! The runtime model that is built from it lives in `crate::views`.

use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    str::FromStr,
};

use ipnet::IpNet;
use serde::{Deserialize, Deserializer, de::Error};

use crate::domain_rewrite::DomainRewrite;

/// Name of the view that exists when the config defines no views
const DEFAULT_VIEW_NAME: &str = "default";
/// Upstream of the default view
const DEFAULT_UPSTREAM: &str = "1.1.1.1:53";

#[derive(Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ViewConfig {
    pub name: String,
    /// Clients that select this view, as CIDR blocks or single IP addresses.
    /// A single address is stored as a `/32` (IPv4) or `/128` (IPv6) network.
    /// A view without entries is the default view.
    #[serde(default, rename = "match", deserialize_with = "parse_matches")]
    pub cidrs: Vec<IpNet>,
    pub upstream: SocketAddr,
    /// Source URLs for domain lists to block
    #[serde(default)]
    pub blocklists: Vec<String>,
    #[serde(default)]
    pub blocked_domains: Vec<String>,
    /// `<domain>:<ip>` rules, for example `nas.home:192.168.1.10` or `*.lab.home:192.168.1.20`
    #[serde(default, deserialize_with = "parse_rewrites")]
    pub rewrite_a: Vec<DomainRewrite>,
}

fn parse_matches<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<IpNet>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|raw| {
            IpNet::from_str(raw)
                .or_else(|_| {
                    // `::ffff:a.b.c.d` becomes an IPv4 network, because `ViewTable::select` canonicalises clients
                    IpAddr::from_str(raw).map(|ip| IpNet::from(ip.to_canonical()))
                })
                .map_err(|_| {
                    D::Error::custom(format!("match '{raw}': not an IP address or CIDR block"))
                })
        })
        .collect()
}

fn parse_rewrites<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<DomainRewrite>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|raw| {
            DomainRewrite::from_str(raw)
                .map_err(|e| D::Error::custom(format!("rewrite_a '{raw}': {e}")))
        })
        .collect()
}

impl ViewConfig {
    /// The catch-all view: it matches every client, forwards to `DEFAULT_UPSTREAM`
    /// and neither blocks nor rewrites any domain.
    pub(super) fn default_view() -> Self {
        Self {
            name: DEFAULT_VIEW_NAME.into(),
            cidrs: Vec::new(),
            upstream: DEFAULT_UPSTREAM.parse().unwrap(),
            blocklists: Vec::new(),
            blocked_domains: Vec::new(),
            rewrite_a: Vec::new(),
        }
    }
}

/// Checks the rules that span all views: unique names and at most one default view.
pub(super) fn validate(views: &[ViewConfig]) -> Result<(), String> {
    let mut names = HashSet::new();
    for view in views {
        if !names.insert(view.name.as_str()) {
            return Err(format!("config: duplicate view name '{}'", view.name));
        }
    }

    let defaults = views.iter().filter(|v| v.cidrs.is_empty()).count();
    if defaults > 1 {
        return Err(format!(
            "config: only one view can omit `match` (the default view), found {defaults}"
        ));
    }

    Ok(())
}

#[cfg(test)]
mod test {
    use crate::config::Config;

    const FULL: &str = r#"
        [[view]]
        name = "lan"
        match = ["192.168.1.0/24", "fd00::/8"]
        upstream = "192.168.1.1:53"
        blocklists = ["http://example.com/hosts"]
        blocked_domains = ["ads.example"]
        rewrite_a = ["nas.home:192.168.1.10", "*.lab.home:192.168.1.20"]

        [[view]]
        name = "fallback"
        upstream = "[2606:4700:4700::1111]:53"
    "#;

    fn err(text: &str) -> String {
        Config::from_toml(text).unwrap_err()
    }

    #[test]
    fn test_full_config() {
        let config = Config::from_toml(FULL).unwrap();
        assert_eq!(config.view.len(), 2);

        let lan = &config.view[0];
        assert_eq!(lan.name, "lan");
        assert_eq!(
            lan.cidrs,
            ["192.168.1.0/24", "fd00::/8"].map(|c| c.parse().unwrap())
        );
        assert_eq!(lan.upstream, "192.168.1.1:53".parse().unwrap());
        assert_eq!(lan.blocklists, ["http://example.com/hosts"]);
        assert_eq!(lan.blocked_domains, ["ads.example"]);
        assert_eq!(
            lan.rewrite_a,
            ["nas.home:192.168.1.10", "*.lab.home:192.168.1.20"].map(|r| r.parse().unwrap())
        );

        assert_eq!(
            config.view[1].upstream,
            "[2606:4700:4700::1111]:53".parse().unwrap()
        );
    }

    #[test]
    fn test_match_accepts_addresses_and_cidrs() {
        let config = Config::from_toml(
            "[[view]]\nname='a'\nupstream='1.1.1.1:53'\n\
             match=['192.168.1.0/24', '192.168.1.5', 'fd00::/8', '2001:db8::1', '::ffff:10.0.0.1']",
        )
        .unwrap();
        assert_eq!(
            config.view[0].cidrs,
            [
                "192.168.1.0/24",
                "192.168.1.5/32",
                "fd00::/8",
                "2001:db8::1/128",
                "10.0.0.1/32",
            ]
            .map(|c| c.parse().unwrap())
        );
    }

    #[test]
    fn test_invalid_match_entries() {
        for bad in [
            "1.2.3",
            "1.2.3.4/33",
            "1.2.3.4/",
            "::1/129",
            "example.com",
            "",
        ] {
            let err = err(&format!(
                "[[view]]\nname='a'\nupstream='1.1.1.1:53'\nmatch=['{bad}']"
            ));
            assert!(err.starts_with("config:"), "{bad:?} -> {err}");
            assert!(err.contains(&format!("match '{bad}'")), "{bad:?} -> {err}");
        }
    }

    #[test]
    fn test_optional_fields_default_to_empty() {
        let config = Config::from_toml("[[view]]\nname = 'a'\nupstream = '1.1.1.1:53'").unwrap();
        let view = &config.view[0];
        assert!(view.cidrs.is_empty());
        assert!(view.blocklists.is_empty());
        assert!(view.blocked_domains.is_empty());
        assert!(view.rewrite_a.is_empty());
    }

    #[test]
    fn test_default_view() {
        let config = Config::from_toml("").unwrap();
        assert_eq!(config.view.len(), 1);

        let view = &config.view[0];
        assert_eq!(view.name, "default");
        assert!(view.cidrs.is_empty(), "must match every client");
        assert_eq!(view.upstream, "1.1.1.1:53".parse().unwrap());
        assert!(view.blocklists.is_empty());
        assert!(view.blocked_domains.is_empty());
        assert!(view.rewrite_a.is_empty());
    }

    #[test]
    fn test_invalid_configs() {
        let cases = [
            (
                "[[view]]\nname='a'\nupstream='1.1.1.1:53'\nbogus=1",
                "bogus",
            ),
            (
                "[[view]]\nname='a'\nmatch=['nope']\nupstream='1.1.1.1:53'",
                "match 'nope'",
            ),
            ("[[view]]\nname='a'\nupstream='1.1.1.1'", "config:"),
            ("[[view]]\nname='a'", "upstream"),
            ("[[view]]\nupstream='1.1.1.1:53'", "name"),
            (
                "[[view]]\nname='a'\nupstream='1.1.1.1:53'\n[[view]]\nname='a'\nmatch=['10.0.0.0/8']\nupstream='1.1.1.1:53'",
                "duplicate view name 'a'",
            ),
            (
                "[[view]]\nname='a'\nupstream='1.1.1.1:53'\n[[view]]\nname='b'\nupstream='1.1.1.1:53'",
                "only one view",
            ),
        ];
        for (text, expected) in cases {
            let err = err(text);
            assert!(err.starts_with("config:"), "{text:?} -> {err}");
            assert!(err.contains(expected), "{text:?} -> {err}");
        }
    }

    #[test]
    fn test_invalid_rewrites_are_rejected_at_load_time() {
        let cases = [
            ("a.com:nope", "a.com:nope"),
            ("a.com", "required format"),
            (":1.2.3.4", "domain is missing"),
            ("*.*.a.com:1.2.3.4", "invalid wildcard"),
        ];
        for (rule, expected) in cases {
            let err = err(&format!(
                "[[view]]\nname='a'\nupstream='1.1.1.1:53'\nrewrite_a=['{rule}']"
            ));
            assert!(err.contains("rewrite_a"), "{rule} -> {err}");
            assert!(err.contains(expected), "{rule} -> {err}");
        }
    }
}
