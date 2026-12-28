use std::{
    collections::BTreeSet,
    net::{IpAddr, SocketAddr},
};

use ipnet::IpNet;

use crate::{config::ViewConfig, domain_rewrite::DomainRewrites};

/// A named set of resolution rules that applies to a group of clients.
#[derive(Debug)]
pub(crate) struct View {
    pub name: String,
    cidrs: Vec<IpNet>,
    pub upstream: SocketAddr,
    pub blocked_domains: BTreeSet<String>,
    pub domain_rewrites: DomainRewrites,
}

impl View {
    /// `extra_blocked_domains` holds the domains that were fetched from `config.blocklists`.
    pub fn from_config(config: &ViewConfig, extra_blocked_domains: Vec<String>) -> Self {
        Self {
            name: config.name.clone(),
            cidrs: config.cidrs.clone(),
            upstream: config.upstream,
            blocked_domains: config
                .blocked_domains
                .iter()
                .cloned()
                .chain(extra_blocked_domains)
                .collect(),
            domain_rewrites: config.rewrite_a.iter().cloned().collect(),
        }
    }

    fn is_default(&self) -> bool {
        self.cidrs.is_empty()
    }

    /// Returns the first CIDR of this view that contains the IP.
    fn matching_cidr(&self, ip: IpAddr) -> Option<IpNet> {
        self.cidrs.iter().find(|cidr| cidr.contains(&ip)).copied()
    }
}

/// Why a view was selected for a client.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MatchReason {
    /// The client IP is inside this CIDR of the selected view.
    Cidr(IpNet),
    /// No CIDR matched, so the default view applies.
    Default,
}

/// The result of selecting a view for a client.
#[derive(Debug)]
pub(crate) struct Selection<'a> {
    pub id: usize,
    pub view: &'a View,
    pub reason: MatchReason,
}

#[derive(Debug)]
pub(crate) struct ViewTable {
    views: Vec<View>,
}

impl ViewTable {
    pub fn new(views: Vec<View>) -> Self {
        Self { views }
    }

    /// Returns the number of configured views.
    pub fn len(&self) -> usize {
        self.views.len()
    }

    /// Returns the selected view and the reason for a client IP. The first view with a matching CIDR wins.
    /// The default view applies if no CIDR matches. `None` means the client matches no view.
    pub fn select(&self, client: IpAddr) -> Option<Selection<'_>> {
        // `::ffff:a.b.c.d` must match IPv4 CIDRs
        let client = client.to_canonical();
        self.views
            .iter()
            .enumerate()
            .find_map(|(id, view)| {
                view.matching_cidr(client).map(|cidr| Selection {
                    id,
                    view,
                    reason: MatchReason::Cidr(cidr),
                })
            })
            .or_else(|| {
                self.views
                    .iter()
                    .enumerate()
                    .find(|(_, view)| view.is_default())
                    .map(|(id, view)| Selection {
                        id,
                        view,
                        reason: MatchReason::Default,
                    })
            })
    }
}

#[cfg(test)]
mod test {
    use std::net::IpAddr;

    use super::{MatchReason, View, ViewTable};
    use crate::config::Config;

    const FULL: &str = r#"
        [[view]]
        name = "lan"
        match = ["192.168.1.0/24", "fd00::/8"]
        upstream = "192.168.1.1:53"
        blocked_domains = ["ads.example"]
        rewrite_a = ["nas.home:192.168.1.10", "*.lab.home:192.168.1.20"]

        [[view]]
        name = "guest"
        match = ["192.168.50.0/24"]
        upstream = "9.9.9.9:53"

        [[view]]
        name = "fallback"
        upstream = "1.1.1.1:53"
    "#;

    fn table(text: &str) -> ViewTable {
        let config = Config::from_toml(text).unwrap();
        ViewTable::new(
            config
                .view
                .iter()
                .map(|v| View::from_config(v, vec![]))
                .collect(),
        )
    }

    fn selected(table: &ViewTable, ip: &str) -> Option<String> {
        table
            .select(ip.parse::<IpAddr>().unwrap())
            .map(|s| s.view.name.clone())
    }

    fn reason(table: &ViewTable, ip: &str) -> Option<MatchReason> {
        table
            .select(ip.parse::<IpAddr>().unwrap())
            .map(|s| s.reason)
    }

    #[test]
    fn test_match_reason() {
        let table = table(FULL);
        assert_eq!(
            reason(&table, "192.168.1.7"),
            Some(MatchReason::Cidr("192.168.1.0/24".parse().unwrap()))
        );
        assert_eq!(
            reason(&table, "::ffff:192.168.50.1"),
            Some(MatchReason::Cidr("192.168.50.0/24".parse().unwrap()))
        );
        assert_eq!(reason(&table, "10.0.0.1"), Some(MatchReason::Default));
    }

    #[test]
    fn test_select() {
        let table = table(FULL);
        let cases = [
            ("192.168.1.7", Some("lan")),
            ("192.168.50.200", Some("guest")),
            ("fd12::1", Some("lan")),
            ("::ffff:192.168.50.1", Some("guest")),
            ("10.0.0.1", Some("fallback")),
            ("2001:db8::1", Some("fallback")),
        ];
        for (ip, expected) in cases {
            assert_eq!(selected(&table, ip).as_deref(), expected, "{ip}");
        }
    }

    #[test]
    fn test_first_match_wins() {
        let table = table(
            r#"
            [[view]]
            name = "wide"
            match = ["10.0.0.0/8"]
            upstream = "1.1.1.1:53"

            [[view]]
            name = "narrow"
            match = ["10.1.0.0/16"]
            upstream = "1.1.1.1:53"
            "#,
        );
        assert_eq!(selected(&table, "10.1.2.3").as_deref(), Some("wide"));
    }

    #[test]
    fn test_no_default_means_no_view() {
        let table = table(
            r#"
            [[view]]
            name = "lan"
            match = ["192.168.1.0/24"]
            upstream = "1.1.1.1:53"
            "#,
        );
        assert_eq!(selected(&table, "10.0.0.1"), None);
        assert_eq!(reason(&table, "10.0.0.1"), None);
    }

    #[test]
    fn test_single_address_match() {
        let table = table(
            r#"
            [[view]]
            name = "host"
            match = ["192.168.1.5", "2001:db8::1"]
            upstream = "1.1.1.1:53"

            [[view]]
            name = "net"
            match = ["192.168.1.0/24"]
            upstream = "1.1.1.1:53"
            "#,
        );
        let cases = [
            ("192.168.1.5", Some("host")),
            ("::ffff:192.168.1.5", Some("host")),
            ("2001:db8::1", Some("host")),
            ("192.168.1.6", Some("net")),
            ("2001:db8::2", None),
        ];
        for (ip, expected) in cases {
            assert_eq!(selected(&table, ip).as_deref(), expected, "{ip}");
        }
    }

    #[test]
    fn test_default_view_matches_every_client_and_changes_nothing() {
        let config = Config::from_toml("").unwrap();
        let table = ViewTable::new(
            config
                .view
                .iter()
                .map(|v| View::from_config(v, vec![]))
                .collect(),
        );
        for ip in ["10.0.0.1", "127.0.0.1", "2001:db8::1", "::ffff:192.168.1.1"] {
            let view = table.select(ip.parse().unwrap()).unwrap().view;
            assert_eq!(view.name, "default", "{ip}");
            assert!(view.blocked_domains.is_empty());
            assert_eq!(view.domain_rewrites.resolve("example.com"), None);
        }
    }

    #[test]
    fn test_view_without_match_selects_any_client() {
        let table = table(
            r#"
            [[view]]
            name = "any"
            upstream = "1.1.1.1:53"
            blocked_domains = ["ads.example"]
            "#,
        );
        for ip in ["10.0.0.1", "127.0.0.1", "2001:db8::1", "::ffff:192.168.1.1"] {
            assert_eq!(selected(&table, ip).as_deref(), Some("any"), "{ip}");
        }
    }

    #[test]
    fn test_view_rules_are_applied() {
        let table = table(FULL);
        let lan = table.select("192.168.1.7".parse().unwrap()).unwrap().view;
        assert!(lan.blocked_domains.contains("ads.example"));
        assert_eq!(
            lan.domain_rewrites.resolve("x.lab.home").map(|m| m.ip),
            Some("192.168.1.20".parse().unwrap())
        );
        let guest = table.select("192.168.50.1".parse().unwrap()).unwrap().view;
        assert!(guest.blocked_domains.is_empty());
        assert_eq!(guest.domain_rewrites.resolve("nas.home"), None);
    }
}
