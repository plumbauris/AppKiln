pub mod backend;
pub mod customizer;
pub mod dep_progress;
pub mod error;
pub mod importer;
pub mod onboarding;
pub mod policy;
pub mod provider;
pub mod recipe_pkg;
pub mod recipes;
pub mod scanner;
pub mod security_audit;
pub mod studio_assistant;
pub mod tools;

pub use backend::AgentBackend;
pub use customizer::{
    touches_dependency_manifest, CustomizationTurnOutcome, CustomizationTurnRequest,
    CustomizerConfig, CustomizerDeps, CustomizerEvent, CustomizerEventSink,
    CustomizerOrchestrator, CustomizerTurnError, DEPENDENCY_MANIFEST_FILES,
    MAX_DATA_BACKUP_BYTES, MAX_SCREENSHOT_PNG_BYTES,
};
pub use dep_progress::{DepItemProgress, DepItemState, DepProgressSnapshot};
pub use error::AgentError;
pub use importer::{
    import_source, import_source_with_options, list_builtin_templates, BuiltinTemplateInfo,
    ImportResult, ImportSource,
};
pub use onboarding::{
    approved_start_path, ensure_plain_userdata_dirs, ensure_tauri_custom_protocol_feature,
    is_compiled_build_step, is_safe_manifest_start_command, load_approved_start,
    matches_approved_start, permissions_for_trust_mode, recommend_install_plan,
    resolve_trusted_runtime_stem, save_approved_start, wait_for_visible_window,
    ApprovedStartRecord, ByokProxyProvisioner, InstallPlanDecision, InstallPlanPrompter,
    OnboardingConfig, OnboardingDeps, OnboardingEvent, OnboardingEventSink,
    OnboardingOrchestrator, OnboardingOutcome, OnboardingPhase, PreInstallPlan, SecretPrompter,
    SecretSubmission, APPROVED_START_FILENAME,
};
pub use policy::{
    is_trust_session_allowed, ApprovalDecision, ApprovalPrompter, ApprovalRequest,
    OnboardingTrustMode, PolicyDecision, ToolPolicyGate, NON_TRUSTABLE_ACTION_KINDS,
};
pub use provider::{
    build_provider, build_provider_for_target, build_provider_with_proxy, detect_all_local_clis,
    detect_local_cli, fetch_provider_models, fetch_provider_models_with_cli_path,
    suggested_models_for_cli, ChatMessage, CliAuthStatus, ContentPart, FetchedModelInfo,
    LlmProvider, LlmRequest, LlmResponse, LlmStreamEvent, LocalCliStatus, Role, StreamSink,
    TokenUsage, ToolCall, ToolDefinition, ToolResult,
};
pub use recipe_pkg::{
    export_fictil_package, inspect_fictil_package, select_starter_for_prompt,
    FictilPackageExportReport, FictilPackageInspectReport, FictilPackageMeta, PromptStarterPlan,
    PromptSurfaceHint, FICTIL_PACKAGE_FORMAT_VERSION,
};
pub use recipes::{
    find_curated_recipe, list_curated_recipes, parse_catalog_json, CuratedRecipeInfo,
};
pub use scanner::{scan_workspace, CompatibilityVerdict, ScanReport, SupportTier};
pub use security_audit::{
    audit_workspace, classify_domain, extract_external_domains, AuditFinding, AuditRiskLevel,
    DetectedDomain, DomainClassification, SecurityAuditReport,
};
pub use studio_assistant::{
    StudioAppSandboxTarget, StudioAppSnapshotRef, StudioAssistantConfig, StudioAssistantDeps,
    StudioAssistantEvent, StudioAssistantEventSink, StudioAssistantOrchestrator,
    StudioAssistantTurnOutcome, StudioAssistantTurnRequest, StudioHostActions,
    StudioImportAppRequest, StudioScopedApprovalPrompter, StudioStartedJobRef,
};
pub use tools::{BeforeFirstWriteHook, WorkspaceToolbox};
