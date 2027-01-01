use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use dns::{
    parser::{DnsPacketBuffer, DnsParser},
    protocol::{packet::DnsPacket, record_type::RecordType},
    resolver::{relay_query_async, stub_response_with_delay},
    serialize::{generate_a_response, generate_nx_response, generate_refused_response},
};
use log::{error, info, warn};
use tokio::{net::UdpSocket, sync::RwLock, time::Instant};
use tracing::{Instrument, Span, info_span};

use crate::{
    cache::{CacheKey, RequestCache},
    config::GeneralConfig,
    domain_rewrite::RewriteMatch,
    views::{MatchReason, Selection, ViewTable},
};

/// TTL in seconds for locally generated replies to rewritten domains
const REWRITE_TTL_SECONDS: u32 = 60;

/// Maximum time to wait for an upstream DNS server to reply
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(2);

/// Marks the current request span as handled, with the given outcome.
fn record_outcome(outcome: &'static str) {
    Span::current().record("dns.outcome", outcome);
}

/// Records the chosen route and the reason for it on the route span and on the request span.
fn record_route(route_span: &Span, route: &'static str, reason: &'static str) {
    for span in [route_span, &Span::current()] {
        span.record("dns.route", route);
        span.record("dns.route.reason", reason);
    }
}

/// Marks the current request span as failed, with the given outcome and error message.
fn record_error(outcome: &'static str, message: &str) {
    let span = Span::current();
    span.record("dns.outcome", outcome);
    span.record("error", true);
    span.record("error.message", message);
}

pub struct Resolver {
    pub(crate) general: GeneralConfig,
    pub(crate) request_cache: Arc<RwLock<RequestCache>>,
    pub(crate) views: Arc<ViewTable>,
    pub(crate) client_socket: UdpSocket,
}

impl Resolver {
    pub fn new(general: GeneralConfig, views: ViewTable, client_socket: UdpSocket) -> Self {
        Self {
            request_cache: Arc::new(RwLock::new(RequestCache::new())),
            views: Arc::new(views),
            general,
            client_socket,
        }
    }

    pub async fn process(&self, client_packet: &DnsPacketBuffer, sender: &SocketAddr) {
        let parse_result = info_span!("parse").in_scope(|| DnsParser::new(client_packet).parse());
        if let Err(e) = &parse_result {
            record_error("parse_error", &e.to_string());
        }
        let request_packet = parse_result.unwrap();

        let span = Span::current();
        span.record("dns.id", request_packet.header.request_id);
        span.record("dns.qname", request_packet.question.domain_name.as_str());
        span.record("dns.qtype", format!("{:?}", request_packet.question.r#type));

        if self.general.benchmark {
            handle_benchmark(
                request_packet.header.request_id,
                &self.client_socket,
                sender,
                std::time::Duration::from_millis(self.general.resolution_delay_ms),
            )
            .await;
            return;
        }

        // Every client gets the rules of the first view that matches its source IP
        let select_span = info_span!(
            "view_select",
            client.ip = %sender.ip(),
            client.ip.canonical = %sender.ip().to_canonical(),
            view.candidates = self.views.len(),
            view.id = tracing::field::Empty,
            view.name = tracing::field::Empty,
            view.match.reason = tracing::field::Empty,
            view.match.cidr = tracing::field::Empty,
        );
        let selected = select_span.in_scope(|| self.views.select(sender.ip()));
        match &selected {
            Some(Selection { id, view, reason }) => {
                select_span.record("view.id", *id as u64);
                select_span.record("view.name", view.name.as_str());
                match reason {
                    MatchReason::Cidr(cidr) => {
                        select_span.record("view.match.reason", "cidr");
                        select_span.record("view.match.cidr", cidr.to_string());
                    }
                    MatchReason::Default => {
                        select_span.record("view.match.reason", "default");
                    }
                }
            }
            None => {
                select_span.record("view.match.reason", "none");
            }
        }
        let Some(Selection {
            id: view_id, view, ..
        }) = selected
        else {
            record_error("refused_no_view", "no matching view and no default view");
            if !self.general.quiet {
                info!("Refusing request from {}: no matching view", sender.ip());
            }
            let reply = generate_refused_response(request_packet.header.request_id).unwrap();
            self.client_socket.send_to(&reply, sender).await.unwrap();
            return;
        };

        span.record("view.id", view_id as u64);
        span.record("view.name", view.name.as_str());

        if !self.general.quiet {
            info!(
                "Received {:?} query for {} from {} [view={}]",
                request_packet.question.r#type,
                request_packet.question.domain_name,
                sender,
                view.name
            );
        }

        // Record why this query is rewritten, blocked, answered from cache or sent upstream
        let domain = &request_packet.question.domain_name;
        let is_a_query = request_packet.question.r#type == RecordType::A;
        let route_span = info_span!(
            "route",
            rewrite.rules = view.domain_rewrites.len(),
            rewrite.applicable = is_a_query,
            rewrite.matched = tracing::field::Empty,
            rewrite.rule = tracing::field::Empty,
            rewrite.ip = tracing::field::Empty,
            rewrite.skipped = tracing::field::Empty,
            rewrite.would_match = tracing::field::Empty,
            blocklist.size = view.blocked_domains.len(),
            blocklist.matched = tracing::field::Empty,
            dns.route = tracing::field::Empty,
            dns.route.reason = tracing::field::Empty,
        );
        let rewrite = view.domain_rewrites.resolve(domain);
        if is_a_query {
            route_span.record("rewrite.matched", rewrite.is_some());
            if let Some(m) = &rewrite {
                route_span.record("rewrite.rule", m.rule.as_str());
                route_span.record("rewrite.ip", m.ip.to_string());
            }
        } else if view.domain_rewrites.len() > 0 {
            // Rewrites only apply to `A` queries. This shows when a rule exists but was skipped.
            route_span.record("rewrite.skipped", "qtype_not_a");
            route_span.record("rewrite.would_match", rewrite.is_some());
        }
        let rewrite = rewrite.filter(|_| is_a_query);
        let blocked = view.blocked_domains.contains(domain);
        route_span.record("blocklist.matched", blocked);

        if let Some(RewriteMatch { ip, .. }) = rewrite {
            record_route(&route_span, "rewrite", "rewrite rule matched");
            record_outcome("rewritten");
            handle_rewrite(
                &self.general,
                &request_packet,
                ip,
                &self.client_socket,
                sender,
            )
            .instrument(info_span!("rewrite", rewrite.ip = %ip))
            .await;
        } else if blocked {
            record_route(&route_span, "blocked", "domain in view blocklist");
            record_outcome("blocked");
            handle_filter(&self.general, &request_packet, &self.client_socket, sender)
                .instrument(info_span!("filter"))
                .await;
        } else {
            let start = Instant::now();

            let cache_key = CacheKey::from_packet(view_id, &request_packet);

            // TODO: refactor into reply_from_cache & check out write() vs read() on RWLock
            let cache_span = info_span!(
                "cache_lookup",
                cache.enabled = self.general.caching,
                cache.hit = tracing::field::Empty
            );
            let cached = if self.general.caching {
                self.request_cache
                    .write()
                    .await
                    .get(cache_key.clone(), request_packet.header.request_id)
            } else {
                None
            };
            cache_span.record("cache.hit", cached.is_some());
            drop(cache_span);

            if let Some(dns_reply) = cached {
                record_route(&route_span, "cache", "cache hit");
                record_outcome("cache_hit");
                self.client_socket
                    .send_to(&dns_reply, sender)
                    .await
                    .unwrap();

                // todo: record cache hit

                if !self.general.quiet {
                    info!(
                        "[Cache Hit] Handled {:?} query for {} [view={}] [{}ms]",
                        request_packet.question.r#type,
                        request_packet.question.domain_name,
                        view.name,
                        start.elapsed().as_millis()
                    );
                }

                return;
            }

            // We send the incoming client DNS packet to the configured relay DNS server and get back
            // a DNS response as a raw `DnsPacketBuffer` or an error.
            let (route_reason, upstream_reason) = if self.general.caching {
                ("no rewrite or block match, cache miss", "cache_miss")
            } else {
                (
                    "no rewrite or block match, cache disabled",
                    "cache_disabled",
                )
            };
            record_route(&route_span, "upstream", route_reason);
            let upstream_span = info_span!(
                "upstream_resolve",
                upstream.addr = %view.upstream,
                upstream.reason = upstream_reason,
                latency_ms = tracing::field::Empty,
                reply.rcode = tracing::field::Empty,
            );
            let upstream_result = relay_query_async(client_packet, view.upstream, UPSTREAM_TIMEOUT)
                .instrument(upstream_span.clone())
                .await;
            upstream_span.record("latency_ms", start.elapsed().as_millis() as u64);
            match upstream_result {
                Ok(reply_buffer) => {
                    // todo: limit the number of times we need to parse DNS packets
                    let reply_packet = match DnsParser::new(&reply_buffer).parse() {
                        Ok(packet) => packet,
                        Err(e) => {
                            record_error("upstream_invalid_reply", &e.to_string());
                            error!("Invalid reply from upstream {}: {e}", view.upstream);
                            return;
                        }
                    };
                    upstream_span.record("reply.rcode", reply_packet.header.flags.response_code);

                    if reply_packet.header.request_id != request_packet.header.request_id {
                        record_error(
                            "upstream_id_mismatch",
                            "upstream reply id does not match request id",
                        );
                        warn!(
                            "Upstream {} replied with a mismatching request id",
                            view.upstream
                        );
                        return;
                    }

                    // Send the upstream DNS reply to the client that sent the DNS query. We use the
                    // socket that accepted the query, so that the client does not invalidate our
                    // response because of a port mismatch.
                    self.client_socket
                        .send_to(&reply_buffer, sender)
                        .await
                        .unwrap();

                    if self.general.caching {
                        self.request_cache
                            .write()
                            .await
                            .set(cache_key, reply_buffer);
                    }

                    if !self.general.quiet {
                        record_outcome("resolved");
                        info!(
                            "Handled {:?} query for {} [view={}] [{}ms]",
                            request_packet.question.r#type,
                            request_packet.question.domain_name,
                            view.name,
                            start.elapsed().as_millis()
                        );
                    }
                }
                Err(e) => {
                    // TODO: handle error: divide into retry/transient and non-retry cases
                    record_error("upstream_error", &e.to_string());
                    error!("Upstream query to {} failed: {e}", view.upstream);
                }
            }
        }
    }
}

pub async fn handle_filter(
    general: &GeneralConfig,
    request_packet: &DnsPacket,
    socket: &tokio::net::UdpSocket,
    sender: &std::net::SocketAddr,
) {
    if !general.quiet {
        info!(
            "Blocking request for {:?}",
            request_packet.question.domain_name
        );
    }
    let nx_response = generate_nx_response(request_packet.header.request_id).unwrap();
    socket.send_to(&nx_response, sender).await.unwrap();
}

pub async fn handle_rewrite(
    general: &GeneralConfig,
    request_packet: &DnsPacket,
    ip: Ipv4Addr,
    socket: &tokio::net::UdpSocket,
    sender: &std::net::SocketAddr,
) {
    if !general.quiet {
        info!(
            "Rewriting request for {:?} to {}",
            request_packet.question.domain_name, ip
        );
    }
    let reply = generate_a_response(
        request_packet.header.request_id,
        &request_packet.question.domain_name,
        ip,
        REWRITE_TTL_SECONDS,
    )
    .unwrap();
    socket.send_to(&reply, sender).await.unwrap();
}

pub async fn handle_benchmark(
    request_id: u16,
    socket: &tokio::net::UdpSocket,
    sender: &std::net::SocketAddr,
    resolution_delay: std::time::Duration,
) {
    let (_, reply) = stub_response_with_delay(Some(request_id), resolution_delay)
        .await
        .unwrap();
    socket.send_to(&reply, sender).await.unwrap();
}

#[cfg(test)]
mod test {
    use std::{sync::Arc, time::Duration};

    use tokio::{net::UdpSocket, time::timeout};

    use super::Resolver;
    use crate::{
        config::Config,
        views::{View, ViewTable},
    };

    /// A query as `dig` sends it: with an EDNS OPT record that carries a client cookie
    fn dig_query(id: u16) -> [u8; 512] {
        let mut packet = [0u8; 512];
        let mut bytes = vec![];
        bytes.extend_from_slice(&id.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x20]); // flags: RD, AD
        bytes.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 1]); // 1 question, 1 additional
        bytes.extend_from_slice(b"\x06google\x03com\x00");
        bytes.extend_from_slice(&[0, 1, 0, 1]); // A, IN
        bytes.extend_from_slice(&[0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 12]); // OPT, 4096 bytes, rdlength 12
        bytes.extend_from_slice(&[0, 10, 0, 8, 1, 2, 3, 4, 5, 6, 7, 8]); // COOKIE option
        packet[..bytes.len()].copy_from_slice(&bytes);
        packet
    }

    #[tokio::test]
    async fn test_default_view_forwards_dig_query_and_replies() {
        let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0u8; 512];
            let (_, from) = upstream.recv_from(&mut buffer).await.unwrap();
            buffer[2] |= 0x80; // QR bit: the query becomes a reply
            upstream.send_to(&buffer, from).await.unwrap();
        });

        let config = Config::from_toml(&format!(
            "[[view]]\nname = \"any\"\nupstream = \"{upstream_addr}\""
        ))
        .unwrap();
        let views = ViewTable::new(
            config
                .view
                .iter()
                .map(|v| View::from_config(v, vec![]))
                .collect(),
        );
        let resolver = Arc::new(Resolver::new(
            config.general,
            views,
            UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        ));
        let resolver_addr = resolver.client_socket.local_addr().unwrap();

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client.local_addr().unwrap();
        client
            .send_to(&dig_query(0x1234), resolver_addr)
            .await
            .unwrap();

        let mut received = [0u8; 512];
        let (_, from) = resolver
            .client_socket
            .recv_from(&mut received)
            .await
            .unwrap();
        assert_eq!(from, client_addr);
        let task = Arc::clone(&resolver);
        tokio::spawn(async move { task.process(&received, &from).await });

        let mut reply = [0u8; 512];
        timeout(Duration::from_secs(2), client.recv_from(&mut reply))
            .await
            .expect("no reply within 2s")
            .unwrap();
        assert_eq!(u16::from_be_bytes([reply[0], reply[1]]), 0x1234);
        assert_eq!(reply[2] & 0x80, 0x80, "QR bit marks a response");
    }

    #[tokio::test]
    async fn test_silent_upstream_does_not_block_later_queries() {
        // Upstream drops the first query and answers every later one
        let upstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0u8; 512];
            upstream.recv_from(&mut buffer).await.unwrap();
            loop {
                let (_, from) = upstream.recv_from(&mut buffer).await.unwrap();
                buffer[2] |= 0x80;
                upstream.send_to(&buffer, from).await.unwrap();
            }
        });

        let config = Config::from_toml(&format!(
            "[[view]]\nname = \"any\"\nupstream = \"{upstream_addr}\""
        ))
        .unwrap();
        let views = ViewTable::new(
            config
                .view
                .iter()
                .map(|v| View::from_config(v, vec![]))
                .collect(),
        );
        let resolver = Arc::new(Resolver::new(
            config.general,
            views,
            UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        ));
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client.local_addr().unwrap();

        // The first query gets no reply, but `process` must still return
        let first = Arc::clone(&resolver);
        let first_query = dig_query(1);
        timeout(
            Duration::from_secs(10),
            tokio::spawn(async move { first.process(&first_query, &client_addr).await }),
        )
        .await
        .expect("process did not return after the upstream timeout")
        .unwrap();

        // A later query for another domain still gets answered
        let second_query = dig_query(2);
        resolver.process(&second_query, &client_addr).await;
        let mut reply = [0u8; 512];
        timeout(Duration::from_secs(2), client.recv_from(&mut reply))
            .await
            .expect("no reply to second query")
            .unwrap();
        assert_eq!(u16::from_be_bytes([reply[0], reply[1]]), 2);
    }
}
