//! The only code that imports the three API crates (`tests/boundaries.rs` greps for that). Each adapter turns a crate's
//! types into the server's own ports and types, so replacing a crate means rewriting one adapter and nothing else.
pub mod anthropic;
pub mod openai;
pub mod twilio;
