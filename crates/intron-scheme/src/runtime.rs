use std::sync::Arc;

use scheme_rs::env::TopLevelEnvironment;
use scheme_rs::exceptions::Exception;
use scheme_rs::proc::{ContBarrier, Procedure};
use scheme_rs::runtime::Runtime;
use scheme_rs::value::Value;
use tokio::sync::Mutex;

use intron_core::error::{Error, Result};

/// One interpreter per process. scheme-rs keeps the JIT and GC in a process
/// global, so this handle owns the environment and serializes evaluation.
pub struct SchemeRuntime {
    runtime: Runtime,
    env: Mutex<TopLevelEnvironment>,
}

impl SchemeRuntime {
    pub fn new() -> Result<Arc<Self>> {
        let runtime = Runtime::handle();
        let env = TopLevelEnvironment::new_repl();
        Ok(Arc::new(Self {
            runtime,
            env: Mutex::new(env),
        }))
    }

    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    pub async fn eval(&self, source: &str) -> Result<Vec<Value>> {
        let env = self.env.lock().await;
        env.eval(true, source).await.map_err(scheme_error)
    }

    /// Evaluate with the host output buffer active. The capture starts after
    /// the interpreter lock is held, so no other task's Scheme output can be
    /// attributed to this eval, and the output is returned even when the eval
    /// fails.
    pub async fn eval_captured(&self, source: &str) -> (Result<Vec<Value>>, String) {
        let env = self.env.lock().await;
        let Some(host) = crate::host::host() else {
            return (
                env.eval(true, source).await.map_err(scheme_error),
                String::new(),
            );
        };
        host.begin_output_capture();
        let result = env.eval(true, source).await.map_err(scheme_error);
        let output = host.finish_output_capture();
        (result, output)
    }

    pub async fn import(&self, library: &str) -> Result<()> {
        let env = self.env.lock().await;
        let import_set = library
            .parse()
            .map_err(|error: Exception| scheme_error(error))?;
        env.import(import_set).await.map_err(scheme_error)
    }

    /// Call a procedure in the same image `eval` mutates.
    ///
    /// The lock is deliberate: status samplers, key bindings, hooks and tools
    /// all reach one process-wide interpreter, and scheme-rs does not promise
    /// that concurrent calls are safe. Taking it here means a slow hook can
    /// delay a status sample, but never the UI, which samples on its own task.
    pub async fn call(&self, procedure: &Procedure, args: &[Value]) -> Result<Vec<Value>> {
        let _env = self.env.lock().await;
        procedure
            .call(args, &mut ContBarrier::new())
            .await
            .map_err(scheme_error)
    }

    /// Call a procedure with a fresh continuation barrier. Scheme hooks are
    /// stored as procedures; this is the only entry point they need.
    pub async fn call_values(&self, procedure: Procedure, args: Vec<Value>) -> Result<Vec<Value>> {
        self.call(&procedure, &args).await
    }
}

pub fn scheme_error(error: Exception) -> Error {
    Error::message(format!("scheme: {error}"))
}
