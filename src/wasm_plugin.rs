use dprint_core::configuration::ConfigKeyMap;
use dprint_core::configuration::GlobalConfiguration;
use dprint_core::generate_plugin_code;
use dprint_core::plugins::CheckConfigUpdatesMessage;
use dprint_core::plugins::ConfigChange;
use dprint_core::plugins::FileEncoding;
use dprint_core::plugins::FileMatchingInfo;
use dprint_core::plugins::FormatError;
use dprint_core::plugins::FormatResult;
use dprint_core::plugins::PluginInfo;
use dprint_core::plugins::PluginResolveConfigurationResult;
use dprint_core::plugins::SyncFormatRequest;
use dprint_core::plugins::SyncHostFormatRequest;
use dprint_core::plugins::SyncPluginHandler;
use dprint_core::plugins::decode_file_bytes;

use super::configuration::Configuration;
use super::configuration::resolve_config;
use super::format_memory::FormatMemory;
use super::format_range::format_text_range;
use super::format_text::format_bytes;
use super::format_text::format_text;

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: [u8; 2] = [0xFF, 0xFE];
const UTF16_BE_BOM: [u8; 2] = [0xFE, 0xFF];

#[derive(Default)]
struct JsonPluginHandler {
  /// The memory to format the files with, which is reused between formats.
  memory: FormatMemory,
}

impl SyncPluginHandler<Configuration> for JsonPluginHandler {
  fn resolve_config(
    &mut self,
    config: ConfigKeyMap,
    global_config: &GlobalConfiguration,
  ) -> PluginResolveConfigurationResult<Configuration> {
    let config = resolve_config(config, global_config);
    PluginResolveConfigurationResult {
      config: config.config,
      diagnostics: config.diagnostics,
      file_matching: FileMatchingInfo {
        file_extensions: vec!["json".to_string(), "jsonc".to_string(), "json5".to_string()],
        file_names: vec![],
        additive: false,
      },
    }
  }

  fn check_config_updates(&self, _message: CheckConfigUpdatesMessage) -> Result<Vec<ConfigChange>, FormatError> {
    Ok(Vec::new())
  }

  fn plugin_info(&mut self) -> PluginInfo {
    let version = env!("CARGO_PKG_VERSION").to_string();
    PluginInfo {
      name: env!("CARGO_PKG_NAME").to_string(),
      version: version.clone(),
      config_key: "json".to_string(),
      help_url: "https://dprint.dev/plugins/json".to_string(),
      config_schema_url: format!(
        "https://plugins.dprint.dev/dprint/dprint-plugin-json/{}/schema.json",
        version
      ),
      update_url: Some("https://plugins.dprint.dev/dprint/dprint-plugin-json/latest.json".to_string()),
      supports_range_formatting: true,
      // formatting the output again can still change it in rare cases
      skip_stable_format: false,
    }
  }

  fn license_text(&mut self) -> String {
    std::str::from_utf8(include_bytes!("../LICENSE")).unwrap().into()
  }

  fn format(
    &mut self,
    request: SyncFormatRequest<Configuration>,
    _format_with_host: impl FnMut(SyncHostFormatRequest) -> FormatResult,
  ) -> FormatResult {
    if request.file_bytes.starts_with(&UTF16_LE_BOM) || request.file_bytes.starts_with(&UTF16_BE_BOM) {
      let (text, encoding) = decode_file_bytes(request.file_bytes)?;
      let result = match request.range {
        Some(range) => {
          let range = encoding.text_range(&text, range);
          format_text_range(request.file_path, &text, range, request.config, &self.memory)
        }
        None => format_text(request.file_path, &text, request.config, &self.memory),
      };
      return Ok(result.map_err(FormatError::new)?.map(|text| encoding.encode(text)));
    }

    // UTF-8 isn't decoded so that a file with bytes that aren't valid UTF-8 (ex. in a string) can
    // still be formatted
    let (bom, bytes) = match request.file_bytes.strip_prefix(&UTF8_BOM) {
      Some(bytes) => (&UTF8_BOM[..], bytes),
      None => (&[][..], &request.file_bytes[..]),
    };
    // formatting the whole file removes a byte order mark, but formatting a range only changes
    // the range, so the mark is put back on the formatted bytes
    let removes_bom = request.range.is_none() && !bom.is_empty();
    let result = match request.range {
      // range formatting finds the members to replace with a parser that needs text, so a file
      // that isn't valid UTF-8 is left as it is rather than formatting more than the range
      Some(range) => match std::str::from_utf8(bytes) {
        Ok(file_text) => {
          let encoding = if bom.is_empty() {
            FileEncoding::Utf8
          } else {
            FileEncoding::Utf8Bom
          };
          let range = encoding.text_range(file_text, range);
          format_text_range(request.file_path, file_text, range, request.config, &self.memory)
            .map(|maybe_text| maybe_text.map(|text| text.into_bytes()))
        }
        Err(_) => Ok(None),
      },
      // the bytes are formatted directly, so a file that isn't valid UTF-8 can be formatted
      None => format_bytes(request.file_path, bytes, request.config, &self.memory),
    };
    let maybe_bytes = result.map_err(FormatError::new)?;
    if removes_bom {
      // the file changes even when the text is already formatted, since the mark is removed
      return Ok(Some(maybe_bytes.unwrap_or_else(|| {
        // the mark is removed from the file's bytes rather than copying the rest of them
        let mut file_bytes = request.file_bytes;
        file_bytes.drain(..UTF8_BOM.len());
        file_bytes
      })));
    }
    Ok(maybe_bytes.map(|formatted| {
      if bom.is_empty() {
        formatted
      } else {
        [bom, &formatted].concat()
      }
    }))
  }
}

generate_plugin_code!(JsonPluginHandler, JsonPluginHandler::default());
