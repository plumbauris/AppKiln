pub mod error;
pub mod manifest;
pub mod redactor;
pub mod registry;
pub mod root;
pub mod secrets;
pub mod settings;

pub use error::KilnCoreError;
pub use manifest::{
    is_protected_manifest_env_key, validate_app_id, AppKind, BuildSpec, KilnManifest,
    ManifestCommand, ReadinessSpec, RuntimeSpec, SecretRequirement, SourceMeta, WindowSpec,
    MAX_APP_ID_LEN, PROTECTED_MANIFEST_ENV_KEYS,
};
pub use redactor::{SecretRedactor, REDACTED_PLACEHOLDER};
pub use registry::{AppRecord, AppState, RegistryDb};
pub use root::KilnRoot;
pub use secrets::{mask_secret_preview, SecretStore};
pub use settings::{
    normalize_download_dir, normalize_skipped_update_version, AiConfig, AiModelEntry,
    AiModelInputs, AiProviderKind, AiProviderProfile, AiReasoningLevelOption, AiRetryPolicy,
    MirrorConfig, MirrorPreset, ResolvedAiTarget, Settings, ThemeMode, UiLanguage, UpdateChannel,
};
