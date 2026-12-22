//! What runs the engines of a pipeline: a ConfigMap with the policies in force, a Secret
//! with the token for the engines' API, a Service and a Deployment.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use anyhow::Context;
use hitari::engine::Version;
use hitari::policy::{Baseline, PolicySet};
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Secret, Service};
use kube::api::{Patch, PatchParams, PostParams};
use kube::{Api, Client, Resource, ResourceExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::crd::{EngineKind, Pipeline};

const MANAGER: &str = "hitari-operator";
const ARROW_CONFIG: &str = include_str!("../../config/arrow-engine.yaml");

/// The images for pipelines that name none.
#[derive(Clone)]
pub struct Images {
    pub small: String,
    pub arrow: String,
}

/// What the ConfigMap holds. Engines read `version` and `set` from it when they start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    #[serde(flatten)]
    pub version: Version,
    /// The last version number that was given out.
    pub last: u64,
}

pub fn name(pipeline: &Pipeline) -> String {
    format!("{}-engines", pipeline.name_any())
}

/// `host:port` of the engines' API.
pub fn address(pipeline: &Pipeline) -> String {
    let namespace = pipeline.namespace().unwrap_or_default();
    format!("{}.{namespace}.svc:8080", name(pipeline))
}

pub async fn read(client: &Client, pipeline: &Pipeline) -> anyhow::Result<Option<Saved>> {
    let configs = api::<ConfigMap>(client, pipeline);
    let config = configs.get_opt(&name(pipeline)).await?;
    let Some(data) = config.and_then(|config| config.data) else {
        return Ok(None);
    };
    let saved = data.get("policies.json").context("no policies.json")?;
    Ok(Some(serde_json::from_str(saved)?))
}

/// A first set of policies, for a pipeline that has none yet.
pub fn first(baseline: Baseline, policies: BTreeMap<String, hitari::policy::Policy>) -> Saved {
    Saved {
        version: Version {
            version: 1,
            set: PolicySet { baseline, policies },
        },
        last: 1,
    }
}

pub async fn save(client: &Client, pipeline: &Pipeline, saved: &Saved) -> anyhow::Result<()> {
    let config = json!({
        "metadata": metadata(pipeline),
        "data": {
            "policies.json": serde_json::to_string_pretty(saved)?,
            "arrow-engine.yaml": ARROW_CONFIG
                .replace("http://backend:4317", &pipeline.spec.forward_to),
        },
    });
    apply::<ConfigMap>(client, pipeline, config).await?;
    Ok(())
}

/// Makes the token once. Deleting the Secret replaces it.
pub async fn token(client: &Client, pipeline: &Pipeline) -> anyhow::Result<String> {
    let secrets = api::<Secret>(client, pipeline);
    let secret = match secrets.get_opt(&name(pipeline)).await? {
        Some(secret) => secret,
        None => {
            let token = format!("{:032x}", rand::random::<u128>());
            let secret = json!({
                "metadata": metadata(pipeline),
                "stringData": { "token": token },
            });
            let secret = serde_json::from_value(secret)?;
            secrets.create(&PostParams::default(), &secret).await?
        }
    };
    let token = secret.data.unwrap_or_default().remove("token");
    let token = token.context("the Secret has no token")?;
    Ok(String::from_utf8(token.0)?)
}

/// Returns how many engines are ready.
pub async fn deploy(
    client: &Client,
    pipeline: &Pipeline,
    images: &Images,
    token: &str,
    wait_ms: u128,
) -> anyhow::Result<i32> {
    apply::<Service>(client, pipeline, service(pipeline)).await?;
    let deployment = deployment(pipeline, images, token, wait_ms);
    let deployment: Deployment = apply(client, pipeline, deployment).await?;
    let status = deployment.status.unwrap_or_default();
    Ok(status.ready_replicas.unwrap_or(0))
}

fn service(pipeline: &Pipeline) -> Value {
    json!({
        "metadata": metadata(pipeline),
        "spec": {
            // Headless, so that the collectors in front and the operator see every engine.
            "clusterIP": "None",
            "selector": labels(pipeline),
            "ports": [
                { "name": "otlp-grpc", "port": 4317 },
                { "name": "api", "port": 8080 },
            ],
        },
    })
}

fn deployment(pipeline: &Pipeline, images: &Images, token: &str, wait_ms: u128) -> Value {
    let spec = &pipeline.spec;
    let (image, command) = match spec.engine {
        EngineKind::Small => (&images.small, vec!["hitari-engine"]),
        EngineKind::Arrow => (
            &images.arrow,
            vec!["arrow-engine", "/policies/arrow-engine.yaml"],
        ),
    };
    let memory = spec.pending_mib + spec.history_mib + 256;
    let resources = match &spec.resources {
        Some(resources) => json!(resources),
        None => json!({
            "requests": { "cpu": "100m", "memory": format!("{memory}Mi") },
            "limits": { "memory": format!("{}Mi", memory * 3 / 2) },
        }),
    };
    let mut hash = DefaultHasher::new();
    (token, &spec.forward_to).hash(&mut hash);
    json!({
        "metadata": metadata(pipeline),
        "spec": {
            "replicas": spec.replicas,
            "selector": { "matchLabels": labels(pipeline) },
            "template": {
                "metadata": {
                    "labels": labels(pipeline),
                    // Engines read these only when they start.
                    "annotations": { "hitari.dev/settings": format!("{:016x}", hash.finish()) },
                },
                "spec": {
                    "automountServiceAccountToken": false,
                    // An engine that stops gets nothing new, and has this long to decide on
                    // what it holds. Log records can wait for six times the decision wait.
                    "terminationGracePeriodSeconds": wait_ms * 6 / 1000 + 15,
                    "securityContext": {
                        "runAsNonRoot": true,
                        "runAsUser": 65532,
                        "runAsGroup": 65532,
                        "fsGroup": 65532,
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "containers": [{
                        "name": "engine",
                        "image": spec.image.as_ref().unwrap_or(image),
                        "command": command,
                        "workingDir": "/data",
                        "env": [
                            { "name": "FORWARD_TO", "value": spec.forward_to },
                            { "name": "FIRST_POLICIES", "value": "/policies/policies.json" },
                            { "name": "DECISION_WAIT_MS", "value": wait_ms.to_string() },
                            { "name": "PENDING_MIB", "value": spec.pending_mib.to_string() },
                            { "name": "HISTORY_MIB", "value": spec.history_mib.to_string() },
                            { "name": "API_TOKEN", "valueFrom": { "secretKeyRef": {
                                "name": name(pipeline), "key": "token",
                            } } },
                        ],
                        "ports": [
                            { "name": "otlp-grpc", "containerPort": 4317 },
                            { "name": "api", "containerPort": 8080 },
                        ],
                        "readinessProbe": {
                            "httpGet": { "path": "/ready", "port": "api" },
                            "periodSeconds": 5,
                        },
                        "lifecycle": { "preStop": { "sleep": {
                            "seconds": wait_ms * 6 / 1000 + 10,
                        } } },
                        "resources": resources,
                        "securityContext": {
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"] },
                        },
                        "volumeMounts": [
                            { "name": "policies", "mountPath": "/policies", "readOnly": true },
                            { "name": "data", "mountPath": "/data" },
                        ],
                    }],
                    "volumes": [
                        { "name": "policies", "configMap": { "name": name(pipeline) } },
                        { "name": "data", "emptyDir": {} },
                    ],
                },
            },
        },
    })
}

fn labels(pipeline: &Pipeline) -> Value {
    json!({
        "app.kubernetes.io/name": "hitari-engine",
        "app.kubernetes.io/instance": pipeline.name_any(),
    })
}

fn metadata(pipeline: &Pipeline) -> Value {
    json!({
        "name": name(pipeline),
        "labels": labels(pipeline),
        "ownerReferences": [pipeline.controller_owner_ref(&())],
    })
}

fn api<K>(client: &Client, pipeline: &Pipeline) -> Api<K>
where
    K: Resource<DynamicType = (), Scope = k8s_openapi::NamespaceResourceScope>,
{
    let namespace = pipeline.namespace().unwrap_or_default();
    Api::namespaced(client.clone(), &namespace)
}

/// Creates the object or corrects the fields that the operator sets.
async fn apply<K>(client: &Client, pipeline: &Pipeline, mut object: Value) -> anyhow::Result<K>
where
    K: Resource<DynamicType = (), Scope = k8s_openapi::NamespaceResourceScope>
        + Clone
        + std::fmt::Debug
        + serde::de::DeserializeOwned,
{
    object["apiVersion"] = json!(K::api_version(&()));
    object["kind"] = json!(K::kind(&()));
    let params = PatchParams::apply(MANAGER).force();
    api::<K>(client, pipeline)
        .patch(&name(pipeline), &params, &Patch::Apply(&object))
        .await
        .with_context(|| format!("cannot apply the {}", K::kind(&())))
}
