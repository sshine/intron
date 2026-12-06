use async_trait::async_trait;
use scheme_rs::value::Value;
use serde_json::Value as Json;
use std::sync::Arc;

use intron_core::hooks::{AgentHooks, FinishTurn};
use intron_core::message::Message;
use intron_core::provider::ProviderRequest;
use intron_core::tool::ToolResult;

use crate::host::HostState;
use crate::value::{json_to_value, value_to_json, value_to_string};

/// The seven hooks, backed by Scheme procedures in the host registry.
pub struct SchemeHooks {
    host: Arc<HostState>,
}

impl SchemeHooks {
    pub fn new(host: Arc<HostState>) -> Self {
        Self { host }
    }

    async fn call(&self, name: &str, args: Vec<Value>) -> Option<Vec<Value>> {
        let (owner, procedure) = {
            let hooks = self.host.hooks.read().ok()?;
            hooks.get(name).cloned()
        }?;
        let _serial = self.host.plugin_scope.lock().await;
        let plugin = owner.plugin_id().unwrap_or("init").to_string();
        let previous = self
            .host
            .current_plugin
            .write()
            .map(|mut current| current.replace(plugin))
            .unwrap_or(None);
        let _reset = self.host.enter_scope(owner);
        let result = self.host.runtime.call(&procedure, &args).await;
        if let Ok(mut current) = self.host.current_plugin.write() {
            *current = previous;
        }
        match result {
            Ok(values) => Some(values),
            Err(error) => {
                tracing::error!(hook = name, %error, "hook raised");
                None
            }
        }
    }
}

#[async_trait]
impl AgentHooks for SchemeHooks {
    async fn prepare_request(&self, request: &mut ProviderRequest) {
        let abort = request.abort.clone();
        let Ok(json) = serde_json::to_value(&*request) else {
            return;
        };
        let Some(values) = self
            .call("prepare-request", vec![json_to_value(&json)])
            .await
        else {
            return;
        };
        let Some(value) = values.first() else {
            return;
        };
        let json = value_to_json(value);
        if let Ok(mut updated) = serde_json::from_value::<ProviderRequest>(json) {
            updated.abort = abort;
            *request = updated;
        }
    }

    async fn finish_turn(&self, message: &Message) -> FinishTurn {
        let Ok(json) = serde_json::to_value(message) else {
            return FinishTurn::Continue;
        };
        let Some(values) = self.call("finish-turn", vec![json_to_value(&json)]).await else {
            return FinishTurn::Continue;
        };
        let Some(value) = values.first() else {
            return FinishTurn::Continue;
        };
        match value_to_json(value) {
            Json::Null | Json::Bool(false) => FinishTurn::Continue,
            Json::Bool(true) => FinishTurn::End,
            Json::String(reason) if reason == "end" => FinishTurn::End,
            Json::String(reason) => FinishTurn::Stop(reason),
            _ => FinishTurn::Continue,
        }
    }

    async fn before_tool_call(&self, name: &str, arguments: &Json) -> Option<(bool, String)> {
        let args = vec![Value::from(name.to_string()), json_to_value(arguments)];
        let values = self.call("before-tool-call", args).await?;
        let value = values.first()?;
        let json = value_to_json(value);
        match json {
            Json::Null | Json::Bool(false) => None,
            Json::Bool(true) => Some((true, "blocked".to_string())),
            Json::Array(items) => {
                let block = items.first().and_then(Json::as_bool).unwrap_or(true);
                let reason = items
                    .get(1)
                    .and_then(Json::as_str)
                    .unwrap_or("blocked")
                    .to_string();
                Some((block, reason))
            }
            Json::String(reason) => Some((true, reason)),
            _ => None,
        }
    }

    async fn after_tool_call(&self, name: &str, arguments: &Json, result: &mut ToolResult) {
        let Ok(result_json) = serde_json::to_value(&*result) else {
            return;
        };
        let args = vec![
            Value::from(name.to_string()),
            json_to_value(arguments),
            json_to_value(&result_json),
        ];
        let Some(values) = self.call("after-tool-call", args).await else {
            return;
        };
        let Some(value) = values.first() else {
            return;
        };
        let json = value_to_json(value);
        if let Ok(updated) = serde_json::from_value::<ToolResult>(json) {
            *result = updated;
        }
    }

    async fn steering_messages(&self) -> Vec<Message> {
        self.messages_hook("get-steering-messages").await
    }

    async fn follow_up_messages(&self) -> Vec<Message> {
        self.messages_hook("get-follow-up-messages").await
    }
}

impl SchemeHooks {
    async fn messages_hook(&self, name: &str) -> Vec<Message> {
        let Some(values) = self.call(name, Vec::new()).await else {
            return Vec::new();
        };
        let Some(value) = values.first() else {
            return Vec::new();
        };
        let json = value_to_json(value);
        serde_json::from_value::<Vec<Message>>(json).unwrap_or_default()
    }
}

#[allow(dead_code)]
fn _string(value: &Value) -> Result<String, scheme_rs::exceptions::Exception> {
    value_to_string(value)
}
