//! The trace policies as an OTel Arrow processor, `processor:policies`.
//!
//! OTel Arrow runs one copy of a pipeline on each core, and a trace's spans can arrive
//! on any of them. So the copies share one [`Engine`], which also outlives a pipeline
//! that is reconfigured. It has a runtime of its own, for its clock and its HTTP API.

use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use linkme::distributed_slice;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use otel_arrow_dfe_config::SignalType;
use otel_arrow_dfe_config::error::Error as ConfigError;
use otel_arrow_dfe_config::node::NodeUserConfig;
use otel_arrow_dfe_engine::config::ProcessorConfig;
use otel_arrow_dfe_engine::context::PipelineContext;
use otel_arrow_dfe_engine::control::{AckMsg, CallData, NackMsg, NodeControlMsg};
use otel_arrow_dfe_engine::error::Error;
use otel_arrow_dfe_engine::local::processor as local;
use otel_arrow_dfe_engine::message::Message;
use otel_arrow_dfe_engine::node::NodeId;
use otel_arrow_dfe_engine::processor::ProcessorWrapper;
use otel_arrow_dfe_engine::{
    ConsumerEffectHandlerExtension, Interests, MessageSourceLocalEffectHandlerExtension,
    ProcessorFactory, ProducerEffectHandlerExtension,
};
use otel_arrow_dfe_otap::OTAP_PROCESSOR_FACTORIES;
use otel_arrow_dfe_otap::pdata::{OtapPdata, PdataEffectHandlerExtension};
use otel_arrow_dfe_pdata::OtlpProtoBytes;
use otel_arrow_dfe_pdata_codec::{EncodePolicy, EncodingPlan, PdataEncoding};
use prost::Message as _;
use rheostat::engine::{Config, Engine, Trace};
use rheostat::{engine_api, setting};
use tokio::sync::{Mutex, mpsc};

const URN: &str = "urn:rheostat:processor:policies";

/// How often kept traces go downstream.
const TICK: Duration = Duration::from_millis(100);
/// Traces sent downstream in one message.
const BATCH: usize = 200;

#[allow(unsafe_code)]
#[distributed_slice(OTAP_PROCESSOR_FACTORIES)]
static FACTORY: ProcessorFactory<OtapPdata> = ProcessorFactory {
    name: URN,
    create: |context, node, node_config, processor_config, _capabilities| {
        create(context, node, node_config, processor_config)
    },
    validate_config: otel_arrow_dfe_config::validation::no_config,
    work_coordinators: None,
    context_declarations: None,
    wiring_contract: otel_arrow_dfe_engine::wiring_contract::WiringContract::UNRESTRICTED,
};

#[derive(Clone)]
struct Shared {
    engine: Arc<Engine>,
    kept: Arc<Mutex<mpsc::Receiver<Trace>>>,
}

/// Starts the engine for the first pipeline copy, and returns the same one to the others.
fn shared() -> anyhow::Result<Shared> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    let shared = SHARED.get_or_init(|| start().map_err(|error| format!("{error:#}")));
    shared.clone().map_err(anyhow::Error::msg)
}

fn start() -> anyhow::Result<Shared> {
    let config = Config::from_env()?;
    let file: PathBuf = setting("POLICY_FILE", "engine-policies.json".to_owned())?.into();
    let baseline = setting("BASELINE", 5.0)?;
    let address = setting("API", "0.0.0.0:8080".to_owned())?;
    let listener = std::net::TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("live-policies")
        .enable_all()
        .build()?;
    let guard = runtime.enter();
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let (engine, kept) = Engine::start(config, engine_api::load(&file, baseline));
    let router = engine_api::router(engine.clone(), file);
    runtime.spawn(async move { axum::serve(listener, router).await });
    drop(guard);
    // The engine runs for as long as the process does.
    std::mem::forget(runtime);
    Ok(Shared {
        engine,
        kept: Arc::new(Mutex::new(kept)),
    })
}

fn create(
    _context: PipelineContext,
    node: NodeId,
    node_config: Arc<NodeUserConfig>,
    processor_config: &ProcessorConfig,
) -> Result<ProcessorWrapper<OtapPdata>, ConfigError> {
    let invalid = |error: String| ConfigError::InvalidUserConfig { error };
    let shared = shared().map_err(|error| invalid(format!("{error:#}")))?;
    let processor = LivePolicies {
        shared,
        plan: None,
        started: false,
    };
    Ok(ProcessorWrapper::local(
        processor,
        node,
        node_config,
        processor_config,
    ))
}

struct LivePolicies {
    shared: Shared,
    /// How spans are encoded for the engine. The codecs are only known once a message
    /// arrives.
    plan: Option<EncodingPlan>,
    started: bool,
}

type Effects = local::EffectHandler<OtapPdata>;

impl LivePolicies {
    /// Hands the spans to the engine. The sender gets its answer right away, because the
    /// decision comes seconds later.
    async fn receive(&mut self, pdata: OtapPdata, effects: &Effects) -> Result<(), Error> {
        let (context, mut payload) = pdata.into_parts();
        let plan = match self.plan {
            Some(plan) => plan,
            None => *self.plan.insert(
                effects.resolve_encoding_plan(&PdataEncoding::OTLP, EncodePolicy::default())?,
            ),
        };
        let bytes = effects.encode_owned(&mut payload, &plan).await;
        let pdata = OtapPdata::new(context, payload);
        let request = match bytes {
            Ok(bytes) => ExportTraceServiceRequest::decode(bytes).map_err(|e| e.to_string()),
            Err(error) => Err(error.to_string()),
        };
        match request {
            Err(error) => {
                let refused = NackMsg::new_permanent(error, pdata);
                effects.notify_nack(refused).await
            }
            Ok(request) => match self.shared.engine.accept(request).await {
                Ok(()) => effects.notify_ack(AckMsg::new(pdata)).await,
                Err(_) => {
                    let refused = NackMsg::new("too many undecided spans", pdata);
                    effects.notify_nack(refused).await
                }
            },
        }
    }

    /// Sends on what the engine decided to keep. One pipeline copy at a time does it.
    async fn send_kept(&mut self, effects: &Effects) -> Result<(), Error> {
        let Ok(mut kept) = self.shared.kept.clone().try_lock_owned() else {
            return Ok(());
        };
        loop {
            let traces = std::iter::from_fn(|| kept.try_recv().ok()).take(BATCH);
            let resource_spans: Vec<_> = traces.flatten().collect();
            if resource_spans.is_empty() {
                return Ok(());
            }
            let request = ExportTraceServiceRequest { resource_spans };
            let bytes = OtlpProtoBytes::ExportTracesRequest(request.encode_to_vec().into());
            let mut pdata = OtapPdata::new_todo_context(bytes.into());
            effects.subscribe_to(Interests::NACKS, CallData::new(), &mut pdata);
            effects.send_message_with_source_node(pdata).await?;
        }
    }
}

#[async_trait(?Send)]
impl local::Processor<OtapPdata> for LivePolicies {
    async fn process(
        &mut self,
        message: Message<OtapPdata>,
        effects: &mut Effects,
    ) -> Result<(), Error> {
        if !self.started {
            self.started = true;
            let _ = effects.start_periodic_timer(TICK).await?;
        }
        match message {
            Message::PData(pdata) if pdata.signal_type() == SignalType::Traces => {
                self.receive(pdata, effects).await
            }
            Message::PData(pdata) => {
                effects.send_message_with_source_node(pdata).await?;
                Ok(())
            }
            Message::Control(NodeControlMsg::TimerTick {}) => self.send_kept(effects).await,
            Message::Control(NodeControlMsg::Nack(_)) => {
                // It comes back only after the retry processor gave up.
                let counters = &self.shared.engine.counters;
                counters.forward_failures.fetch_add(1, Relaxed);
                Ok(())
            }
            Message::Control(_) => Ok(()),
        }
    }
}
