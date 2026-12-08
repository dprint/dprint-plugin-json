use dprint_core::configuration::*;
use dprint_core::generate_str_to_from;
use serde::Deserialize;
use serde::Serialize;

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

/// How to write the names of properties in JSON5 files.
#[derive(Debug, Clone, PartialEq, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuotePropsKind {
  /// Keep the names as written. (Default)
  Preserve,
  /// Remove the quotes of names that don't need them.
  AsNeeded,
  /// Quote every name in an object when one of them needs quotes, and otherwise remove them.
  Consistent,
}

generate_str_to_from![
  QuotePropsKind,
  [Preserve, "preserve"],
  [AsNeeded, "asNeeded"],
  [Consistent, "consistent"]
];

/// The quotes of strings in JSON5 files.
#[derive(Debug, Clone, PartialEq, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuoteStyle {
  /// Keep the quotes as written. (Default)
  Preserve,
  /// Always use double quotes.
  AlwaysDouble,
  /// Always use single quotes.
  AlwaysSingle,
  /// Prefer double quotes, except where single quotes need fewer escapes.
  PreferDouble,
  /// Prefer single quotes, except where double quotes need fewer escapes.
  PreferSingle,
}

generate_str_to_from![
  QuoteStyle,
  [Preserve, "preserve"],
  [AlwaysDouble, "alwaysDouble"],
  [AlwaysSingle, "alwaysSingle"],
  [PreferDouble, "preferDouble"],
  [PreferSingle, "preferSingle"]
];

generate_str_to_from![
  EofNewLineKind,
  [Always, "always"],
  [Maintain, "maintain"],
  [Never, "never"]
];
