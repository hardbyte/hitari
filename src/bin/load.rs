//! `load` sends traces to `TARGETS` and counts what comes back on port 4319.

use std::time::Duration;

use rheostat::load::{Sink, generate};
use rheostat::setting;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    rheostat::log();
    let targets: String = setting("TARGETS", "http://localhost:4317".to_owned())?;
    let targets: Vec<_> = targets.split(',').map(str::to_owned).collect();
    let sink = Sink::default();
    tokio::spawn(sink.clone().serve("0.0.0.0:4319".parse()?));
    let rate = setting("TRACES_PER_SECOND", 1000)?;
    let sent = generate(&targets, rate, setting("SECONDS", 30)?).await?;
    // The last traces still wait for their decision.
    tokio::time::sleep(Duration::from_secs(setting("SETTLE_SECONDS", 8)?)).await;
    let result = serde_json::json!({ "sent": sent, "arrived": sink.arrived() });
    println!("{result}");
    Ok(())
}
