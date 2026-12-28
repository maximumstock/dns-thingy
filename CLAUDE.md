# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
# Build
cargo build --all-features --all-targets

# Test (all crates)
cargo test --all-features --all-targets -- --nocapture

# Single test
cargo test -p <crate-name> <test_name>

# Lint (clippy treats warnings as errors)
cargo fmt && cargo clippy -- -D warnings

# Dev (auto-rebuild on change, requires cargo-watch)
make dev

# Benchmark (criterion, dns crate only)
cargo bench -p dns

# Run server manually
cargo run --bin dns-block-tokio
```

## Architecture

Cargo workspace with three crates in `crates/`:

**`dns`** — core library. All DNS protocol types live in `protocol/` (Header, Question, ResourceRecord, RecordType, ResponseCode). `parser.rs` contains `DnsParser` which reads a fixed `[u8; 512]` buffer (`DnsPacketBuffer`) sequentially. `serialize.rs` builds raw response packets. `resolver.rs` provides both sync and async helpers to send/receive DNS queries over UDP. `filter.rs` has `is_domain_blacklisted` — currently a stub (hardcoded to `google.de`).

**`dns-block-tokio`** — async stub resolver / DNS proxy server. Spawns `N/2` acceptor Tokio tasks (where N = CPU cores), each sharing a single bound `UdpSocket` via `Arc`. Per-request processing is spawned as a separate task. Flow: parse incoming packet → check filter → check cache → forward to upstream DNS relay → cache response → reply to client. Shared state: `RequestCache` (TTL-based, keyed by domain + record type) and `RequestAssociationMap` (maps in-flight request IDs back to originating client addresses). CLI args parsed via `clap` in `cli.rs`.

**`dns-client`** — thin CLI wrapper around `dns::resolver::resolve_domain` for manual testing.

### Key design details

- DNS packets are always exactly 512 bytes (`DnsPacketBuffer = [u8; 512]`).
- Cache reuse works by mutating TTL fields in-place in the raw buffer (`DnsParser::update_cached_packet`), avoiding re-serialization.
- Only the first question in a DNS query is processed (multi-question queries are not widely supported by nameservers).
- Unimplemented record types are parsed as `ResourceRecordData::Unknown` — the parser advances past the data rather than failing.

## Deployment targets

Cross-compile for Raspberry Pi (`armv7-unknown-linux-musleabihf`) via `make deploy-nixpi` and for x86 Linux (`x86_64-unknown-linux-musl`) via `make deploy-fishtank`. Both deploy via `rsync` + SSH `systemctl restart dns-thingy`.
