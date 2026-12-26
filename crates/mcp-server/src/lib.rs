//! Lets an AI assistant look at the library and edit it (Model Context Protocol).
//!
//! ```text
//! assistant ── stdio ──> openlaser --mcp ── local socket ──> running app
//! ```
//!
//! The assistant starts the small helper [`run_helper`] itself. It speaks the
//! protocol and passes every call on to the running app, where a [`Listener`]
//! waits if the user has switched it on. Nothing here changes anything directly:
//! a call becomes a [`Step`] that the app carries out like any other edit, with
//! undo. There is no tool for arming the lasers, and there must never be one.

mod helper;
mod listener;
mod tools;
mod venue;

pub use helper::run_helper;
pub use listener::{Call, Listener, ask};
pub use tools::{Arrangement, LayerSong, MAX_LIGHT_S, MixSong, Step, plan};
pub use venue::{Camera, Look, PICTURE, Picture, View};
