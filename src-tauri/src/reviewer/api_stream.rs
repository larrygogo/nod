//! Collect one Chat Completions SSE reply. A tool call or verdict is only visible
//! to the review loop after the stream has completed.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read};

use serde_json::{json, Value};

/// Only fall back on a request validation error about a streaming field.
/// In particular, "upstream" is not a rejection of "stream".
pub(super) fn rejected_parameter(text: &str) -> Option<&'static str> {
    let text = text.to_lowercase();
    let body = serde_json::from_str::<Value>(&text).unwrap_or_default();
    let error = &body["error"];
    let param = error["param"].as_str().filter(|s| !s.is_empty());
    let reason = param
        .or_else(|| error["message"].as_str())
        .or_else(|| body["message"].as_str())
        .unwrap_or(&text);
    if param.is_none()
        && ![
            "support",
            "unknown",
            "unrecognized",
            "not allowed",
            "not permitted",
            "not available",
            "disabled",
            "must be false",
            "extra_forbidden",
            "不支持",
            "不允许",
        ]
        .iter()
        .any(|s| reason.contains(s))
    {
        return None;
    }
    let mut stream = false;
    for word in reason.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        match word {
            "stream_options" | "include_usage" => return Some("stream_options"),
            "stream" | "streaming" => stream = true,
            _ => {}
        }
    }
    stream.then_some("stream")
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn append(field: &mut Value, fragment: &str) {
    if let Value::String(s) = field {
        s.push_str(fragment);
    } else {
        *field = Value::String(fragment.to_owned());
    }
}

#[derive(Default)]
struct Reply {
    model: Value,
    usage: Value,
    message: Value,
    finish: Value,
    // Parallel calls can arrive interleaved. Never size an array from a remote index.
    calls: BTreeMap<u64, Value>,
}

impl Reply {
    fn push(&mut self, chunk: &Value) -> io::Result<()> {
        if self.model.is_null() && chunk["model"].is_string() {
            self.model = chunk["model"].clone();
        }
        // The usage-only chunk can follow the finish reason and have no choices.
        if let Some(usage) = chunk["usage"].as_object() {
            for (key, value) in usage {
                if !value.is_null() {
                    self.usage[key] = value.clone();
                }
            }
            if chunk["choices"].is_null() {
                return Ok(());
            }
        }
        let choices = chunk["choices"]
            .as_array()
            .ok_or_else(|| invalid("missing choices in chat stream"))?;
        let Some(choice) = choices
            .iter()
            .find(|c| c["index"].as_u64().unwrap_or(0) == 0)
        else {
            return Ok(());
        };
        if !choice["error"].is_null() || choice["finish_reason"] == "error" {
            return Err(invalid("the API reported an error in the chat stream"));
        }
        if choice["finish_reason"].is_string() {
            self.finish = choice["finish_reason"].clone();
        }
        let delta = &choice["delta"];
        if let Some(s) = delta["content"].as_str() {
            append(&mut self.message["content"], s);
        } else if delta["content"].is_array() {
            append(
                &mut self.message["content"],
                &super::api::message_text(delta),
            );
        }
        for key in ["reasoning_content", "reasoning", "refusal"] {
            if let Some(s) = delta[key].as_str() {
                append(&mut self.message[key], s);
            }
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for (position, part) in calls.iter().enumerate() {
                let index = part["index"].as_u64().unwrap_or(position as u64);
                let call = self
                    .calls
                    .entry(index)
                    .or_insert_with(|| json!({"type":"function"}));
                if let Some(id) = part["id"].as_str() {
                    if call["id"] != id {
                        append(&mut call["id"], id);
                    }
                }
                for key in ["name", "arguments"] {
                    if let Some(s) = part["function"][key].as_str() {
                        append(&mut call["function"][key], s);
                    }
                }
                if !part["extra_content"].is_null() {
                    call["extra_content"] = part["extra_content"].clone();
                }
            }
        }
        Ok(())
    }

    fn complete(mut self) -> io::Result<Value> {
        if self.message.is_null() && self.calls.is_empty() && self.finish.is_null() {
            return Err(invalid("empty chat stream"));
        }
        self.message["role"] = json!("assistant");
        if !self.calls.is_empty() {
            if self.calls.values().any(|c| {
                c["id"].as_str().is_none_or(str::is_empty)
                    || c["function"]["name"].as_str().is_none_or(str::is_empty)
            }) {
                return Err(invalid("incomplete tool call in chat stream"));
            }
            self.message["tool_calls"] = Value::Array(self.calls.into_values().collect());
        }
        Ok(json!({
            "model": self.model, "usage": self.usage,
            "choices": [{"message": self.message, "finish_reason": self.finish}]
        }))
    }
}

pub(super) fn read(input: impl Read) -> io::Result<Value> {
    // Bound even an unterminated line. SSE repeats metadata on every token.
    let mut reader = BufReader::new(input.take(64 * 1024 * 1024));
    let mut reply = Reply::default();
    let mut line = String::new();
    let mut data = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "chat stream ended before [DONE]",
            ));
        }
        let field = line
            .trim_start_matches('\u{feff}')
            .trim_end_matches(['\r', '\n']);
        if let Some(value) = field.strip_prefix("data:") {
            if data.is_empty() && value.trim() == "[DONE]" {
                return reply.complete();
            }
            data.push_str(value);
            data.push('\n');
        } else if field
            .strip_prefix("event:")
            .is_some_and(|s| s.trim() == "error")
        {
            return Err(invalid("the API reported an error in the chat stream"));
        } else if field.is_empty() && !data.is_empty() {
            if data.trim().is_empty() {
                data.clear();
                continue;
            }
            let chunk: Value =
                serde_json::from_str(&data).map_err(|_| invalid("invalid JSON in chat stream"))?;
            if !chunk["error"].is_null() {
                // Discard any partial answer. Use the same error reporting as JSON replies.
                return Ok(json!({"error":chunk["error"]}));
            }
            reply.push(&chunk)?;
            data.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_events_and_usage_after_finish() {
        let input = concat!(
            "\u{feff}: heartbeat\r\n\r\ndata:\n\n",
            "event: message\n",
            "data: {\"choices\":[{\"index\":1,\"delta\":{\"content\":\"other\"}},\n",
            "data: {\"index\":0,\"delta\":{\"content\":[{\"text\":\"你\"},\"好\"]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"usage\":{\"completion_tokens\":4}}\n\n",
            "data:[DONE]\n",
        );
        let v = read(input.as_bytes()).unwrap();
        assert_eq!(v["choices"][0]["message"]["content"], "你好");
        assert_eq!(v["choices"][0]["finish_reason"], "stop");
        assert_eq!(v["usage"]["completion_tokens"], 4);
    }

    #[test]
    fn errors_and_incomplete_calls_never_return_partial_tool_calls() {
        let partial =
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\"}]}}]}\n\n";
        for suffix in ["", "data: [DONE]\n\n", "event: error\ndata: {}\n\n"] {
            assert!(read(format!("{partial}{suffix}").as_bytes()).is_err());
        }
        let error = format!("{partial}data: {{\"error\":{{\"message\":\"busy\"}}}}\n\n");
        let v = read(error.as_bytes()).unwrap();
        assert_eq!(v["error"]["message"], "busy");
        assert!(v["choices"].is_null());
    }

    #[test]
    fn only_stream_validation_errors_disable_stream_defaults() {
        for reason in [
            "unsupported upstream model",
            "stream interrupted",
            "unsupported tools",
        ] {
            assert_eq!(rejected_parameter(reason), None);
        }
        assert_eq!(rejected_parameter("stream must be false"), Some("stream"));
        assert_eq!(
            rejected_parameter("Unsupported stream_options.include_usage"),
            Some("stream_options")
        );
        assert_eq!(
            rejected_parameter(
                r#"{"error":{"param":"tools","message":"tools not supported when streaming"}}"#
            ),
            None
        );
    }
}
