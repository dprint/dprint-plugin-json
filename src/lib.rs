pub mod configuration;
mod format_memory;
mod format_range;
mod format_text;
mod glob;
mod package_json;
pub mod streaming;

pub use format_memory::FormatMemory;
pub use format_range::format_text_range;
pub use format_text::format_bytes;
pub use format_text::format_text;
pub use streaming::FormatStreamingOptions;
pub use streaming::format_streaming;

#[cfg(feature = "wasm")]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm_plugin;
