use dprint_core::configuration::*;
use dprint_core::generate_str_to_from;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrailingCommaKind {
  /// Always format with trailing commas. Beware: trailing commas can cause many JSON parsers to fail.
  Always,
  /// Use trailing commas in JSONC and JSON5 files and do not use trailing commas in JSON files. Beware: trailing commas can cause some JSONC parsers to fail.
  Jsonc,
  /// Keep the trailing comma if it exists. (Default)
  Maintain,
  /// Never format with trailing commas.
  Never,
}

generate_str_to_from![
  TrailingCommaKind,
  [Always, "always"],
  [Maintain, "maintain"],
  [Never, "never"],
  [Jsonc, "jsonc"]
];

#[derive(Debug, Clone, PartialEq, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EofNewLineKind {
  /// Always end the file with a newline. (Default)
  Always,
  /// End the file with a newline only when it already ends with one.
  Maintain,
  /// Never end the file with a newline.
  Never,
}

generate_str_to_from![
  EofNewLineKind,
  [Always, "always"],
  [Maintain, "maintain"],
  [Never, "never"]
];
