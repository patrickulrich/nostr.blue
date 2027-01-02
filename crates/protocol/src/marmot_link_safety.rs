//! Hostile-content link safety verdict engine (R4).
//!
//! Links inside encrypted chats are untrusted: a sender controls both the
//! visible label and the destination. Every rendered Markdown link and autolink
//! is evaluated into one deterministic [`LinkVerdict`]:
//!
//! - **Openable or inert**: only `http`, `https`, and `mailto` open outside
//!   the app, and only internal app routes (`marmot:`, `nostr:`, and bare
//!   public Nostr entities) navigate inside it. Everything else (`tel:`,
//!   `intent:`, `file:`, `smb:`, `afp:`, `javascript:`, `data:`, custom
//!   schemes, relative paths, and sensitive `nsec` material) stays strictly
//!   inert text.
//! - **Canonical URL**: external verdicts carry the WHATWG URL parser's
//!   canonical serialization; callers MUST open that exact canonical string,
//!   never the raw source string.
//! - **Confirmation**: external links open immediately only when
//!   `confirmation_reasons.is_empty()`. Any spoofing, hidden-character, IDN,
//!   IP-literal, non-public host, userinfo, or non-default-port signal forces
//!   an explicit confirmation modal showing ASCII + Unicode hosts, every
//!   reason, and the full canonical URL.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

/// Internal app URL schemes permitted to navigate in-app without external open.
const APP_SCHEMES: [&str; 2] = ["marmot", "nostr"];

/// Parser-supplied coarse classification of a Markdown link destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkClass {
    Web,
    Contact,
    Nostr,
    App,
    Relative,
    Unknown,
    Dangerous,
    Sensitive,
}

/// Kind of autolink destination before normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutolinkSourceKind {
    Uri,
    Email,
    Www,
}

/// What the UI must do with a rendered link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkVerdict {
    /// Render the label as plain inert text; never clickable or openable.
    Inert,
    /// Navigate internally without external browser handoff.
    InApp { url: String },
    /// External `http`, `https`, or `mailto` destination.
    External {
        /// Canonical WHATWG-serialized URL. Callers MUST open this exact string.
        url: String,
        /// Primary destination host (or first `mailto:` recipient domain).
        display_host: Option<LinkDisplayHost>,
        /// Ordered, deduplicated disclosure reasons requiring explicit user
        /// confirmation before opening. Empty means direct open is allowed.
        confirmation_reasons: Vec<LinkConfirmationReason>,
    },
}

/// Destination host prepared for safe human inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkDisplayHost {
    /// Exact ASCII/punycode host or bracketed IP literal that will be dialed.
    pub ascii: String,
    /// Punycode-decoded Unicode host with bidi/invisible characters stripped.
    /// Equal to `ascii` for pure ASCII hosts and IP literals.
    pub unicode: String,
}

/// Why an external link must ask for confirmation before opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LinkConfirmationReason {
    /// The visible text is not the destination URL.
    LabelNotUrl,
    /// The visible text contains bidirectional controls or invisible characters.
    LabelHiddenCharacters,
    /// The destination host contains internationalized (punycode) labels.
    InternationalizedHost,
    /// The destination host is an IP address literal.
    IpAddressHost,
    /// The destination host is private, loopback, single-label, or local-only.
    NonPublicHost,
    /// The URL carries embedded `user:pass@` credentials before the host.
    Userinfo,
    /// The URL specifies a port other than the scheme's default.
    NonDefaultPort,
}

impl LinkConfirmationReason {
    /// Concise human-readable disclosure copy for the confirmation modal.
    pub const fn description(self) -> &'static str {
        match self {
            Self::LabelNotUrl => "The link text does not match the actual destination URL.",
            Self::LabelHiddenCharacters => {
                "The link text contains hidden or bidirectional formatting characters."
            }
            Self::InternationalizedHost => {
                "The domain uses internationalized (punycode) characters that can resemble another domain."
            }
            Self::IpAddressHost => "The destination uses a raw IP address instead of a domain name.",
            Self::NonPublicHost => {
                "The destination points to a local, private, or non-public network host."
            }
            Self::Userinfo => {
                "The URL embeds a username or credentials before the destination host."
            }
            Self::NonDefaultPort => "The URL connects to a non-standard network port.",
        }
    }
}

/// Unicode `Default_Ignorable_Code_Point` property (`DerivedCoreProperties`):
/// bidi controls, zero-width spaces/joiners, soft hyphens, variation selectors,
/// and reserved ignorable ranges.
pub fn is_default_ignorable(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFF8}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Unicode interlinear annotation format controls (`U+FFF9..=U+FFFB`).
pub fn is_interlinear_annotation(c: char) -> bool {
    matches!(c, '\u{FFF9}'..='\u{FFFB}')
}

/// True if `c` is a non-whitespace control character, default-ignorable code
/// point, or interlinear annotation character.
pub fn is_hidden_character(c: char) -> bool {
    (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        || is_default_ignorable(c)
        || is_interlinear_annotation(c)
}

/// Evaluate a Markdown link `[label](destination)` into a deterministic verdict.
///
/// `label_plain` must be `true` only when the visible label contains solely
/// literal text (no images, mentions, timestamps, math, or line breaks) and
/// stayed within nesting depth bounds.
pub fn evaluate_link_verdict(
    destination: &str,
    class: LinkClass,
    label_text: &str,
    label_plain: bool,
) -> LinkVerdict {
    let destination = destination.trim();
    match class {
        LinkClass::App | LinkClass::Nostr if is_app_route(destination) => LinkVerdict::InApp {
            url: destination.to_owned(),
        },
        LinkClass::Web | LinkClass::Contact => external(destination, label_text, label_plain),
        LinkClass::App
        | LinkClass::Nostr
        | LinkClass::Relative
        | LinkClass::Unknown
        | LinkClass::Dangerous
        | LinkClass::Sensitive => LinkVerdict::Inert,
    }
}

/// Evaluate an autolink (whose visible text is its own destination).
pub fn evaluate_autolink_verdict(
    url: &str,
    kind: AutolinkSourceKind,
    class: LinkClass,
) -> LinkVerdict {
    let destination = match kind {
        AutolinkSourceKind::Uri => url.to_owned(),
        AutolinkSourceKind::Email => {
            if url
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
            {
                url.to_owned()
            } else {
                format!("mailto:{url}")
            }
        }
        AutolinkSourceKind::Www => format!("https://{url}"),
    };
    evaluate_link_verdict(&destination, class, &destination, true)
}

fn is_app_route(destination: &str) -> bool {
    destination.split_once(':').is_none_or(|(scheme, _)| {
        APP_SCHEMES
            .iter()
            .any(|app| scheme.eq_ignore_ascii_case(app))
    })
}

fn external(destination: &str, label_text: &str, label_plain: bool) -> LinkVerdict {
    let Ok(url) = Url::parse(destination) else {
        return LinkVerdict::Inert;
    };
    // `Contact` also includes `tel:`, which must stay inert.
    if !matches!(url.scheme(), "http" | "https" | "mailto") {
        return LinkVerdict::Inert;
    }
    let mut reasons = Vec::new();
    if !(label_plain && label_is_url(label_text, &url)) {
        reasons.push(LinkConfirmationReason::LabelNotUrl);
    }
    if label_text.chars().any(is_hidden_character) {
        reasons.push(LinkConfirmationReason::LabelHiddenCharacters);
    }
    let Some(hosts) = destination_hosts(&url) else {
        return LinkVerdict::Inert;
    };
    for host in &hosts {
        host_reasons(host, &mut reasons);
    }
    if !url.username().is_empty() || url.password().is_some() {
        reasons.push(LinkConfirmationReason::Userinfo);
    }
    if url.port().is_some() {
        reasons.push(LinkConfirmationReason::NonDefaultPort);
    }
    reasons.sort();
    reasons.dedup();
    let display_host = hosts.first().map(display_host_for);
    LinkVerdict::External {
        url: url.into(),
        display_host,
        confirmation_reasons: reasons,
    }
}

fn label_is_url(label: &str, url: &Url) -> bool {
    let label = label.trim();
    if label.is_empty() || label.contains(char::is_whitespace) {
        return false;
    }
    let separator = if url.has_authority() { "://" } else { ":" };
    [
        label.to_owned(),
        format!("{}{separator}{label}", url.scheme()),
    ]
    .iter()
    .any(|candidate| Url::parse(candidate).is_ok_and(|parsed| parsed == *url))
}

fn destination_hosts(url: &Url) -> Option<Vec<Host<String>>> {
    if url.scheme() != "mailto" {
        return Some(url.host().map(|h| h.to_owned()).into_iter().collect());
    }
    // Reject `mailto://host` authority syntax (RFC 6068 has no authority form).
    if url.has_authority() {
        return None;
    }
    let mut recipients = percent_decode(url.path())?;
    for (field, value) in url.query_pairs() {
        if ["to", "cc", "bcc"]
            .iter()
            .any(|name| field.eq_ignore_ascii_case(name))
        {
            recipients.push(',');
            recipients.push_str(&value);
        }
    }
    recipients
        .split(',')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|recipient| {
            let (_, domain) = recipient.rsplit_once('@')?;
            Host::parse(domain).ok()
        })
        .collect()
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = tail
                .get(..2)
                .filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let is_cgnat = a == 100 && (64..=127).contains(&b);
    let is_ietf_protocol = a == 192 && b == 0 && c == 0;
    let is_benchmark = a == 198 && (b == 18 || b == 19);
    let is_reserved = a >= 240;
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || is_cgnat
        || is_ietf_protocol
        || is_benchmark
        || is_reserved)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let segs = ip.segments();
    let is_unique_local = (segs[0] & 0xfe00) == 0xfc00;
    let is_unicast_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8;
    let is_discard = segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0;
    let is_ietf_special = segs[0] == 0x2001 && segs[1] < 0x0020;
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_unicast_link_local
        || is_documentation
        || is_discard
        || is_ietf_special)
}

pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_domain(domain: &str) -> bool {
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    let Some((_, top)) = domain.rsplit_once('.') else {
        return false;
    };
    !matches!(top, "localhost" | "local" | "internal")
        && domain != "home.arpa"
        && !domain.ends_with(".home.arpa")
}

fn host_reasons(host: &Host<String>, reasons: &mut Vec<LinkConfirmationReason>) {
    match host {
        Host::Domain(domain) => {
            if domain.split('.').any(|label| label.starts_with("xn--")) {
                reasons.push(LinkConfirmationReason::InternationalizedHost);
            }
            if !is_public_domain(domain) {
                reasons.push(LinkConfirmationReason::NonPublicHost);
            }
        }
        Host::Ipv4(address) => {
            reasons.push(LinkConfirmationReason::IpAddressHost);
            if !is_public_ip(IpAddr::V4(*address)) {
                reasons.push(LinkConfirmationReason::NonPublicHost);
            }
        }
        Host::Ipv6(address) => {
            reasons.push(LinkConfirmationReason::IpAddressHost);
            if !is_public_ip(IpAddr::V6(*address)) {
                reasons.push(LinkConfirmationReason::NonPublicHost);
            }
        }
    }
}

fn display_host_for(host: &Host<String>) -> LinkDisplayHost {
    let ascii = host.to_string();
    let unicode = match host {
        Host::Domain(domain) => url::quirks::domain_to_unicode(domain)
            .chars()
            .filter(|&c| !is_hidden_character(c))
            .collect(),
        Host::Ipv4(_) | Host::Ipv6(_) => ascii.clone(),
    };
    LinkDisplayHost { ascii, unicode }
}

#[cfg(test)]
mod tests {
    use super::LinkConfirmationReason::*;
    use super::*;

    #[test]
    fn inert_schemes_never_open() {
        for (dest, class) in [
            ("intent://scan/#Intent;scheme=zxing;end", LinkClass::Dangerous),
            ("file:///etc/passwd", LinkClass::Dangerous),
            ("smb://server/share", LinkClass::Unknown),
            ("afp://server/share", LinkClass::Unknown),
            ("javascript:alert(1)", LinkClass::Dangerous),
            ("data:text/html,hi", LinkClass::Dangerous),
            ("tel:+15550100", LinkClass::Contact),
            ("custom-app:open", LinkClass::App),
            ("/relative/path", LinkClass::Relative),
            ("mailto://evil.example/a@b.com", LinkClass::Contact),
            ("nostr:nsec1qqqqqqqq", LinkClass::Sensitive),
        ] {
            assert_eq!(
                evaluate_link_verdict(dest, class, "click", true),
                LinkVerdict::Inert,
                "expected Inert for {dest}"
            );
        }
    }

    #[test]
    fn app_routes_navigate_in_app() {
        assert_eq!(
            evaluate_link_verdict("nostr:npub1abc", LinkClass::Nostr, "alice", true),
            LinkVerdict::InApp {
                url: "nostr:npub1abc".to_string()
            }
        );
        assert_eq!(
            evaluate_link_verdict("marmot:group/123", LinkClass::App, "grp", true),
            LinkVerdict::InApp {
                url: "marmot:group/123".to_string()
            }
        );
    }

    #[test]
    fn clean_public_autolink_opens_without_confirmation() {
        let v = evaluate_autolink_verdict(
            "https://example.com/path",
            AutolinkSourceKind::Uri,
            LinkClass::Web,
        );
        assert_eq!(
            v,
            LinkVerdict::External {
                url: "https://example.com/path".to_string(),
                display_host: Some(LinkDisplayHost {
                    ascii: "example.com".to_string(),
                    unicode: "example.com".to_string(),
                }),
                confirmation_reasons: vec![],
            }
        );
    }

    #[test]
    fn bare_host_label_matches_only_root_not_subpath() {
        let root = evaluate_link_verdict(
            "https://example.com/",
            LinkClass::Web,
            "example.com",
            true,
        );
        assert!(matches!(
            root,
            LinkVerdict::External {
                ref confirmation_reasons,
                ..
            } if confirmation_reasons.is_empty()
        ));

        let sub = evaluate_link_verdict(
            "https://example.com/phish",
            LinkClass::Web,
            "example.com",
            true,
        );
        assert!(matches!(
            sub,
            LinkVerdict::External {
                ref confirmation_reasons,
                ..
            } if confirmation_reasons == &[LabelNotUrl]
        ));
    }

    #[test]
    fn all_seven_confirmation_reasons_trigger_in_order() {
        // LabelNotUrl + LabelHiddenCharacters
        let hidden = evaluate_link_verdict(
            "https://example.com/",
            LinkClass::Web,
            "exam\u{202E}ple.com",
            true,
        );
        assert!(matches!(
            hidden,
            LinkVerdict::External {
                ref confirmation_reasons,
                ..
            } if confirmation_reasons == &[LabelNotUrl, LabelHiddenCharacters]
        ));

        // InternationalizedHost (punycode)
        let idn = evaluate_autolink_verdict(
            "https://xn--pple-43d.com/",
            AutolinkSourceKind::Uri,
            LinkClass::Web,
        );
        match idn {
            LinkVerdict::External {
                display_host,
                confirmation_reasons,
                ..
            } => {
                assert_eq!(confirmation_reasons, vec![InternationalizedHost]);
                let dh = display_host.expect("display_host");
                assert_eq!(dh.ascii, "xn--pple-43d.com");
                assert_ne!(dh.unicode, dh.ascii);
            }
            other => panic!("unexpected verdict: {other:?}"),
        }

        // IpAddressHost + NonPublicHost + Userinfo + NonDefaultPort
        let ip_full = evaluate_link_verdict(
            "http://alice:pw@192.168.1.5:8080/admin",
            LinkClass::Web,
            "http://alice:pw@192.168.1.5:8080/admin",
            true,
        );
        assert!(matches!(
            ip_full,
            LinkVerdict::External {
                ref confirmation_reasons,
                ..
            } if confirmation_reasons == &[IpAddressHost, NonPublicHost, Userinfo, NonDefaultPort]
        ));

        // Public IPv4 triggers IpAddressHost only (not NonPublicHost).
        let pub_ip = evaluate_autolink_verdict(
            "https://1.1.1.1/",
            AutolinkSourceKind::Uri,
            LinkClass::Web,
        );
        assert!(matches!(
            pub_ip,
            LinkVerdict::External {
                ref confirmation_reasons,
                ..
            } if confirmation_reasons == &[IpAddressHost]
        ));

        // Localhost / .local / single-label trigger NonPublicHost.
        for local_url in [
            "http://localhost/",
            "http://printer.local/",
            "http://intranet/",
            "http://router.home.arpa/",
        ] {
            let v = evaluate_autolink_verdict(local_url, AutolinkSourceKind::Uri, LinkClass::Web);
            assert!(matches!(
                v,
                LinkVerdict::External {
                    ref confirmation_reasons,
                    ..
                } if confirmation_reasons == &[NonPublicHost]
            ));
        }

        // Mailto checks cc/bcc domains too.
        let mail = evaluate_autolink_verdict(
            "mailto:alice@example.com?bcc=bob@xn--pple-43d.com",
            AutolinkSourceKind::Uri,
            LinkClass::Contact,
        );
        assert!(matches!(
            mail,
            LinkVerdict::External {
                ref confirmation_reasons,
                ..
            } if confirmation_reasons == &[InternationalizedHost]
        ));
    }
}
