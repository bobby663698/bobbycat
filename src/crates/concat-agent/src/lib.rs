//! The assistant: one conversation against a model, streamed token by token.
//!
//! Two wire formats are spoken, because they are the two that every provider a
//! user brings either implements or proxies: the OpenAI one (`/chat/completions`
//! with SSE `choices[].delta.content`), and the Anthropic one (`/v1/messages`
//! with `content_block_delta`). Everything else — DeepSeek, Moonshot, SiliconFlow,
//! Ollama, LM Studio, a company gateway — is the OpenAI shape behind another
//! `base`, which is why `base` is a field and not a constant.
//!
//! Deliberately synchronous: the caller owns a thread, calls [`chat`] on it, and
//! gets each delta through a sink as it arrives. No runtime, no channels, no
//! cancellation token — a dropped connection is the cancellation.

mod anthropic;
mod config;
mod openai;
mod sse;

pub use config::{Config, DesktopEndpointError, Endpoint, Flavour, save_desktop_endpoint};

#[cfg(windows)]
mod credentials;

use serde::{Deserialize, Serialize};

/// Why a conversation could not be had.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint returned a non-success HTTP status.
    #[error("model endpoint returned HTTP {0}")]
    Status(u16),
    /// The request never got an answer.
    #[error("transport: {0}")]
    Transport(String),
    /// The stream carried something that was not the documented shape.
    #[error("protocol: {0}")]
    Protocol(String),
    /// The config file could not be read or written.
    #[error("config: {0}")]
    Config(String),
}

impl From<ureq::Error> for Error {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Status(code, _) => Error::Status(code),
            ureq::Error::Transport(_) => Error::Transport("could not reach model endpoint".into()),
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Error::Protocol("model endpoint returned invalid JSON".into())
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Error::Transport("could not read model response".into())
    }
}

/// Who is speaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Instructions the host sets before the conversation.
    System,
    /// Something the person typed.
    User,
    /// Something the model answered.
    Assistant,
}

/// One turn on the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    /// Who produced this turn.
    pub role: Role,
    /// The text of the turn.
    pub content: String,
}

impl Message {
    /// A system instruction before the conversation.
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
        }
    }

    /// A turn from the person.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
        }
    }

    /// A turn from the model.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
        }
    }
}

/// Run one conversation to completion.
///
/// `sink` is called once per delta with the text of that delta; the return value
/// is the whole reply, so a caller that only wants the end result can ignore the
/// sink. The sink runs on the calling thread.
pub fn chat(
    endpoint: &Endpoint,
    messages: &[Message],
    sink: &mut dyn FnMut(&str),
) -> Result<String, Error> {
    match endpoint.flavour {
        Flavour::Anthropic => anthropic::stream(endpoint, messages, sink),
        Flavour::OpenAi => openai::stream(endpoint, messages, sink),
    }
}

/// Result of looking for the selected model on the endpoint's model list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelDiagnostic {
    /// The selected model appears in the returned list.
    Listed,
    /// The endpoint answered, but the selected model was not listed.
    /// Gateways can omit models, so this does not prove chat is unavailable.
    NotListed,
}

/// A model-list probe failed. These values carry no URL, key or response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ModelDiagnosticError {
    /// The endpoint returned an HTTP error.
    #[error("model endpoint returned HTTP {0}")]
    Http(u16),
    /// The connection failed or timed out.
    #[error("could not reach model endpoint")]
    Transport,
    /// The response was not a model list.
    #[error("model endpoint returned an invalid model list")]
    InvalidResponse,
}

/// Probe the selected model without a completion request or project data.
/// Run this on a worker. Success only verifies the model list, not chat.
pub fn diagnose_model(endpoint: &Endpoint) -> Result<ModelDiagnostic, ModelDiagnosticError> {
    let agent = model_agent()
        .timeout(std::time::Duration::from_secs(5))
        .build();
    let response = model_request(&agent, endpoint)
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(code, _) => ModelDiagnosticError::Http(code),
            ureq::Error::Transport(_) => ModelDiagnosticError::Transport,
        })?;
    if !(200..300).contains(&response.status()) {
        return Err(ModelDiagnosticError::Http(response.status()));
    }
    let body: serde_json::Value = response
        .into_json()
        .map_err(|_| ModelDiagnosticError::InvalidResponse)?;
    let data = body["data"]
        .as_array()
        .ok_or(ModelDiagnosticError::InvalidResponse)?;
    if data.iter().any(|model| model["id"].as_str().is_none()) {
        return Err(ModelDiagnosticError::InvalidResponse);
    }
    Ok(
        if data
            .iter()
            .any(|model| model["id"].as_str() == Some(endpoint.model.as_str()))
        {
            ModelDiagnostic::Listed
        } else {
            ModelDiagnostic::NotListed
        },
    )
}

/// Ask the endpoint what models it serves, for the picker.
///
/// OpenAI-compatible endpoints answer `GET {base}/models`; Anthropic answers
/// `GET {base}/v1/models`. A failure here is not fatal — the picker falls back
/// to the model already in the config plus free text.
pub fn models(endpoint: &Endpoint) -> Result<Vec<String>, Error> {
    let resp = successful(model_request(&model_agent().build(), endpoint).call())?;
    let v: serde_json::Value = resp.into_json()?;
    let mut out = Vec::new();
    if let Some(items) = v["data"].as_array() {
        for item in items {
            if let Some(id) = item["id"].as_str() {
                out.push(id.to_owned());
            }
        }
    }
    Ok(out)
}

fn model_agent() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().redirects(0)
}

fn successful(response: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response, Error> {
    let response = response?;
    if !(200..300).contains(&response.status()) {
        return Err(Error::Status(response.status()));
    }
    Ok(response)
}

fn model_request(agent: &ureq::Agent, endpoint: &Endpoint) -> ureq::Request {
    let url = match endpoint.flavour {
        Flavour::Anthropic => format!("{}/v1/models", endpoint.base.trim_end_matches('/')),
        Flavour::OpenAi => format!("{}/models", endpoint.base.trim_end_matches('/')),
    };
    let key = endpoint.resolve_key();
    let req = agent.get(&url);
    match endpoint.flavour {
        Flavour::Anthropic => req
            .set("x-api-key", &key)
            .set("anthropic-version", "2023-06-01"),
        Flavour::OpenAi => req.set("Authorization", &format!("Bearer {key}")),
    }
}

/// The system prompt BobbyCat ships with, when the user has not written one.
pub const DEFAULT_SYSTEM: &str = "You are the assistant inside BobbyCat, a video editor. \
Answer in the user's language. When the user asks for an edit, reply with the \
concrete steps in BobbyCat's own terms — tracks, clips, keyframes, effects — \
not with generic advice.";

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    fn probe(
        flavour: Flavour,
        status: &str,
        body: &str,
    ) -> Result<ModelDiagnostic, ModelDiagnosticError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut endpoint = Endpoint::custom(
            "test",
            format!("http://{}", listener.local_addr().unwrap()),
            "chosen",
        );
        endpoint.flavour = flavour;
        endpoint.key = "test-token".into();
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                let bytes = reader.read_line(&mut line).unwrap();
                if bytes == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line.to_ascii_lowercase());
            }
            match flavour {
                Flavour::OpenAi => {
                    assert!(request.starts_with("get /models "));
                    assert!(request.contains("authorization: bearer test-token\r\n"));
                }
                Flavour::Anthropic => {
                    assert!(request.starts_with("get /v1/models "));
                    assert!(request.contains("x-api-key: test-token\r\n"));
                    assert!(request.contains("anthropic-version: 2023-06-01\r\n"));
                }
            }
            stream.write_all(answer.as_bytes()).unwrap();
        });
        let result = diagnose_model(&endpoint);
        if result != Err(ModelDiagnosticError::Transport) {
            server.join().unwrap();
        }
        result
    }

    #[test]
    fn diagnoses_selected_model_without_a_completion() {
        assert_eq!(
            probe(Flavour::OpenAi, "200 OK", r#"{"data":[{"id":"chosen"}]}"#),
            Ok(ModelDiagnostic::Listed)
        );
        assert_eq!(
            probe(Flavour::Anthropic, "200 OK", r#"{"data":[{"id":"other"}]}"#),
            Ok(ModelDiagnostic::NotListed)
        );
    }

    #[test]
    fn diagnoses_refusals_without_provider_body_and_rejects_invalid_shape() {
        assert_eq!(
            probe(
                Flavour::OpenAi,
                "401 Unauthorized",
                "sensitive provider reply"
            ),
            Err(ModelDiagnosticError::Http(401))
        );
        assert_eq!(
            probe(Flavour::OpenAi, "200 OK", r#"{"data":[{}]}"#),
            Err(ModelDiagnosticError::InvalidResponse)
        );
    }
}
