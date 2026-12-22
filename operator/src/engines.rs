//! What runs the engines of a pipeline: a ConfigMap with the policies in force, a Secret
//! with the token for the engines' API, a Service and a Deployment.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use anyhow::Context;
use hitari::engine::Version;
use hitari::policy::PolicySet;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{ConfigMap, Secret, Service};
use k8s_openapi::api::policy::v1::PodDisruptionBudget;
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

/// What the ConfigMap holds, if it can be read, and its resource version.
pub async fn read(
    client: &Client,
    pipeline: &Pipeline,
) -> anyhow::Result<(Option<Saved>, Option<String>)> {
    let configs = api::<ConfigMap>(client, pipeline);
    let Some(config) = configs.get_opt(&name(pipeline)).await? else {
        return Ok((None, None));
    };
    let resource_version = config.resource_version();
    let data = config.data.unwrap_or_default();
    let saved = data.get("policies.json").context("no policies.json");
    let saved = saved.and_then(|saved| Ok(serde_json::from_str(saved)?));
    let saved = saved
        .inspect_err(|error| tracing::error!("The saved policies are unreadable: {error:#}"))
        .ok();
    Ok((saved, resource_version))
}

/// A set of policies for a pipeline that has none saved.
pub fn first(
    pipeline: &Pipeline,
    policies: BTreeMap<String, hitari::policy::Policy>,
    now: u64,
) -> Saved {
    // Engines tell versions apart by number. If what was saved is lost, they may run any
    // number until now, and the time in seconds is higher than what counting gets to.
    let had_one = pipeline.status.as_ref().and_then(|status| status.version);
    let version = had_one.map_or(1, |_| now);
    Saved {
        version: Version {
            version,
            set: PolicySet {
                baseline: pipeline.spec.baseline,
                policies,
            },
        },
        last: version,
    }
}

/// Fails with a conflict if someone else wrote since `resource_version`. Returns the new one.
pub async fn save(
    client: &Client,
    pipeline: &Pipeline,
    saved: &Saved,
    resource_version: Option<&str>,
) -> Result<Option<String>, kube::Error> {
    let mut metadata = metadata(pipeline);
    if let Some(version) = resource_version {
        metadata["resourceVersion"] = json!(version);
    }
    let config = json!({
        "metadata": metadata,
        "data": {
            "policies.json": serde_json::to_string_pretty(saved).map_err(kube::Error::SerdeError)?,
            "arrow-engine.yaml": ARROW_CONFIG
                .replace("http://backend:4317", &pipeline.spec.forward_to),
        },
    });
    let config = apply::<ConfigMap>(client, pipeline, config).await?;
    Ok(config.resource_version())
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
    let applied = apply::<Service>(client, pipeline, service(pipeline)).await;
    applied.context("cannot apply the Service")?;
    // A drain takes one engine at a time, and can take the only one.
    let budget = json!({
        "metadata": metadata(pipeline),
        "spec": {
            "maxUnavailable": 1,
            "selector": { "matchLabels": labels(pipeline) },
        },
    });
    let applied = apply::<PodDisruptionBudget>(client, pipeline, budget).await;
    applied.context("cannot apply the PodDisruptionBudget")?;
    let deployment = deployment(pipeline, images, token, wait_ms);
    let applied = apply::<Deployment>(client, pipeline, deployment).await;
    let deployment = applied.context("cannot apply the Deployment")?;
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
    let memory = format!("{}Mi", spec.memory_mib);
    let resources = match &spec.resources {
        Some(resources) => json!(resources),
        None => json!({
            // Memory is filled during an outage, so the node has to have it.
            "requests": { "cpu": "100m", "memory": memory },
            "limits": { "memory": memory },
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
                    // Not required, so that a small cluster can run them too.
                    "topologySpreadConstraints": [{
                        "maxSkew": 1,
                        "topologyKey": "kubernetes.io/hostname",
                        "whenUnsatisfiable": "ScheduleAnyway",
                        "labelSelector": { "matchLabels": labels(pipeline) },
                    }],
                    "containers": [{
                        "name": "engine",
                        "image": spec.image.as_ref().unwrap_or(image),
                        "command": command,
                        "workingDir": "/data",
                        "env": [
                            { "name": "FORWARD_TO", "value": spec.forward_to },
                            { "name": "FIRST_POLICIES", "value": "/policies/policies.json" },
                            { "name": "DECISION_WAIT_MS", "value": wait_ms.to_string() },
                            { "name": "MEMORY_MIB", "value": spec.memory_mib.to_string() },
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
async fn apply<K>(client: &Client, pipeline: &Pipeline, mut object: Value) -> Result<K, kube::Error>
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
}
