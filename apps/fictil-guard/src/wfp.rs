use fictil_core::NetworkPolicy;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::ptr;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
use windows::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FwpmEngineClose0, FwpmEngineOpen0, FwpmFilterAdd0, FwpmFilterDeleteById0, FwpmFreeMemory0,
    FwpmGetAppIdFromFileName0, FwpmSubLayerAdd0, FwpmTransactionAbort0, FwpmTransactionBegin0,
    FwpmTransactionCommit0, FWP_ACTION_BLOCK, FWP_ACTION_PERMIT, FWP_ACTION_TYPE, FWP_BYTE_BLOB,
    FWP_BYTE_BLOB_TYPE, FWP_CONDITION_VALUE0, FWP_CONDITION_VALUE0_0, FWP_MATCH_EQUAL, FWP_SID,
    FWP_UINT16, FWP_UINT8, FWP_V4_ADDR_AND_MASK, FWP_V4_ADDR_MASK, FWP_V6_ADDR_AND_MASK,
    FWP_V6_ADDR_MASK, FWP_VALUE0, FWP_VALUE0_0, FWPM_ACTION0, FWPM_CONDITION_ALE_APP_ID,
    FWPM_CONDITION_ALE_PACKAGE_ID, FWPM_CONDITION_IP_REMOTE_ADDRESS, FWPM_CONDITION_IP_REMOTE_PORT,
    FWPM_DISPLAY_DATA0, FWPM_FILTER0, FWPM_FILTER_CONDITION0, FWPM_FILTER_FLAGS,
    FWPM_LAYER_ALE_AUTH_CONNECT_V4, FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_SESSION0,
    FWPM_SESSION_FLAG_DYNAMIC, FWPM_SUBLAYER0,
};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    NetworkIsolationGetAppContainerConfig, NetworkIsolationSetAppContainerConfig,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, PSID, SID, SID_AND_ATTRIBUTES};
use windows::Win32::System::Memory::{GetProcessHeap, HeapFree, HEAP_FLAGS};

pub const FICTIL_GUARD_SERVICE_NAME: &str = "FictilGuard";
pub const FICTIL_GUARD_DISPLAY_NAME: &str = "Fictil Sandbox Network Guard";
pub const FICTIL_GUARD_DESCRIPTION: &str =
    "Pure user-mode Windows Filtering Platform (FWPM_SESSION_DYNAMIC) network guard for Fictil sandboxed apps. Rules are automatically cleared when stopped.";
pub const FICTIL_GUARD_PIPE_NAME: &str = r"\\.\pipe\fictil-guard-v1";

const RPC_C_AUTHN_WINNT: u32 = 10;

/// Deterministic sublayer GUID owned exclusively by `FictilGuard` within its dynamic WFP session.
const FICTIL_GUARD_SUBLAYER_KEY: GUID = GUID::from_values(
    0x7c9a_5e11,
    0x4b22,
    0x4f93,
    [0x92, 0x6a, 0x3b, 0x10, 0xf1, 0xc7, 0x88, 0x4d],
);

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GuardPolicyRule {
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appcontainer_sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_exe_path: Option<String>,
    pub network_policy: NetworkPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_port: Option<u16>,
    #[serde(default)]
    pub allowed_loopback_ports: Vec<u16>,
}

impl GuardPolicyRule {
    pub fn validate(&self) -> Result<(), String> {
        if self.app_id.trim().is_empty() {
            return Err("appId must not be empty".into());
        }
        let has_sid = self
            .appcontainer_sid
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let has_exe = self
            .app_exe_path
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_sid && !has_exe {
            return Err("either appcontainerSid or appExePath must be provided".into());
        }
        Ok(())
    }

    pub fn effective_loopback_ports(&self) -> Vec<u16> {
        let mut ports = BTreeSet::new();
        if let Some(port) = self.gateway_port.filter(|&p| p > 0) {
            ports.insert(port);
        }
        for &port in &self.allowed_loopback_ports {
            if port > 0 {
                ports.insert(port);
            }
        }
        ports.into_iter().collect()
    }

    /// Computes how many WFP filters this rule produces.
    ///
    /// - `Full`: 0 outbound block filters (only optional AppContainer loopback exemption).
    /// - `Offline` / `Allowlist`:
    ///   - 2 PERMIT filters (IPv4 `127.0.0.1` + IPv6 `::1`) per allowed loopback port (weight 14)
    ///   - 2 BLOCK filters for all other loopback traffic (`127.0.0.0/8` + `::1/128`, weight 10)
    ///   - 2 BLOCK filters for all direct outbound IPv4/IPv6 traffic (weight 5)
    pub fn planned_filter_count(&self) -> usize {
        match self.network_policy {
            NetworkPolicy::Full => 0,
            NetworkPolicy::Offline | NetworkPolicy::Allowlist => {
                self.effective_loopback_ports().len() * 2 + 4
            }
        }
    }

    pub fn needs_loopback_exemption(&self) -> bool {
        self.appcontainer_sid
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
            && !self.effective_loopback_ports().is_empty()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GuardEngineStats {
    pub mode: String,
    pub active_apps: usize,
    pub active_filters: usize,
    pub loopback_exempt_sids: usize,
}

pub trait WfpBackend: Send + Sync {
    fn mode(&self) -> &'static str;
    fn apply_policy(&mut self, rule: GuardPolicyRule) -> Result<usize, String>;
    fn remove_policy(&mut self, app_id: &str) -> Result<usize, String>;
    fn clear_all(&mut self) -> Result<usize, String>;
    fn stats(&self) -> GuardEngineStats;
}

/// Deterministic in-memory WFP backend used for unit tests and `--mock-wfp` console sessions.
#[derive(Default)]
pub struct InMemoryWfpEngine {
    rules: BTreeMap<String, GuardPolicyRule>,
    loopback_sids: BTreeSet<String>,
}

impl InMemoryWfpEngine {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn active_rule(&self, app_id: &str) -> Option<&GuardPolicyRule> {
        self.rules.get(app_id)
    }

    #[cfg(test)]
    pub fn loopback_exempt_sids(&self) -> &BTreeSet<String> {
        &self.loopback_sids
    }

    fn recompute_loopback_sids(&mut self) {
        self.loopback_sids.clear();
        for rule in self.rules.values() {
            if rule.needs_loopback_exemption() {
                if let Some(sid) = rule.appcontainer_sid.as_deref().map(str::trim) {
                    if !sid.is_empty() {
                        self.loopback_sids.insert(sid.to_string());
                    }
                }
            }
        }
    }
}

impl WfpBackend for InMemoryWfpEngine {
    fn mode(&self) -> &'static str {
        "mock"
    }

    fn apply_policy(&mut self, rule: GuardPolicyRule) -> Result<usize, String> {
        rule.validate()?;
        let filter_count = rule.planned_filter_count();
        self.rules.insert(rule.app_id.clone(), rule);
        self.recompute_loopback_sids();
        Ok(filter_count)
    }

    fn remove_policy(&mut self, app_id: &str) -> Result<usize, String> {
        let removed = self
            .rules
            .remove(app_id)
            .map(|r| r.planned_filter_count())
            .unwrap_or(0);
        self.recompute_loopback_sids();
        Ok(removed)
    }

    fn clear_all(&mut self) -> Result<usize, String> {
        let removed: usize = self.rules.values().map(|r| r.planned_filter_count()).sum();
        self.rules.clear();
        self.loopback_sids.clear();
        Ok(removed)
    }

    fn stats(&self) -> GuardEngineStats {
        GuardEngineStats {
            mode: self.mode().to_string(),
            active_apps: self.rules.len(),
            active_filters: self.rules.values().map(|r| r.planned_filter_count()).sum(),
            loopback_exempt_sids: self.loopback_sids.len(),
        }
    }
}

struct OwnedLocalSid(PSID);

impl OwnedLocalSid {
    fn from_str(sid: &str) -> Result<Self, String> {
        let wide = to_wide_null(sid);
        let mut psid = PSID::default();
        // SAFETY: `wide` is null-terminated; returned SID is owned and freed via `LocalFree`.
        unsafe {
            ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut psid)
                .map_err(|e| format!("ConvertStringSidToSidW({sid}) failed: {e}"))?;
        }
        if psid.0.is_null() {
            return Err(format!("ConvertStringSidToSidW({sid}) returned null"));
        }
        Ok(Self(psid))
    }

    fn as_psid(&self) -> PSID {
        self.0
    }
}

impl Drop for OwnedLocalSid {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            // SAFETY: allocated by `ConvertStringSidToSidW`.
            unsafe {
                let _ = LocalFree(HLOCAL(self.0 .0));
            }
        }
    }
}

struct OwnedAppIdBlob(*mut FWP_BYTE_BLOB);

impl OwnedAppIdBlob {
    fn from_path(path: &str) -> Result<Self, String> {
        let wide = to_wide_null(path);
        let mut blob: *mut FWP_BYTE_BLOB = ptr::null_mut();
        // SAFETY: `wide` is null-terminated; `FwpmGetAppIdFromFileName0` allocates `blob`
        // which is released with `FwpmFreeMemory0` on Drop.
        let status = unsafe { FwpmGetAppIdFromFileName0(PCWSTR(wide.as_ptr()), &mut blob) };
        if status != ERROR_SUCCESS.0 || blob.is_null() {
            return Err(format!(
                "FwpmGetAppIdFromFileName0({path}) failed with Win32 error 0x{status:08X}"
            ));
        }
        Ok(Self(blob))
    }

    fn as_ptr(&self) -> *mut FWP_BYTE_BLOB {
        self.0
    }
}

impl Drop for OwnedAppIdBlob {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let mut raw: *mut c_void = self.0.cast();
            // SAFETY: `self.0` was allocated by `FwpmGetAppIdFromFileName0`.
            unsafe {
                FwpmFreeMemory0(&mut raw);
            }
            self.0 = ptr::null_mut();
        }
    }
}

struct AppWfpRecord {
    filter_ids: Vec<u64>,
    loopback_sid: Option<String>,
}

/// Real pure user-mode Windows Filtering Platform engine using `FWPM_SESSION_DYNAMIC`.
///
/// Every filter and sublayer added on this engine handle is automatically purged by the
/// Windows Base Filtering Engine (BFE) the instant the handle closes or the process exits.
pub struct WindowsWfpEngine {
    engine: HANDLE,
    apps: BTreeMap<String, AppWfpRecord>,
    managed_loopback_sids: BTreeSet<String>,
}

// SAFETY: `WindowsWfpEngine` owns an exclusive WFP session handle accessed solely through
// `&mut self` (behind a `Mutex` in the IPC handler).
unsafe impl Send for WindowsWfpEngine {}
unsafe impl Sync for WindowsWfpEngine {}

impl WindowsWfpEngine {
    pub fn open() -> Result<Self, String> {
        let mut session_name = to_wide_null("FictilGuard Dynamic Session");
        let mut session_desc =
            to_wide_null("Dynamic user-mode WFP session owned by Fictil Sandbox Network Guard");
        let session = FWPM_SESSION0 {
            displayData: FWPM_DISPLAY_DATA0 {
                name: PWSTR(session_name.as_mut_ptr()),
                description: PWSTR(session_desc.as_mut_ptr()),
            },
            flags: FWPM_SESSION_FLAG_DYNAMIC,
            ..Default::default()
        };

        let mut engine = HANDLE::default();
        // SAFETY: `session` and its display strings remain alive across `FwpmEngineOpen0`.
        let status = unsafe {
            FwpmEngineOpen0(
                PCWSTR::null(),
                RPC_C_AUTHN_WINNT,
                None,
                Some(&session),
                &mut engine,
            )
        };
        if status != ERROR_SUCCESS.0 || engine.is_invalid() || engine.0.is_null() {
            return Err(format!(
                "FwpmEngineOpen0 failed with Win32 error 0x{status:08X} (requires LocalSystem or Administrator)"
            ));
        }

        let mut sublayer_name = to_wide_null("FictilGuard Sandbox Sublayer");
        let mut sublayer_desc = to_wide_null("Per-app egress and loopback confinement filters");
        let sublayer = FWPM_SUBLAYER0 {
            subLayerKey: FICTIL_GUARD_SUBLAYER_KEY,
            displayData: FWPM_DISPLAY_DATA0 {
                name: PWSTR(sublayer_name.as_mut_ptr()),
                description: PWSTR(sublayer_desc.as_mut_ptr()),
            },
            weight: 0x8000,
            ..Default::default()
        };

        // SAFETY: `engine` is a live dynamic WFP handle; `sublayer` strings stay valid for the call.
        let sub_status =
            unsafe { FwpmSubLayerAdd0(engine, &sublayer, PSECURITY_DESCRIPTOR::default()) };
        if sub_status != ERROR_SUCCESS.0 {
            unsafe {
                let _ = FwpmEngineClose0(engine);
            }
            return Err(format!(
                "FwpmSubLayerAdd0 failed with Win32 error 0x{sub_status:08X}"
            ));
        }

        Ok(Self {
            engine,
            apps: BTreeMap::new(),
            managed_loopback_sids: BTreeSet::new(),
        })
    }

    fn delete_filters_in_txn(&self, filter_ids: &[u64]) {
        for &id in filter_ids {
            // SAFETY: `self.engine` is open inside an active transaction.
            unsafe {
                let _ = FwpmFilterDeleteById0(self.engine, id);
            }
        }
    }

    fn add_filter(
        &self,
        name: &str,
        layer_key: GUID,
        weight: u8,
        action_type: FWP_ACTION_TYPE,
        conditions: &mut [FWPM_FILTER_CONDITION0],
    ) -> Result<u64, String> {
        let mut name_wide = to_wide_null(name);
        let mut desc_wide = to_wide_null("FictilGuard dynamic per-app filter");
        let filter = FWPM_FILTER0 {
            displayData: FWPM_DISPLAY_DATA0 {
                name: PWSTR(name_wide.as_mut_ptr()),
                description: PWSTR(desc_wide.as_mut_ptr()),
            },
            flags: FWPM_FILTER_FLAGS(0),
            layerKey: layer_key,
            subLayerKey: FICTIL_GUARD_SUBLAYER_KEY,
            weight: FWP_VALUE0 {
                r#type: FWP_UINT8,
                Anonymous: FWP_VALUE0_0 { uint8: weight },
            },
            numFilterConditions: u32::try_from(conditions.len())
                .map_err(|_| "too many WFP filter conditions".to_string())?,
            filterCondition: conditions.as_mut_ptr(),
            action: FWPM_ACTION0 {
                r#type: action_type,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut filter_id = 0u64;
        // SAFETY: `filter`, `conditions`, and display strings stay valid for `FwpmFilterAdd0`.
        let status = unsafe {
            FwpmFilterAdd0(
                self.engine,
                &filter,
                PSECURITY_DESCRIPTOR::default(),
                Some(&mut filter_id),
            )
        };
        if status != ERROR_SUCCESS.0 {
            return Err(format!(
                "FwpmFilterAdd0({name}) failed with Win32 error 0x{status:08X}"
            ));
        }
        Ok(filter_id)
    }

    fn sync_loopback_exemptions(&mut self) -> Result<(), String> {
        let desired: BTreeSet<String> = self
            .apps
            .values()
            .filter_map(|rec| rec.loopback_sid.clone())
            .collect();
        if desired == self.managed_loopback_sids {
            return Ok(());
        }

        // Preserve every existing OS / third-party AppContainer loopback exemption while
        // replacing only the SIDs that FictilGuard itself manages.
        let existing = read_system_loopback_exemptions()?;
        let mut merged: BTreeSet<String> = existing
            .into_iter()
            .filter(|sid| !self.managed_loopback_sids.contains(sid))
            .collect();
        merged.extend(desired.iter().cloned());

        write_system_loopback_exemptions(&merged)?;
        self.managed_loopback_sids = desired;
        Ok(())
    }
}

impl WfpBackend for WindowsWfpEngine {
    fn mode(&self) -> &'static str {
        "wfp"
    }

    fn apply_policy(&mut self, rule: GuardPolicyRule) -> Result<usize, String> {
        rule.validate()?;

        // Prepare owned identity material before starting the WFP transaction.
        let sid_guard = match rule
            .appcontainer_sid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(sid) => Some(OwnedLocalSid::from_str(sid)?),
            None => None,
        };
        let blob_guard = if sid_guard.is_none() {
            let exe = rule
                .app_exe_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing identity".to_string())?;
            Some(OwnedAppIdBlob::from_path(exe)?)
        } else {
            None
        };

        let identity_cond = if let Some(ref sid) = sid_guard {
            FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_ALE_PACKAGE_ID,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_SID,
                    Anonymous: FWP_CONDITION_VALUE0_0 {
                        sid: sid.as_psid().0.cast::<SID>(),
                    },
                },
            }
        } else if let Some(ref blob) = blob_guard {
            FWPM_FILTER_CONDITION0 {
                fieldKey: FWPM_CONDITION_ALE_APP_ID,
                matchType: FWP_MATCH_EQUAL,
                conditionValue: FWP_CONDITION_VALUE0 {
                    r#type: FWP_BYTE_BLOB_TYPE,
                    Anonymous: FWP_CONDITION_VALUE0_0 {
                        byteBlob: blob.as_ptr(),
                    },
                },
            }
        } else {
            return Err("missing identity condition".into());
        };

        // SAFETY: `self.engine` is open.
        let begin_status = unsafe { FwpmTransactionBegin0(self.engine, 0) };
        if begin_status != ERROR_SUCCESS.0 {
            return Err(format!(
                "FwpmTransactionBegin0 failed with Win32 error 0x{begin_status:08X}"
            ));
        }

        let previous_ids = self
            .apps
            .get(&rule.app_id)
            .map(|r| r.filter_ids.clone())
            .unwrap_or_default();
        self.delete_filters_in_txn(&previous_ids);

        let mut new_ids = Vec::new();
        let build_result: Result<(), String> = (|| {
            if matches!(
                rule.network_policy,
                NetworkPolicy::Offline | NetworkPolicy::Allowlist
            ) {
                let mut loopback_v4_exact = FWP_V4_ADDR_AND_MASK {
                    addr: 0x7F00_0001, // 127.0.0.1
                    mask: 0xFFFF_FFFF,
                };
                let mut loopback_v4_subnet = FWP_V4_ADDR_AND_MASK {
                    addr: 0x7F00_0000, // 127.0.0.0/8
                    mask: 0xFF00_0000,
                };
                let mut loopback_v6_exact = FWP_V6_ADDR_AND_MASK {
                    addr: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
                    prefixLength: 128,
                };

                // 1. High-weight (14) PERMIT for gateway port + app's own loopback ports.
                for port in rule.effective_loopback_ports() {
                    let mut v4_conds = [
                        identity_cond,
                        FWPM_FILTER_CONDITION0 {
                            fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                            matchType: FWP_MATCH_EQUAL,
                            conditionValue: FWP_CONDITION_VALUE0 {
                                r#type: FWP_V4_ADDR_MASK,
                                Anonymous: FWP_CONDITION_VALUE0_0 {
                                    v4AddrMask: &mut loopback_v4_exact,
                                },
                            },
                        },
                        FWPM_FILTER_CONDITION0 {
                            fieldKey: FWPM_CONDITION_IP_REMOTE_PORT,
                            matchType: FWP_MATCH_EQUAL,
                            conditionValue: FWP_CONDITION_VALUE0 {
                                r#type: FWP_UINT16,
                                Anonymous: FWP_CONDITION_VALUE0_0 { uint16: port },
                            },
                        },
                    ];
                    new_ids.push(self.add_filter(
                        &format!("FictilGuard allow v4 loopback {}:{}", rule.app_id, port),
                        FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                        14,
                        FWP_ACTION_PERMIT,
                        &mut v4_conds,
                    )?);

                    let mut v6_conds = [
                        identity_cond,
                        FWPM_FILTER_CONDITION0 {
                            fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                            matchType: FWP_MATCH_EQUAL,
                            conditionValue: FWP_CONDITION_VALUE0 {
                                r#type: FWP_V6_ADDR_MASK,
                                Anonymous: FWP_CONDITION_VALUE0_0 {
                                    v6AddrMask: &mut loopback_v6_exact,
                                },
                            },
                        },
                        FWPM_FILTER_CONDITION0 {
                            fieldKey: FWPM_CONDITION_IP_REMOTE_PORT,
                            matchType: FWP_MATCH_EQUAL,
                            conditionValue: FWP_CONDITION_VALUE0 {
                                r#type: FWP_UINT16,
                                Anonymous: FWP_CONDITION_VALUE0_0 { uint16: port },
                            },
                        },
                    ];
                    new_ids.push(self.add_filter(
                        &format!("FictilGuard allow v6 loopback {}:{}", rule.app_id, port),
                        FWPM_LAYER_ALE_AUTH_CONNECT_V6,
                        14,
                        FWP_ACTION_PERMIT,
                        &mut v6_conds,
                    )?);
                }

                // 2. Medium-weight (10) BLOCK for all other loopback ports (anti-lateral movement).
                let mut v4_loopback_block = [
                    identity_cond,
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                        matchType: FWP_MATCH_EQUAL,
                        conditionValue: FWP_CONDITION_VALUE0 {
                            r#type: FWP_V4_ADDR_MASK,
                            Anonymous: FWP_CONDITION_VALUE0_0 {
                                v4AddrMask: &mut loopback_v4_subnet,
                            },
                        },
                    },
                ];
                new_ids.push(self.add_filter(
                    &format!("FictilGuard block other v4 loopback {}", rule.app_id),
                    FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                    10,
                    FWP_ACTION_BLOCK,
                    &mut v4_loopback_block,
                )?);

                let mut v6_loopback_block = [
                    identity_cond,
                    FWPM_FILTER_CONDITION0 {
                        fieldKey: FWPM_CONDITION_IP_REMOTE_ADDRESS,
                        matchType: FWP_MATCH_EQUAL,
                        conditionValue: FWP_CONDITION_VALUE0 {
                            r#type: FWP_V6_ADDR_MASK,
                            Anonymous: FWP_CONDITION_VALUE0_0 {
                                v6AddrMask: &mut loopback_v6_exact,
                            },
                        },
                    },
                ];
                new_ids.push(self.add_filter(
                    &format!("FictilGuard block other v6 loopback {}", rule.app_id),
                    FWPM_LAYER_ALE_AUTH_CONNECT_V6,
                    10,
                    FWP_ACTION_BLOCK,
                    &mut v6_loopback_block,
                )?);

                // 3. Low-weight (5) BLOCK for all direct IPv4/IPv6 outbound connections.
                let mut v4_block_all = [identity_cond];
                new_ids.push(self.add_filter(
                    &format!("FictilGuard block direct v4 outbound {}", rule.app_id),
                    FWPM_LAYER_ALE_AUTH_CONNECT_V4,
                    5,
                    FWP_ACTION_BLOCK,
                    &mut v4_block_all,
                )?);

                let mut v6_block_all = [identity_cond];
                new_ids.push(self.add_filter(
                    &format!("FictilGuard block direct v6 outbound {}", rule.app_id),
                    FWPM_LAYER_ALE_AUTH_CONNECT_V6,
                    5,
                    FWP_ACTION_BLOCK,
                    &mut v6_block_all,
                )?);
            }
            Ok(())
        })();

        if let Err(err) = build_result {
            unsafe {
                let _ = FwpmTransactionAbort0(self.engine);
            }
            return Err(err);
        }

        // SAFETY: commits the active WFP transaction.
        let commit_status = unsafe { FwpmTransactionCommit0(self.engine) };
        if commit_status != ERROR_SUCCESS.0 {
            unsafe {
                let _ = FwpmTransactionAbort0(self.engine);
            }
            return Err(format!(
                "FwpmTransactionCommit0 failed with Win32 error 0x{commit_status:08X}"
            ));
        }

        let count = new_ids.len();
        let loopback_sid = if rule.needs_loopback_exemption() {
            rule.appcontainer_sid.map(|s| s.trim().to_string())
        } else {
            None
        };
        self.apps.insert(
            rule.app_id,
            AppWfpRecord {
                filter_ids: new_ids,
                loopback_sid,
            },
        );
        self.sync_loopback_exemptions()?;
        Ok(count)
    }

    fn remove_policy(&mut self, app_id: &str) -> Result<usize, String> {
        let Some(record) = self.apps.remove(app_id) else {
            return Ok(0);
        };
        let count = record.filter_ids.len();
        if !record.filter_ids.is_empty() {
            // SAFETY: open engine handle.
            let begin_status = unsafe { FwpmTransactionBegin0(self.engine, 0) };
            if begin_status == ERROR_SUCCESS.0 {
                self.delete_filters_in_txn(&record.filter_ids);
                let _ = unsafe { FwpmTransactionCommit0(self.engine) };
            }
        }
        let _ = self.sync_loopback_exemptions();
        Ok(count)
    }

    fn clear_all(&mut self) -> Result<usize, String> {
        let all_ids: Vec<u64> = self
            .apps
            .values()
            .flat_map(|rec| rec.filter_ids.iter().copied())
            .collect();
        let count = all_ids.len();
        if !all_ids.is_empty() {
            let begin_status = unsafe { FwpmTransactionBegin0(self.engine, 0) };
            if begin_status == ERROR_SUCCESS.0 {
                self.delete_filters_in_txn(&all_ids);
                let _ = unsafe { FwpmTransactionCommit0(self.engine) };
            }
        }
        self.apps.clear();
        let _ = self.sync_loopback_exemptions();
        Ok(count)
    }

    fn stats(&self) -> GuardEngineStats {
        GuardEngineStats {
            mode: self.mode().to_string(),
            active_apps: self.apps.len(),
            active_filters: self.apps.values().map(|r| r.filter_ids.len()).sum(),
            loopback_exempt_sids: self.managed_loopback_sids.len(),
        }
    }
}

impl Drop for WindowsWfpEngine {
    fn drop(&mut self) {
        let _ = self.clear_all();
        if !self.engine.is_invalid() && !self.engine.0.is_null() {
            // SAFETY: closes the dynamic WFP session, causing BFE to purge any remaining rules.
            unsafe {
                let _ = FwpmEngineClose0(self.engine);
            }
            self.engine = HANDLE::default();
        }
    }
}

fn read_system_loopback_exemptions() -> Result<Vec<String>, String> {
    let mut count = 0u32;
    let mut sids_ptr: *mut SID_AND_ATTRIBUTES = ptr::null_mut();
    // SAFETY: `NetworkIsolationGetAppContainerConfig` allocates an array freed with `HeapFree`.
    let status = unsafe { NetworkIsolationGetAppContainerConfig(&mut count, &mut sids_ptr) };
    if status != ERROR_SUCCESS.0 {
        return Err(format!(
            "NetworkIsolationGetAppContainerConfig failed with Win32 error 0x{status:08X}"
        ));
    }
    let mut result = Vec::with_capacity(count as usize);
    if !sids_ptr.is_null() && count > 0 {
        // SAFETY: `sids_ptr` points to `count` valid `SID_AND_ATTRIBUTES` entries.
        let slice = unsafe { std::slice::from_raw_parts(sids_ptr, count as usize) };
        for entry in slice {
            if !entry.Sid.0.is_null() {
                let mut wide = PWSTR::null();
                if unsafe { ConvertSidToStringSidW(entry.Sid, &mut wide) }.is_ok()
                    && !wide.0.is_null()
                {
                    if let Ok(s) = unsafe { wide.to_string() } {
                        result.push(s);
                    }
                    unsafe {
                        let _ = LocalFree(HLOCAL(wide.0.cast()));
                    }
                }
            }
        }
        if let Ok(heap) = unsafe { GetProcessHeap() } {
            let _ = unsafe { HeapFree(heap, HEAP_FLAGS(0), Some(sids_ptr.cast())) };
        }
    }
    Ok(result)
}

fn write_system_loopback_exemptions(sids: &BTreeSet<String>) -> Result<(), String> {
    let mut owned = Vec::with_capacity(sids.len());
    for sid in sids {
        owned.push(OwnedLocalSid::from_str(sid)?);
    }
    let entries: Vec<SID_AND_ATTRIBUTES> = owned
        .iter()
        .map(|s| SID_AND_ATTRIBUTES {
            Sid: s.as_psid(),
            Attributes: 0,
        })
        .collect();
    // SAFETY: `entries` and `owned` stay alive for the duration of the Win32 call.
    let status = unsafe { NetworkIsolationSetAppContainerConfig(&entries) };
    if status != ERROR_SUCCESS.0 {
        return Err(format!(
            "NetworkIsolationSetAppContainerConfig failed with Win32 error 0x{status:08X}"
        ));
    }
    Ok(())
}

pub fn to_wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_engine_computes_filter_counts_and_loopback_sids() {
        let mut engine = InMemoryWfpEngine::new();
        let count = engine
            .apply_policy(GuardPolicyRule {
                app_id: "demo-web".into(),
                appcontainer_sid: Some("S-1-15-2-100-200".into()),
                app_exe_path: None,
                network_policy: NetworkPolicy::Allowlist,
                gateway_port: Some(18443),
                allowed_loopback_ports: vec![3000, 18443],
            })
            .unwrap();
        // 2 unique loopback ports * 2 (v4/v6) + 2 loopback catch-all blocks + 2 outbound blocks = 8.
        assert_eq!(count, 8);
        assert_eq!(engine.stats().active_apps, 1);
        assert_eq!(engine.stats().active_filters, 8);
        assert_eq!(
            engine.active_rule("demo-web").unwrap().network_policy,
            NetworkPolicy::Allowlist
        );
        assert!(engine.loopback_exempt_sids().contains("S-1-15-2-100-200"));

        // Switching to Full removes outbound blocks while keeping loopback exemption if ports exist.
        let full_count = engine
            .apply_policy(GuardPolicyRule {
                app_id: "demo-web".into(),
                appcontainer_sid: Some("S-1-15-2-100-200".into()),
                app_exe_path: None,
                network_policy: NetworkPolicy::Full,
                gateway_port: Some(18443),
                allowed_loopback_ports: vec![],
            })
            .unwrap();
        assert_eq!(full_count, 0);
        assert_eq!(engine.stats().active_filters, 0);
        assert_eq!(engine.stats().loopback_exempt_sids, 1);

        // Removing the app clears its loopback exemption cleanly.
        engine.remove_policy("demo-web").unwrap();
        assert_eq!(engine.stats().active_apps, 0);
        assert_eq!(engine.stats().loopback_exempt_sids, 0);
    }

    #[test]
    fn policy_validation_requires_identity_and_app_id() {
        let mut engine = InMemoryWfpEngine::new();
        let err = engine
            .apply_policy(GuardPolicyRule {
                app_id: "demo".into(),
                appcontainer_sid: None,
                app_exe_path: None,
                network_policy: NetworkPolicy::Offline,
                gateway_port: None,
                allowed_loopback_ports: vec![],
            })
            .unwrap_err();
        assert!(err.contains("appcontainerSid"));
    }
}
