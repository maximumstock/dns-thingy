use std::{
    collections::{
        HashMap,
        hash_map::Entry::{Occupied, Vacant},
    },
    time::{Duration, Instant},
};

use dns::{
    parser::{DnsPacketBuffer, DnsParser},
    protocol::packet::DnsPacket,
    protocol::record_type::RecordType,
};

#[derive(Debug, Clone, Default)]
pub(crate) struct RequestCache {
    inner: HashMap<CacheKey, CacheValue>,
}

impl RequestCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads a valid, existing entry for the cache key and automatically invalidates outdated cache entries.
    pub fn get(&mut self, key: CacheKey, new_request_id: u16) -> Option<DnsPacketBuffer> {
        match self.inner.entry(key) {
            Vacant(_) => None,
            Occupied(mut entry) => {
                let cached = entry.get_mut();
                if cached.is_valid() {
                    // todo: maybe we should not re-parse the packet on every cache hit
                    let parser = DnsParser::new(&cached.packet);
                    // We construct a version of the cached DNS reply that has up-to-date answer TTL values
                    // and is compatible with the given `new_request_id`, but we never update the cached data.
                    let updated_packet: DnsPacketBuffer = parser
                        .update_cached_packet(cached.get_remaining_ttl(), new_request_id)
                        .expect("Could not parse and reduce ttl of DNS packet answers");

                    Some(updated_packet)
                } else {
                    entry.remove_entry();
                    None
                }
            }
        }
    }

    pub fn set(&mut self, key: CacheKey, buffer: DnsPacketBuffer) {
        self.inner.insert(key, CacheValue::new(buffer));
    }
}

#[derive(PartialEq, Eq, Clone, Debug, Hash)]
pub(crate) struct CacheKey {
    /// Index of the view that the request belongs to. Views can use different upstreams.
    view: usize,
    record_type: RecordType,
    domain: String,
}

impl CacheKey {
    pub fn new(view: usize, record_type: RecordType, domain: String) -> Self {
        CacheKey {
            view,
            record_type,
            domain,
        }
    }

    pub(crate) fn from_packet(view: usize, packet: &DnsPacket) -> Self {
        CacheKey::new(
            view,
            packet.question.r#type,
            packet.question.domain_name.clone(),
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CacheValue {
    /// The point in time when the cached entry expires. We need this to quickly check if an entry can be discarded or not.
    pub(crate) expires_at: Instant,
    /// The point in time when the entry was cached. We need this to calculate how much TTL is left when updating the cached `DnsPacketBuffer` buffer.
    pub(crate) cached_at: Instant,
    /// We cache the entire original buffer
    pub(crate) packet: DnsPacketBuffer,
}

impl CacheValue {
    pub fn new(reply: DnsPacketBuffer) -> Self {
        // We use the minimum TTL over all records in the DNS answer to calculate until when
        // the cached entry should still be usable
        let parsed = DnsParser::new(&reply).parse().unwrap();
        let remaining_ttl = parsed.answers.iter().map(|a| a.meta.ttl).min().unwrap_or(0);
        let expires_at = Instant::now()
            .checked_add(Duration::from_secs(remaining_ttl as u64))
            .unwrap();

        CacheValue {
            expires_at,
            cached_at: Instant::now(),
            packet: reply,
        }
    }

    pub fn is_valid(&self) -> bool {
        Instant::now() <= self.expires_at
    }

    pub fn get_remaining_ttl(&self) -> Duration {
        Instant::now().duration_since(self.cached_at)
    }
}
