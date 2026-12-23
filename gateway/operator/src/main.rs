use std::collections::HashMap;
use std::fmt::Debug;
use std::time::Duration;

use futures::StreamExt;
use hitari_gateway::setting;
use hitari_operator::engines::Images;
use hitari_operator::sync::{self, Context};
use k8s_openapi::NamespaceResourceScope;
use kube::runtime::reflector::{self, ObjectRef, Store};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client, Resource};
use serde::de::DeserializeOwned;
use tokio::task::JoinHandle;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    hitari_gateway::log();
    let client = Client::try_default().await?;
    let context = Context {
        images: Images {
            small: setting("ENGINE_IMAGE", "hitari".to_owned())?,
            arrow: setting("ARROW_ENGINE_IMAGE", "hitari-arrow".to_owned())?,
        },
        gateways: watch(&client),
        policies: watch(&client),
        allowances: watch(&client),
        boosts: watch(&client),
        client,
    };
    // An unread resource must not look like a deleted one.
    context.gateways.wait_until_ready().await?;
    context.policies.wait_until_ready().await?;
    context.allowances.wait_until_ready().await?;
    context.boosts.wait_until_ready().await?;
    tracing::info!("Started");

    let mut running: HashMap<ObjectRef<_>, JoinHandle<()>> = HashMap::new();
    let mut stop = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        running.retain(|_, task| !task.is_finished());
        for gateway in context.gateways.state() {
            let key = ObjectRef::from_obj(&*gateway);
            running
                .entry(key.clone())
                .or_insert_with(|| tokio::spawn(sync::run(context.clone(), key)));
        }
        if let Err(error) = sync::orphans(&context).await {
            tracing::warn!("{error:#}");
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = stop.recv() => return Ok(()),
        }
    }
}

/// Keeps a copy of all resources of a kind.
fn watch<K>(client: &Client) -> Store<K>
where
    K: Resource<DynamicType = (), Scope = NamespaceResourceScope>
        + Clone
        + Debug
        + DeserializeOwned
        + Send
        + Sync
        + 'static,
{
    let (store, writer) = reflector::store();
    let events = watcher(Api::<K>::all(client.clone()), watcher::Config::default());
    let mut events = Box::pin(events.default_backoff().reflect(writer));
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            if let Err(error) = event {
                tracing::warn!(kind = %K::kind(&()), %error, "Cannot watch");
            }
        }
    });
    store
}
