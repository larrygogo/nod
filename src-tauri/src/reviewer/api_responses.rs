//! The OpenAI Responses protocol (`/responses`) for the API engine: the chat-completions request the engine builds
//! is turned into a Responses request, and the reply back into a chat-completions reply (see api_anthropic).

use serde_json::{json, Map, Value};

/// A chat-completions request body as a Responses request body.
pub fn request(body: &Value) -> Value {
    let mut out = Map::new();
    let mut system: Vec<String> = vec![];
    let mut input: Vec<Value> = vec![];
    for m in body["messages"].as_array().into_iter().flatten() {
        let text = super::api_anthropic::text_of(&m["content"]);
        match m["role"].as_str().unwrap_or("") {
            "system" | "developer" => system.push(text),
            "assistant" => {
                if !text.trim().is_empty() {
                    input.push(json!({"role": "assistant", "content": text}));
                }
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    input.push(json!({"type": "function_call", "call_id": c["id"], "name": c["function"]["name"],
                        "arguments": c["function"]["arguments"]}));
                }
            }
            "tool" => input.push(json!({"type": "function_call_output", "call_id": m["tool_call_id"], "output": text})),
            _ => input.push(json!({"role": "user", "content": text})),
        }
    }
    out.insert("model".into(), body["model"].clone());
    if !system.is_empty() {
        out.insert("instructions".into(), json!(system.join("\n\n")));
    }
    out.insert("input".into(), json!(input));
    // nothing is kept on the provider's side
    out.insert("store".into(), json!(false));
    if let Some(n) = body["max_tokens"]
        .as_u64()
        .or_else(|| body["max_completion_tokens"].as_u64())
    {
        out.insert("max_output_tokens".into(), json!(n));
    }
    if let Some(tools) = body["tools"].as_array() {
        let defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                let f = &t["function"];
                json!({"type": "function", "name": f["name"], "description": f["description"], "parameters": f["parameters"]})
            })
            .collect();
        out.insert("tools".into(), json!(defs));
        let choice = match &body["tool_choice"] {
            Value::Object(o) => {
                json!({"type": "function", "name": o.get("function").map(|f| f["name"].clone()).unwrap_or_default()})
            }
            Value::String(s) => json!(s),
            _ => json!("auto"),
        };
        out.insert("tool_choice".into(), choice);
    }
    if body["response_format"]["type"] == "json_object" {
        out.insert("text".into(), json!({"format": {"type": "json_object"}}));
    }
    if let Value::Object(b) = body {
        let handled = [
            "model",
            "messages",
            "max_tokens",
            "max_completion_tokens",
            "tools",
            "tool_choice",
            "response_format",
            "stream",
        ];
        for (k, v) in b {
            if !handled.contains(&k.as_str()) && !out.contains_key(k) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// A Responses reply as a chat-completions reply.
pub fn response(res: &Value) -> Value {
    let mut text = String::new();
    let mut calls = vec![];
    for item in res["output"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("message") => {
                for c in item["content"].as_array().into_iter().flatten() {
                    if c["type"] == "output_text" {
                        text.push_str(c["text"].as_str().unwrap_or(""));
                    }
                }
            }
            Some("function_call") => calls.push(json!({
                "id": item["call_id"], "type": "function",
                "function": {"name": item["name"], "arguments": item["arguments"]},
            })),
            _ => {}
        }
    }
    let finish = if res["incomplete_details"]["reason"] == "max_output_tokens" {
        "length"
    } else if !calls.is_empty() {
        "tool_calls"
    } else {
        "stop"
    };
    let mut message = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    json!({
        "model": res["model"],
        "choices": [{"message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": res["usage"]["input_tokens"], "completion_tokens": res["usage"]["output_tokens"],
            "prompt_tokens_details": {"cached_tokens": res["usage"]["input_tokens_details"]["cached_tokens"]}},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_conversation_round_trips() {
        let body = json!({
            "model": "gpt-5", "temperature": 0, "max_tokens": 100,
            "messages": [
                {"role": "system", "content": "review"},
                {"role": "user", "content": "the diff"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "A"},
            ],
            "tools": [{"type": "function", "function": {"name": "read_file", "description": "read", "parameters": {"type": "object"}}}],
            "tool_choice": "auto",
        });
        let r = request(&body);
        assert_eq!(
            (r["instructions"].as_str(), r["store"].as_bool()),
            (Some("review"), Some(false))
        );
        assert_eq!(r["max_output_tokens"], 100);
        assert_eq!(r["tools"][0]["name"], "read_file");
        assert_eq!(r["input"][1]["type"], "function_call");
        assert_eq!(
            r["input"][2],
            json!({"type": "function_call_output", "call_id": "c1", "output": "A"})
        );

        let back = response(&json!({"model": "gpt-5", "output": [
            {"type": "reasoning", "summary": []},
            {"type": "function_call", "call_id": "c2", "name": "list_dir", "arguments": "{}"},
        ], "usage": {"input_tokens": 50, "output_tokens": 3}}));
        assert_eq!(back["choices"][0]["message"]["tool_calls"][0]["id"], "c2");
        assert_eq!(back["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(back["usage"]["prompt_tokens"], 50);
    }
}
