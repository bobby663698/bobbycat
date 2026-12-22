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
        Flavour::Anthropic => anthropic::stream(endpoint, messages, None, sink),
        Flavour::OpenAi => openai::stream(endpoint, messages, None, sink),
    }
}

/// Explicit consent for a single image-bearing request. The caller must obtain
/// this again for each operation after showing the actual frames and endpoint.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImageConsent {
    Declined,
    ApprovedForThisRequest,
}

pub const MAX_IMAGE_ATTACHMENTS: usize = 4;
pub const MAX_IMAGE_BYTES: usize = 128 * 1024;
pub const MAX_IMAGE_EDGE: u32 = 512;

/// One locally re-encoded low-resolution PNG. Never part of the serializable
/// conversation history, and deliberately has no Debug implementation.
pub struct ImageAttachment {
    png: Vec<u8>,
}

impl ImageAttachment {
    /// Locally encode the selected frame's RGB pixels as PNG. No paths,
    /// arbitrary encoded files or metadata are accepted by this API.
    pub fn from_rgb(width: u32, height: u32, pixels: &[u8]) -> Result<Self, Error> {
        let invalid = || Error::Protocol("image must be a bounded RGB frame".into());
        if width == 0 || height == 0 || width > MAX_IMAGE_EDGE || height > MAX_IMAGE_EDGE
            || pixels.len() != (width as usize) * (height as usize) * 3
        {
            return Err(invalid());
        }
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, width, height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().map_err(|_| invalid())?;
            writer.write_image_data(pixels).map_err(|_| invalid())?;
            writer.finish().map_err(|_| invalid())?;
        }
        if png.len() > MAX_IMAGE_BYTES {
            return Err(invalid());
        }
        Ok(Self { png })
    }

    pub(crate) fn base64(&self) -> String {
        use base64::{Engine, engine::general_purpose::STANDARD};
        STANDARD.encode(&self.png)
    }
}

fn approve_images(endpoint: &Endpoint, messages: &[Message], consent: ImageConsent,
    images: &[ImageAttachment]) -> Result<(), Error> {
    if !endpoint.accepts_images || endpoint.image_destination().is_none() {
        return Err(Error::Protocol("the selected endpoint has no explicit image-input capability".into()));
    }
    if consent != ImageConsent::ApprovedForThisRequest {
        return Err(Error::Protocol("this operation has no image-sharing approval".into()));
    }
    if images.is_empty() || images.len() > MAX_IMAGE_ATTACHMENTS
        || !messages.last().is_some_and(|m| m.role == Role::User)
    {
        return Err(Error::Protocol("image input requires 1–4 frames on the final user turn".into()));
    }
    Ok(())
}

/// Explicit, bounded image-bearing variant of chat. The ordinary chat API
/// always sends text only. Images are attached to the final user turn only.
pub fn chat_with_images(
    endpoint: &Endpoint,
    messages: &[Message],
    consent: ImageConsent,
    images: &[ImageAttachment],
    sink: &mut dyn FnMut(&str),
) -> Result<String, Error> {
    approve_images(endpoint, messages, consent, images)?;
    match endpoint.flavour {
        Flavour::Anthropic => anthropic::stream(endpoint, messages, Some(images), sink),
        Flavour::OpenAi => openai::stream(endpoint, messages, Some(images), sink),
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

#[cfg(test)]
mod image_protocol_tests {
    use super::*;
    use serde_json::json;

    fn fixture_image() -> ImageAttachment {
        ImageAttachment::from_rgb(1, 1, &[255, 0, 0]).unwrap()
    }

    #[test]
    fn image_payload_is_bounded_and_encoded_as_plain_png() {
        let image = fixture_image();
        assert!(image.png.starts_with(b"\x89PNG\r\n\x1a\n"));
        // A PNG produced from pixels carries no user-supplied text/EXIF chunks.
        let mut rest = &image.png[8..];
        while rest.len() >= 12 {
            let size = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            assert!(matches!(&rest[4..8], b"IHDR" | b"IDAT" | b"IEND"));
            rest = &rest[12 + size..];
        }
        assert!(rest.is_empty());
        assert!(ImageAttachment::from_rgb(0, 1, &[]).is_err());
        assert!(ImageAttachment::from_rgb(MAX_IMAGE_EDGE + 1, 1, &[]).is_err());
        assert!(ImageAttachment::from_rgb(1, 1, &[255, 0]).is_err());
        // Incompressible deterministic fixture exceeds the compressed size cap.
        let mut seed = 0x914ba9af_u32;
        let pixels: Vec<u8> = (0..MAX_IMAGE_EDGE * MAX_IMAGE_EDGE * 3).map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        }).collect();
        assert!(ImageAttachment::from_rgb(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, &pixels).is_err());
    }

    #[test]
    fn image_requests_require_explicit_capability_and_approval() {
        let mut endpoint = Endpoint::custom("mock", "https://never-request.invalid", "vision");
        let messages = [Message::user("describe frame")];
        let frames: Vec<_> = (0..5).map(|_| fixture_image()).collect();
        assert!(approve_images(&endpoint, &messages, ImageConsent::ApprovedForThisRequest, &frames[..1]).is_err());
        endpoint.accepts_images = true;
        assert!(approve_images(&endpoint, &messages, ImageConsent::Declined, &frames[..1]).is_err());
        assert!(approve_images(&endpoint, &messages, ImageConsent::ApprovedForThisRequest, &frames).is_err());
        assert!(approve_images(&endpoint, &messages, ImageConsent::ApprovedForThisRequest, &[]).is_err());
        assert!(approve_images(&endpoint, &[Message::assistant("prior")], ImageConsent::ApprovedForThisRequest, &frames[..1]).is_err());
        assert!(approve_images(&endpoint, &messages, ImageConsent::ApprovedForThisRequest, &frames[..4]).is_ok());
    }

    #[test]
    fn image_wire_shapes_keep_old_text_turns_plain() {
        let mut endpoint = Endpoint::custom("mock", "https://never-request.invalid", "chosen");
        endpoint.temperature = Some(0.5);
        endpoint.max_tokens = Some(256);
        let messages = [
            Message::system("system"),
            Message::user("previous question"),
            Message::assistant("previous reply"),
            Message::user("describe frame 1"),
        ];
        let frames = [fixture_image()];
        let encoded = frames[0].base64();
        let openai_text = json!({
            "model":"chosen", "stream":true, "temperature":0.5, "max_tokens":256,
            "messages":[
                {"role":"system","content":"system"},
                {"role":"user","content":"previous question"},
                {"role":"assistant","content":"previous reply"},
                {"role":"user","content":"describe frame 1"}
            ]
        });
        let anthropic_text = json!({
            "model":"chosen","system":"system","stream":true,"temperature":0.5,"max_tokens":256,
            "messages":[
                {"role":"user","content":"previous question"},
                {"role":"assistant","content":"previous reply"},
                {"role":"user","content":"describe frame 1"}
            ]
        });
        assert_eq!(openai::request_body(&endpoint,&messages,None).to_string(), openai_text.to_string());
        assert_eq!(anthropic::request_body(&endpoint,&messages,None).to_string(), anthropic_text.to_string());
        let mut openai_expected = openai_text;
        openai_expected["messages"][3]["content"] = json!([
            {"type":"text","text":"describe frame 1"},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{encoded}"),"detail":"low"}}
        ]);
        let mut anthropic_expected = anthropic_text;
        anthropic_expected["messages"][2]["content"] = json!([
            {"type":"text","text":"describe frame 1"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":encoded}}
        ]);
        assert_eq!(openai::request_body(&endpoint,&messages,Some(&frames)),openai_expected);
        assert_eq!(anthropic::request_body(&endpoint,&messages,Some(&frames)),anthropic_expected);
        // The exact encoded pixels shown for approval are transported in both formats.
        use base64::{Engine, engine::general_purpose::STANDARD};
        for base64 in [
            openai_expected["messages"][3]["content"][1]["image_url"]["url"]
                .as_str().unwrap().strip_prefix("data:image/png;base64,").unwrap(),
            anthropic_expected["messages"][2]["content"][1]["source"]["data"].as_str().unwrap(),
        ] {
            let png = STANDARD.decode(base64).unwrap();
            let decoder = png::Decoder::new(std::io::Cursor::new(png));
            let mut reader = decoder.read_info().unwrap();
            let mut pixels = vec![0; reader.output_buffer_size()];
            let info = reader.next_frame(&mut pixels).unwrap();
            assert_eq!((info.width, info.height), (1, 1));
            assert_eq!(&pixels[..info.buffer_size()], &[255, 0, 0]);
        }
    }
}
