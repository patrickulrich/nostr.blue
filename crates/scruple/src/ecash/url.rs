//! RFC 3986 gateway URL canonicalization and SSRF protection for SIP-0002 federations.
//!
//! Delegates to the single canonical implementation in [`nostrblue_protocol::scruple_types`]
//! so protocol validators, native transports, WASM sidecars, and UI components stay 100%
//! consistent.

pub use nostrblue_protocol::scruple_types::{
    canonicalize_guardian_url, clean_host_label, is_non_public_ip, GatewayUrlPolicy,
};

use crate::error::{ScrupleError, ScrupleResult};

/// Strictly validate and canonicalize a federation gateway URL against RFC 3986 and SSRF rules.
pub fn validate_untrusted_gateway_url(raw: &str, policy: GatewayUrlPolicy) -> ScrupleResult<String> {
    nostrblue_protocol::scruple_types::validate_untrusted_gateway_url(raw, policy).map_err(|err| {
        match err {
            nostrblue_protocol::scruple_types::ScrupleError::InvalidArgument(msg) => {
                ScrupleError::InvalidArgument(msg)
            }
            other => ScrupleError::InvalidArgument(other.to_string()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_rfc3986_aliases_and_strips_default_ports() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        assert_eq!(
            validate_untrusted_gateway_url("HTTPS://SCRUPLE.GrowNostr.org:443/", p).unwrap(),
            "https://scruple.grownostr.org"
        );
        assert_eq!(
            validate_untrusted_gateway_url("https://mint.example.com:8443/v1%2Dgw/", p).unwrap(),
            "https://mint.example.com:8443/v1-gw"
        );
    }

    #[test]
    fn rejects_ssrf_and_malformed_gateway_urls() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        for bad in [
            "http://scruple.grownostr.org",
            "https://127.0.0.1",
            "https://localhost:8080",
            "https://10.0.0.1",
            "https://192.168.1.5",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1",
            "https://[::1]",
            "https://[fc00::1]",
            "https://[::ffff:127.0.0.1]",
            "https://user:pass@scruple.grownostr.org",
            "https://scruple.grownostr.org?foo=bar",
            "https://scruple.grownostr.org/a/../b",
            "https://mint.local",
            "https://intranet",
            "http://example1234567890.onion",
        ] {
            assert!(
                validate_untrusted_gateway_url(bad, p).is_err(),
                "expected SSRF/malformed URL to fail: {bad}"
            );
        }

        // .onion HTTP permitted strictly when allow_onion_http is enabled.
        let p_tor = GatewayUrlPolicy::strict_mainnet(true);
        assert_eq!(
            validate_untrusted_gateway_url("http://example1234567890.onion:80/", p_tor).unwrap(),
            "http://example1234567890.onion"
        );
    }

    #[test]
    fn url_blocks_ipv6_nat64_6to4_and_teredo_ssrf() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        for bad in [
            "https://[64:ff9b::127.0.0.1]",
            "https://[64:ff9b::169.254.169.254]",
            "https://[64:ff9b:1::10.0.0.1]",
            "https://[2002:7f00:0001::1]",
            "https://[2002:a9fe:a9fe::1]",
            "https://[2002:0a00:0001::1]",
            "https://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]",
        ] {
            assert!(
                validate_untrusted_gateway_url(bad, p).is_err(),
                "expected IPv6 SSRF URL {bad} to be rejected"
            );
        }
        assert!(validate_untrusted_gateway_url("https://[2606:4700:4700::1111]", p).is_ok());
    }
}
