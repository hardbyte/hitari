//! `load` sends traces to `TARGETS` and counts what comes back on port 4319. It logs the
//! count every 5 seconds, and prints it at the end. It can be a backend that is down for a
//! while.

use std::time::Duration;

use hitari_gateway::load::{Sink, generate};
use hitari_gateway::setting;
use tokio::time::Instant;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    hitari_gateway::log();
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
    // Such as `20-80`, in seconds from now.
    let outage: String = setting("SINK_DOWN", String::new())?;
    if let Some((from, to)) = outage.split_once('-') {
        let (from, to) = (from.parse()?, to.parse()?);
        let (sink, started) = (sink.clone(), Instant::now());
        tokio::spawn(async move {
            tokio::time::sleep_until(started + Duration::from_secs(from)).await;
            sink.set_down(true);
            tokio::time::sleep_until(started + Duration::from_secs(to)).await;
            sink.set_down(false);
        });
    }
    let rate = setting("TRACES_PER_SECOND", 1000)?;
    let sent = generate(&targets, rate, setting("SECONDS", 30)?).await?;
    // The last traces still wait for their decision.
    tokio::time::sleep(Duration::from_secs(setting("SETTLE_SECONDS", 8)?)).await;
    let result = serde_json::json!({ "sent": sent, "arrived": sink.arrived() });
    println!("{result}");
    Ok(())
}
