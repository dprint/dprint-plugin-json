use dprint_core::formatting::ArenaPool;

/// The memory that formatting reuses between files, which is where the tokens of a file and
/// what's worked out about them are kept while it's formatted.
///
/// The memory is kept until it's cleared or this is dropped, so keep one around for all the files
/// that are formatted (ex. in a plugin's state). It holds about as much as the largest files that
/// were formatted at the same time.
///
/// Cloning it is cheap and the clones share the same memory.
#[derive(Clone, Default)]
pub struct FormatMemory {
  pub(crate) arena_pool: ArenaPool,
}

impl FormatMemory {
  pub fn new() -> Self {
    Self::default()
  }

  /// Frees the memory that's kept.
  ///
  /// The memory of what's still being formatted is kept once it's done.
  pub fn clear(&self) {
    self.arena_pool.clear();
  }
}
