mod blocklist;
mod cache;
mod cli;
mod config;
mod domain_rewrite;
mod recording;
mod resolution;
mod telemetry;
mod views;

use cli::ServerArgs;
use config::{Config, GeneralConfig};
use futures::stream::{self, StreamExt};
use http::{HeaderValue, Uri};
use log::{debug, error, info, warn};
use resolution::Resolver;
use std::{sync::Arc, thread::available_parallelism};
use tokio::{signal, task::JoinHandle};
use tracing::{Instrument, info_span, instrument};
use views::{View, ViewTable};

use dns::parser::DnsPacketBuffer;

#[tokio::main]
async fn main() {
    let args = ServerArgs::from_env();
    let tracer_provider = telemetry::init();

    let config = match Config::load(args.config.as_deref()) {
        Ok(config) => config,
        Err(e) => {
            error!("{e}");
            std::process::exit(1);
        }
    };

    info!(
        "Started DNS blocker on {0}::{1} [benchmark={2}]",
        config.general.bind_address, config.general.bind_port, config.general.benchmark,
    );
    info!("Options {:#?}", config.general);

    info!(
        "Number of Cores: {0}",
        available_parallelism().unwrap().get()
    );

    let views = build_views(&config).await;

    start_server_with_acceptors(config.general, views, get_acceptor_pool_size()).await;

    if let Some(provider) = tracer_provider
        && let Err(e) = provider.shutdown()
    {
        error!("Failed to flush traces on shutdown: {e}");
    }
}

/// Builds the views from the config. Blocklist URLs are fetched here, once for each view.
#[instrument(skip_all)]
async fn build_views(config: &Config) -> ViewTable {
    let mut views = Vec::with_capacity(config.view.len());
    for view_config in &config.view {
        // TODO: what about wildcard domain blocklist entries? Should *.<domain>.<tld> block any subdomain of <domain>.<tld>
        // or should blocking <domain>.<tld> just imply blocking any subdomain as well?
        let fetched = resolve_external_blocked_domains(&view_config.blocklists)
            .instrument(info_span!("view_blocklists", view.name = %view_config.name))
            .await;
        views.push(View::from_config(view_config, fetched));
    }
    ViewTable::new(views)
}

async fn start_server_with_acceptors(
    config: GeneralConfig,
    views: ViewTable,
    num_acceptor_tasks: u8,
) {
    let client_socket =
        tokio::net::UdpSocket::bind((config.bind_address.clone(), config.bind_port))
            .await
            .unwrap();
    let upstream_socket = tokio::net::UdpSocket::bind(("0.0.0.0", 0)).await.unwrap();

    let resolver = Arc::new(Resolver::new(config, views, client_socket, upstream_socket));

    let acceptor_task_handles: Vec<JoinHandle<_>> = (0..num_acceptor_tasks)
        .map(|_| {
            let resolver = Arc::clone(&resolver);

            tokio::spawn(async move {
                // Every acceptor task blocks and waits for the next UDP packet to come in...
                loop {
                    let resolver = Arc::clone(&resolver);
                    let mut buffer: DnsPacketBuffer = [0u8; 512];
                    let (_, sender) = resolver.client_socket.recv_from(&mut buffer).await.unwrap();

                    // ...and then dispatches processing that UDP packet to an independent Tokio task, so that accepting and processing
                    // are decoupled and we don't block accepting new incoming UDP packets from being processed
                    let span = info_span!(
                        "dns.request",
                        client.addr = %sender,
                        dns.id = tracing::field::Empty,
                        dns.qname = tracing::field::Empty,
                        dns.qtype = tracing::field::Empty,
                        view.id = tracing::field::Empty,
                        view.name = tracing::field::Empty,
                        dns.route = tracing::field::Empty,
                        dns.route.reason = tracing::field::Empty,
                        dns.outcome = tracing::field::Empty,
                        error = tracing::field::Empty,
                        error.message = tracing::field::Empty,
                    );
                    tokio::spawn(
                        async move {
                            resolver.process(&buffer, &sender).await;
                        }
                        .instrument(span),
                    );
                }
            })
        })
        .collect();

    match signal::ctrl_c().await {
        Ok(_) => info!("Received SIGINT, shutting down gracefully..."),
        Err(e) => error!("Error when handling SIGINT {e}"),
    };

    for handle in acceptor_task_handles {
        handle.abort();
    }
}

#[instrument(skip_all, fields(urls = domain_blacklist_uris.len()))]
async fn resolve_external_blocked_domains(domain_blacklist_uris: &[String]) -> Vec<String> {
    let valid_uris = domain_blacklist_uris
        .iter()
        .flat_map(|string| string.parse::<Uri>());

    let successful_response_bodies = stream::iter(valid_uris)
        .map(|uri| reqwest::get(uri.to_string()))
        .filter_map(|res| async move {
            let res = res.await;

            match res {
                Ok(response) => {
                    if !response.status().is_success()
                        || !response
                            .headers()
                            .get("content-type")
                            .unwrap_or(&HeaderValue::from_static("text/plain"))
                            .to_str()
                            .unwrap()
                            .starts_with("text/plain")
                    {
                        warn!(
                            "Fetching blocked domains from {} failed",
                            response.url().as_str()
                        );
                        return None;
                    }

                    let url = response.url().as_str().to_string();
                    let body = response.text().await;

                    match body {
                        Ok(text) => Some(async { (url, text) }),
                        Err(err) => {
                            warn!(
                                "Fetching blocked domains from {} failed: {:?}",
                                err.url().unwrap(),
                                err
                            );
                            None
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        "Fetching blocked domains from {} failed: {:?}",
                        err.url().unwrap(),
                        err
                    );
                    None
                }
            }
        })
        .buffer_unordered(5)
        .collect::<Vec<_>>()
        .await;

    let domains = successful_response_bodies
        .into_iter()
        .flat_map(|(url, body)| {
            let domains = blocklist::parse_blocklist(&body);

            debug!("Loaded {} blocked domains from {}", domains.len(), url);

            domains
        })
        .collect::<Vec<_>>();

    domains.iter().map(|s| s.to_string()).collect()
}

/// Returns the number of acceptor Tokio tasks to spawn, based on the number
/// of CPU cores that this application runs on.
fn get_acceptor_pool_size() -> u8 {
    available_parallelism().unwrap().get() as u8 / 2
}
