//! Where the endpoints live, and what one endpoint is.
//!
//! One JSON file beside the project folder, because that is what a user can
//! edit by hand and what a support thread can ask them to paste. The key is
//! read from the environment when `key_env` is set, so a user who does not want
//! it on disk does not have to have it on disk.

use crate::Error;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Which wire format an endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flavour {
    /// `{base}/chat/completions` — OpenAI, DeepSeek, Moonshot, Qwen, Ollama,
    /// LM Studio, any gateway that copies the shape.
    OpenAi,
    /// `{base}/v1/messages` — Anthropic and the proxies that mirror it.
    Anthropic,
}

/// One place to send a conversation.
#[derive(Clone, Serialize, Deserialize)]
pub struct Endpoint {
    /// Shown in the picker.
    pub name: String,
    /// Everything before the verb: `https://api.openai.com/v1`.
    pub base: String,
    /// The key itself. Empty when `key_env` supplies it.
    #[serde(default)]
    pub key: String,
    /// Environment variable to read the key from instead of `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// Reference to a key stored in Windows Credential Manager.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    /// Default model for this endpoint.
    pub model: String,
    /// Which wire format this endpoint speaks.
    pub flavour: Flavour,
    /// Explicitly configured image-input support for this address and model.
    /// A compatible wire format or a listed model does not imply support.
    #[serde(default, skip_serializing_if = "images_disabled")]
    pub accepts_images: bool,
    /// Sampling temperature, when the endpoint accepts one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Cap on generated tokens, when the endpoint accepts one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

fn images_disabled(value: &bool) -> bool { !*value }

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("Endpoint")
            .field("name", &self.name)
            .field("model", &self.model)
            .field("flavour", &self.flavour)
            .finish_non_exhaustive()
    }
}

impl Endpoint {
    /// Reject credentials, query strings and non-loopback plain HTTP in
    /// a destination that will receive images, including hand-edited config.
    pub fn image_destination(&self) -> Option<String> {
        normalized_address(&self.base).ok()
    }

    /// Check the configured destination, exact model, protocol and credential selection.
    pub fn same_image_endpoint(&self, other: &Self) -> bool {
        self.base == other.base && self.model == other.model && self.flavour == other.flavour
            && self.key == other.key && self.key_env == other.key_env
            && self.credential_ref == other.credential_ref
    }

    /// The key to send: the environment's if `key_env` names one that is set,
    /// otherwise the stored one.
    pub fn resolve_key(&self) -> String {
        if let Some(var) = &self.key_env
            && let Ok(v) = std::env::var(var)
            && !v.is_empty()
        {
            return v;
        }
        #[cfg(windows)]
        if let Some(reference) = &self.credential_ref
            && let Some(key) = super::credentials::read(reference)
        {
            return key;
        }
        self.key.clone()
    }

    /// An endpoint preset for OpenAI.
    pub fn openai(key: impl Into<String>) -> Self {
        Self {
            name: "OpenAI".into(),
            base: "https://api.openai.com/v1".into(),
            key: key.into(),
            key_env: None,
            credential_ref: None,
            model: "gpt-4o".into(),
            flavour: Flavour::OpenAi,
            accepts_images: false,
            temperature: None,
            max_tokens: None,
        }
    }

    /// An endpoint preset for Anthropic.
    pub fn anthropic(key: impl Into<String>) -> Self {
        Self {
            name: "Anthropic".into(),
            base: "https://api.anthropic.com".into(),
            key: key.into(),
            key_env: None,
            credential_ref: None,
            model: "claude-sonnet-4-20250514".into(),
            flavour: Flavour::Anthropic,
            accepts_images: false,
            temperature: None,
            max_tokens: None,
        }
    }

    /// A gateway or a local server: anything that copies the OpenAI shape.
    pub fn custom(
        name: impl Into<String>,
        base: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            base: base.into(),
            key: String::new(),
            key_env: None,
            credential_ref: None,
            model: model.into(),
            flavour: Flavour::OpenAi,
            accepts_images: false,
            temperature: None,
            max_tokens: None,
        }
    }
}

/// Everything the assistant pane remembers between runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Every endpoint the user has configured.
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
    /// Index into `endpoints`; clamped on load.
    #[serde(default)]
    pub active: usize,
    /// Instructions sent before every conversation.
    #[serde(default)]
    pub system_prompt: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoints: Vec::new(),
            active: 0,
            system_prompt: crate::DEFAULT_SYSTEM.to_string(),
        }
    }
}

impl Config {
    /// The endpoint in use, if any.
    pub fn active_endpoint(&self) -> Option<&Endpoint> {
        self.endpoints
            .get(self.active.min(self.endpoints.len().saturating_sub(1)))
    }

    /// The endpoint in use, mutably.
    pub fn active_endpoint_mut(&mut self) -> Option<&mut Endpoint> {
        let i = self.active.min(self.endpoints.len().saturating_sub(1));
        self.endpoints.get_mut(i)
    }

    /// Read the config, or a default when there is no file yet.
    ///
    /// A file that exists but does not parse is an error rather than a silently
    /// replaced default: overwriting a user's key because a comma was missing
    /// is the worse outcome.
    pub fn load() -> Result<Self, Error> {
        Self::load_from(&config_path())
    }

    /// Save desktop endpoint settings using an explicitly selected wire format.
    pub fn save_desktop_endpoint(
        base: &str,
        model: &str,
        key: &str,
        key_env: &str,
        flavour: Flavour,
    ) -> Result<(), DesktopEndpointError> {
        save_desktop_endpoint_inner(base, model, key, key_env, Some(flavour))
    }

    /// Record user-confirmed capability for exactly this endpoint. It does
    /// not grant permission to upload any material.
    pub fn set_desktop_image_capability(expected: &Endpoint, enabled: bool) -> Result<(), DesktopEndpointError> {
        if expected.image_destination().is_none() {
            return Err(DesktopEndpointError::InvalidAddress);
        }
        let path = config_path();
        let _locked = lock_config(&path).map_err(|_| DesktopEndpointError::Config)?;
        let mut config = Config::load_from(&path).map_err(|_| DesktopEndpointError::Config)?;
        let endpoint = config.active_endpoint_mut().filter(|endpoint| endpoint.same_image_endpoint(expected))
            .ok_or(DesktopEndpointError::Config)?;
        endpoint.accepts_images = enabled;
        config.save_to(&path).map_err(|_| DesktopEndpointError::Config)
    }

    fn load_from(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        serde_json::from_str(&text).map_err(|e| Error::Config(format!("{}: {e}", path.display())))
    }

    /// Write the config back, creating the folder if needed.
    pub fn save(&self) -> Result<(), Error> {
        let path = config_path();
        let _locked = lock_config(&path)?;
        self.save_to(&path)
    }

    fn save_to(&self, path: &Path) -> Result<(), Error> {
        let dir = config_dir(path);
        let error = |e| Error::Config(format!("{}: {e}", path.display()));
        let text = serde_json::to_string_pretty(self)?;
        let pending = dir.join(format!(".agent-{}.tmp", nonce()));
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&pending).map_err(error)?;
        let write = (|| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })();
        drop(file);
        let replace = write.and_then(|_| std::fs::rename(&pending, path));
        if replace.is_err() {
            let _ = std::fs::remove_file(&pending);
        }
        replace.map_err(error)
    }
}


pub(super) fn nonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{now:x}-{:x}-{:x}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

fn config_dir(path: &Path) -> &Path {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

fn lock_config(path: &Path) -> Result<std::fs::File, Error> {
    let dir = config_dir(path);
    let error = |e| Error::Config(format!("{}: {e}", path.display()));
    std::fs::create_dir_all(dir).map_err(error)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("json.lock"))
        .map_err(error)?;
    lock.try_lock().map_err(|_| Error::Config("model configuration is being saved".into()))?;
    Ok(lock)
}

/// Failure saving an endpoint from the editor. Details omit credentials and raw config contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DesktopEndpointError {
    /// A remote address requires HTTPS, and an address must not embed credentials.
    #[error("use HTTPS or a loopback HTTP address, with no user info, query or fragment")]
    InvalidAddress,
    /// A nonempty model identifier is required.
    #[error("enter the model identifier")]
    MissingModel,
    /// Only a normal environment variable name is accepted.
    #[error("enter an environment variable name using letters, digits or underscores")]
    InvalidEnv,
    /// Do not use competing credential sources in one save.
    #[error("use either a stored key or an environment variable")]
    ConflictingKey,
    /// The supplied credential is too long or contains control characters.
    #[error("the API key is not valid")]
    InvalidKey,
    /// The operating system did not store a newly entered key.
    #[error("could not save to the system credential store")]
    CredentialStore,
    /// The existing configuration could not be read or the replacement could not be written.
    #[error("could not read or save the model configuration")]
    Config,
}

fn normalized_address(base: &str) -> Result<String, DesktopEndpointError> {
    let url = url::Url::parse(base.trim()).map_err(|_| DesktopEndpointError::InvalidAddress)?;
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(host)) => host.is_loopback(),
        Some(url::Host::Ipv6(host)) => host.is_loopback(),
        None => false,
    };
    if url.host().is_none()
        || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(DesktopEndpointError::InvalidAddress);
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn valid_env(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn configure(
    config: &mut Config,
    base: &str,
    model: &str,
    key_env: &str,
    flavour: Option<Flavour>,
) -> Result<(), DesktopEndpointError> {
    let base = normalized_address(base)?;
    let model = model.trim();
    if model.is_empty() || model.chars().any(char::is_control) {
        return Err(DesktopEndpointError::MissingModel);
    }
    if !key_env.is_empty() && !valid_env(key_env) {
        return Err(DesktopEndpointError::InvalidEnv);
    }
    if let Some(endpoint) = config.active_endpoint_mut() {
        let changed_base = normalized_address(&endpoint.base).ok().as_deref() != Some(base.as_str());
        let changed_flavour = flavour.is_some_and(|flavour| flavour != endpoint.flavour);
        if changed_base || changed_flavour || endpoint.model != model {
            endpoint.accepts_images = false;
        }
        if changed_base || changed_flavour || !key_env.is_empty() {
            endpoint.key.clear();
            endpoint.key_env = None;
            endpoint.credential_ref = None;
        }
        endpoint.base = base;
        endpoint.model = model.to_owned();
    } else {
        config.endpoints.push(Endpoint::custom("Custom", base, model));
        config.active = 0;
    }
    let endpoint = config.active_endpoint_mut().expect("an endpoint exists");
    if let Some(flavour) = flavour {
        endpoint.flavour = flavour;
    }
    if !key_env.is_empty() {
        endpoint.key_env = Some(key_env.to_owned());
    }
    Ok(())
}

/// Save address and model of the active endpoint without changing its wire format.
/// On Windows a newly entered key is stored in that user's Credential Manager.
/// Empty key fields keep an existing credential only while the address stays the same.
pub fn save_desktop_endpoint(
    base: &str,
    model: &str,
    key: &str,
    key_env: &str,
) -> Result<(), DesktopEndpointError> {
    save_desktop_endpoint_inner(base, model, key, key_env, None)
}

fn save_desktop_endpoint_inner(
    base: &str,
    model: &str,
    key: &str,
    key_env: &str,
    flavour: Option<Flavour>,
) -> Result<(), DesktopEndpointError> {
    let key = key.trim();
    let key_env = key_env.trim();
    if !key.is_empty() && !key_env.is_empty() {
        return Err(DesktopEndpointError::ConflictingKey);
    }
    if key.chars().any(char::is_control) {
        return Err(DesktopEndpointError::InvalidKey);
    }
    let path = config_path();
    let _locked = lock_config(&path).map_err(|_| DesktopEndpointError::Config)?;
    let mut config = Config::load_from(&path).map_err(|_| DesktopEndpointError::Config)?;
    #[cfg(windows)]
    let old_ref = config.active_endpoint().and_then(|ep| ep.credential_ref.clone());
    configure(&mut config, base, model, key_env, flavour)?;
    #[cfg(not(windows))]
    if !key.is_empty() {
        return Err(DesktopEndpointError::CredentialStore);
    }
    #[cfg(windows)]
    let new_ref = if key.is_empty() {
        None
    } else {
        let reference = super::credentials::write(key).map_err(|_| DesktopEndpointError::CredentialStore)?;
        let endpoint = config.active_endpoint_mut().expect("an endpoint exists");
        endpoint.key.clear();
        endpoint.key_env = None;
        endpoint.credential_ref = Some(reference.clone());
        Some(reference)
    };
    if config.save_to(&path).is_err() {
        #[cfg(windows)]
        if let Some(reference) = new_ref {
            super::credentials::remove(&reference);
        }
        return Err(DesktopEndpointError::Config);
    }
    #[cfg(windows)]
    if let Some(reference) = old_ref
        && !config.endpoints.iter().any(|ep| ep.credential_ref.as_ref() == Some(&reference))
    {
        super::credentials::remove(&reference);
    }
    Ok(())
}

#[cfg(test)]
mod desktop_tests {
    use super::*;

    #[test]
    fn image_capability_is_default_off_and_bound_to_endpoint_identity() {
        let mut endpoint: Endpoint = serde_json::from_value(serde_json::json!({
            "name": "old", "base": "https://gateway.invalid", "model": "old",
            "flavour": "openai"
        })).unwrap();
        assert!(!endpoint.accepts_images);
        assert!(!serde_json::to_value(&endpoint).unwrap().as_object().unwrap().contains_key("accepts_images"));
        endpoint.accepts_images = true;
        let mut config = Config { endpoints: vec![endpoint], ..Default::default() };
        configure(&mut config, "https://gateway.invalid/", "old", "", None).unwrap();
        assert!(config.active_endpoint().unwrap().accepts_images);
        configure(&mut config, "https://gateway.invalid", "new", "", None).unwrap();
        assert!(!config.active_endpoint().unwrap().accepts_images);
        config.active_endpoint_mut().unwrap().accepts_images = true;
        configure(&mut config, "https://gateway2.invalid", "new", "", None).unwrap();
        assert!(!config.active_endpoint().unwrap().accepts_images);
        config.active_endpoint_mut().unwrap().accepts_images = true;
        configure(&mut config, "https://gateway2.invalid", "new", "", Some(Flavour::Anthropic)).unwrap();
        assert!(!config.active_endpoint().unwrap().accepts_images);
    }

    #[test]
    fn an_old_key_is_kept_for_model_edits_but_not_sent_to_a_new_address() {
        let mut config = Config {
            endpoints: vec![Endpoint::openai("legacy-test-only"), Endpoint::anthropic("other-test-only")],
            ..Default::default()
        };
        configure(&mut config, "https://api.openai.com/v1/", "new-model", "", None).unwrap();
        assert_eq!(config.endpoints[0].key, "legacy-test-only");
        configure(&mut config, "https://other.invalid/v1", "new-model", "", None).unwrap();
        assert!(config.endpoints[0].resolve_key().is_empty());
        assert_eq!(config.endpoints[1].key, "other-test-only");
    }

    #[test]
    fn credentials_stay_with_the_same_address_and_wire_format() {
        let mut endpoint = Endpoint::custom("Mock gateway", "https://gateway.invalid", "old");
        endpoint.key = "legacy-test-only".to_owned();
        endpoint.key_env = Some("LOCAL_FIXTURE_TOKEN".to_owned());
        endpoint.credential_ref = Some("fixture-only-reference".to_owned());
        let mut config = Config { endpoints: vec![endpoint], ..Default::default() };

        configure(
            &mut config, "https://gateway.invalid/", "updated", "", Some(Flavour::OpenAi),
        ).unwrap();
        let endpoint = config.active_endpoint().unwrap();
        assert_eq!(endpoint.key, "legacy-test-only");
        assert_eq!(endpoint.key_env.as_deref(), Some("LOCAL_FIXTURE_TOKEN"));
        assert_eq!(endpoint.credential_ref.as_deref(), Some("fixture-only-reference"));

        configure(
            &mut config, "https://gateway.invalid", "anthropic", "", Some(Flavour::Anthropic),
        ).unwrap();
        let endpoint = config.active_endpoint().unwrap();
        assert_eq!(endpoint.flavour, Flavour::Anthropic);
        assert!(endpoint.key.is_empty());
        assert!(endpoint.key_env.is_none());
        assert!(endpoint.credential_ref.is_none());

        configure(
            &mut config, "https://gateway.invalid", "openai", "NEW_FIXTURE_TOKEN",
            Some(Flavour::OpenAi),
        ).unwrap();
        let endpoint = config.active_endpoint().unwrap();
        assert_eq!(endpoint.flavour, Flavour::OpenAi);
        assert_eq!(endpoint.key_env.as_deref(), Some("NEW_FIXTURE_TOKEN"));
    }

    #[test]
    fn a_new_explicit_anthropic_endpoint_round_trips() {
        let mut config = Config::default();
        configure(
            &mut config, "http://localhost:8899", "local-model", "", Some(Flavour::Anthropic),
        ).unwrap();
        let encoded = serde_json::to_string(&config).unwrap();
        let decoded: Config = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.active_endpoint().unwrap().flavour, Flavour::Anthropic);
    }

    #[test]
    fn local_http_and_a_named_environment_variable_are_supported() {
        let mut config = Config::default();
        configure(&mut config, "http://[::1]:8899/v1/", "local-model", "BOBBYCAT_TEST_KEY", None).unwrap();
        assert_eq!(config.endpoints[0].base, "http://[::1]:8899/v1");
        assert_eq!(config.endpoints[0].key_env.as_deref(), Some("BOBBYCAT_TEST_KEY"));
    }

    #[test]
    fn updates_replace_the_config_and_a_contending_writer_cannot_enter() {
        let temp = std::env::temp_dir().join(format!("bobbycat-config-test-{}", nonce()));
        std::fs::create_dir(&temp).unwrap();
        let path = temp.join("agent.json");
        let guard = lock_config(&path).unwrap();
        let mut config = Config::default();
        configure(&mut config, "http://localhost:8899/v1", "first", "", None).unwrap();
        config.save_to(&path).unwrap();
        assert!(lock_config(&path).is_err());
        configure(&mut config, "http://localhost:8899/v1", "second", "", None).unwrap();
        config.save_to(&path).unwrap();
        assert_eq!(Config::load_from(&path).unwrap().endpoints[0].model, "second");
        drop(guard);
        drop(lock_config(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(path.with_extension("json.lock")).unwrap();
        std::fs::remove_dir(temp).unwrap();
    }

    #[test]
    fn endpoint_debug_does_not_print_the_legacy_key() {
        let endpoint = Endpoint::openai("fake-secret-for-this-test");
        assert!(!format!("{endpoint:?}").contains("fake-secret-for-this-test"));
    }

    #[test]
    fn invalid_addresses_and_environment_names_are_rejected_before_any_update() {
        let mut config = Config::default();
        for invalid in ["http://remote.invalid/v1", "https://user:secret@remote.invalid/v1", "https://remote.invalid/?key=test"] {
            assert_eq!(configure(&mut config, invalid, "model", "", None), Err(DesktopEndpointError::InvalidAddress));
        }
        assert_eq!(configure(&mut config, "https://remote.invalid", "model", "BAD=NAME", None), Err(DesktopEndpointError::InvalidEnv));
        assert!(config.endpoints.is_empty());
    }
}

/// `%APPDATA%\BobbyCat\agent.json`, `~/.config/bobbycat/agent.json`, or
/// `$BOBBYCAT_HOME/agent.json` when the user keeps their settings elsewhere.
pub fn config_path() -> PathBuf {
    if let Ok(home) = std::env::var("BOBBYCAT_HOME") {
        return PathBuf::from(home).join("agent.json");
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("BobbyCat").join("agent.json");
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("bobbycat").join("agent.json");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config/bobbycat/agent.json");
        }
    }
    PathBuf::from("agent.json")
}
