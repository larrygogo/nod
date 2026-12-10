//! The Google GenAI protocol (Gemini `models/<model>:generateContent`) for the API engine: the chat-completions
//! request the engine builds is turned into a generateContent request, and the reply back (see api_anthropic).
//!
//! Gemini's function calls have no ids, and newer models attach a thought signature that has to come back with the
//! call: both ride in the tool call id the engine echoes (`g<n>|<signature>`).

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};

static NEXT: AtomicU64 = AtomicU64::new(1);

/// A chat-completions request body as a generateContent request body (the model goes in the URL).
pub fn request(body: &Value) -> Value {
    let mut system: Vec<String> = vec![];
    let mut contents: Vec<Value> = vec![];
    // tool results name their call by id; Gemini wants the function's name
    let mut names: std::collections::HashMap<String, String> = Default::default();
    let mut push = |role: &str, parts: Vec<Value>| {
        if parts.is_empty() {
            return;
        }
        if let Some(last) = contents.last_mut() {
            if last["role"] == role {
                if let Some(p) = last["parts"].as_array_mut() {
                    p.extend(parts);
                    return;
                }
            }
        }
        contents.push(json!({"role": role, "parts": parts}));
    };
    for m in body["messages"].as_array().into_iter().flatten() {
        let text = super::api_anthropic::text_of(&m["content"]);
        match m["role"].as_str().unwrap_or("") {
            "system" | "developer" => system.push(text),
            "assistant" => {
                let mut parts = vec![];
                if !text.trim().is_empty() {
                    parts.push(json!({"text": text}));
                }
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    let id = c["id"].as_str().unwrap_or("");
                    let name = c["function"]["name"].as_str().unwrap_or("");
                    names.insert(id.to_string(), name.to_string());
                    let args = serde_json::from_str::<Value>(
                        c["function"]["arguments"].as_str().unwrap_or("{}"),
                    )
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                    let mut part = json!({"functionCall": {"name": name, "args": args}});
                    if let Some((_, sig)) = id.split_once('|') {
                        part["thoughtSignature"] = json!(sig);
                    }
                    parts.push(part);
                }
                push("model", parts);
            }
            "tool" => {
                let id = m["tool_call_id"].as_str().unwrap_or("");
                let name = names.get(id).cloned().unwrap_or_default();
                push(
                    "user",
                    vec![
                        json!({"functionResponse": {"name": name, "response": {"content": text}}}),
                    ],
                );
            }
            _ => push("user", vec![json!({"text": text})]),
        }
    }
    let mut out = Map::new();
    if !system.is_empty() {
        out.insert(
            "systemInstruction".into(),
            json!({"parts": [{"text": system.join("\n\n")}]}),
        );
    }
    out.insert("contents".into(), json!(contents));
    if let Some(tools) = body["tools"].as_array() {
        let decls: Vec<Value> = tools
            .iter()
            .map(|t| {
                let f = &t["function"];
                json!({"name": f["name"], "description": f["description"], "parameters": f["parameters"]})
            })
            .collect();
        out.insert("tools".into(), json!([{"functionDeclarations": decls}]));
        let mode = match &body["tool_choice"] {
            Value::String(s) if s == "none" => "NONE",
            Value::String(s) if s == "required" => "ANY",
            _ => "AUTO",
        };
        out.insert(
            "toolConfig".into(),
            json!({"functionCallingConfig": {"mode": mode}}),
        );
    }
    // sampling settings go in generationConfig: the usual names mapped, anything else as written
    let mut gen = Map::new();
    if body["response_format"]["type"] == "json_object" {
        gen.insert("responseMimeType".into(), json!("application/json"));
    }
    if let Value::Object(b) = body {
        for (k, v) in b {
            let key = match k.as_str() {
                "model" | "messages" | "tools" | "tool_choice" | "response_format" | "stream" => {
                    continue
                }
                "max_tokens" | "max_completion_tokens" => "maxOutputTokens",
                "top_p" => "topP",
                "top_k" => "topK",
                other => other,
            };
            gen.insert(key.to_string(), v.clone());
        }
    }
    if !gen.is_empty() {
        out.insert("generationConfig".into(), Value::Object(gen));
    }
    Value::Object(out)
}

/// A generateContent reply as a chat-completions reply.
pub fn response(res: &Value) -> Value {
    let cand = &res["candidates"][0];
    let mut text = String::new();
    let mut calls = vec![];
    for p in cand["content"]["parts"].as_array().into_iter().flatten() {
        if let Some(t) = p["text"].as_str() {
            if p["thought"] != true {
                text.push_str(t);
            }
        } else if p["functionCall"].is_object() {
            let mut id = format!("g{}", NEXT.fetch_add(1, Ordering::Relaxed));
            if let Some(sig) = p["thoughtSignature"].as_str() {
                id = format!("{id}|{sig}");
            }
            calls.push(json!({
                "id": id, "type": "function",
                "function": {"name": p["functionCall"]["name"], "arguments": p["functionCall"]["args"].to_string()},
            }));
        }
    }
    let finish = match cand["finishReason"].as_str() {
        Some("MAX_TOKENS") => "length",
        _ if !calls.is_empty() => "tool_calls",
        _ => "stop",
    };
    let mut message = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    let u = &res["usageMetadata"];
    json!({
        "model": res["modelVersion"],
        "choices": [{"message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": u["promptTokenCount"], "completion_tokens": u["candidatesTokenCount"],
            "prompt_tokens_details": {"cached_tokens": u["cachedContentTokenCount"]}},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A call comes back with its thought signature in the id, and goes out again with it; its result is named by
    /// the function.
    #[test]
    fn a_tool_conversation_round_trips_with_its_signature() {
        let back = response(
            &json!({"modelVersion": "gemini-3-pro", "candidates": [{"content": {"role": "model", "parts": [
            {"text": "thinking", "thought": true},
            {"functionCall": {"name": "read_file", "args": {"path": "a.rs"}}, "thoughtSignature": "SIG"},
        ]}, "finishReason": "STOP"}], "usageMetadata": {"promptTokenCount": 40, "candidatesTokenCount": 2}}),
        );
        let msg = &back["choices"][0]["message"];
        assert!(msg["content"].is_null(), "thoughts are not the answer");
        let id = msg["tool_calls"][0]["id"].as_str().unwrap().to_string();
        assert!(id.ends_with("|SIG"));
        assert_eq!(back["usage"]["prompt_tokens"], 40);

        let body = json!({
            "model": "gemini-3-pro", "temperature": 0, "top_p": 0.9, "response_format": {"type": "json_object"},
            "messages": [
                {"role": "system", "content": "review"},
                {"role": "user", "content": "the diff"},
                msg.clone(),
                {"role": "tool", "tool_call_id": id, "content": "A"},
            ],
            "tools": [{"type": "function", "function": {"name": "read_file", "description": "read", "parameters": {"type": "object"}}}],
            "tool_choice": "none",
        });
        let r = request(&body);
        assert_eq!(r["systemInstruction"]["parts"][0]["text"], "review");
        assert_eq!(r["contents"][1]["parts"][0]["thoughtSignature"], "SIG");
        assert_eq!(
            r["contents"][2]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );
        assert_eq!(r["toolConfig"]["functionCallingConfig"]["mode"], "NONE");
        assert_eq!(
            r["generationConfig"],
            json!({"temperature": 0, "topP": 0.9, "responseMimeType": "application/json"})
        );
        assert!(r.get("model").is_none());
    }
}
