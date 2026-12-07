use dprint_core::plugins::is_same_text;
use std::borrow::Cow;
use std::path::Path;

use super::configuration::Configuration;
use super::configuration::TrailingCommaKind;
use super::format_memory::FormatMemory;
use super::glob;
use super::package_json;
use crate::streaming::FormatStreamingOptions;
use crate::streaming::StreamError;
use crate::streaming::format_streaming;

/// Error that occurs while formatting.
///
/// The [`Display`](std::fmt::Display) output is a formatted diagnostic, while
/// the underlying [`StreamError`] can be recovered via [`FormatError::stream_error`].
#[derive(Debug, thiserror::Error)]
#[error("{diagnostic}")]
pub struct FormatError {
  diagnostic: String,
  // not the error's source, since the diagnostic already has its message and dprint would show
  // the message again after the diagnostic
  error: StreamError,
}

impl FormatError {
  fn new(error: StreamError, bytes: &[u8]) -> Self {
    // the diagnostic needs text, so measure the positions in it for when the bytes aren't valid UTF-8
    let text = String::from_utf8_lossy(bytes);
    let position = |byte_index: usize| match &text {
      Cow::Borrowed(_) => byte_index,
      Cow::Owned(_) => String::from_utf8_lossy(&bytes[..byte_index]).len(),
    };
    let range = (position(error.start), position(error.end));
    let diagnostic = dprint_core::formatting::utils::string_utils::format_diagnostic(Some(range), error.message, &text);
    FormatError { diagnostic, error }
  }

  /// The error message without position or source highlight (ex. `Unexpected token`).
  pub fn message(&self) -> String {
    self.error.message.to_string()
  }

  /// The syntax error that caused this formatting error.
  pub fn stream_error(&self) -> &StreamError {
    &self.error
  }
}

/// Formats a file, returning `None` when it's already formatted.
///
/// The memory is what formatting works in, which is reused between files, so keep one around
/// for all of them (ex. `FormatMemory::new()`).
pub fn format_text(
  path: &Path,
  text: &str,
  config: &Configuration,
  memory: &FormatMemory,
) -> Result<Option<String>, FormatError> {
  let result = format_text_inner(path, text, config, None, memory)?;
  if is_same_text(&result, text) {
    Ok(None)
  } else {
    Ok(Some(result))
  }
}

/// Formats the bytes of a file, which don't need to be valid UTF-8, returning `None` when they're
/// already formatted.
///
/// Bytes that aren't valid UTF-8 (ex. within a string) are kept as they are. The `package.json`
/// conventions are only applied to text that's valid UTF-8.
pub fn format_bytes(
  path: &Path,
  bytes: &[u8],
  config: &Configuration,
  memory: &FormatMemory,
) -> Result<Option<Vec<u8>>, FormatError> {
  let result = format_bytes_inner(path, bytes, config, None, memory)?;
  if is_same_text(&result, bytes) {
    Ok(None)
  } else {
    Ok(Some(result))
  }
}

/// Formats a file, only applying the `package.json` conventions to the sections that are the
/// values of the top level properties at the provided indexes when given any.
pub(crate) fn format_text_inner(
  path: &Path,
  text: &str,
  config: &Configuration,
  package_json_sections: Option<&[usize]>,
  memory: &FormatMemory,
) -> Result<String, FormatError> {
  let bytes = format_bytes_inner(path, text.as_bytes(), config, package_json_sections, memory)?;
  // the formatter only moves the input's bytes around and adds ASCII, so valid UTF-8 stays valid
  Ok(String::from_utf8(bytes).expect("formatted output is valid UTF-8"))
}

fn format_bytes_inner(
  path: &Path,
  bytes: &[u8],
  config: &Configuration,
  package_json_sections: Option<&[usize]>,
  memory: &FormatMemory,
) -> Result<Vec<u8>, FormatError> {
  let bytes = bytes.strip_prefix(BOM.as_bytes()).unwrap_or(bytes);
  let bytes = if config.package_json_apply_conventions && package_json::is_package_json_file(path) {
    // the conventions need to parse the text, so they can't apply to text that isn't valid UTF-8
    match std::str::from_utf8(bytes) {
      Ok(text) => {
        let text = match package_json_sections {
          Some(sections) => package_json::apply_conventions_to_sections(text, config, sections),
          None => package_json::apply_conventions(text, config),
        };
        match text {
          Cow::Borrowed(text) => Cow::Borrowed(text.as_bytes()),
          Cow::Owned(text) => Cow::Owned(text.into_bytes()),
        }
      }
      Err(_) => Cow::Borrowed(bytes),
    }
  } else {
    Cow::Borrowed(bytes)
  };
  // only used for jsonc trailing commas, so avoid matching the path otherwise
  let is_jsonc = config.trailing_commas == TrailingCommaKind::Jsonc && is_jsonc_file(path, config);
  let options = FormatStreamingOptions {
    is_jsonc,
    is_json5: is_json5_file(path),
  };
  format_streaming(&bytes, config, options, memory).map_err(|err| FormatError::new(err, &bytes))
}

const BOM: &str = "\u{FEFF}";

pub(crate) fn strip_bom(text: &str) -> &str {
  text.strip_prefix(BOM).unwrap_or(text)
}

fn is_json5_file(path: &Path) -> bool {
  path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json5"))
}

/// Whether the file allows trailing commas.
fn is_jsonc_file(path: &Path, config: &Configuration) -> bool {
  fn has_jsonc_extension(path: &Path) -> bool {
    path
      .extension()
      .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonc") || ext.eq_ignore_ascii_case("json5"))
  }

  fn is_special_json_file(path: &Path, config: &Configuration) -> bool {
    if config.json_trailing_comma_files.is_empty() {
      return false;
    }

    let path = path.to_string_lossy();
    config
      .json_trailing_comma_files
      .iter()
      .any(|pattern| glob::matches_path_end(pattern, &path))
  }

  has_jsonc_extension(path) || is_special_json_file(path, config)
}

#[cfg(test)]
mod tests {
  use crate::FormatMemory;
  use std::path::PathBuf;

  use crate::configuration::ConfigurationBuilder;
  use crate::configuration::EofNewLineKind;
  use crate::configuration::QuotePropsKind;
  use crate::configuration::TrailingCommaKind;

  use super::super::configuration::resolve_config;
  use super::*;
  use dprint_core::configuration::*;

  #[test]
  fn should_error_on_syntax_diagnostic() {
    let global_config = GlobalConfiguration::default();
    let config = resolve_config(ConfigKeyMap::new(), &global_config).config;
    let message = format_text(Path::new("."), "{ &*&* }", &config, &FormatMemory::new())
      .err()
      .unwrap()
      .to_string();
    assert_eq!(
      message,
      concat!("Line 1, column 3: Unexpected token\n", "\n", "  { &*&* }\n", "    ~")
    );
  }

  #[test]
  fn no_panic_diagnostic_at_multibyte_char() {
    let global_config = GlobalConfiguration::default();
    let config = resolve_config(ConfigKeyMap::new(), &global_config).config;
    let message = format_text(Path::new("."), "{ \"a\":\u{200b}5 }", &config, &FormatMemory::new())
      .err()
      .unwrap()
      .to_string();
    assert_eq!(
      message,
      "Line 1, column 7: Unexpected token\n\n  { \"a\":\u{200b}5 }\n        ~"
    );
  }

  #[test]
  fn no_panic_diagnostic_multiple_values() {
    let global_config = GlobalConfiguration::default();
    let config = resolve_config(ConfigKeyMap::new(), &global_config).config;
    let message = format_text(Path::new("."), "{},\n", &config, &FormatMemory::new())
      .err()
      .unwrap()
      .to_string();
    assert_eq!(
      message,
      "Line 1, column 3: Text cannot contain more than one JSON value\n\n  {},\n    ~"
    );
  }

  #[test]
  fn diagnostic_has_message_once() {
    let global_config = GlobalConfiguration::default();
    let config = resolve_config(ConfigKeyMap::new(), &global_config).config;
    let err = format_text(Path::new("."), "{ & }", &config, &FormatMemory::new())
      .err()
      .unwrap();
    // dprint shows an error followed by its sources, so a source would repeat the message
    assert!(std::error::Error::source(&err).is_none());
    assert_eq!(err.to_string(), "Line 1, column 3: Unexpected token\n\n  { & }\n    ~");
  }

  #[test]
  fn test_is_jsonc_file() {
    let config = ConfigurationBuilder::new()
      .json_trailing_comma_files(vec!["tsconfig.json".to_string(), ".vscode/settings.json".to_string()])
      .build();
    assert!(!is_jsonc_file(&PathBuf::from("/asdf.json"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/asdf.jsonc"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/ASDF.JSONC"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/asdf.json5"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/tsconfig.json"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/test/.vscode/settings.json"), &config));
    assert!(!is_jsonc_file(&PathBuf::from("/test/vscode/settings.json"), &config));
    if cfg!(windows) {
      assert!(is_jsonc_file(&PathBuf::from("test\\.vscode\\settings.json"), &config));
    }
  }

  #[test]
  fn test_is_jsonc_file_globs() {
    let config = ConfigurationBuilder::new()
      .json_trailing_comma_files(vec!["{j,t}sconfig*.json".to_string(), ".vscode/*.json".to_string()])
      .build();
    assert!(is_jsonc_file(&PathBuf::from("/tsconfig.json"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/a/jsconfig.json"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/a/tsconfig.lib.prod.json"), &config));
    assert!(!is_jsonc_file(&PathBuf::from("/a/psconfig.json"), &config));
    assert!(is_jsonc_file(&PathBuf::from("/a/.vscode/tasks.json"), &config));
    assert!(!is_jsonc_file(&PathBuf::from("/a/.vscode/sub/tasks.json"), &config));
    assert!(!is_jsonc_file(&PathBuf::from("/a/vscode/tasks.json"), &config));
    assert!(is_jsonc_file(&PathBuf::from("C:\\a\\.vscode\\launch.json"), &config));
  }

  #[test]
  fn package_json_listed_as_a_trailing_comma_file() {
    // opting package.json into jsonc is the caller's business; the conventions still apply, and
    // the two compose into a reordered file with the trailing comma that was asked for
    let config = ConfigurationBuilder::new()
      .json_trailing_comma_files(vec!["package.json".to_string()])
      .trailing_commas(TrailingCommaKind::Jsonc)
      .build();
    let text = "{\n  \"version\": \"1.0.0\",\n  \"name\": \"a\"\n}\n";
    let output = format_text(Path::new("/package.json"), text, &config, &FormatMemory::new())
      .unwrap()
      .unwrap();
    assert_eq!(output, "{\n  \"name\": \"a\",\n  \"version\": \"1.0.0\",\n}\n");
  }

  #[test]
  fn package_json_that_fails_to_parse_reports_the_usual_diagnostic() {
    // text that doesn't parse is handed straight back by the conventions, so the positions in the
    // message are the ones the author wrote
    let global_config = GlobalConfiguration::default();
    let config = resolve_config(ConfigKeyMap::new(), &global_config).config;
    let message = format_text(Path::new("/package.json"), "{ &*&* }", &config, &FormatMemory::new())
      .err()
      .unwrap()
      .to_string();
    assert_eq!(
      message,
      concat!("Line 1, column 3: Unexpected token\n", "\n", "  { &*&* }\n", "    ~")
    );
  }

  #[test]
  fn eof_new_line_maintain_whitespace() {
    // the spec files can't express these since they normalize newlines and editors trim trailing spaces
    let config = ConfigurationBuilder::new()
      .eof_new_line(EofNewLineKind::Maintain)
      .new_line_kind(NewLineKind::Auto)
      .build();
    assert_eq!(format(&config, "{\"a\":1}\r\n"), "{ \"a\": 1 }\r\n");
    assert_eq!(format(&config, "{\"a\":1}\r\n\r\n"), "{ \"a\": 1 }\r\n");
    assert_eq!(format(&config, "{\"a\":1}  "), "{ \"a\": 1 }");
    assert_eq!(format(&config, "{\"a\":1}\n  "), "{ \"a\": 1 }\n");
    assert_eq!(format(&config, "\u{FEFF}{\"a\":1}"), "{ \"a\": 1 }");

    let config = ConfigurationBuilder::new()
      .eof_new_line(EofNewLineKind::Maintain)
      .build();
    assert_eq!(format(&config, "{\"a\":1}\r"), "{ \"a\": 1 }\n");
  }

  #[test]
  fn eof_new_line_never_crlf() {
    let config = ConfigurationBuilder::new()
      .eof_new_line(EofNewLineKind::Never)
      .new_line_kind(NewLineKind::Auto)
      .build();
    assert_eq!(format(&config, "{\r\n  \"a\": 1\r\n}\r\n"), "{\r\n  \"a\": 1\r\n}");
  }

  #[test]
  fn should_strip_bom() {
    for input_text in ["\u{FEFF}{}", "\u{FEFF}{ }"] {
      let global_config = GlobalConfiguration::default();
      let config = resolve_config(ConfigKeyMap::new(), &global_config).config;
      let output_text = format_text(Path::new("."), input_text, &config, &FormatMemory::new())
        .unwrap()
        .unwrap();
      assert_eq!(output_text, "{}\n");
    }
  }

  #[test]
  fn escapes_raw_control_chars_in_strings() {
    // json doesn't allow these unescaped in strings (https://github.com/dprint/dprint-plugin-json/issues/63)
    let config = ConfigurationBuilder::new().build();
    assert_eq!(format(&config, "\"a\nb\""), "\"a\\nb\"\n");
    assert_eq!(format(&config, "\"a\r\nb\""), "\"a\\r\\nb\"\n");
    assert_eq!(format(&config, "\"a\tb\u{08}\u{0C}\""), "\"a\\tb\\b\\f\"\n");
    assert_eq!(
      format(&config, "\"a\u{00}\u{1B}\u{1F}\""),
      "\"a\\u0000\\u001b\\u001f\"\n"
    );
    assert_eq!(format(&config, "'a\"\n\\'b'"), "\"a\\\"\\n'b\"\n");
    // escape sequences and non-control characters are left alone
    assert_eq!(format(&config, "\"a\\n\\\\\u{7F}\""), "\"a\\n\\\\\u{7F}\"\n");
  }

  #[test]
  fn handles_json5_escapes_in_strings() {
    // the spec files can't reliably express these since editors change raw line breaks and tabs
    let config = ConfigurationBuilder::new().build();
    // line continuations mean nothing
    assert_eq!(format(&config, "\"a \\\nb\""), "\"a b\"\n");
    assert_eq!(format(&config, "'a \\\r\nb \\\rc'"), "\"a b c\"\n");
    // an escaped control character is that character
    assert_eq!(format(&config, "\"a\\\tb\""), "\"a\\tb\"\n");
    // an escaped backslash before a control character isn't an escape of it
    assert_eq!(format(&config, "\"a\\\\\nb\""), "\"a\\\\\\nb\"\n");
    // single quoted strings with escaped quotes
    assert_eq!(format(&config, r#"'\"'"#), r#""\"""#.to_string() + "\n");
    assert_eq!(format(&config, r#"'a\\\'b"c'"#), r#""a\\'b\"c""#.to_string() + "\n");
    // other json5 escapes are left alone
    assert_eq!(format(&config, r#""\x41\v\0""#), r#""\x41\v\0""#.to_string() + "\n");
  }

  #[test]
  fn keeps_the_quotes_of_json5_names_with_escapes() {
    // the spec files can't express these since they unescape the text
    let config = ConfigurationBuilder::new()
      .json5_quote_props(QuotePropsKind::AsNeeded)
      .build();
    let path = Path::new("/file.json5");
    let text = r#"{ "a\u0062": 1, "c": 2 }"#;
    let output = format_text(path, text, &config, &FormatMemory::new()).unwrap();
    assert_eq!(output.as_deref(), Some(concat!(r#"{ "a\u0062": 1, c: 2 }"#, "\n")));
  }

  #[test]
  fn block_comment_lines_use_the_configured_newline() {
    // the spec files can't express this since they normalize newlines
    let config = ConfigurationBuilder::new()
      .new_line_kind(NewLineKind::CarriageReturnLineFeed)
      .build();
    assert_eq!(
      format(&config, "{\n  /* a\n     b */\n  \"a\": 1\n}\n"),
      "{\r\n  /* a\r\n     b */\r\n  \"a\": 1\r\n}\r\n"
    );
    assert_eq!(
      format(&config, "{\n  // dprint-ignore\n  \"a\": [1,\n    2]\n}\n"),
      "{\r\n  // dprint-ignore\r\n  \"a\": [1,\r\n    2]\r\n}\r\n"
    );
  }

  #[test]
  fn errors_on_too_deep_nesting() {
    let config = ConfigurationBuilder::new().build();
    let text = format!("{}{}", "[".repeat(512), "]".repeat(512));
    assert!(format_text(Path::new("/file.json"), &text, &config, &FormatMemory::new()).is_ok());
    let text = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let err = format_text(Path::new("/file.json"), &text, &config, &FormatMemory::new())
      .err()
      .unwrap();
    assert_eq!(err.message(), "Maximum nesting depth exceeded");
    assert_eq!((err.stream_error().start, err.stream_error().end), (512, 513));
  }

  #[test]
  fn error_messages() {
    let config = ConfigurationBuilder::new().build();
    let message = |text: &str| {
      format_text(Path::new("/file.json"), text, &config, &FormatMemory::new())
        .err()
        .unwrap()
        .message()
    };
    assert_eq!(message("{\"a\": 1"), "Unterminated object");
    assert_eq!(message("[1, 2"), "Unterminated array");
    assert_eq!(
      message("{\"a\" 1}"),
      "Expected colon after the string or word in object property"
    );
    assert_eq!(message("{\"a\":"), "Expected value after colon in object property");
    assert_eq!(message("{,}"), "Unexpected token in object");
    assert_eq!(message("[1,,]"), "Unexpected comma");
    assert_eq!(message("[}"), "Unexpected close brace");
    assert_eq!(message("]"), "Unexpected close bracket");
  }

  #[test]
  fn formats_bytes_that_are_not_valid_utf8() {
    let config = ConfigurationBuilder::new().build();
    let mut input = b"{\"a\":\"".to_vec();
    input.extend_from_slice(&[0xed, 0xa0, 0xb4]); // a lone surrogate, which isn't valid UTF-8
    input.extend_from_slice(b"\" /* \xff */}");
    let output = format_bytes(Path::new("/package.json"), &input, &config, &FormatMemory::new())
      .unwrap()
      .unwrap();
    let mut expected = b"{ \"a\": \"".to_vec();
    expected.extend_from_slice(&[0xed, 0xa0, 0xb4]);
    expected.extend_from_slice(b"\" /* \xff */ }\n");
    assert_eq!(output, expected);
    assert_eq!(
      format_bytes(Path::new("/package.json"), &output, &config, &FormatMemory::new()).unwrap(),
      None
    );

    // the diagnostic points at the error in the text with the invalid bytes replaced
    let err = format_bytes(Path::new("/file.json"), b"[\"\xff\", &]", &config, &FormatMemory::new())
      .err()
      .unwrap();
    assert_eq!(
      err.to_string(),
      "Line 1, column 7: Unexpected token\n\n  [\"\u{FFFD}\", &]\n        ~"
    );
  }

  #[test]
  fn formats_a_range_with_comments_around_a_colon() {
    let config = ConfigurationBuilder::new().build();
    let text = "{\n  \"a\" // c\n  : /* b */ 1,\n  \"b\":   2\n}\n";
    let range = text.find("\"b\"").unwrap()..text.len() - 2;
    let output = crate::format_text_range(Path::new("/file.json"), text, range, &config, &FormatMemory::new())
      .unwrap()
      .unwrap();
    assert_eq!(output, "{\n  \"a\" // c\n  : /* b */ 1,\n  \"b\": 2\n}\n");
  }

  fn format(config: &Configuration, text: &str) -> String {
    let output = format_text(Path::new("/file.json"), text, config, &FormatMemory::new())
      .unwrap()
      .unwrap_or_else(|| text.to_string());
    // ensure formatting is stable
    assert_eq!(
      format_text(Path::new("/file.json"), &output, config, &FormatMemory::new()).unwrap(),
      None
    );
    output
  }
}
