pub const KILN_DOMAIN_SUFFIX: &str = ".kiln.local";

/// Generates a PAC (Proxy Auto-Configuration) script routing only `*.kiln.local`
/// through the local gateway while sending all other traffic `DIRECT`.
pub fn generate_pac_script(port: u16) -> String {
    format!(
        "function FindProxyForURL(url, host) {{\n    host = host.toLowerCase();\n    if (dnsDomainIs(host, \"{KILN_DOMAIN_SUFFIX}\")) {{\n        return \"PROXY 127.0.0.1:{port}\";\n    }}\n    return \"DIRECT\";\n}}\n"
    )
}
