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
    // sampling settings go in generationConfig: only known Gemini fields and mapped OpenAI names
    let mut gen = Map::new();
    if body["response_format"]["type"] == "json_object" {
        gen.insert("responseMimeType".into(), json!("application/json"));
    }
    if let Value::Object(b) = body {
        for (k, v) in b {
            let key = match k.as_str() {
                "max_tokens" | "max_completion_tokens" => "maxOutputTokens",
                "top_p" => "topP",
                "top_k" => "topK",
                "temperature"
                | "topP"
                | "topK"
                | "maxOutputTokens"
                | "candidateCount"
                | "stopSequences"
                | "presencePenalty"
                | "frequencyPenalty"
                | "responseMimeType"
                | "responseSchema"
                | "responseJsonSchema"
                | "responseLogprobs"
                | "logprobs"
                | "seed"
                | "thinkingConfig"
                | "responseModalities"
                | "mediaResolution"
                | "speechConfig"
                | "enableEnhancedCivicAnswers" => k.as_str(),
                _ => continue,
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
    let u = &res["usageMetadata"];
    let completion = match (
        u["candidatesTokenCount"].as_u64(),
        u["thoughtsTokenCount"].as_u64(),
    ) {
        (None, None) => Value::Null,
        (c, t) => json!(c.unwrap_or(0).saturating_add(t.unwrap_or(0))),
    };
    let usage = json!({
        "prompt_tokens": u["promptTokenCount"],
        "completion_tokens": completion,
        "prompt_tokens_details": {"cached_tokens": u["cachedContentTokenCount"]},
    });
    let Some(cand) = res["candidates"].as_array().and_then(|c| c.first()) else {
        let mut out = json!({
            "model": res["modelVersion"],
            "choices": [],
            "usage": usage,
        });
        if !res["error"].is_null() {
            out["error"] = res["error"].clone();
        } else if let Some(reason) = res["promptFeedback"]["blockReason"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            out["error"] = json!({"message": format!("prompt blocked: {reason}")});
        }
        return out;
    };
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
    let raw_reason = cand["finishReason"].as_str().unwrap_or("");
    let (finish, refusal) = match raw_reason {
        "MAX_TOKENS" => ("length", None),
        r @ ("SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII") => {
            ("content_filter", Some(format!("blocked: {r}")))
        }
        "MALFORMED_FUNCTION_CALL" => (
            "malformed_function_call",
            Some("malformed function call".to_string()),
        ),
        _ if !calls.is_empty() => ("tool_calls", None),
        "" | "STOP" => ("stop", None),
        other => (other, None),
    };
    let mut message = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    if text.is_empty() && calls.is_empty() {
        if let Some(reason) = refusal {
            message["refusal"] = json!(reason);
        }
    }
    let mut out = json!({
        "model": res["modelVersion"],
        "choices": [{"message": message, "finish_reason": finish}],
        "usage": usage,
    });
    if !res["error"].is_null() {
        out["error"] = res["error"].clone();
    }
    out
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

    #[test]
    fn thoughts_blocks_and_unknown_generation_params_are_handled_explicitly() {
        let with_thoughts = response(&json!({
            "candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 3, "thoughtsTokenCount": 17}
        }));
        assert_eq!(with_thoughts["usage"]["completion_tokens"], 20);

        let thoughts_only = response(&json!({
            "candidates": [{"content": {"parts": []}, "finishReason": "MAX_TOKENS"}],
            "usageMetadata": {"promptTokenCount": 10, "thoughtsTokenCount": 12}
        }));
        assert_eq!(thoughts_only["usage"]["completion_tokens"], 12);
        assert_eq!(thoughts_only["choices"][0]["finish_reason"], "length");

        let blocked_prompt = response(&json!({
            "candidates": [],
            "promptFeedback": {"blockReason": "SAFETY"}
        }));
        assert!(blocked_prompt["choices"].as_array().unwrap().is_empty());
        assert_eq!(blocked_prompt["error"]["message"], "prompt blocked: SAFETY");

        let empty_no_reason = response(&json!({"candidates": []}));
        assert!(empty_no_reason["choices"].as_array().unwrap().is_empty());

        for reason in [
            "SAFETY",
            "RECITATION",
            "PROHIBITED_CONTENT",
            "BLOCKLIST",
            "SPII",
        ] {
            let r = response(&json!({"candidates": [{"finishReason": reason}]}));
            assert_eq!(r["choices"][0]["finish_reason"], "content_filter");
            assert!(r["choices"][0]["message"]["refusal"]
                .as_str()
                .unwrap()
                .contains(reason));
        }

        let malformed =
            response(&json!({"candidates": [{"finishReason": "MALFORMED_FUNCTION_CALL"}]}));
        assert_eq!(
            malformed["choices"][0]["finish_reason"],
            "malformed_function_call"
        );
        assert!(malformed["choices"][0]["message"]["refusal"].is_string());

        let r = request(&json!({
            "model": "gemini-3-pro",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 128,
            "reasoning_effort": "high",
            "thinking": {"type": "enabled"},
            "enable_thinking": true,
            "parallel_tool_calls": false,
            "stream_options": {"include_usage": true},
            "prompt_cache_key": "nod-1",
            "thinkingConfig": {"thinkingBudget": 1024},
            "temperature": 0.2
        }));
        assert_eq!(
            r["generationConfig"],
            json!({
                "maxOutputTokens": 128,
                "thinkingConfig": {"thinkingBudget": 1024},
                "temperature": 0.2
            })
        );
    }
}
