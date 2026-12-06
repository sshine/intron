//! Model providers. OpenCode Zen is the real one; the mock is deterministic and
//! backs the whole offline suite.

pub mod http_log;
pub mod mock;
pub mod opencode;
pub mod registry;

pub use http_log::{HttpErrorLog, HttpErrorRecord, HttpRequestInfo};
pub use mock::MockProvider;
pub use opencode::OpenCodeProvider;
pub use registry::ProviderRegistry;
