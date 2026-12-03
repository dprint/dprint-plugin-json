//! The emit engine for the streaming formatter: turns a validated token stream
//! into formatted bytes. Tracks the output column for unicode-aware width
//! decisions and places comments positionally.
//!
//! The layout decisions follow what dprint-core's printer did with the IR the
//! old formatter generated: a line that goes over the line width breaks at the
//! last place it could on that line, preferring the outermost object or array.

use std::cell::Cell;
use std::cell::OnceCell;

use dprint_core::configuration::NewLineKind;

use super::Kind;
use super::Token;
use super::is_close;
use super::is_comment;
use super::is_open;
use crate::configuration::Configuration;
use crate::configuration::EofNewLineKind;
use crate::configuration::TrailingCommaKind;

/// Builds a printer and formats the (already validated) token stream.
pub(super) fn format(src: &[u8], toks: &[Token], closes: &[usize], config: &Configuration, is_jsonc: bool) -> Vec<u8> {
  let mut p = Printer {
    src,
    toks,
    closes,
    out: Vec::with_capacity(src.len()),
    col: 0,
    level: 0,
    line_indent: 0,
    line_comment_open: false,
    line_width: config.line_width as usize,
    indent_width: config.indent_width as usize,
    use_tabs: config.use_tabs,
    is_jsonc,
    any_comments: toks.iter().any(|t| is_comment(t.kind)),
    force_space_after_slashes: config.comment_line_force_space_after_slashes,
    ignore_text: &config.ignore_node_comment_text,
    trailing_commas: config.trailing_commas,
    array_prefer_single_line: config.array_prefer_single_line,
    object_prefer_single_line: config.object_prefer_single_line,
    space_surrounding_properties: config.space_surrounding_properties,
    newline: resolve_newline(src, config.new_line_kind),
    eof_new_line: should_end_with_new_line(src, config.eof_new_line),
    lines: OnceCell::new(),
    multi_line_memo: vec![Cell::new(Memo::Unknown); toks.len()],
    forcing_comment_memo: vec![Cell::new(Memo::Unknown); toks.len()],
  };
  p.emit_root();
  p.out
}

/// Previous emitted token kind, for picking single-line separators.
#[derive(PartialEq)]
enum Prev {
  Open,
  Comma,
  Comment,
  Value,
}

/// How an object or array is laid out.
#[derive(PartialEq)]
enum Layout {
  /// All on one line.
  Flat,
  /// An array on one line, except for the object elements at the end, which break up at the
  /// array's own indentation (ex. `[1, {` ... `}]`).
  Inline,
  /// One member per line.
  MultiLine,
}

/// A cached answer to a question about an object or array.
#[derive(Clone, Copy, PartialEq)]
enum Memo {
  Unknown,
  No,
  Yes,
}

/// Text rendered on a single line, which stops being rendered once it's wider than the limit.
struct Flat {
  buf: Vec<u8>,
  width: usize,
  limit: usize,
}

impl Flat {
  fn new(limit: usize) -> Self {
    Flat {
      buf: Vec::new(),
      width: 0,
      limit,
    }
  }

  fn push(&mut self, bytes: &[u8]) {
    self.width += char_width(bytes);
    self.buf.extend_from_slice(bytes);
  }

  /// Appends what `write` writes to the buffer.
  fn write(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
    let start = self.buf.len();
    write(&mut self.buf);
    self.width += char_width(&self.buf[start..]);
  }

  fn is_over(&self) -> bool {
    self.width > self.limit
  }
}

struct Printer<'a> {
  src: &'a [u8],
  toks: &'a [Token],
  /// The index of the token that closes each object or array, by the index of its open token.
  closes: &'a [usize],
  out: Vec<u8>,
  col: usize,
  /// The indent level most recently written.
  level: usize,
  /// The column the current line's indentation ends at.
  line_indent: usize,
  /// Whether a line comment ends the current line, so nothing else may go on it.
  line_comment_open: bool,
  line_width: usize,
  indent_width: usize,
  use_tabs: bool,
  is_jsonc: bool,
  any_comments: bool,
  force_space_after_slashes: bool,
  ignore_text: &'a str,
  trailing_commas: TrailingCommaKind,
  array_prefer_single_line: bool,
  object_prefer_single_line: bool,
  space_surrounding_properties: bool,
  newline: &'static [u8],
  eof_new_line: bool,
  /// The line each token starts on in the source, which is only found when needed.
  lines: OnceCell<Vec<usize>>,
  multi_line_memo: Vec<Cell<Memo>>,
  forcing_comment_memo: Vec<Cell<Memo>>,
}

impl Printer<'_> {
  // ---- root ----
  fn emit_root(&mut self) {
    let len = self.toks.len();
    let mut idx = 0;
    let mut started = false;

    // leading comments
    while idx < len && is_comment(self.toks[idx].kind) {
      if started {
        if self.toks[idx].nl_before == 0 && self.leads_member_on_same_line(idx, len) {
          self.space();
        } else {
          self.nl();
          if self.toks[idx].nl_before >= 2 {
            self.nl();
          }
        }
      }
      self.emit_comment(idx);
      started = true;
      idx += 1;
    }

    // root value
    if idx < len {
      if started {
        if self.toks[idx].nl_before == 0 && !self.line_comment_open {
          self.space();
        } else {
          self.nl();
          if self.toks[idx].nl_before >= 2 {
            self.nl();
          }
        }
      }
      let end = self.skip_value_index(idx);
      let trailing = self.same_line_comments_width(end);
      idx = self.print_value(idx, 0, trailing);
    }

    // trailing comments after the value
    while idx < len {
      if self.toks[idx].nl_before == 0 {
        self.separate();
        self.emit_comment(idx);
      } else {
        self.emit_own_line_comment(idx, 0, self.toks[idx].nl_before >= 2);
      }
      idx += 1;
    }

    // final newline
    if self.eof_new_line && !self.out.is_empty() && self.out.last() != Some(&b'\n') {
      self.nl();
    }
  }

  // ---- values ----
  fn print_value(&mut self, i: usize, level: usize, trailing: usize) -> usize {
    if self.is_ignored(i) {
      let end = self.skip_value_index(i);
      self.emit_raw(i, end);
      return end;
    }

    let kind = self.toks[i].kind;
    if !is_open(kind) {
      return self.emit_flat(i, usize::MAX).unwrap();
    }

    let is_array = kind == Kind::ArrOpen;
    let close = self.closes[i];
    if close == i + 1 {
      // empty
      if is_array || !self.originally_multiline(i) {
        self.emit(if is_array { b"[]" } else { b"{}" });
      } else {
        self.emit(b"{");
        self.nl();
        self.indent(level);
        self.emit(b"}");
      }
      return close + 1;
    }

    // what fits on the line goes on it, which is most things, so try that first
    if !self.structurally_multiline(i)
      && let Some(limit) = self.line_width.checked_sub(self.col + trailing)
      && let Some(next) = self.emit_flat(i, limit)
    {
      return next;
    }
    let layout = if is_array {
      self.array_layout(i, self.col, self.line_indent, trailing)
    } else if self.object_is_flat(i, self.col, self.line_indent, trailing) {
      Layout::Flat
    } else {
      Layout::MultiLine
    };
    match layout {
      Layout::Flat => self.emit_flat(i, usize::MAX).unwrap(),
      Layout::Inline => self.print_array_inline(i, level, trailing),
      Layout::MultiLine => {
        let prefer_single_line = if is_array {
          self.array_prefer_single_line
        } else {
          self.object_prefer_single_line
        };
        let preserve_blanks = !prefer_single_line && self.originally_multiline(i);
        // When it only breaks up for being too wide, dprint-core first lays out its last member on
        // a line that ends with the space before the close brace, and a member that breaks up
        // there stays broken up.
        let last_member_trailing =
          usize::from(!is_array && self.space_surrounding_properties && !self.structurally_multiline(i));
        self.print_container_multiline(i, level, preserve_blanks, last_member_trailing)
      }
    }
  }

  /// Decides how to lay out the non-empty array at `open` when it starts at `col` on a line
  /// indented to `line_indent` and is followed by `trailing` columns of text on its last line.
  fn array_layout(&self, open: usize, col: usize, line_indent: usize, trailing: usize) -> Layout {
    if self.has_forcing_comment(open) || self.keeps_multi_line(open) {
      return Layout::MultiLine;
    }
    let elements = self.member_indexes(open);
    // dprint-core can break the line before the first element when there's more than one or the
    // array doesn't start within the line's indentation
    let can_break_before_first = elements.len() > 1 || col + 1 > line_indent + self.indent_width;

    // a multi-line element can only stay on the array's lines when it's an object, and then only
    // when every element after it is a multi-line object too
    if let Some(first) = elements.iter().position(|&e| self.structurally_multiline(e)) {
      let all_objects = elements[first..]
        .iter()
        .all(|&e| self.toks[e].kind == Kind::ObjOpen && !self.is_ignored(e) && self.structurally_multiline(e));
      if !all_objects {
        return Layout::MultiLine;
      }
      // the line up to the first object's open brace needs to fit, or it breaks before an element
      if can_break_before_first && !self.inline_first_line_fits(open, elements[first], col) {
        return Layout::MultiLine;
      }
      return Layout::Inline;
    }

    if self.fits_flat(open, col, trailing) {
      return Layout::Flat;
    }
    // it's too wide, so it breaks up before an element, except a lone element has nowhere to go
    // but the line it's on when the line can't break before it
    if can_break_before_first {
      return Layout::MultiLine;
    }
    let element = elements[0];
    if self.is_ignored(element) {
      return Layout::Flat;
    }
    match self.toks[element].kind {
      Kind::ObjOpen => {
        if self.closes[element] == element + 1 || self.object_is_flat(element, col + 1, line_indent, trailing + 1) {
          Layout::Flat
        } else {
          Layout::Inline
        }
      }
      Kind::ArrOpen => {
        if self.closes[element] == element + 1
          || self.array_layout(element, col + 1, line_indent, trailing + 1) == Layout::Flat
        {
          Layout::Flat
        } else {
          Layout::MultiLine
        }
      }
      _ => Layout::Flat,
    }
  }

  /// Whether the non-empty object at `open` goes on a single line when it starts at `col`.
  fn object_is_flat(&self, open: usize, col: usize, line_indent: usize, trailing: usize) -> bool {
    if self.structurally_multiline(open) {
      return false;
    }
    if self.fits_flat(open, col, trailing) {
      return true;
    }
    // it's too wide, so it breaks up after its open brace or between its properties, except when
    // it can do neither and nothing within it can break either
    if self.space_surrounding_properties || col + 1 > line_indent + self.indent_width {
      return false;
    }
    let properties = self.member_indexes(open);
    properties.len() == 1 && !is_open(self.toks[self.object_value_index(properties[0])].kind)
  }

  fn print_array_inline(&mut self, open: usize, level: usize, trailing: usize) -> usize {
    let close = self.closes[open];
    let last_element = self.last_member(open);
    self.emit(b"[");
    let mut idx = open + 1;
    let mut prev = Prev::Open;
    while idx < close {
      let k = self.toks[idx].kind;
      if k == Kind::Comma {
        // drop a trailing comma (single-line mode never keeps one)
        if self.next_non_comment(idx + 1) != close {
          self.emit(b",");
          prev = Prev::Comma;
        }
        idx += 1;
        continue;
      }
      if is_comment(k) {
        if prev != Prev::Open {
          self.separate();
        }
        self.emit_comment(idx);
        prev = Prev::Comment;
        idx += 1;
        continue;
      }
      // element
      match prev {
        Prev::Open => {}
        Prev::Comma | Prev::Comment => self.separate(),
        Prev::Value => self.emit(b", "),
      }
      // the last element's last line ends with the close bracket
      let element_trailing = if Some(idx) == last_element { trailing + 1 } else { 1 };
      idx = self.print_value(idx, level, element_trailing);
      prev = Prev::Value;
    }
    self.emit(b"]");
    close + 1
  }

  fn print_container_multiline(
    &mut self,
    open: usize,
    level: usize,
    preserve_blanks: bool,
    last_member_trailing: usize,
  ) -> usize {
    let close = self.closes[open];
    let is_array = self.toks[open].kind == Kind::ArrOpen;
    let last_member = self.last_member(open);
    self.emit(if is_array { b"[" } else { b"{" });
    let inner = level + 1;
    let mut idx = open + 1;

    // Only a LINE comment on the open token's line trails it (dprint's
    // gen_first_line_trailing_comment). A block comment there is a leading
    // comment of the first member and goes on its own line.
    if self.toks[idx].kind == Kind::Line && self.toks[idx].nl_before == 0 {
      self.space();
      self.emit_comment(idx);
      idx += 1;
    }

    let mut started = false;
    // Once a comment is placed on its own line as a statement, following
    // comments stay on their own lines even if they shared a source line with
    // it (dprint separates statement comments with newlines). A comment that
    // trails a value/comma/brace on the same line glues instead. At the start
    // of a container body we're already in statement position.
    let mut last_was_statement = true;
    // blank lines around comments on their own lines are kept even when the ones between members
    // aren't
    let mut prev_was_own_line_comment = false;
    // block comments that lead a member on the same line keep it there
    let mut member_on_comment_line = false;
    let mut members_before = 0;
    while idx < close {
      let t = self.toks[idx];
      if t.kind == Kind::Comma {
        idx += 1; // stray separator (members consume their own comma)
        continue;
      }
      if is_comment(t.kind) {
        if member_on_comment_line {
          // another comment on the line of the member it leads
          self.space();
          self.emit_comment(idx);
        } else if t.nl_before > 0 || last_was_statement {
          let blank = started
            && t.nl_before >= 2
            && (preserve_blanks || prev_was_own_line_comment || self.only_comments_until(idx, close));
          self.emit_own_line_comment(idx, inner, blank);
          started = true;
          last_was_statement = true;
          prev_was_own_line_comment = true;
          member_on_comment_line = self.leads_member_on_same_line(idx, close);
        } else {
          // trails the previous member
          self.separate();
          self.emit_comment(idx);
          last_was_statement = false;
        }
        idx += 1;
        continue;
      }
      // member
      if member_on_comment_line {
        self.space();
      } else {
        self.nl();
        if started && t.nl_before >= 2 && (preserve_blanks || prev_was_own_line_comment) {
          self.nl();
        }
        self.indent(inner);
      }
      let extra_trailing = if Some(idx) == last_member && members_before > 0 {
        last_member_trailing
      } else {
        0
      };
      members_before += 1;
      started = true;
      last_was_statement = false;
      prev_was_own_line_comment = false;
      member_on_comment_line = false;
      idx = self.emit_member(idx, inner, is_array, extra_trailing);
    }

    self.nl();
    self.indent(level);
    self.emit(if is_array { b"]" } else { b"}" });
    close + 1
  }

  /// Emit one member (array element or object property) plus its comma, and the
  /// comments that sit between the value and the comma. Returns the index
  /// positioned just after the consumed comma (or after the value when there is
  /// none), so comments after the comma are left to the caller.
  fn emit_member(&mut self, idx: usize, level: usize, is_array: bool, extra_trailing: usize) -> usize {
    let ignored = self.is_ignored(idx);
    let value_idx = if is_array { idx } else { self.object_value_index(idx) };
    let value_end = self.skip_value_index(value_idx);

    let comma_idx = self.next_non_comment(value_end);
    let src_comma = self.toks[comma_idx].kind == Kind::Comma;
    let after_comma = if src_comma { comma_idx + 1 } else { comma_idx };
    let is_last = is_close(self.toks[self.next_non_comment(after_comma)].kind);
    let emit_comma = match is_last {
      false => true,
      // an ignore comment also applies to the node's trailing comma
      true if ignored => src_comma,
      true => self.trailing_comma_for_last(src_comma),
    };
    // of the comments between the value and its comma, the ones on the value's line trail it and
    // the rest go on their own lines
    let mut same_line_end = value_end;
    if src_comma {
      while same_line_end < comma_idx && self.toks[same_line_end].nl_before == 0 {
        same_line_end += 1;
        if self.toks[same_line_end - 1].kind == Kind::Line {
          break;
        }
      }
    }
    let has_own_line_comments = same_line_end < comma_idx;
    // the line needs room for the comma and the block comments that end up on it
    let mut trailing = usize::from(emit_comma) + self.same_line_comments_width(value_end) + extra_trailing;
    if src_comma && !has_own_line_comments {
      trailing += self.same_line_comments_width(comma_idx + 1);
    }

    if ignored {
      self.emit_raw(idx, value_end);
    } else if is_array {
      self.print_value(value_idx, level, trailing);
    } else {
      self.emit_object_property(idx, value_idx, level, trailing);
    }

    if !src_comma {
      if emit_comma {
        self.emit(b",");
      }
      return value_end;
    }
    if emit_comma && !has_own_line_comments {
      // the comma goes right after the value, and the comments before it go after it
      self.emit(b",");
      for g in value_end..comma_idx {
        self.separate();
        self.emit_comment(g);
      }
    } else {
      for g in value_end..comma_idx {
        if g < same_line_end {
          self.separate();
          self.emit_comment(g);
        } else {
          self.emit_own_line_comment(g, level, false);
        }
      }
      if emit_comma {
        // a comma only stays on its own line below a comment
        if self.line_comment_open || self.toks[comma_idx].nl_before > 0 {
          self.nl();
          self.indent(level);
        }
        self.emit(b",");
      }
    }
    comma_idx + 1
  }

  fn emit_object_property(&mut self, key_idx: usize, value_idx: usize, level: usize, trailing: usize) {
    let mut key = Vec::new();
    self.render_key(&self.toks[key_idx], &mut key);
    self.emit(&key);

    // comments on the key's line stay before the colon and the rest move after it
    let colon_idx = self.colon_index(key_idx);
    let mut idx = key_idx + 1;
    while idx < colon_idx && self.toks[idx].nl_before == 0 && !self.line_comment_open {
      self.space();
      self.emit_comment(idx);
      idx += 1;
    }
    if self.line_comment_open {
      self.nl();
      self.indent(level);
    }
    self.emit(b":");

    let mut had_comments = false;
    let mut value_own_line = false;
    for g in (idx..colon_idx).chain(colon_idx + 1..value_idx) {
      if g < colon_idx || self.toks[g].nl_before > 0 || self.line_comment_open {
        self.emit_own_line_comment(g, level, false);
        value_own_line = true;
      } else {
        self.space();
        self.emit_comment(g);
      }
      had_comments = true;
    }

    if had_comments && (value_own_line || self.line_comment_open || self.toks[value_idx].nl_before > 0) {
      self.nl();
      self.indent(level);
    } else {
      self.space();
    }
    self.print_value(value_idx, level, trailing);
  }

  // ---- flat (single-line) rendering ----
  /// Whether the value at `i` fits on one line starting at `col`, followed by `trailing` columns.
  fn fits_flat(&self, i: usize, col: usize, trailing: usize) -> bool {
    let Some(limit) = self.line_width.checked_sub(col + trailing) else {
      return false;
    };
    let mut flat = Flat::new(limit);
    self.flat_value(i, &mut flat);
    !flat.is_over()
  }

  /// Whether the first line of an inline array, which ends with the open brace of its first
  /// multi-line element, fits when the array starts at `col`.
  fn inline_first_line_fits(&self, open: usize, first_object: usize, col: usize) -> bool {
    let Some(limit) = self.line_width.checked_sub(col) else {
      return false;
    };
    let mut flat = Flat::new(limit);
    flat.push(b"[");
    let mut prev = Prev::Open;
    let mut idx = open + 1;
    while idx < first_object && !flat.is_over() {
      let k = self.toks[idx].kind;
      if k == Kind::Comma {
        flat.push(b",");
        prev = Prev::Comma;
        idx += 1;
        continue;
      }
      if is_comment(k) {
        if prev != Prev::Open {
          flat.push(b" ");
        }
        flat.write(|buf| self.render_comment(&self.toks[idx], buf));
        prev = Prev::Comment;
        idx += 1;
        continue;
      }
      match prev {
        Prev::Open => {}
        Prev::Comma | Prev::Comment => flat.push(b" "),
        Prev::Value => flat.push(b", "),
      }
      idx = self.flat_value(idx, &mut flat);
      prev = Prev::Value;
    }
    match prev {
      Prev::Open => {}
      Prev::Comma | Prev::Comment => flat.push(b" "),
      Prev::Value => flat.push(b", "),
    }
    flat.push(b"{");
    !flat.is_over()
  }

  fn flat_value(&self, i: usize, flat: &mut Flat) -> usize {
    if self.is_ignored(i) {
      let end = self.skip_value_index(i);
      flat.push(&self.src[self.toks[i].start..self.toks[end - 1].end]);
      return end;
    }
    match self.toks[i].kind {
      Kind::String => {
        flat.write(|buf| self.render_string(&self.toks[i], buf));
        i + 1
      }
      Kind::Word => {
        flat.push(&self.src[self.toks[i].start..self.toks[i].end]);
        i + 1
      }
      Kind::ObjOpen => self.flat_container(i, flat, false),
      Kind::ArrOpen => self.flat_container(i, flat, true),
      _ => i + 1,
    }
  }

  fn flat_container(&self, i: usize, flat: &mut Flat, is_array: bool) -> usize {
    // Walk tokens emitting commas positionally so a leading comment after a
    // comma (`[], /* c */ key`) keeps its place. `prev` tracks the previous
    // emitted token kind to pick the separator. Objects pad with `{ ` / ` }`
    // only when they hold a member and `spaceSurroundingProperties` is on;
    // comment-only objects render `{/*a*/}`.
    let close = self.closes[i];
    flat.push(if is_array { b"[" } else { b"{" });
    let pad = !is_array && self.space_surrounding_properties && self.next_non_comment(i + 1) != close;
    if pad {
      flat.push(b" ");
    }
    let mut idx = i + 1;
    let mut prev = Prev::Open;
    while idx < close {
      if flat.is_over() {
        return close + 1;
      }
      let k = self.toks[idx].kind;
      if k == Kind::Comma {
        // drop a trailing comma (nothing but comments before the close)
        if self.next_non_comment(idx + 1) != close {
          flat.push(b",");
          prev = Prev::Comma;
        }
        idx += 1;
        continue;
      }
      if is_comment(k) {
        if prev != Prev::Open {
          flat.push(b" ");
        }
        flat.write(|buf| self.render_comment(&self.toks[idx], buf));
        prev = Prev::Comment;
        idx += 1;
        continue;
      }
      // member
      match prev {
        Prev::Open => {}
        Prev::Comma | Prev::Comment => flat.push(b" "),
        Prev::Value => flat.push(b", "), // consecutive values (no source comma)
      }
      idx = if is_array {
        self.flat_value(idx, flat)
      } else {
        self.flat_property(idx, flat)
      };
      prev = Prev::Value;
    }
    if pad {
      flat.push(b" ");
    }
    flat.push(if is_array { b"]" } else { b"}" });
    close + 1
  }

  fn flat_property(&self, key_idx: usize, flat: &mut Flat) -> usize {
    let value_idx = self.object_value_index(key_idx);
    if self.is_ignored(key_idx) {
      let end = self.skip_value_index(value_idx);
      flat.push(&self.src[self.toks[key_idx].start..self.toks[end - 1].end]);
      return end;
    }
    flat.write(|buf| self.render_key(&self.toks[key_idx], buf));
    // only block comments on the same line can be around the colon, since anything else breaks
    // the object up
    let colon_idx = self.colon_index(key_idx);
    for g in key_idx + 1..colon_idx {
      flat.push(b" ");
      flat.write(|buf| self.render_comment(&self.toks[g], buf));
    }
    flat.push(b":");
    for g in colon_idx + 1..value_idx {
      flat.push(b" ");
      flat.write(|buf| self.render_comment(&self.toks[g], buf));
    }
    flat.push(b" ");
    self.flat_value(value_idx, flat)
  }

  // ---- structure helpers ----
  /// The indexes of the first tokens of the members of the object or array at `open`.
  fn member_indexes(&self, open: usize) -> Vec<usize> {
    self.members(open).collect()
  }

  /// Iterates the indexes of the first tokens of the members of the object or array at `open`.
  fn members(&self, open: usize) -> impl Iterator<Item = usize> {
    let close = self.closes[open];
    let is_array = self.toks[open].kind == Kind::ArrOpen;
    let mut idx = open + 1;
    std::iter::from_fn(move || {
      idx = self.next_non_comment_or_comma(idx);
      if idx >= close {
        return None;
      }
      let member = idx;
      idx = if is_array {
        self.skip_value_index(idx)
      } else {
        self.skip_value_index(self.object_value_index(idx))
      };
      Some(member)
    })
  }

  /// The last member of the object or array at `open`.
  fn last_member(&self, open: usize) -> Option<usize> {
    self.members(open).last()
  }

  fn next_non_comment_or_comma(&self, mut idx: usize) -> usize {
    while idx < self.toks.len() && (self.toks[idx].kind == Kind::Comma || is_comment(self.toks[idx].kind)) {
      idx += 1;
    }
    idx
  }

  fn colon_index(&self, key_idx: usize) -> usize {
    self.next_non_comment(key_idx + 1)
  }

  fn object_value_index(&self, key_idx: usize) -> usize {
    self.next_non_comment(self.colon_index(key_idx) + 1)
  }

  fn next_non_comment(&self, mut idx: usize) -> usize {
    while idx < self.toks.len() && is_comment(self.toks[idx].kind) {
      idx += 1;
    }
    idx
  }

  /// Index just after the value starting at `i`.
  fn skip_value_index(&self, i: usize) -> usize {
    if is_open(self.toks[i].kind) {
      self.closes[i] + 1
    } else {
      i + 1
    }
  }

  /// Whether the block comment at `idx`, and any others after it up to the next member, sit on
  /// that member's line, so they lead it there.
  fn leads_member_on_same_line(&self, idx: usize, end: usize) -> bool {
    if self.toks[idx].kind == Kind::Line {
      return false;
    }
    let mut j = idx + 1;
    while j < end && is_comment(self.toks[j].kind) {
      if self.toks[j].nl_before > 0 || self.toks[j].kind == Kind::Line {
        return false;
      }
      j += 1;
    }
    j < end && self.toks[j].kind != Kind::Comma && self.toks[j].nl_before == 0
  }

  fn only_comments_until(&self, idx: usize, end: usize) -> bool {
    self.next_non_comment(idx) >= end
  }

  /// The width of the block comments from `idx` on that stay on the line of what's before them,
  /// which the line needs room for. Line comments don't count, like with dprint-core.
  fn same_line_comments_width(&self, idx: usize) -> usize {
    let mut width = 0;
    for t in &self.toks[idx..] {
      if t.nl_before > 0 || t.kind != Kind::Block {
        break;
      }
      let text = &self.src[t.start..t.end];
      let first_line = text.split(|&b| b == b'\n').next().unwrap_or(text);
      width += 1 + char_width(first_line);
    }
    width
  }

  /// Whether the non-empty object or array at `open` goes on multiple lines because of how it was
  /// written, which is when its first member is on a later line than its open token, or it's on a
  /// single line that's so long that it surely won't fit (unless it prefers a single line).
  fn keeps_multi_line(&self, open: usize) -> bool {
    let prefer_single_line = if self.toks[open].kind == Kind::ArrOpen {
      self.array_prefer_single_line
    } else {
      self.object_prefer_single_line
    };
    if prefer_single_line {
      return false;
    }
    let close = self.closes[open];
    if self.originally_multiline(open) {
      return true;
    }
    self.toks[close].end - self.toks[open].start > self.line_width * 2 && {
      let lines = self.lines.get_or_init(|| token_lines(self.src, self.toks));
      lines[open] == lines[close]
    }
  }

  /// Did the source put the first member on a later line than the open token?
  /// dprint keys this off the first element, so leading comments are skipped —
  /// but a newline before such a comment still counts (it precedes the element).
  fn originally_multiline(&self, open: usize) -> bool {
    let mut idx = open + 1;
    loop {
      if self.toks[idx].nl_before > 0 {
        return true;
      }
      if is_comment(self.toks[idx].kind) {
        idx += 1; // same-line leading comment; keep looking for the element
      } else {
        return false; // reached the first element / close on the open's line
      }
    }
  }

  /// Any direct-level comment that prevents a single-line rendering. A line
  /// comment (eats to EOL), an own-line block comment, or one spanning lines
  /// always forces. A same-line block comment forces only when it sits
  /// immediately after the open of a multi-line container — there it is a
  /// leading comment of the first element (which is on a later line) and
  /// renders on its own line; anywhere else a same-line block stays inline and
  /// the container may still collapse.
  fn has_forcing_comment(&self, open: usize) -> bool {
    if !self.any_comments {
      return false;
    }
    memoized(&self.forcing_comment_memo[open], || {
      let close = self.closes[open];
      let mut idx = open + 1;
      while idx < close {
        let t = &self.toks[idx];
        if is_open(t.kind) {
          idx = self.closes[idx] + 1;
          continue;
        }
        let spans_lines = t.kind == Kind::Block && self.src[t.start..t.end].contains(&b'\n');
        if t.kind == Kind::Line || is_comment(t.kind) && (t.nl_before > 0 || spans_lines) {
          return true;
        }
        idx += 1;
      }
      let first = &self.toks[open + 1];
      first.kind == Kind::Block && first.nl_before == 0 && self.originally_multiline(open)
    })
  }

  /// Will the value at `i` render multi-line regardless of width? Mirrors
  /// dprint-core's separated-values forcing.
  fn structurally_multiline(&self, i: usize) -> bool {
    if self.is_ignored(i) {
      let end = self.skip_value_index(i);
      return self.src[self.toks[i].start..self.toks[end - 1].end].contains(&b'\n');
    }
    let kind = self.toks[i].kind;
    if !is_open(kind) {
      return false;
    }
    memoized(&self.multi_line_memo[i], || {
      let is_array = kind == Kind::ArrOpen;
      if self.closes[i] == i + 1 {
        return !is_array && self.originally_multiline(i);
      }
      if self.has_forcing_comment(i) {
        return true;
      }
      if self.keeps_multi_line(i) {
        return true;
      }
      self.members(i).any(|member| {
        if is_array {
          // an object element that renders multi-line makes the array span
          // multiple lines too — either inline or a full break
          self.structurally_multiline(member)
        } else if self.is_ignored(member) {
          let end = self.skip_value_index(self.object_value_index(member));
          self.src[self.toks[member].start..self.toks[end - 1].end].contains(&b'\n')
        } else {
          self.structurally_multiline(self.object_value_index(member))
        }
      })
    })
  }

  fn trailing_comma_for_last(&self, had_comma: bool) -> bool {
    match self.trailing_commas {
      TrailingCommaKind::Always => true,
      TrailingCommaKind::Never => false,
      TrailingCommaKind::Jsonc => self.is_jsonc,
      TrailingCommaKind::Maintain => had_comma,
    }
  }

  // ---- ignore comments ----
  /// Whether the member or value starting at `i` directly follows an ignore comment, so it's kept
  /// as written.
  fn is_ignored(&self, i: usize) -> bool {
    self.any_comments && i > 0 && is_comment(self.toks[i - 1].kind) && self.is_ignore_comment(i - 1)
  }

  fn is_ignore_comment(&self, idx: usize) -> bool {
    let t = &self.toks[idx];
    let text = if t.kind == Kind::Line {
      &self.src[t.start + 2..t.end]
    } else {
      &self.src[t.start + 2..t.end - 2]
    };
    text_has_dprint_ignore(text, self.ignore_text.as_bytes())
  }

  // ---- string / key / comment rendering ----
  /// Writes a string in double quotes with the same value. Control characters (U+0000 through
  /// U+001F), which JSON doesn't allow unescaped in strings, get escaped. That includes a control
  /// character escaped the JSON5 way (ex. a backslash then a tab), and a JSON5 line continuation
  /// (a backslash then a newline) is removed since it means nothing. Works on bytes, so text that
  /// isn't valid UTF-8 passes through.
  fn render_string(&self, t: &Token, buf: &mut Vec<u8>) {
    let raw = &self.src[t.start..t.end];
    let is_single_quoted = raw[0] == b'\'';
    let inner = &raw[1..raw.len() - 1];
    buf.push(b'"');
    let needs_change = |b: &u8| *b < 0x20 || is_single_quoted && matches!(b, b'"' | b'\'');
    if !inner.iter().any(needs_change) {
      buf.extend_from_slice(inner);
    } else {
      let mut k = 0;
      while k < inner.len() {
        let c = inner[k];
        k += 1;
        match c {
          b'\\' => match inner.get(k) {
            Some(b'\n') => k += 1,
            Some(b'\r') => {
              k += 1;
              if inner.get(k) == Some(&b'\n') {
                k += 1;
              }
            }
            Some(&c) if c < 0x20 => {
              push_escaped_control_char(buf, c);
              k += 1;
            }
            Some(b'\'') if is_single_quoted => {
              buf.push(b'\'');
              k += 1;
            }
            Some(&c) => {
              buf.push(b'\\');
              buf.push(c);
              k += 1;
            }
            None => buf.push(b'\\'),
          },
          b'"' if is_single_quoted => buf.extend_from_slice(b"\\\""),
          c if c < 0x20 => push_escaped_control_char(buf, c),
          c => buf.push(c),
        }
      }
    }
    buf.push(b'"');
  }

  fn render_key(&self, t: &Token, buf: &mut Vec<u8>) {
    if t.kind == Kind::String {
      self.render_string(t, buf);
    } else {
      buf.push(b'"');
      buf.extend_from_slice(&self.src[t.start..t.end]);
      buf.push(b'"');
    }
  }

  fn render_comment(&self, t: &Token, buf: &mut Vec<u8>) {
    if t.kind == Kind::Line {
      // text after the leading //
      let text = &self.src[t.start + 2..t.end];
      let non_slash = text.iter().take_while(|&&c| c == b'/').count();
      let start = if self.force_space_after_slashes && text.get(non_slash) == Some(&b' ') {
        non_slash + 1
      } else {
        non_slash
      };
      let rest = text[start..].trim_ascii_end();
      buf.extend_from_slice(b"//");
      buf.extend_from_slice(&text[..non_slash]); // extra slashes
      if !rest.is_empty() {
        if self.force_space_after_slashes {
          buf.push(b' ');
        }
        buf.extend_from_slice(rest);
      }
    } else {
      // block: /* + per-line trailing-trim (keep last line ws) + */, using the configured newlines
      let inner = &self.src[t.start + 2..t.end - 2];
      buf.extend_from_slice(b"/*");
      let mut lines = inner.split(|&b| b == b'\n').peekable();
      while let Some(line) = lines.next() {
        if lines.peek().is_some() {
          buf.extend_from_slice(line.trim_ascii_end());
          buf.extend_from_slice(self.newline);
        } else {
          buf.extend_from_slice(line); // keep last line as-is
        }
      }
      buf.extend_from_slice(b"*/");
    }
  }

  // ---- low-level emit (tracks column) ----
  fn emit(&mut self, b: &[u8]) {
    if self.line_comment_open {
      // nothing can follow a line comment on its line
      self.nl();
      self.indent(self.level);
    }
    if let Some(pos) = b.iter().rposition(|&c| c == b'\n') {
      self.col = char_width(&b[pos + 1..]);
      self.line_indent = 0;
    } else {
      self.col += char_width(b);
    }
    self.out.extend_from_slice(b);
  }

  /// Emits the value at `i` on the current line when it's no wider than `limit`, returning the
  /// index after it.
  fn emit_flat(&mut self, i: usize, limit: usize) -> Option<usize> {
    self.emit(b""); // starts a new line after a line comment
    let start = self.out.len();
    // render straight into the output, which is put back as it was when it doesn't fit
    let mut flat = Flat {
      buf: std::mem::take(&mut self.out),
      width: 0,
      limit,
    };
    let next = self.flat_value(i, &mut flat);
    let fits = !flat.is_over();
    self.out = flat.buf;
    if fits {
      self.col += flat.width;
      Some(next)
    } else {
      self.out.truncate(start);
      None
    }
  }

  /// Emits the source text of the tokens from `start` up to `end` as it was written, other than
  /// using the configured newlines.
  fn emit_raw(&mut self, start: usize, end: usize) {
    let raw = &self.src[self.toks[start].start..self.toks[end - 1].end];
    let mut lines = raw.split(|&b| b == b'\n').peekable();
    while let Some(line) = lines.next() {
      if lines.peek().is_some() {
        self.emit(line.strip_suffix(b"\r").unwrap_or(line));
        self.nl();
      } else {
        self.emit(line);
      }
    }
  }

  fn nl(&mut self) {
    self.out.extend_from_slice(self.newline);
    self.col = 0;
    self.line_indent = 0;
    self.line_comment_open = false;
  }

  fn space(&mut self) {
    self.emit(b" ");
  }

  /// Separates what's next from what's before it on the line, which a newline does when a line
  /// comment ends the line.
  fn separate(&mut self) {
    if !self.line_comment_open {
      self.space();
    }
  }

  fn indent(&mut self, level: usize) {
    self.level = level;
    if self.use_tabs {
      self.out.extend(std::iter::repeat_n(b'\t', level));
    } else {
      self.out.extend(std::iter::repeat_n(b' ', level * self.indent_width));
    }
    self.col += level * self.indent_width;
    self.line_indent = self.col;
  }

  fn emit_comment(&mut self, idx: usize) {
    let mut buf = Vec::new();
    self.render_comment(&self.toks[idx], &mut buf);
    self.emit(&buf);
    if self.toks[idx].kind == Kind::Line {
      self.line_comment_open = true;
    }
  }

  /// Place a comment on its own line at `level`, optionally preceded by a blank.
  fn emit_own_line_comment(&mut self, idx: usize, level: usize, blank: bool) {
    self.nl();
    if blank {
      self.nl();
    }
    self.indent(level);
    self.emit_comment(idx);
  }
}

/// The line each token starts on in the source.
fn token_lines(src: &[u8], toks: &[Token]) -> Vec<usize> {
  let mut line = 0;
  toks
    .iter()
    .map(|t| {
      line += t.nl_before as usize;
      let start_line = line;
      if matches!(t.kind, Kind::Block | Kind::String) {
        line += src[t.start..t.end].iter().filter(|&&b| b == b'\n').count();
      }
      start_line
    })
    .collect()
}

fn memoized(cell: &Cell<Memo>, compute: impl FnOnce() -> bool) -> bool {
  match cell.get() {
    Memo::Yes => true,
    Memo::No => false,
    Memo::Unknown => {
      let result = compute();
      cell.set(if result { Memo::Yes } else { Memo::No });
      result
    }
  }
}

fn char_width(bytes: &[u8]) -> usize {
  // unicode display width (UAX#11), matching dprint-core's line measurement.
  // Fast path: printable ASCII is 1 column/byte (the overwhelmingly common case
  // in JSON), so skip the per-char table lookup entirely.
  if bytes.is_ascii() {
    return bytes.len();
  }
  match std::str::from_utf8(bytes) {
    Ok(s) => unicode_width::UnicodeWidthStr::width(s),
    // count what isn't valid UTF-8 as a column per byte
    Err(_) => String::from_utf8_lossy(bytes)
      .chars()
      .map(|c| {
        if c == char::REPLACEMENT_CHARACTER {
          1
        } else {
          unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)
        }
      })
      .sum(),
  }
}

fn text_has_dprint_ignore(text: &[u8], searching: &[u8]) -> bool {
  if searching.is_empty() {
    return false;
  }
  let mut i = 0;
  while i + searching.len() <= text.len() {
    if &text[i..i + searching.len()] == searching {
      let before_ok = i == 0 || !text[i - 1].is_ascii_alphanumeric();
      let after = i + searching.len();
      let after_ok = after >= text.len() || !text[after].is_ascii_alphanumeric();
      if before_ok && after_ok {
        return true;
      }
    }
    i += 1;
  }
  false
}

fn resolve_newline(src: &[u8], kind: NewLineKind) -> &'static [u8] {
  match kind {
    NewLineKind::LineFeed => b"\n",
    NewLineKind::CarriageReturnLineFeed => b"\r\n",
    NewLineKind::Auto => {
      let mut found_slash_n = false;
      for c in src.iter().rev() {
        if found_slash_n {
          return if *c == b'\r' { b"\r\n" } else { b"\n" };
        }
        if *c == b'\n' {
          found_slash_n = true;
        }
      }
      b"\n"
    }
  }
}

fn should_end_with_new_line(src: &[u8], kind: EofNewLineKind) -> bool {
  match kind {
    EofNewLineKind::Always => true,
    EofNewLineKind::Never => false,
    // look for a newline anywhere in the trailing whitespace so that ex. a space after it doesn't count
    // against it, and include `\r` for files that use it on its own as the newline
    EofNewLineKind::Maintain => src[src.trim_ascii_end().len()..]
      .iter()
      .any(|&b| matches!(b, b'\n' | b'\r')),
  }
}

fn push_escaped_control_char(buf: &mut Vec<u8>, c: u8) {
  match c {
    b'\n' => buf.extend_from_slice(b"\\n"),
    b'\r' => buf.extend_from_slice(b"\\r"),
    b'\t' => buf.extend_from_slice(b"\\t"),
    0x08 => buf.extend_from_slice(b"\\b"),
    0x0C => buf.extend_from_slice(b"\\f"),
    _ => buf.extend_from_slice(format!("\\u{:04x}", c).as_bytes()),
  }
}
