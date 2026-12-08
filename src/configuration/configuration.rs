use dprint_core::configuration::NewLineKind;
use serde::Deserialize;
use serde::Serialize;

use super::types::EofNewLineKind;
use super::types::QuotePropsKind;
use super::types::QuoteStyle;
use super::types::TrailingCommaKind;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Configuration {
  pub line_width: u32,
  pub use_tabs: bool,
  pub indent_width: u8,
  pub new_line_kind: NewLineKind,
  pub eof_new_line: EofNewLineKind,
  #[serde(rename = "commentLine.forceSpaceAfterSlashes")]
  pub comment_line_force_space_after_slashes: bool,
  pub ignore_node_comment_text: String,
  #[serde(rename = "array.preferSingleLine")]
  pub array_prefer_single_line: bool,
  #[serde(rename = "object.preferSingleLine")]
  pub object_prefer_single_line: bool,
  pub space_surrounding_properties: bool,
  #[serde(rename = "packageJson.applyConventions")]
  pub package_json_apply_conventions: bool,
  pub trailing_commas: TrailingCommaKind,
  /// Glob patterns matched against the end of a file path to treat the file as JSONC.
  ///
  /// Brace groups (ex. `{a,b}`) are expanded when resolving the configuration, so
  /// they aren't supported here.
  pub json_trailing_comma_files: Vec<String>,
  #[serde(rename = "json5.quoteProps")]
  pub json5_quote_props: QuotePropsKind,
  #[serde(rename = "json5.quoteStyle")]
  pub json5_quote_style: QuoteStyle,
}
