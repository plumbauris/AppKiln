pub const FICTIL_DOMAIN_SUFFIX: &str = ".fictil.local";

/// Generates a PAC (Proxy Auto-Configuration) script routing only `*.fictil.local`
/// through the local gateway while sending all other traffic `DIRECT`.
pub fn generate_pac_script(port: u16) -> String {
    format!(
        "function FindProxyForURL(url, host) {{\n    host = host.toLowerCase();\n    if (dnsDomainIs(host, \"{FICTIL_DOMAIN_SUFFIX}\")) {{\n        return \"PROXY 127.0.0.1:{port}\";\n    }}\n    return \"DIRECT\";\n}}\n"
    )
}
