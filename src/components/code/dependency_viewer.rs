//! Dependency Viewer Component
//!
//! Parses and displays dependency information from `Cargo.toml`, `package.json`,
//! `requirements.txt`, and `go.mod`, with optional on-demand OSV.dev vulnerability auditing.
use crate::components::icons;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Dependency {
    pub name: String,
    pub version: String,
    pub dep_type: DepType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepType {
    Runtime,
    Dev,
    Build,
    Optional,
}

impl DepType {
    fn label(&self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Dev => "dev",
            Self::Build => "build",
            Self::Optional => "optional",
        }
    }
    fn css_class(&self) -> &'static str {
        match self {
            Self::Runtime => "bg-blue-500/10 text-blue-600 dark:text-blue-400",
            Self::Dev => "bg-purple-500/10 text-purple-600 dark:text-purple-400",
            Self::Build => "bg-orange-500/10 text-orange-600 dark:text-orange-400",
            Self::Optional => "bg-muted text-muted-foreground",
        }
    }
}

/// Split a TOML inline table body by top-level commas (ignoring commas inside `[...]`, `{...}`, or `"..."`).
fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_bracket = 0usize;
    let mut depth_brace = 0usize;
    let mut in_quotes = false;
    let mut escape = false;
    let mut start = 0usize;

    for (idx, ch) in input.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            ',' if depth_bracket == 0 && depth_brace == 0 => {
                parts.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= input.len() {
        parts.push(&input[start..]);
    }
    parts
}

fn strip_toml_string(raw: &str) -> String {
    let no_comment = raw.split('#').next().unwrap_or(raw).trim();
    let trimmed = no_comment.trim_end_matches('}').trim();
    if let Some(rest) = trimmed.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return rest[..end].to_string();
    }
    if let Some(rest) = trimmed.strip_prefix('\'')
        && let Some(end) = rest.find('\'')
    {
        return rest[..end].to_string();
    }
    trimmed.to_string()
}

fn classify_cargo_section(section_inner: &str) -> Option<(DepType, Option<String>)> {
    // Strip optional `[target.'...'.` prefix
    let tail = if let Some(idx) = section_inner.find("dev-dependencies") {
        &section_inner[idx..]
    } else if let Some(idx) = section_inner.find("build-dependencies") {
        &section_inner[idx..]
    } else {
        let idx = section_inner.find("dependencies")?;
        &section_inner[idx..]
    };

    let (base_type, rest) = if let Some(r) = tail.strip_prefix("dev-dependencies") {
        (DepType::Dev, r)
    } else if let Some(r) = tail.strip_prefix("build-dependencies") {
        (DepType::Build, r)
    } else {
        let r = tail.strip_prefix("dependencies")?;
        (DepType::Runtime, r)
    };

    if rest.is_empty() {
        Some((base_type, None))
    } else if let Some(sub) = rest.strip_prefix('.') {
        let name = sub.trim().trim_matches('"').trim_matches('\'');
        if !name.is_empty() && !name.contains('.') {
            Some((base_type, Some(name.to_string())))
        } else {
            None
        }
    } else {
        None
    }
}

struct SubtableDep {
    name: String,
    version: Option<String>,
    fallback: Option<String>,
    is_optional: bool,
    base_type: DepType,
}

/// Parse dependencies from `Cargo.toml` content (supports inline tables with feature arrays,
/// `{ workspace = true }`, `{ path = ... }`, `{ git = ... }`, and `[dependencies.foo]` subtables).
pub fn parse_cargo_toml(content: &str) -> Vec<Dependency> {
    let mut deps = Vec::new();
    let mut current_section: Option<(DepType, Option<String>)> = None;
    let mut subtable_dep: Option<SubtableDep> = None;

    let flush_subtable = |deps: &mut Vec<Dependency>, slot: &mut Option<SubtableDep>| {
        if let Some(sub) = slot.take() {
            let version = sub.version.or(sub.fallback).unwrap_or_else(|| "*".to_string());
            let dep_type = if sub.is_optional {
                DepType::Optional
            } else {
                sub.base_type
            };
            deps.push(Dependency {
                name: sub.name,
                version,
                dep_type,
            });
        }
    };

    let lines: Vec<&str> = content.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush_subtable(&mut deps, &mut subtable_dep);
            let inner = trimmed.trim_start_matches('[').trim_end_matches(']').trim();
            current_section = classify_cargo_section(inner);
            if let Some((base_type, Some(ref pkg_name))) = current_section {
                subtable_dep = Some(SubtableDep {
                    name: pkg_name.clone(),
                    version: None,
                    fallback: None,
                    is_optional: false,
                    base_type,
                });
            }
            i += 1;
            continue;
        }

        // Inside `[dependencies.foo]` subtable
        if let Some(ref mut sub) = subtable_dep {
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = strip_toml_string(v);
                match key {
                    "version" => sub.version = Some(val),
                    "workspace" if val == "true" => sub.fallback = Some("workspace".to_string()),
                    "path" => sub.fallback = Some(format!("path:{val}")),
                    "git" => sub.fallback = Some("git".to_string()),
                    "optional" if val == "true" => sub.is_optional = true,
                    _ => {}
                }
            }
            i += 1;
            continue;
        }

        let Some((base_type, None)) = current_section else {
            i += 1;
            continue;
        };

        if let Some((raw_name, rest)) = trimmed.split_once('=') {
            let name = raw_name.trim().trim_matches('"').trim_matches('\'').to_string();
            let rest_trimmed = rest.trim();
            let (version, dep_type) = if rest_trimmed.starts_with('"') || rest_trimmed.starts_with('\'') {
                (strip_toml_string(rest_trimmed), base_type)
            } else if rest_trimmed.starts_with('{') {
                let mut combined = rest_trimmed.to_string();
                let mut brace_depth: i32 = combined
                    .chars()
                    .map(|c| match c {
                        '{' => 1,
                        '}' => -1,
                        _ => 0,
                    })
                    .sum();
                while brace_depth > 0 && i + 1 < lines.len() {
                    i += 1;
                    let next_line = lines[i].trim();
                    combined.push(' ');
                    combined.push_str(next_line);
                    for c in next_line.chars() {
                        if c == '{' {
                            brace_depth += 1;
                        } else if c == '}' {
                            brace_depth -= 1;
                        }
                    }
                }
                let body = combined
                    .trim()
                    .strip_prefix('{')
                    .unwrap_or(&combined)
                    .rsplit_once('}')
                    .map(|(inner, _)| inner)
                    .unwrap_or(&combined);

                let mut ver = None;
                let mut fallback = None;
                let mut is_optional = false;
                for token in split_top_level_commas(body) {
                    if let Some((k, v)) = token.trim().split_once('=') {
                        let key = k.trim();
                        let val = strip_toml_string(v);
                        match key {
                            "version" => ver = Some(val),
                            "workspace" if val == "true" => fallback = Some("workspace".to_string()),
                            "path" => fallback = Some(format!("path:{val}")),
                            "git" => fallback = Some("git".to_string()),
                            "optional" if val == "true" => is_optional = true,
                            _ => {}
                        }
                    }
                }
                let version = ver.or(fallback).unwrap_or_else(|| "*".to_string());
                let dt = if is_optional { DepType::Optional } else { base_type };
                (version, dt)
            } else {
                ("*".to_string(), base_type)
            };
            if !name.is_empty() {
                deps.push(Dependency {
                    name,
                    version,
                    dep_type,
                });
            }
        }
        i += 1;
    }

    flush_subtable(&mut deps, &mut subtable_dep);
    deps
}

/// Parse dependencies from `package.json` content.
pub fn parse_package_json(content: &str) -> Vec<Dependency> {
    let mut deps = Vec::new();
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(content) {
        for (key, dep_type) in [
            ("dependencies", DepType::Runtime),
            ("devDependencies", DepType::Dev),
            ("optionalDependencies", DepType::Optional),
            ("peerDependencies", DepType::Runtime),
        ] {
            if let Some(obj) = json.get(key).and_then(|v| v.as_object()) {
                for (name, version) in obj {
                    deps.push(Dependency {
                        name: name.clone(),
                        version: version.as_str().unwrap_or("*").to_string(),
                        dep_type,
                    });
                }
            }
        }
        let bundle_val = json
            .get("bundleDependencies")
            .or_else(|| json.get("bundledDependencies"));
        if let Some(val) = bundle_val {
            if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some(name) = item.as_str() {
                        deps.push(Dependency {
                            name: name.to_string(),
                            version: "*".to_string(),
                            dep_type: DepType::Runtime,
                        });
                    }
                }
            } else if let Some(obj) = val.as_object() {
                for (name, version) in obj {
                    deps.push(Dependency {
                        name: name.clone(),
                        version: version.as_str().unwrap_or("*").to_string(),
                        dep_type: DepType::Runtime,
                    });
                }
            }
        }
    }
    deps
}

/// PEP 508 version operators, ordered longest-first.
const PEP508_OPERATORS: &[&str] = &["===", "~=", "!=", "<=", ">=", "==", "<", ">"];

/// Parse dependencies from `requirements.txt` (skips pip CLI flags, normalizes extras `[...]`, handles `@ url`).
pub fn parse_requirements_txt(content: &str) -> Vec<Dependency> {
    content
        .lines()
        .filter_map(|raw| {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('-') {
                return None;
            }
            let spec_part = line.split(';').next().unwrap_or(line).trim();
            let spec_clean = spec_part.split('#').next().unwrap_or(spec_part).trim();
            if spec_clean.is_empty() || spec_clean.starts_with('-') {
                return None;
            }
            // Strip inline --hash=... continuations
            let spec_clean = spec_clean.split(" --").next().unwrap_or(spec_clean).trim();

            // Direct reference syntax: `pkg[extra] @ https://...`
            if let Some((lhs, rhs)) = spec_clean.split_once(" @ ") {
                let name = lhs.split('[').next().unwrap_or(lhs).trim().to_string();
                if name.is_empty() {
                    return None;
                }
                return Some(Dependency {
                    name,
                    version: rhs.trim().to_string(),
                    dep_type: DepType::Runtime,
                });
            }

            let mut found = None;
            for op in PEP508_OPERATORS {
                if let Some(pos) = spec_clean.find(op) {
                    let raw_name = spec_clean[..pos].trim();
                    let name = raw_name.split('[').next().unwrap_or(raw_name).trim();
                    let version = spec_clean[pos..].trim();
                    found = Some((name.to_string(), version.to_string()));
                    break;
                }
            }
            match found {
                Some((name, version)) if !name.is_empty() => Some(Dependency {
                    name,
                    version,
                    dep_type: DepType::Runtime,
                }),
                None => {
                    let name = spec_clean.split('[').next().unwrap_or(spec_clean).trim();
                    (!name.is_empty()).then(|| Dependency {
                        name: name.to_string(),
                        version: "*".to_string(),
                        dep_type: DepType::Runtime,
                    })
                }
                _ => None,
            }
        })
        .collect()
}

/// Parse dependencies from `go.mod` content (`require (...)` blocks and single-line `require`).
pub fn parse_go_mod(content: &str) -> Vec<Dependency> {
    let mut deps = Vec::new();
    let mut in_require_block = false;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with("require (") || line == "require(" {
            in_require_block = true;
            continue;
        }
        if in_require_block && line.starts_with(')') {
            in_require_block = false;
            continue;
        }

        let is_indirect = line.contains("// indirect");
        let body = line.split("//").next().unwrap_or(line).trim();
        let entry = if in_require_block {
            Some(body)
        } else {
            body.strip_prefix("require ").map(str::trim)
        };

        if let Some(spec) = entry {
            let mut parts = spec.split_whitespace();
            if let (Some(name), Some(version)) = (parts.next(), parts.next()) {
                deps.push(Dependency {
                    name: name.to_string(),
                    version: version.to_string(),
                    dep_type: if is_indirect {
                        DepType::Optional
                    } else {
                        DepType::Runtime
                    },
                });
            }
        }
    }
    deps
}

/// Detect manifest file type and parse dependencies.
pub fn parse_dependencies(filename: &str, content: &str) -> Vec<Dependency> {
    if filename.ends_with("Cargo.toml") {
        parse_cargo_toml(content)
    } else if filename.ends_with("package.json") {
        parse_package_json(content)
    } else if filename.ends_with("requirements.txt") {
        parse_requirements_txt(content)
    } else if filename.ends_with("go.mod") {
        parse_go_mod(content)
    } else {
        Vec::new()
    }
}

fn osv_ecosystem_for_filename(filename: &str) -> Option<&'static str> {
    if filename.ends_with("Cargo.toml") {
        Some("crates.io")
    } else if filename.ends_with("package.json") {
        Some("npm")
    } else if filename.ends_with("requirements.txt") {
        Some("PyPI")
    } else if filename.ends_with("go.mod") {
        Some("Go")
    } else {
        None
    }
}

fn clean_semver_for_osv(version: &str) -> Option<String> {
    let cleaned = version
        .trim()
        .trim_start_matches(['^', '~', '=', '>', '<', '!', ' '])
        .split(',')
        .next()
        .unwrap_or("")
        .trim();
    if cleaned.is_empty()
        || cleaned == "*"
        || cleaned == "workspace"
        || cleaned.starts_with("path:")
        || cleaned == "git"
        || cleaned.contains("://")
    {
        return None;
    }
    Some(cleaned.to_string())
}

#[derive(Debug, Clone, PartialEq)]
struct OsvAdvisory {
    id: String,
    summary: String,
}

#[derive(Serialize)]
struct OsvPackage<'a> {
    name: &'a str,
    ecosystem: &'a str,
}

#[derive(Serialize)]
struct OsvQuery<'a> {
    package: OsvPackage<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
}

#[derive(Serialize)]
struct OsvBatchRequest<'a> {
    queries: Vec<OsvQuery<'a>>,
}

#[derive(Deserialize)]
struct OsvVulnEntry {
    id: String,
    #[serde(default)]
    summary: String,
}

#[derive(Deserialize)]
struct OsvResultEntry {
    #[serde(default)]
    vulns: Vec<OsvVulnEntry>,
}

#[derive(Deserialize)]
struct OsvBatchResponse {
    #[serde(default)]
    results: Vec<OsvResultEntry>,
}

async fn run_osv_audit(
    filename: &str,
    deps: &[Dependency],
) -> Result<HashMap<String, Vec<OsvAdvisory>>, String> {
    let Some(ecosystem) = osv_ecosystem_for_filename(filename) else {
        return Err("Vulnerability audit is not supported for this manifest type".to_string());
    };
    let batch: Vec<&Dependency> = deps.iter().take(100).collect();
    if batch.is_empty() {
        return Ok(HashMap::new());
    }
    let queries: Vec<OsvQuery<'_>> = batch
        .iter()
        .map(|d| OsvQuery {
            package: OsvPackage {
                name: &d.name,
                ecosystem,
            },
            version: clean_semver_for_osv(&d.version),
        })
        .collect();
    let payload = OsvBatchRequest { queries };
    let client = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let resp = crate::platform::http::send_with_timeout(
        client
            .post("https://api.osv.dev/v1/querybatch")
            .json(&payload),
        "OSV.dev querybatch",
    )
    .await
    .map_err(|e| format!("OSV.dev request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("OSV.dev API error: {}", resp.status()));
    }
    let body = crate::platform::http::read_response_text_bounded(resp, 4 * 1024 * 1024)
        .await
        .map_err(|e| format!("Failed to read OSV.dev response: {e}"))?;
    let parsed: OsvBatchResponse =
        serde_json::from_str(&body).map_err(|e| format!("Failed to parse OSV.dev response: {e}"))?;
    let mut out: HashMap<String, Vec<OsvAdvisory>> = HashMap::new();
    for (dep, res) in batch.iter().zip(parsed.results) {
        if !res.vulns.is_empty() {
            let entry = out.entry(dep.name.clone()).or_default();
            for v in res.vulns {
                if !entry.iter().any(|existing| existing.id == v.id) {
                    entry.push(OsvAdvisory {
                        id: v.id,
                        summary: v.summary,
                    });
                }
            }
        }
    }
    Ok(out)
}

#[component]
pub fn DependencyViewer(deps: Vec<Dependency>, filename: String) -> Element {
    let mut auditing = use_signal(|| false);
    let mut audit_done = use_signal(|| false);
    let mut audit_error = use_signal(|| None::<String>);
    let mut advisories = use_signal(HashMap::<String, Vec<OsvAdvisory>>::new);

    let runtime_count = deps.iter().filter(|d| d.dep_type == DepType::Runtime).count();
    let dev_count = deps.iter().filter(|d| d.dep_type == DepType::Dev).count();
    let build_count = deps.iter().filter(|d| d.dep_type == DepType::Build).count();
    let optional_count = deps.iter().filter(|d| d.dep_type == DepType::Optional).count();
    let can_audit = osv_ecosystem_for_filename(&filename).is_some() && !deps.is_empty();

    let filename_for_audit = filename.clone();
    let deps_for_audit = deps.clone();
    let total_vulns: usize = advisories.read().values().map(|v| v.len()).sum();

    rsx! {
        div { class: "space-y-4",
            // Header
            div { class: "flex items-center justify-between gap-3 flex-wrap",
                div {
                    h3 { class: "text-base font-semibold text-foreground", "Dependencies" }
                    p { class: "text-xs text-muted-foreground",
                        "from {filename} · {deps.len()} total"
                    }
                }
                if can_audit {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-card hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                        disabled: *auditing.read(),
                        onclick: move |_| {
                            let fname = filename_for_audit.clone();
                            let list = deps_for_audit.clone();
                            auditing.set(true);
                            audit_error.set(None);
                            spawn(async move {
                                match run_osv_audit(&fname, &list).await {
                                    Ok(map) => {
                                        advisories.set(map);
                                        audit_done.set(true);
                                    }
                                    Err(e) => {
                                        audit_error.set(Some(e));
                                    }
                                }
                                auditing.set(false);
                            });
                        },
                        if *auditing.read() {
                            icons::SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            "Auditing…"
                        } else {
                            icons::ShieldIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Audit via OSV.dev"
                        }
                    }
                }
            }

            if let Some(ref err) = *audit_error.read() {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/20 text-xs text-destructive",
                    "{err}"
                }
            } else if *audit_done.read() {
                div {
                    class: if total_vulns == 0 {
                        "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/20 text-xs text-emerald-700 dark:text-emerald-300 flex items-center gap-2"
                    } else {
                        "p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 text-xs text-amber-800 dark:text-amber-300 flex items-center gap-2"
                    },
                    if total_vulns == 0 {
                        icons::CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "No known vulnerabilities found in OSV.dev for checked packages." }
                    } else {
                        icons::AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Found {total_vulns} advisory match(es) across {advisories.read().len()} package(s)." }
                    }
                }
            }

            // Stats bar
            div { class: "flex flex-wrap gap-3 text-xs",
                if runtime_count > 0 {
                    span { class: "text-blue-600 dark:text-blue-400 font-medium", "{runtime_count} runtime" }
                }
                if dev_count > 0 {
                    span { class: "text-purple-600 dark:text-purple-400 font-medium", "{dev_count} dev" }
                }
                if build_count > 0 {
                    span { class: "text-orange-600 dark:text-orange-400 font-medium", "{build_count} build" }
                }
                if optional_count > 0 {
                    span { class: "text-muted-foreground font-medium", "{optional_count} optional/indirect" }
                }
            }

            // Dependency list
            div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden",
                div { class: "grid grid-cols-3 gap-4 px-3.5 py-2.5 bg-muted/60 text-xs font-medium text-muted-foreground uppercase tracking-wider",
                    span { "Package" }
                    span { "Version" }
                    span { "Type" }
                }
                div { class: "max-h-96 overflow-y-auto scrollbar-styled divide-y divide-border/60",
                    for (idx, dep) in deps.iter().enumerate() {
                        {
                            let pkg_vulns = advisories.read().get(&dep.name).cloned().unwrap_or_default();
                            rsx! {
                                div {
                                    key: "{dep.name}:{dep.dep_type:?}:{dep.version}:{idx}",
                                    class: "px-3.5 py-2.5 hover:bg-accent/30 transition text-sm space-y-1.5",
                                    div { class: "grid grid-cols-3 gap-4 items-center",
                                        span { class: "font-medium text-foreground truncate", "{dep.name}" }
                                        code { class: "text-muted-foreground font-mono text-xs truncate", "{dep.version}" }
                                        span {
                                            span { class: "px-2 py-0.5 rounded-full text-xs {dep.dep_type.css_class()}",
                                                "{dep.dep_type.label()}"
                                            }
                                        }
                                    }
                                    if !pkg_vulns.is_empty() {
                                        div { class: "flex flex-wrap gap-1.5 pt-0.5",
                                            for vuln in pkg_vulns.iter().take(4) {
                                                a {
                                                    key: "{vuln.id}",
                                                    href: "https://osv.dev/vulnerability/{vuln.id}",
                                                    target: "_blank",
                                                    rel: "noopener noreferrer",
                                                    title: "{vuln.summary}",
                                                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-mono bg-destructive/10 text-destructive border border-destructive/20 hover:bg-destructive/20 transition",
                                                    icons::AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                    "{vuln.id}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cargo_toml_handles_inline_arrays_workspace_path_and_subtables() {
        let toml = r#"
[package]
name = "demo"

[dependencies]
serde = { version = "1.0", features = ["derive", "rc"] }
tokio = { workspace = true }
local-crate = { path = "../local" }
opt-dep = { version = "0.5", optional = true }

[dependencies.nostr-sdk]
version = "0.45"
features = ["nip57"]

[dev-dependencies]
proptest = "1.4"

[build-dependencies.cc]
version = "1.0"
"#;
        let deps = parse_cargo_toml(toml);
        assert!(deps.iter().any(|d| d.name == "serde" && d.version == "1.0" && d.dep_type == DepType::Runtime));
        assert!(deps.iter().any(|d| d.name == "tokio" && d.version == "workspace"));
        assert!(deps.iter().any(|d| d.name == "local-crate" && d.version == "path:../local"));
        assert!(deps.iter().any(|d| d.name == "opt-dep" && d.dep_type == DepType::Optional));
        assert!(deps.iter().any(|d| d.name == "nostr-sdk" && d.version == "0.45" && d.dep_type == DepType::Runtime));
        assert!(deps.iter().any(|d| d.name == "proptest" && d.dep_type == DepType::Dev));
        assert!(deps.iter().any(|d| d.name == "cc" && d.version == "1.0" && d.dep_type == DepType::Build));
    }

    #[test]
    fn parse_requirements_txt_handles_flags_extras_and_urls() {
        let reqs = r#"
# comment
-r base.txt
--extra-index-url https://pypi.example.com/simple
requests[security,socks]>=2.31.0 # inline comment
uvicorn[standard]==0.30.0 ; python_version >= "3.10"
my-lib @ git+https://example.com/org/my-lib.git
pytest
"#;
        let deps = parse_requirements_txt(reqs);
        assert_eq!(deps.len(), 4);
        assert_eq!(deps[0].name, "requests");
        assert_eq!(deps[0].version, ">=2.31.0");
        assert_eq!(deps[1].name, "uvicorn");
        assert_eq!(deps[1].version, "==0.30.0");
        assert_eq!(deps[2].name, "my-lib");
        assert!(deps[2].version.starts_with("git+https://"));
        assert_eq!(deps[3].name, "pytest");
        assert_eq!(deps[3].version, "*");
    }

    #[test]
    fn parse_go_mod_handles_single_and_block_requires() {
        let gomod = r#"
module example.com/app

go 1.22

require github.com/pkg/errors v0.9.1

require (
    golang.org/x/crypto v0.25.0
    golang.org/x/sys v0.22.0 // indirect
)
"#;
        let deps = parse_go_mod(gomod);
        assert_eq!(deps.len(), 3);
        assert_eq!(deps[0].name, "github.com/pkg/errors");
        assert_eq!(deps[0].version, "v0.9.1");
        assert_eq!(deps[1].dep_type, DepType::Runtime);
        assert_eq!(deps[2].name, "golang.org/x/sys");
        assert_eq!(deps[2].dep_type, DepType::Optional);
    }
}
