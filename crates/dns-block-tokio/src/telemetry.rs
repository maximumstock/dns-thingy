//! Logging and OTLP trace export setup.

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig};
use opentelemetry_sdk::{Resource, trace::SdkTracerProvider};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

const OTLP_ENDPOINT_ENV: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// Installs the global subscriber. This also routes `log` records into `tracing`.
/// Spans are exported via OTLP/HTTP only if `OTEL_EXPORTER_OTLP_ENDPOINT` is set.
/// The caller must call `shutdown` on the returned provider to flush pending spans.
pub fn init() -> Option<SdkTracerProvider> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let registry = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer());

    if std::env::var_os(OTLP_ENDPOINT_ENV).is_none() {
        registry.init();
        return None;
    }

    let exporter = SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .build()
        .expect("Failed to create OTLP span exporter");
    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(Resource::builder().with_service_name("dns-thingy").build())
        .build();
    let tracer = provider.tracer("dns-thingy");

    registry
        .with(tracing_opentelemetry::layer().with_tracer(tracer))
        .init();
    Some(provider)
}
