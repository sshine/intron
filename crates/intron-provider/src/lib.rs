//! Model providers. OpenCode Zen is the real one; the mock is deterministic and
//! backs the whole offline suite.

pub mod mock;
pub mod opencode;
pub mod registry;

pub use mock::MockProvider;
pub use opencode::OpenCodeProvider;
pub use registry::ProviderRegistry;
