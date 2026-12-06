//! The embedded scheme-rs extension kernel.

pub mod bridges;
pub mod hooks;
pub mod host;
pub mod kernel;
pub mod output;
pub mod plugin;
pub mod registry;
pub mod runtime;
pub mod scope;
pub mod tool;
pub mod value;

pub use hooks::SchemeHooks;
pub use kernel::{ReplResult, SchemeKernel, split_forms};
pub use runtime::SchemeRuntime;
pub use scope::Scope;
