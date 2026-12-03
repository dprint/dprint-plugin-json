extern crate dprint_development;
extern crate dprint_plugin_json;

//#[macro_use] extern crate debug_here;

use std::path::PathBuf;
use std::sync::Arc;
// use std::time::Instant;

use dprint_core::configuration::*;
use dprint_development::*;
use dprint_plugin_json::configuration::resolve_config;
use dprint_plugin_json::*;

#[test]
fn test_specs() {
  //debug_here!();
  let global_config = GlobalConfiguration::default();

  run_specs(
    &PathBuf::from("./tests/specs"),
    &ParseSpecOptions {
      default_file_name: "file.json",
    },
    &RunSpecsOptions {
      fix_failures: false,
      format_twice: true,
    },
    {
      let global_config = global_config.clone();
      let memory = FormatMemory::new();
      Arc::new(move |path, file_text, range, spec_config| {
        let spec_config: ConfigKeyMap = serde_json::from_value(spec_config.clone().into()).unwrap();
        let config_result = resolve_config(spec_config, &global_config);
        ensure_no_diagnostics(&config_result.diagnostics);

        let result = match range {
          Some(range) => format_text_range(path, file_text, range, &config_result.config, &memory),
          None => format_text(path, file_text, &config_result.config, &memory),
        };
        result.map_err(|err| err.into())
      })
    },
    Arc::new(|_, _, _| panic!("tracing isn't supported")),
  )
}
