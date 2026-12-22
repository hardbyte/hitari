pub mod demo;
pub mod engine;
pub mod engine_api;
pub mod load;
pub mod otlp;
pub mod policy;
pub mod rollout;
pub mod service;
pub mod tempo;

/// Reads a setting from the environment.
pub fn setting<T: std::str::FromStr>(name: &str, default: T) -> anyhow::Result<T> {
    match std::env::var(name) {
        Ok(value) => value
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid {name}: {value}")),
        Err(_) => Ok(default),
    }
}

/// Logs to standard output, filtered by `RUST_LOG`.
pub fn log() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env();
    tracing_subscriber::fmt()
        .with_env_filter(filter.unwrap_or("info".into()))
        .init();
}
