//! `load` sends traces to `TARGETS` and counts what comes back on port 4319. It logs the
//! count every 5 seconds, and prints it at the end.

use std::time::Duration;

use hitari::load::{Sink, generate};
use hitari::setting;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    hitari::log();
    let targets: String = setting("TARGETS", "http://localhost:4317".to_owned())?;
    let targets: Vec<_> = targets.split(',').map(str::to_owned).collect();
    let sink = Sink::default();
    tokio::spawn(sink.clone().serve("0.0.0.0:4319".parse()?));
    let watched = sink.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            tracing::info!("{}", serde_json::json!(watched.arrived()));
        }
    });
    let rate = setting("TRACES_PER_SECOND", 1000)?;
    let sent = generate(&targets, rate, setting("SECONDS", 30)?).await?;
    // The last traces still wait for their decision.
    tokio::time::sleep(Duration::from_secs(setting("SETTLE_SECONDS", 8)?)).await;
    let result = serde_json::json!({ "sent": sent, "arrived": sink.arrived() });
    println!("{result}");
    Ok(())
}
