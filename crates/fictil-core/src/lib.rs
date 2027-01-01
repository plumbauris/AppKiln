pub mod error;
pub mod manifest;
pub mod permissions;
pub mod redactor;
pub mod registry;
pub mod root;
pub mod secrets;
pub mod settings;

pub use error::FictilCoreError;
pub use manifest::{
    is_protected_manifest_env_key, validate_app_id, AppKind, AppMode, BuildSpec, FictilManifest,
    ManifestCommand, ReadinessSpec, RouteRule, RuntimeSpec, SecretRequirement, ServiceSpec,
    ShutdownSpec, SourceMeta, SurfaceKind, TriggerInputKind, TriggerRule, WidgetLayer, WidgetSpec,
    WindowSpec, DEFAULT_WIDGET_HEIGHT, DEFAULT_WIDGET_MIN_HEIGHT, DEFAULT_WIDGET_MIN_WIDTH,
    DEFAULT_WIDGET_OPACITY, DEFAULT_WIDGET_WIDTH, MAX_APP_ID_LEN, PROTECTED_MANIFEST_ENV_KEYS,
};
pub use permissions::{
    validate_domain_pattern, validate_file_extension, validate_uri_scheme, AppLocalState,
    AppPermissionsRecord, CapabilitySet, DeclaredPermissions, FolderAccessMode, GrantedFolder,
    IsolationLevel, NetworkAuditDecision, NetworkAuditEvent, NetworkPolicy,
    MAX_NETWORK_AUDIT_EVENTS_PER_APP,
};
pub use redactor::{SecretRedactor, REDACTED_PLACEHOLDER};
pub use registry::{AppRecord, AppState, RegistryDb, WidgetRecord};
pub use root::FictilRoot;
pub use secrets::{mask_secret_preview, SecretStore, SecretVaultBackend, WinDpapiVault};
pub use settings::{
    normalize_download_dir, normalize_skipped_update_version, AiConfig, AiModelEntry,
    AiModelInputs, AiProviderKind, AiProviderProfile, AiReasoningLevelOption, AiRetryPolicy,
    MirrorConfig, MirrorPreset, PortableAiConfig, PortableAiProviderProfile, PortableSettings,
    ResolvedAiTarget, Settings, ThemeMode, UiLanguage, UpdateChannel,
};
