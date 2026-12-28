use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};

use dns::{
    parser::{DnsPacketBuffer, DnsParser},
    protocol::{packet::DnsPacket, record_type::RecordType},
    resolver::{relay_query_async, stub_response_with_delay},
    serialize::{generate_a_response, generate_nx_response, generate_refused_response},
};
use tokio::{net::UdpSocket, sync::RwLock, time::Instant};

use crate::{
    cache::{CacheKey, RequestCache},
    config::GeneralConfig,
    views::ViewTable,
};

/// TTL in seconds for locally generated replies to rewritten domains
const REWRITE_TTL_SECONDS: u32 = 60;

pub struct Resolver {
    pub(crate) general: GeneralConfig,
    pub(crate) request_associations: Arc<RwLock<RequestAssociationMap>>,
    pub(crate) request_cache: Arc<RwLock<RequestCache>>,
    pub(crate) views: Arc<ViewTable>,
    pub(crate) client_socket: UdpSocket,
    pub(crate) upstream_socket: UdpSocket,
}

impl Resolver {
    pub fn new(
        general: GeneralConfig,
        views: ViewTable,
        client_socket: UdpSocket,
        upstream_socket: UdpSocket,
    ) -> Self {
        Self {
            request_associations: Default::default(),
            request_cache: Arc::new(RwLock::new(RequestCache::new())),
            views: Arc::new(views),
            general,
            client_socket,
            upstream_socket,
        }
    }

    pub async fn process(&self, client_packet: &DnsPacketBuffer, sender: &SocketAddr) {
        let mut parser = DnsParser::new(client_packet);
        let request_packet = parser.parse().unwrap();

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
        let Some((view_id, view)) = self.views.select(sender.ip()) else {
            if !self.general.quiet {
                println!("Refusing request from {}: no matching view", sender.ip());
            }
            let reply = generate_refused_response(request_packet.header.request_id).unwrap();
            self.client_socket.send_to(&reply, sender).await.unwrap();
            return;
        };

        if !self.general.quiet {
            println!(
                "Received {:?} query for {} from {} [view={}]",
                request_packet.question.r#type,
                request_packet.question.domain_name,
                sender,
                view.name
            );
        }

        if request_packet.question.r#type == RecordType::A
            && let Some(ip) = view
                .domain_rewrites
                .resolve(&request_packet.question.domain_name)
        {
            handle_rewrite(
                &self.general,
                &request_packet,
                ip,
                &self.client_socket,
                sender,
            )
            .await;
        } else if view
            .blocked_domains
            .contains(&request_packet.question.domain_name)
        {
            handle_filter(&self.general, &request_packet, &self.client_socket, sender).await;
        } else {
            let start = Instant::now();

            let cache_key = CacheKey::from_packet(view_id, &request_packet);

            // TODO: refactor into reply_from_cache & check out write() vs read() on RWLock
            if self.general.caching
                && let Some(dns_reply) = self
                    .request_cache
                    .write()
                    .await
                    .get(cache_key.clone(), request_packet.header.request_id)
            {
                self.client_socket
                    .send_to(&dns_reply, sender)
                    .await
                    .unwrap();

                // todo: record cache hit

                if !self.general.quiet {
                    println!(
                        "[Cache Hit] Handled {:?} query for {} [view={}] [{}ms]",
                        request_packet.question.r#type,
                        request_packet.question.domain_name,
                        view.name,
                        start.elapsed().as_millis()
                    );
                }

                return;
            }

            // Create a unqiue key that identifies the query, store it in a shared hashmap and
            // pass it to `handle_resolution` so it can later lookup who to send it to.
            let sender_key = RequestKey::from_packet(view_id, &request_packet);

            self.request_associations.write().await.insert(
                sender_key.clone(),
                (*sender, request_packet, start, cache_key.clone()),
            );

            // We send the incoming client DNS packet to the configured relay DNS server via `relay_socket` and get back
            // a DNS response as a raw `DnsPacketBuffer` or an error.
            match relay_query_async(client_packet, view.upstream, &self.upstream_socket).await {
                Ok(reply_buffer) => {
                    // todo: limit the number of times we need to parse DNS packets
                    let reply_packet = DnsParser::new(&reply_buffer).parse().unwrap();
                    let unique_request_key = RequestKey::from_packet(view_id, &reply_packet);
                    let request_data = self
                        .request_associations
                        .write()
                        .await
                        .remove(&unique_request_key);

                    match request_data {
                        Some((client_address, request_packet, _started_at, cache_key)) => {
                            assert_eq!(
                                reply_packet.question.domain_name,
                                request_packet.question.domain_name
                            );
                            assert_eq!(
                                reply_packet.header.request_id,
                                request_packet.header.request_id
                            );

                            // Send the upstream DNS reply to the original client that sent the DNS query.
                            // We need to use the same client that we used to accept the client's query, so that
                            // the client does not invalidate our response because of a port mismatch, since
                            // any other socket would not be on the DNS listening port.
                            self.client_socket
                                .send_to(&reply_buffer, client_address)
                                .await
                                .unwrap();

                            // todo: record handled response metric

                            if self.general.caching {
                                self.request_cache
                                    .write()
                                    .await
                                    .set(cache_key, reply_buffer);
                            }

                            // TODO: use request packet to do this logging instead of parsing the reply
                            if !self.general.quiet {
                                println!(
                                    "Handled {:?} query for {} [view={}] [{}ms]",
                                    reply_packet.question.r#type,
                                    reply_packet.question.domain_name,
                                    view.name,
                                    start.elapsed().as_millis()
                                );
                            }
                        }
                        None => {
                            // TODO: We seem to be running into this branch, which I don't think we should, ever.
                            // For the request-association table, we only ever insert & remove in one specific place,
                            // so if a key is missing and we end up in this branch, we either:
                            // 1) never inserted it to begin with. Since we insert a request key unconditionally on every
                            //    packet process step, this can't be it.
                            // 2) already removed it before retrieving it again. If the same DNS request is processed
                            //    more than once, then the hashmap would still only contain one element, since its hashmap.
                            //    Later, when reading the upstream DNS server reply, we'd remove from the hashmap,
                            //    leaving all but the first DNS requests without an entry in the hashmap, which means
                            //    we don't know where to send data to.
                            eprintln!("No matching sender address for {:?}", unique_request_key);
                        }
                    }
                }
                Err(e) => {
                    // TODO: handle error: divide into retry/transient and non-retry cases
                    dbg!(e);
                }
            }
        }
    }
}

pub type RequestAssociationMap = HashMap<RequestKey, (SocketAddr, DnsPacket, Instant, CacheKey)>;

#[derive(PartialEq, Eq, Clone, Debug, Hash)]
pub struct RequestKey {
    view: usize,
    record_type: RecordType,
    request_id: u16,
    domain: String,
}

impl RequestKey {
    pub fn new(view: usize, record_type: RecordType, request_id: u16, domain: String) -> Self {
        RequestKey {
            view,
            record_type,
            request_id,
            domain,
        }
    }

    pub(crate) fn from_packet(view: usize, packet: &DnsPacket) -> Self {
        RequestKey::new(
            view,
            packet.question.r#type,
            packet.header.request_id,
            packet.question.domain_name.clone(),
        )
    }
}

pub async fn handle_filter(
    general: &GeneralConfig,
    request_packet: &DnsPacket,
    socket: &tokio::net::UdpSocket,
    sender: &std::net::SocketAddr,
) {
    if !general.quiet {
        println!(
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
        println!(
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
}
