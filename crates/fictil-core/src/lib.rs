pub mod error;
pub mod manifest;
pub mod redactor;
pub mod registry;
pub mod root;
pub mod secrets;
pub mod settings;

pub use error::FictilCoreError;
pub use manifest::{
    is_protected_manifest_env_key, validate_app_id, AppKind, BuildSpec, FictilManifest,
    ManifestCommand, ReadinessSpec, RuntimeSpec, SecretRequirement, SourceMeta, WidgetLayer,
    WidgetSpec, WindowSpec, DEFAULT_WIDGET_HEIGHT, DEFAULT_WIDGET_MIN_HEIGHT,
    DEFAULT_WIDGET_MIN_WIDTH, DEFAULT_WIDGET_OPACITY, DEFAULT_WIDGET_WIDTH, MAX_APP_ID_LEN,
    PROTECTED_MANIFEST_ENV_KEYS,
};
pub use redactor::{SecretRedactor, REDACTED_PLACEHOLDER};
pub use registry::{AppRecord, AppState, RegistryDb, WidgetRecord};
pub use root::FictilRoot;
pub use secrets::{mask_secret_preview, SecretStore};
pub use settings::{
    normalize_download_dir, normalize_skipped_update_version, AiConfig, AiModelEntry,
    AiModelInputs, AiProviderKind, AiProviderProfile, AiReasoningLevelOption, AiRetryPolicy,
    MirrorConfig, MirrorPreset, ResolvedAiTarget, Settings, ThemeMode, UiLanguage, UpdateChannel,
};
