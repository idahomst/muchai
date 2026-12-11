//! JSON-RPC for MCP: initialize, ping, tools/list, tools/call.

use crate::mcp::backend::Backend;
use crate::mcp::tools::{call_tool, is_tool, tool_list};
use serde_json::{json, Value};

/// The protocol version MuchAI speaks.
pub const PROTOCOL: &str = "2025-06-18";
/// Versions a client may negotiate down to.
const SUPPORTED: [&str; 2] = [PROTOCOL, "2025-03-26"];

const INSTRUCTIONS: &str = "MuchAI makes and edits images on this computer with local models. Call muchai_list_models to choose a model, muchai_list_loras for style add-ons, then muchai_generate. Use copy_to to put the images in the project you are building.";

/// What to send back: nothing (a notification) or one JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    None,
    Json(Value),
}

fn error(id: Value, code: i64, message: &str) -> Reply {
    Reply::Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}

fn result(id: Value, result: Value) -> Reply {
    Reply::Json(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub fn handle(b: &dyn Backend, msg: &Value, progress: &(dyn Fn(u32, u32) + Sync)) -> Reply {
    let Some(obj) = msg.as_object() else {
        return error(Value::Null, -32600, "Invalid request: expected one JSON-RPC object.");
    };
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return error(obj.get("id").cloned().unwrap_or(Value::Null), -32600, "Invalid request: no method.");
    };
    // A message without an id is a notification: never answered.
    let Some(id) = obj.get("id").cloned() else {
        return Reply::None;
    };
    let params = obj.get("params").cloned().unwrap_or(json!({}));
    match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = SUPPORTED.iter().find(|v| **v == asked).copied().unwrap_or(PROTOCOL);
            result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "muchai", "title": "MuchAI", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => result(id, json!({"tools": tool_list()})),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return error(id, -32602, "Invalid params: tools/call needs a tool name.");
            };
            if !is_tool(name) {
                return error(id, -32602, &format!("Unknown tool: {name}"));
            }
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let r = call_tool(b, name, &args, progress);
            let mut out = json!({
                "content": [{"type": "text", "text": r.text}],
                "isError": r.is_error,
            });
            if let Some(s) = r.structured {
                out["structuredContent"] = s;
            }
            result(id, out)
        }
        _ => error(id, -32601, &format!("Method not found: {method}")),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::backend::mock::MockBackend;
    use serde_json::json;

    fn call(msg: Value) -> Value {
        match handle(&MockBackend::default(), &msg, &|_, _| {}) {
            Reply::Json(v) => v,
            Reply::None => panic!("expected a reply to {msg}"),
        }
    }

    #[test]
    fn initialize_negotiates_version() {
        let r = call(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}));
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "muchai");
        assert!(r["result"]["capabilities"]["tools"].is_object());
        let r = call(json!({"jsonrpc": "2.0", "id": 2, "method": "initialize",
            "params": {"protocolVersion": "1999-01-01"}}));
        assert_eq!(r["result"]["protocolVersion"], PROTOCOL);
        assert_eq!(r["id"], 2);
    }

    #[test]
    fn notifications_get_no_reply() {
        let b = MockBackend::default();
        let msg = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert!(matches!(handle(&b, &msg, &|_, _| {}), Reply::None));
    }

    #[test]
    fn ping_answers_empty_result() {
        let r = call(json!({"jsonrpc": "2.0", "id": "a", "method": "ping"}));
        assert_eq!(r, json!({"jsonrpc": "2.0", "id": "a", "result": {}}));
    }

    #[test]
    fn unknown_method_is_32601() {
        let r = call(json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}));
        assert_eq!(r["error"]["code"], -32601);
    }

    #[test]
    fn bad_shape_is_32600() {
        let r = call(json!([1, 2]));
        assert_eq!(r["error"]["code"], -32600);
        let r = call(json!({"id": 1}));
        assert_eq!(r["error"]["code"], -32600);
    }

    #[test]
    fn unknown_tool_is_32602() {
        let r = call(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "rm_rf"}}));
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn tool_errors_are_results_not_rpc_errors() {
        let r = call(json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "muchai_generate", "arguments": {"model_id": "nope", "prompt": "x"}}}));
        assert!(r.get("error").is_none(), "{r}");
        assert_eq!(r["result"]["isError"], true);
        assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("nope"));
    }

    #[test]
    fn tools_list_and_call_shapes() {
        let r = call(json!({"jsonrpc": "2.0", "id": 6, "method": "tools/list"}));
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 5);
        let r = call(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": "muchai_status", "arguments": {}}}));
        assert_eq!(r["result"]["isError"], false);
        assert_eq!(r["result"]["content"][0]["type"], "text");
        assert_eq!(r["result"]["structuredContent"]["device"], "RTX 3060");
    }
}
