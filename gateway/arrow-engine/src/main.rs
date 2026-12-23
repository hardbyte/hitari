//! An OTel Arrow collector with the trace policies built in as a processor.

mod processor;

use otel_arrow_dfe_config::engine::OtelDataflowSpec;
use otel_arrow_dfe_controller::Controller;
use otel_arrow_dfe_controller::startup;
// Links the crate, so that its nodes register themselves with the factory.
use otel_arrow_dfe_core_nodes as _;
use otel_arrow_dfe_otap::OTAP_PIPELINE_FACTORY;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    otel_arrow_dfe_otap::crypto::install_crypto_provider()?;
    let file = std::env::args()
        .nth(1)
        .ok_or("usage: arrow-engine <config.yaml>")?;
    let mut config = OtelDataflowSpec::from_file(&file)?;
    let cores = hitari_gateway::setting("CORES", 1)?;
    startup::apply_cli_overrides(&mut config, Some(cores), None, None);

    let controller = Controller::new(&OTAP_PIPELINE_FACTORY);
    controller.validate_engine_components(&config)?;
    let result = controller.run_forever(config);
    startup::shutdown_console_and_exit(&result)
}
