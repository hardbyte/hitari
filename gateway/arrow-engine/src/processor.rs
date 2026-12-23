//! The policies as an OTel Arrow processor, `processor:policies`.
//!
//! OTel Arrow runs one copy of a pipeline on each core, and the parts of a trace can
//! arrive on any of them. So the copies share one [`Engine`], which also outlives a pipeline
//! that is reconfigured. It has a runtime of its own, for its clock and its HTTP API.

use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use hitari_gateway::engine::{Config, Engine, Full, Kept};
use hitari_gateway::{engine_api, setting};
use linkme::distributed_slice;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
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
use tokio::sync::{Mutex, mpsc};

const URN: &str = "urn:hitari:processor:policies";

/// How often what is kept goes downstream.
const TICK: Duration = Duration::from_millis(100);
/// How much goes in one message, in the memory it takes. Its encoding is smaller, and
/// receivers take 4 MiB unless configured otherwise.
const BATCH_BYTES: usize = 2 << 20;
/// The messages of one pipeline copy that the backend has not taken yet. The rest waits here,
/// where its memory is counted.
const MOST_IN_FLIGHT: usize = 16;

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
    kept: Arc<Mutex<mpsc::UnboundedReceiver<Kept>>>,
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
    let (engine, kept) = Engine::start(config, engine_api::load(&file)?);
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
        in_flight: 0,
        unsent: 0,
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
    /// How telemetry is encoded for the engine. The codecs are only known once a message
    /// arrives.
    plan: Option<EncodingPlan>,
    started: bool,
    /// Messages that the backend has not taken yet, and the memory that counts for them.
    in_flight: usize,
    unsent: usize,
}

type Effects = local::EffectHandler<OtapPdata>;

impl LivePolicies {
    /// Hands spans or log records to the engine. The sender gets its answer right away,
    /// because the decision comes seconds later.
    async fn receive(&mut self, pdata: OtapPdata, effects: &Effects) -> Result<(), Error> {
        let signal = pdata.signal_type();
        let (context, mut payload) = pdata.into_parts();
        let plan = match self.plan {
            Some(plan) => plan,
            None => *self.plan.insert(
                effects.resolve_encoding_plan(&PdataEncoding::OTLP, EncodePolicy::default())?,
            ),
        };
        let bytes = effects.encode_owned(&mut payload, &plan).await;
        let pdata = OtapPdata::new(context, payload);
        let accepted = match bytes {
            Ok(bytes) => self.accept(signal, bytes),
            Err(error) => Err(error.to_string()),
        };
        match accepted {
            Err(error) => {
                let refused = NackMsg::new_permanent(error, pdata);
                effects.notify_nack(refused).await
            }
            Ok(Ok(())) => effects.notify_ack(AckMsg::new(pdata)).await,
            Ok(Err(Full)) => {
                let refused = NackMsg::new("too much waits for a decision", pdata);
                effects.notify_nack(refused).await
            }
        }
    }

    fn accept(&self, signal: SignalType, bytes: Bytes) -> Result<Result<(), Full>, String> {
        let engine = &self.shared.engine;
        if signal == SignalType::Logs {
            let request = ExportLogsServiceRequest::decode(bytes);
            let request = request.map_err(|error| error.to_string())?;
            return Ok(engine.accept_logs(request));
        }
        let request = ExportTraceServiceRequest::decode(bytes);
        let request = request.map_err(|error| error.to_string())?;
        Ok(engine.accept_spans(request))
    }

    /// Sends on what the engine decided to keep. One pipeline copy at a time does it.
    async fn send_kept(&mut self, effects: &Effects) -> Result<(), Error> {
        let Ok(mut kept) = self.shared.kept.clone().try_lock_owned() else {
            return Ok(());
        };
        while self.in_flight < MOST_IN_FLIGHT {
            let mut bytes = 0;
            let mut spans = ExportTraceServiceRequest::default();
            let mut records = ExportLogsServiceRequest::default();
            while bytes < BATCH_BYTES
                && let Ok(kept) = kept.try_recv()
            {
                bytes += kept.bytes;
                spans.resource_spans.extend(kept.spans);
                records.resource_logs.extend(kept.logs);
            }
            let (has_spans, has_logs) = (
                !spans.resource_spans.is_empty(),
                !records.resource_logs.is_empty(),
            );
            if !has_spans && !has_logs {
                return Ok(());
            }
            let for_logs = match (has_spans, has_logs) {
                (true, true) => bytes / 2,
                (true, false) => 0,
                (false, _) => bytes,
            };
            if has_spans {
                let message = OtlpProtoBytes::ExportTracesRequest(spans.encode_to_vec().into());
                self.send(message, bytes - for_logs, effects).await?;
            }
            if has_logs {
                let message = OtlpProtoBytes::ExportLogsRequest(records.encode_to_vec().into());
                self.send(message, for_logs, effects).await?;
            }
        }
        Ok(())
    }

    /// `bytes` is what the engine counts for it until the backend has it.
    async fn send(
        &mut self,
        message: OtlpProtoBytes,
        bytes: usize,
        effects: &Effects,
    ) -> Result<(), Error> {
        let mut pdata = OtapPdata::new_todo_context(message.into());
        let data = CallData::from_slice(&[(bytes as u64).into()]);
        effects.subscribe_to(Interests::ACKS | Interests::NACKS, data, &mut pdata);
        self.in_flight += 1;
        self.unsent += bytes;
        effects.send_message_with_source_node(pdata).await?;
        Ok(())
    }

    fn sent(&mut self, data: &CallData) {
        let bytes = data.first().map_or(0, |bytes| u64::from(*bytes)) as usize;
        self.in_flight = self.in_flight.saturating_sub(1);
        self.unsent -= bytes;
        self.shared.engine.sent(bytes);
    }
}

impl Drop for LivePolicies {
    fn drop(&mut self) {
        // The engine outlives this copy of the pipeline.
        self.shared.engine.sent(self.unsent);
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
            Message::PData(pdata) if pdata.signal_type() != SignalType::Metrics => {
                self.receive(pdata, effects).await
            }
            Message::PData(pdata) => {
                effects.send_message_with_source_node(pdata).await?;
                Ok(())
            }
            Message::Control(NodeControlMsg::TimerTick {}) => self.send_kept(effects).await,
            Message::Control(NodeControlMsg::Ack(ack)) => {
                self.sent(&ack.unwind.route.calldata);
                Ok(())
            }
            Message::Control(NodeControlMsg::Nack(nack)) => {
                // It comes back only after the retry processor gave up.
                self.sent(&nack.unwind.route.calldata);
                let counters = &self.shared.engine.counters;
                counters.forward_failures.fetch_add(1, Relaxed);
                Ok(())
            }
            Message::Control(_) => Ok(()),
        }
    }
}
