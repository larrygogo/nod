//! The Anthropic Messages protocol for the API engine. The engine speaks OpenAI chat completions throughout; for an
//! endpoint set to `protocol = "anthropic"` the request is turned into a Messages request on the way out and the reply
//! back into a chat-completions reply, so the conversation, tools and limits work the same on both.

use serde_json::{json, Map, Value};

/// Output tokens asked for when the request names none: Messages requires the field.
const DEFAULT_MAX_TOKENS: u64 = 16384;

/// A chat-completions request body as a Messages request body.
pub fn request(body: &Value) -> Value {
    let mut out = Map::new();
    let mut system: Vec<String> = vec![];
    let mut msgs: Vec<Value> = vec![];
    // Messages wants user and assistant turns alternating: a turn of the same role as the last one joins it
    let mut push = |role: &str, blocks: Vec<Value>| {
        if blocks.is_empty() {
            return;
        }
        if let Some(last) = msgs.last_mut() {
            if last["role"] == role {
                if let Some(c) = last["content"].as_array_mut() {
                    c.extend(blocks);
                    return;
                }
            }
        }
        msgs.push(json!({"role": role, "content": blocks}));
    };
    for m in body["messages"].as_array().into_iter().flatten() {
        let text = text_of(&m["content"]);
        match m["role"].as_str().unwrap_or("") {
            "system" | "developer" => system.push(text),
            "assistant" => {
                let mut blocks = vec![];
                if !text.trim().is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    let args = c["function"]["arguments"].as_str().unwrap_or("{}");
                    let input = serde_json::from_str::<Value>(args)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    blocks.push(json!({"type": "tool_use", "id": c["id"], "name": c["function"]["name"], "input": input}));
                }
                push("assistant", blocks);
            }
            "tool" => push(
                "user",
                vec![
                    json!({"type": "tool_result", "tool_use_id": m["tool_call_id"], "content": text}),
                ],
            ),
            _ => push("user", vec![json!({"type": "text", "text": text})]),
        }
    }
    // the conversation has to start with the user
    if msgs.first().is_some_and(|m| m["role"] != "user") {
        msgs.insert(
            0,
            json!({"role": "user", "content": [{"type": "text", "text": "."}]}),
        );
    }
    // Messages caches only up to the blocks marked for it: the system (with the tools before it) stays the same
    // through a review, and marking the last block lets the next turn read the conversation so far from the cache.
    // A lookup goes back only 20 blocks from a mark, and one turn with many calls adds more: the end of the turn
    // before (the user turn ahead of the model's latest) is marked too, so it is always found.
    let cache = json!({"type": "ephemeral"});
    let last_model = msgs.iter().rposition(|m| m["role"] == "assistant");
    let marks = [
        last_model.and_then(|i| i.checked_sub(1)),
        msgs.len().checked_sub(1),
    ];
    for i in marks.into_iter().flatten() {
        if let Some(b) = msgs[i]["content"].as_array_mut().and_then(|c| c.last_mut()) {
            b["cache_control"] = cache.clone();
        }
    }
    out.insert("model".into(), body["model"].clone());
    if !system.is_empty() {
        out.insert(
            "system".into(),
            json!([{"type": "text", "text": system.join("\n\n"), "cache_control": cache}]),
        );
    }
    out.insert("messages".into(), json!(msgs));
    let max = body["max_tokens"]
        .as_u64()
        .or_else(|| body["max_completion_tokens"].as_u64())
        .unwrap_or(DEFAULT_MAX_TOKENS);
    out.insert("max_tokens".into(), json!(max));
    if let Some(tools) = body["tools"].as_array() {
        let defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                let f = &t["function"];
                json!({"name": f["name"], "description": f["description"], "input_schema": f["parameters"]})
            })
            .collect();
        out.insert("tools".into(), json!(defs));
        let choice = match &body["tool_choice"] {
            Value::String(s) if s == "none" => json!({"type": "none"}),
            Value::String(s) if s == "required" => json!({"type": "any"}),
            Value::Object(o) => {
                json!({"type": "tool", "name": o.get("function").map(|f| f["name"].clone()).unwrap_or_default()})
            }
            _ => json!({"type": "auto"}),
        };
        out.insert("tool_choice".into(), choice);
    }
    // everything else (temperature, top_p, the user's extra parameters) goes as it is, minus what Messages lacks
    if let Value::Object(b) = body {
        for (k, v) in b {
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
            if !handled.contains(&k.as_str()) && !out.contains_key(k) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// A Messages reply as a chat-completions reply.
pub fn response(res: &Value) -> Value {
    let mut text = String::new();
    let mut calls = vec![];
    for b in res["content"].as_array().into_iter().flatten() {
        match b["type"].as_str() {
            Some("text") => text.push_str(b["text"].as_str().unwrap_or("")),
            Some("tool_use") => calls.push(json!({
                "id": b["id"], "type": "function",
                "function": {"name": b["name"], "arguments": b["input"].to_string()},
            })),
            _ => {}
        }
    }
    let finish = match res["stop_reason"].as_str() {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        _ => "stop",
    };
    let mut message = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    let u = &res["usage"];
    let prompt = [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ]
    .iter()
    .filter_map(|k| u[*k].as_u64())
    .sum::<u64>();
    json!({
        "model": res["model"],
        "choices": [{"message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": prompt, "completion_tokens": u["output_tokens"],
            "prompt_tokens_details": {"cached_tokens": u["cache_read_input_tokens"]}},
    })
}

/// Message content as plain text: a string, or the text parts of a list.
pub(super) fn text_of(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool conversation goes over and comes back intact: the system prompt apart, tool calls as tool_use blocks,
    /// their results joined into one user turn, and the reply's tool_use back as tool_calls.
    #[test]
    fn a_tool_conversation_round_trips() {
        let body = json!({
            "model": "claude-opus-5-5", "temperature": 0, "response_format": {"type": "json_object"},
            "messages": [
                {"role": "system", "content": "review"},
                {"role": "user", "content": "the diff"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}},
                    {"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"b.rs\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "A"},
                {"role": "tool", "tool_call_id": "c2", "content": "B"},
                {"role": "user", "content": "time is up"},
            ],
            "tools": [{"type": "function", "function": {"name": "read_file", "description": "read", "parameters": {"type": "object"}}}],
            "tool_choice": "none",
        });
        let r = request(&body);
        // the system and the end of the conversation are marked for the prompt cache
        let cache = json!({"type": "ephemeral"});
        assert_eq!(
            r["system"],
            json!([{"type": "text", "text": "review", "cache_control": cache}])
        );
        assert_eq!(r["max_tokens"], DEFAULT_MAX_TOKENS);
        assert_eq!(r["temperature"], 0);
        assert!(r.get("response_format").is_none());
        assert_eq!(r["tool_choice"], json!({"type": "none"}));
        assert_eq!(r["tools"][0]["input_schema"], json!({"type": "object"}));
        let m = r["messages"].as_array().unwrap();
        assert_eq!(
            m.len(),
            3,
            "user, assistant, then the results and the next message as one user turn"
        );
        assert_eq!(m[1]["content"][1]["input"], json!({"path": "b.rs"}));
        assert_eq!(m[2]["content"][0]["tool_use_id"], "c1");
        assert_eq!(m[2]["content"][2]["text"], "time is up");
        assert_eq!(m[2]["content"][2]["cache_control"], cache);
        assert!(m[1]["content"][1].get("cache_control").is_none());
        // the end of the turn before the model's latest: the first user turn here
        assert_eq!(m[0]["content"][0]["cache_control"], cache);

        let back = response(&json!({
            "model": "claude-opus-5-5", "stop_reason": "tool_use",
            "content": [{"type": "text", "text": "looking"}, {"type": "tool_use", "id": "t1", "name": "read_file", "input": {"path": "c.rs"}}],
            "usage": {"input_tokens": 100, "cache_read_input_tokens": 20, "output_tokens": 5},
        }));
        let msg = &back["choices"][0]["message"];
        assert_eq!(msg["content"], "looking");
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "read_file");
        assert_eq!(
            serde_json::from_str::<Value>(
                msg["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
            json!({"path": "c.rs"})
        );
        assert_eq!(back["usage"]["prompt_tokens"], 120);
        assert_eq!(back["usage"]["prompt_tokens_details"]["cached_tokens"], 20);
        assert_eq!(back["choices"][0]["finish_reason"], "tool_calls");
    }
}
