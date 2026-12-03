//! Format JSON/JSONC directly off a stream of bytes (issue #30).
//!
//! Single pass tokenize + recursive emit, no AST and no dprint-core IR/print
//! engine. Works on `&[u8]` so invalid UTF-8 inside strings passes through.
//!
//! Comments are handled positionally: each token records how many newlines
//! preceded it, which is enough to tell a same-line trailing comment from an
//! own-line one (and to place a comma that sits on its own line after a
//! comment). Line width uses unicode display width (UAX#11), matching
//! dprint-core, with an ASCII fast path.

use std::cell::Cell;

use crate::configuration::Configuration;
use crate::format_memory::FormatMemory;

mod printer;

type BumpVec<'a, T> = dprint_core::formatting::bumpalo::collections::Vec<'a, T>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
  ObjOpen,
  ObjClose,
  ArrOpen,
  ArrClose,
  Comma,
  Colon,
  String,
  Word,  // number / true / false / null / bare word key
  Line,  // // comment
  Block, // /* */ comment
}

/// A token of the text, which is kept small since there's one for about every few bytes of
/// JSON and they're all kept while formatting.
#[derive(Clone)]
pub(crate) struct Token {
  start: u32,
  /// Where the token ends, except for an open brace or bracket, which is one byte long, where
  /// it's the index of the token that closes it.
  end_or_close: u32,
  pub(crate) kind: Kind,
  /// How many newlines are between the token and the one before it (up to 255).
  pub(crate) nl_before: u8,
  /// The printer's cached answers to questions about an object or array, kept in an open token.
  pub(crate) memo: Cell<u8>,
}

impl Token {
  fn new(kind: Kind, start: usize, end: usize, nl_before: u32) -> Self {
    Token {
      start: start as u32,
      end_or_close: end as u32,
      kind,
      nl_before: nl_before.min(u8::MAX as u32) as u8,
      memo: Cell::new(0),
    }
  }

  pub(crate) fn start(&self) -> usize {
    self.start as usize
  }

  pub(crate) fn end(&self) -> usize {
    if is_open(self.kind) {
      self.start() + 1
    } else {
      self.end_or_close as usize
    }
  }

  /// The index of the token that closes this open brace or bracket.
  pub(crate) fn close(&self) -> usize {
    debug_assert!(is_open(self.kind));
    self.end_or_close as usize
  }
}

/// A syntax error found by the streaming formatter (it validates as it goes
/// instead of delegating to a parser). `start`/`end` are byte offsets.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct StreamError {
  pub start: usize,
  pub end: usize,
  pub message: &'static str,
}

/// Format JSON/JSONC bytes directly, no parser. Validates the grammar itself
/// and returns `Err` with a byte range + message on a syntax error. Works on
/// arbitrary bytes — invalid UTF-8 inside strings is preserved.
pub fn format_streaming(
  src: &[u8],
  config: &Configuration,
  is_jsonc: bool,
  memory: &FormatMemory,
) -> Result<Vec<u8>, StreamError> {
  if u32::try_from(src.len()).is_err() {
    return Err(StreamError {
      start: 0,
      end: 0,
      message: "Text is too large to format",
    });
  }
  let arena = memory.arena_pool.create_arena();
  let bump = arena.bump();
  // growing the tokens in the bump would keep each smaller allocation they outgrow, so allocate
  // about what they need up front
  let mut toks = BumpVec::with_capacity_in(max_token_count(src), bump);
  // validate the tokens before a token that can't be read, so the first error is the one reported
  let token_error = tokenize(src, &mut toks).err();
  validate(&mut toks, src, token_error)?;
  Ok(printer::format(src, &toks, config, is_jsonc))
}

/// About the most tokens the text has. A string or word is followed by punctuation or is the last
/// token, so there are at most about twice as many tokens as punctuation, plus the comments.
/// Text that leaves out commas can have more.
fn max_token_count(src: &[u8]) -> usize {
  // counting without branches in chunks small enough to count in a byte vectorizes well
  let punctuation_and_slashes = src
    .chunks(255)
    .map(|chunk| {
      chunk.iter().fold(0u8, |count, &b| {
        count
          + u8::from((b == b'{') | (b == b'}') | (b == b'[') | (b == b']') | (b == b',') | (b == b':') | (b == b'/'))
      }) as usize
    })
    .sum::<usize>();
  punctuation_and_slashes * 2 + 1
}

/// Reads the tokens of the text into `toks`, stopping at one that can't be read.
fn tokenize(src: &[u8], toks: &mut BumpVec<Token>) -> Result<(), StreamError> {
  let mut i = 0;
  let mut nl_before = 0u32;
  let n = src.len();
  while i < n {
    let b = src[i];
    match b {
      b' ' | b'\t' | b'\r' => i += 1,
      b'\n' => {
        nl_before += 1;
        i += 1;
      }
      b'/' => {
        // comment
        if i + 1 >= n || !matches!(src[i + 1], b'/' | b'*') {
          return Err(StreamError {
            start: i,
            end: i + 1,
            message: "Unexpected token",
          });
        }
        match src[i + 1] {
          b'/' => {
            let start = i;
            i += 2;
            while i < n && src[i] != b'\n' {
              i += 1;
            }
            // exclude a trailing \r
            let mut end = i;
            if end > start + 2 && src[end - 1] == b'\r' {
              end -= 1;
            }
            toks.push(Token::new(Kind::Line, start, end, nl_before));
          }
          _ => {
            let start = i;
            i += 2;
            loop {
              if i + 1 >= n {
                return Err(StreamError {
                  start,
                  end: n,
                  message: "Unterminated comment block",
                });
              }
              if src[i] == b'*' && src[i + 1] == b'/' {
                i += 2;
                break;
              }
              i += 1;
            }
            toks.push(Token::new(Kind::Block, start, i, nl_before));
          }
        }
        nl_before = 0;
      }
      b'{' | b'}' | b'[' | b']' | b',' | b':' => {
        let kind = match b {
          b'{' => Kind::ObjOpen,
          b'}' => Kind::ObjClose,
          b'[' => Kind::ArrOpen,
          b']' => Kind::ArrClose,
          b',' => Kind::Comma,
          _ => Kind::Colon,
        };
        toks.push(Token::new(kind, i, i + 1, nl_before));
        nl_before = 0;
        i += 1;
      }
      b'"' | b'\'' => {
        let quote = b;
        let start = i;
        i += 1;
        loop {
          if i >= n {
            return Err(StreamError {
              start,
              end: n,
              message: "Unterminated string literal",
            });
          }
          let c = src[i];
          if c == b'\\' {
            i += 2;
          } else if c == quote {
            i += 1;
            break;
          } else {
            i += 1;
          }
        }
        toks.push(Token::new(Kind::String, start, i, nl_before));
        nl_before = 0;
      }
      _ => {
        let start = i;
        while i < n {
          let c = src[i];
          if c.is_ascii_whitespace() || matches!(c, b'{' | b'}' | b'[' | b']' | b',' | b':' | b'"' | b'\'' | b'/') {
            break;
          }
          i += 1;
        }
        if i == start {
          return Err(StreamError {
            start,
            end: start + 1,
            message: "Unexpected token",
          });
        }
        toks.push(Token::new(Kind::Word, start, i, nl_before));
        nl_before = 0;
      }
    }
  }
  Ok(())
}

pub(crate) fn is_comment(k: Kind) -> bool {
  matches!(k, Kind::Line | Kind::Block)
}

pub(crate) fn is_close(k: Kind) -> bool {
  matches!(k, Kind::ObjClose | Kind::ArrClose)
}

pub(crate) fn is_open(k: Kind) -> bool {
  matches!(k, Kind::ObjOpen | Kind::ArrOpen)
}

/// The deepest objects and arrays may nest, which is the same limit as jsonc-parser's. It keeps
/// the recursion in the validator and the printer from overflowing the stack.
const MAX_NESTING_DEPTH: usize = 512;

/// Validates the token stream as JSON/JSONC grammar in a single pass, so the formatter needs no
/// separate parser. Word tokens are checked only by their first character, which is enough to
/// reject garbage (ex. `&` or a zero-width space) while staying lenient about the rest. The
/// messages are the ones jsonc-parser uses for the same mistakes.
///
/// It also records the index of the token that closes each object and array, so the printer can
/// step over a value without walking its contents.
struct Validator<'a> {
  toks: &'a mut [Token],
  src: &'a [u8],
  /// The error for the token that couldn't be read after the tokens, if any.
  token_error: Option<StreamError>,
  i: usize,
  depth: usize,
}

impl Validator<'_> {
  fn value(&mut self, in_property: bool) -> Result<(), StreamError> {
    self.skip_comments();
    let Some(t) = self.toks.get(self.i).cloned() else {
      return Err(if in_property {
        self.eof("Expected value after colon in object property")
      } else {
        self.eof("Unexpected end of text")
      });
    };
    match t.kind {
      Kind::String => {
        self.i += 1;
        Ok(())
      }
      Kind::Word => {
        self.check_word(&t)?;
        self.i += 1;
        Ok(())
      }
      Kind::ObjOpen => self.object(),
      Kind::ArrOpen => self.array(),
      _ => Err(error_at(&t, unexpected_message(t.kind))),
    }
  }

  fn object(&mut self) -> Result<(), StreamError> {
    let open = self.enter()?;
    loop {
      self.skip_comments();
      let Some(t) = self.toks.get(self.i).cloned() else {
        return Err(self.unterminated(open, "Unterminated object"));
      };
      if t.kind == Kind::ObjClose {
        break;
      }
      // key
      match t.kind {
        Kind::String => {}
        Kind::Word => self.check_word(&t)?,
        _ => return Err(error_at(&t, "Unexpected token in object")),
      }
      self.i += 1;
      // colon
      self.skip_comments();
      match self.toks.get(self.i) {
        Some(c) if c.kind == Kind::Colon => self.i += 1,
        Some(c) => {
          return Err(error_at(
            c,
            "Expected colon after the string or word in object property",
          ));
        }
        None => return Err(self.unterminated(open, "Unterminated object")),
      }
      self.value(true)?;
      // comma, close or the next property when the comma is missing
      self.skip_comments();
      match self.toks.get(self.i) {
        Some(c) if c.kind == Kind::Comma => self.i += 1,
        Some(c) if c.kind == Kind::ObjClose => break,
        Some(_) => {}
        None => return Err(self.unterminated(open, "Unterminated object")),
      }
    }
    self.exit(open);
    Ok(())
  }

  fn array(&mut self) -> Result<(), StreamError> {
    let open = self.enter()?;
    loop {
      self.skip_comments();
      let Some(t) = self.toks.get(self.i) else {
        return Err(self.unterminated(open, "Unterminated array"));
      };
      if t.kind == Kind::ArrClose {
        break;
      }
      self.value(false)?;
      // comma, close or the next element when the comma is missing
      self.skip_comments();
      match self.toks.get(self.i) {
        Some(c) if c.kind == Kind::Comma => self.i += 1,
        Some(c) if c.kind == Kind::ArrClose => break,
        Some(_) => {}
        None => return Err(self.unterminated(open, "Unterminated array")),
      }
    }
    self.exit(open);
    Ok(())
  }

  /// Steps into the object or array at the current token, returning the index of its open token.
  fn enter(&mut self) -> Result<usize, StreamError> {
    let open = self.i;
    self.depth += 1;
    if self.depth > MAX_NESTING_DEPTH {
      return Err(error_at(&self.toks[open], "Maximum nesting depth exceeded"));
    }
    self.i += 1;
    Ok(open)
  }

  /// Steps out of the object or array opened at `open`, which closes at the current token.
  fn exit(&mut self, open: usize) {
    self.toks[open].end_or_close = self.i as u32;
    self.depth -= 1;
    self.i += 1;
  }

  fn skip_comments(&mut self) {
    while self.i < self.toks.len() && is_comment(self.toks[self.i].kind) {
      self.i += 1;
    }
  }

  fn check_word(&self, t: &Token) -> Result<(), StreamError> {
    let first_char = std::str::from_utf8(&self.src[t.start()..t.end()])
      .ok()
      .and_then(|s| s.chars().next());
    match first_char {
      Some(c) if c.is_alphanumeric() || matches!(c, '_' | '$' | '+' | '-' | '.') => Ok(()),
      _ => {
        let len = first_char.map(|c| c.len_utf8()).unwrap_or(1);
        Err(StreamError {
          start: t.start(),
          end: t.start() + len,
          message: "Unexpected token",
        })
      }
    }
  }

  /// Running out of tokens, which is the error for the token that couldn't be read when there is
  /// one, or the text ending too soon otherwise.
  fn eof(&self, message: &'static str) -> StreamError {
    self.token_error.clone().unwrap_or(StreamError {
      start: self.src.len(),
      end: self.src.len(),
      message,
    })
  }

  /// Running out of tokens inside an object or array, which is reported from its open token on
  /// when the text ends there.
  fn unterminated(&self, open: usize, message: &'static str) -> StreamError {
    self.token_error.clone().unwrap_or(StreamError {
      start: self.toks[open].start(),
      end: self.src.len(),
      message,
    })
  }
}

fn error_at(t: &Token, message: &'static str) -> StreamError {
  StreamError {
    start: t.start(),
    end: t.end(),
    message,
  }
}

fn unexpected_message(kind: Kind) -> &'static str {
  match kind {
    Kind::ObjClose => "Unexpected close brace",
    Kind::ArrClose => "Unexpected close bracket",
    Kind::Colon => "Unexpected colon",
    Kind::Comma => "Unexpected comma",
    _ => "Unexpected token",
  }
}

/// Validates the tokens, storing the index of the token that closes each object and array in its
/// open token. `token_error` is the error for a token after them that couldn't be read, which is
/// returned unless there's an error before it.
fn validate(toks: &mut [Token], src: &[u8], token_error: Option<StreamError>) -> Result<(), StreamError> {
  let len = toks.len();
  let mut v = Validator {
    toks,
    src,
    token_error,
    i: 0,
    depth: 0,
  };
  v.skip_comments();
  if v.i < len {
    v.value(false)?;
    v.skip_comments();
    if let Some(t) = v.toks.get(v.i) {
      return Err(error_at(t, "Text cannot contain more than one JSON value"));
    }
  }
  match v.token_error {
    Some(err) => Err(err),
    None => Ok(()),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::configuration::{ConfigurationBuilder, resolve_config};
  use dprint_core::configuration::{ConfigKeyMap, GlobalConfiguration};

  fn default_config() -> Configuration {
    let _ = ConfigurationBuilder::new();
    resolve_config(ConfigKeyMap::new(), &GlobalConfiguration::default()).config
  }

  #[test]
  fn formats_invalid_utf8_in_strings() {
    // issue #5: a string holding bytes that are not valid UTF-8. Formatting it
    // off a byte stream must not error or mangle the bytes (a parser that
    // assumes UTF-8 cannot do this).
    let mut input = b"{\n\"a\":\"".to_vec();
    input.extend_from_slice(&[0xed, 0xa0, 0xb4]); // lone surrogate, invalid UTF-8
    input.extend_from_slice(b"\"}");
    let out = format_streaming(&input, &default_config(), false, &FormatMemory::new()).expect("should format");
    // bytes preserved verbatim inside the string (input was written multi-line)
    let mut expected = b"{\n  \"a\": \"".to_vec();
    expected.extend_from_slice(&[0xed, 0xa0, 0xb4]);
    expected.extend_from_slice(b"\"\n}\n");
    assert_eq!(out, expected);
  }

  #[test]
  fn reports_syntax_error_without_a_parser() {
    let err = format_streaming(b"{ &*&* }", &default_config(), false, &FormatMemory::new())
      .err()
      .unwrap();
    assert_eq!(err.message, "Unexpected token");
    assert_eq!((err.start, err.end), (2, 3)); // the `&`
  }

  #[test]
  fn tokens_are_small() {
    // there's about one for every few bytes of JSON and they're all kept while formatting
    assert_eq!(std::mem::size_of::<Token>(), 12);
  }
}
