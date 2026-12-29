pub mod error;
pub mod manifest;
pub mod redactor;
pub mod registry;
pub mod root;
pub mod secrets;
pub mod settings;

pub use error::KilnCoreError;
pub use manifest::{
    validate_app_id, AppKind, BuildSpec, KilnManifest, ManifestCommand, ReadinessSpec, RuntimeSpec,
    SecretRequirement, SourceMeta, WindowSpec, MAX_APP_ID_LEN,
};
pub use redactor::{SecretRedactor, REDACTED_PLACEHOLDER};
pub use registry::{AppRecord, AppState, RegistryDb};
pub use root::KilnRoot;
pub use secrets::SecretStore;
pub use settings::{AiConfig, AiProviderKind, MirrorConfig, MirrorPreset, Settings, UiLanguage};
