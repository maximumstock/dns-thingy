# dns-thingy

[![Continuous Integration](https://github.com/maximumstock/dns-thingy/actions/workflows/rust.yml/badge.svg?branch=master)](https://github.com/maximumstock/dns-thingy/actions/workflows/rust.yml)

A minimal work-in-progress content filter system based on DNS similar to [AdguardHome](https://github.com/AdguardTeam/AdGuardHome).

This project serves the purpose to learn more about the [Domain Name System](https://en.wikipedia.org/wiki/Domain_Name_System).

This workspace project consists of the following subcrates in `crates`:

- `dns` - a library crate for constructing and consuming DNS packets (currently only supports DNS over UDP)
- `dns-client` - a minimal DNS client that wraps `dns` to test resolving `A` and `CNAME` records for a given domain name
  and optionally given upstream DNS server (default `1.1.1.1`)
- `dns-block-tokio` - an async stub resolver based on Tokio

## How To Run

### From Source

You can clone this repository, install via `cargo install -p dns-block-tokio` and then run `dns-block-tokio`.

### Docker

The current CI pipeline builds and publishes Docker images (only for `linux/amd64` architecture) by pulling the image
`docker run -p 53000:53000 maximumstock2/dns-thingy:latest`

This runs `dns-block-tokio` inside the container on port 53000 and makes it available on your host machine
on port `53000` as well. Optionally, use `-p 53:53000` to map your local port `53` to be used, but that most likely requires root privileges.

At that point `dns-block-tokio` can answer DNS queries, ie. `dig google.com @127.0.0.1 @53000`.

### Tracing (Jaeger)

`dns-block-tokio` exports OpenTelemetry traces via OTLP/HTTP when `OTEL_EXPORTER_OTLP_ENDPOINT` is set. Without it, tracing export is off.
To inspect traces locally, start a Jaeger all-in-one container and point the server at it:

```bash
docker run --rm --name jaeger -p 16686:16686 -p 4318:4318 jaegertracing/all-in-one:latest
OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318 cargo run --bin dns-block-tokio
dig google.com @127.0.0.1 -p 53000
```

Then open <http://localhost:16686> and select the service `dns-thingy`. If `dns-block-tokio` itself runs in Docker,
use `OTEL_EXPORTER_OTLP_ENDPOINT=http://host.docker.internal:4318` instead.

Each request produces one `dns.request` trace with the attributes `client.addr`, `dns.id`, `dns.qname`, `dns.qtype`, `view.name` and
`dns.outcome` (`resolved`, `cache_hit`, `blocked`, `rewritten`, `refused_no_view`, `parse_error`, `upstream_error`, `no_matching_sender`).
Failed requests also carry `error=true` and `error.message`. The attributes `view.id`, `dns.route` (`rewrite`, `blocked`, `cache`, `upstream`)
and `dns.route.reason` explain how the request was handled. Child spans are:

- `parse`
- `view_select`: `client.ip`, `client.ip.canonical`, `view.candidates`, `view.id`, `view.name`, `view.match.reason` (`cidr`, `default`, `none`) and `view.match.cidr`.
- `route`: why the request was rewritten, blocked or looked up. It has `rewrite.rules`, `rewrite.applicable` (rewrites apply to `A` queries only),
  `rewrite.matched`, `rewrite.rule`, `rewrite.ip`, `rewrite.skipped` and `rewrite.would_match` (a rule exists but the query type is not `A`),
  `blocklist.size`, `blocklist.matched`, `dns.route` and `dns.route.reason`.
- `rewrite` and `filter`
- `cache_lookup`: `cache.enabled` and `cache.hit`.
- `upstream_resolve`: `upstream.addr`, `upstream.reason` (`cache_miss`, `cache_disabled`), `latency_ms` and `reply.rcode`.

Log output uses the `log` facade. Set `RUST_LOG` (for example `RUST_LOG=debug`) to change the log level.
The `dns` library crate emits `tracing` events and a `relay_query` span (`upstream.addr`, `response.bytes`) inside `upstream_resolve`.
Upstream send and receive failures show up there as `error` events. Parser details such as skipped record types appear with `RUST_LOG=info,dns=debug`.

## Configuration

All options live in a TOML config file. The only command-line flag is `--config <path>`.
Without it, `dns-block-tokio` reads `config.toml` in the working directory. If that file does not exist, the defaults apply.
If you pass `--config` and the file does not exist, `dns-block-tokio` exits with an error.

### General options

The optional `[general]` table holds the server-wide options. Every key is optional; the values below are the defaults.

```toml
[general]
bind_address = "0.0.0.0"   # address to listen on
bind_port = 53000          # port to listen on
quiet = false              # set to true to disable logging
caching = true             # set to false to disable response caching
benchmark = false          # skip forwarding and answer with a stub reply, to avoid network calls upstream
resolution_delay_ms = 500  # delay of the stub reply when benchmark = true
# recording_folder = "/tmp/rec"  # folder to save DNS query recordings to
```

### Views, Rewriting & Blocking Domains

Upstream, blocking and rewriting are configured per view in a TOML file passed with `--config`.
A view applies to the clients whose source IP is in one of its `match` entries. An entry is a CIDR block or a single IPv4 or IPv6 address. The first matching view wins.
A view without `match` is the default view and applies to every client that no other view matches.

Without a config file, or with a config file that defines no views, a single default view applies to all clients.
It forwards to `1.1.1.1:53` and neither blocks nor rewrites any domain.
If a config file defines views but none of them is a default view, clients that match no view get a `REFUSED` response.

```toml
[[view]]
name = "lan"
match = ["192.168.1.0/24", "fd00::/8", "10.0.0.5"]
upstream = "192.168.1.1:53"
blocked_domains = ["example.com"]
blocklists = ["https://raw.githubusercontent.com/hagezi/dns-blocklists/blob/main/share/ad-shield.txt"]
rewrite_a = ["nas.home:192.168.1.10", "*.lab.home:192.168.1.20"]

[[view]]
name = "default"
upstream = "1.1.1.1:53"
```

```bash
dns-block-tokio --config config.toml
```

- `upstream` is required and has the form `<ip>:<port>`.
- `rewrite_a` rewrites a domain to a hard-coded IPv4 address. Wildcards like `*.a.com` match subdomains at any depth, but not `a.com`. Only `A` records are rewritten; other record types of a rewritten domain are forwarded upstream.
- `blocked_domains` and `blocklists` block domains. A blocklist is a URL that resolves to a `text/plain` HTTP resource, similar to popular DNS blocklists online. A request for a blocked domain gets an `NXDOMAIN` response.

### Caching

Caching is enabled by default and can be disabled with `caching = false` in the `[general]` table.
When enabled, `dns-block-tokio` caches the DNS responses from your configured upstream relay based on the lowest time-to-live
values across all resource records in the DNS reponse.

## Request Flow

Syntax: https://mermaid.js.org/syntax/sequenceDiagram.html

```mermaid
sequenceDiagram
    participant user as User
    participant forwarder as dns-thingy
    participant relay as DNS Relay

    %% flow with filtering
    par flow with filtering
      user->>forwarder: dig A google.com
      activate forwarder
      forwarder->>forwarder: parse question, filter triggers
      forwarder->>forwarder: create NXDOMAIN answer with user's question ID
      forwarder->>user: return answer
      deactivate forwarder
    end

    %% flow without filtering
    par flow without filtering
      user->>forwarder: dig A google.de
      activate forwarder
      forwarder->>forwarder: parse question, filter does not trigger
      forwarder->>relay: forward original DNS question
      deactivate forwarder
      activate relay
      relay->>forwarder: DNS answer
      deactivate relay
      activate forwarder
      forwarder->>forwarder: parse answer, caching based on TTL
      forwarder->>user: return original DNS answer
      deactivate forwarder
    end
```

## References

Some reading material that was helpful:

- https://datatracker.ietf.org/doc/html/rfc1035
- https://github.com/EmilHernvall/dnsguide/blob/master/chapter1.md
- https://blog.cloudflare.com/how-to-stop-running-out-of-ephemeral-ports-and-start-to-love-long-lived-connections/
- `sudo tcpdump -ni any udp port 53000` to track incoming UDP packets
