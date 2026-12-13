//! Editor application layer (use cases, batch selection, layer management, Undo/Redo).
//!
//! Pure Rust application layer with zero dependency on Slint, hardware capture, or FFmpeg.

pub mod error;
pub mod selection;
pub mod session;

pub use error::EditorError;
pub use selection::SelectionState;
pub use session::EditorSession;
