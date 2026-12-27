//! One-click Plugin & Connector Bundles (MCP servers + skills + rules + secret/OAuth templates).
//!
//! Bundles are pure declarative JSON manifests. Installing a bundle registers its MCP servers
//! in `environment.json` (enforcing `${KEY}` placeholder rules), writes its skills to
//! `<skills_root>/<slug>/SKILL.md`, writes its rules to `<konfig_dir>/rules/<slug>.md`,
//! and records installed state in `<konfig_dir>/bundles.v1.json`.

use super::*;
use crate::web::konfig_ui::mcps::{aktive_env_datei, gueltiger_mcp_name, mcp_bearbeiten_in};
use crate::web::konfig_ui::skills::{
    gueltiger_skill_slug, skill_markdown_bauen, skill_slug_ableiten, skill_wurzeln,
};

/// Maximum JSON size for an imported custom bundle manifest (64 KiB).
pub(in crate::web) const BUNDLE_MAX_BYTES: usize = 64 * 1024;
const MAX_BUNDLE_SERVERS: usize = 8;
const MAX_BUNDLE_SKILLS: usize = 16;
const MAX_BUNDLE_RULES: usize = 16;
const MAX_BUNDLE_SECRETS: usize = 16;
const MAX_RULE_BYTES: usize = 32 * 1024;

/// Optional OAuth configuration template documented by a connector bundle.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BundleOAuthTemplate {
    pub(super) authorize_url: String,
    pub(super) token_url: String,
    #[serde(default)]
    pub(super) scopes: Vec<String>,
    #[serde(default)]
    pub(super) docs_url: String,
}

/// Secret key requirement declared by a connector bundle (stored in `secrets/mcp.env`).
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BundleSecretTemplate {
    pub(super) key: String,
    pub(super) label: String,
    #[serde(default)]
    pub(super) hint: String,
    #[serde(default)]
    pub(super) oauth: Option<BundleOAuthTemplate>,
}

/// MCP server template inside a connector bundle.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BundleMcpTemplate {
    pub(super) name: String,
    #[serde(default = "default_stdio")]
    pub(super) transport: String,
    #[serde(default)]
    pub(super) command: String,
    #[serde(default)]
    pub(super) args: Vec<String>,
    #[serde(default)]
    pub(super) url: String,
    #[serde(default)]
    pub(super) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) headers: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) note: String,
}

fn default_stdio() -> String {
    "stdio".to_owned()
}

/// Skill document template bundled with a connector.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BundleSkillTemplate {
    pub(super) name: String,
    pub(super) description: String,
    pub(super) content: String,
}

/// Rule markdown template bundled with a connector.
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BundleRuleTemplate {
    pub(super) name: String,
    pub(super) content: String,
}

/// Declarative Plugin & Connector Bundle manifest (`version: 1`).
#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct BundleManifest {
    pub(super) version: u32,
    pub(super) id: String,
    pub(super) name: String,
    pub(super) description: String,
    #[serde(default)]
    pub(super) category: String,
    #[serde(default)]
    pub(super) mcp_servers: Vec<BundleMcpTemplate>,
    #[serde(default)]
    pub(super) skills: Vec<BundleSkillTemplate>,
    #[serde(default)]
    pub(super) rules: Vec<BundleRuleTemplate>,
    #[serde(default)]
    pub(super) secrets: Vec<BundleSecretTemplate>,
}

#[derive(Debug, Clone, serde::Serialize, Deserialize)]
struct InstalledBundleRecord {
    manifest: BundleManifest,
    enabled: bool,
    installed_servers: Vec<String>,
    installed_skills: Vec<String>,
    installed_rules: Vec<String>,
}

#[derive(Debug, Default, serde::Serialize, Deserialize)]
struct BundleRegistry {
    version: u32,
    bundles: BTreeMap<String, InstalledBundleRecord>,
}

/// Curated built-in connector bundles available for 1-click installation.
#[must_use]
pub(super) fn builtin_bundles() -> Vec<BundleManifest> {
    vec![
        github_bundle(),
        cloudflare_bundle(),
        spotify_bundle(),
        postgres_bundle(),
        filesystem_bundle(),
    ]
}

fn github_bundle() -> BundleManifest {
    BundleManifest {
        version: 1,
        id: "github".to_owned(),
        name: "GitHub Connector".to_owned(),
        description: "GitHub MCP server with PR review skill, workflow rules, and token template. Note: stdio MCP servers execute as local host processes."
            .to_owned(),
        category: "development".to_owned(),
        mcp_servers: vec![BundleMcpTemplate {
            name: "github".to_owned(),
            transport: "stdio".to_owned(),
            command: "npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@modelcontextprotocol/server-github@2025.4.8".to_owned(),
            ],
            url: String::new(),
            env: BTreeMap::from([(
                "GITHUB_PERSONAL_ACCESS_TOKEN".to_owned(),
                "${GITHUB_TOKEN}".to_owned(),
            )]),
            headers: BTreeMap::new(),
            note: "GitHub repositories, issues, and pull requests (stdio MCP server executes as a local host process)".to_owned(),
        }],
        skills: vec![BundleSkillTemplate {
            name: "github-pr-review".to_owned(),
            description: "Inspect pull requests, review diffs, and check CI status via GitHub MCP."
                .to_owned(),
            content: "# GitHub PR Review\n\n1. Fetch PR metadata and changed files first.\n2. Highlight correctness, security, and test coverage gaps with file/line references.\n3. Never merge or close PRs without explicit user approval.\n".to_owned(),
        }],
        rules: vec![BundleRuleTemplate {
            name: "github-safety".to_owned(),
            content: "# GitHub Connector Rules\n\n- Never force-push or rewrite shared branches.\n- Confirm target repository and branch before creating issues or pull requests.\n".to_owned(),
        }],
        secrets: vec![BundleSecretTemplate {
            key: "GITHUB_TOKEN".to_owned(),
            label: "GitHub Personal Access Token".to_owned(),
            hint: "Fine-grained PAT with repo/pull-request scope".to_owned(),
            oauth: Some(BundleOAuthTemplate {
                authorize_url: "https://github.com/login/oauth/authorize".to_owned(),
                token_url: "https://github.com/login/oauth/access_token".to_owned(),
                scopes: vec!["repo".to_owned(), "read:org".to_owned()],
                docs_url: "https://github.com/settings/tokens".to_owned(),
            }),
        }],
    }
}

fn cloudflare_bundle() -> BundleManifest {
    BundleManifest {
        version: 1,
        id: "cloudflare".to_owned(),
        name: "Cloudflare Connector".to_owned(),
        description:
            "Cloudflare MCP server with Workers skill, deployment rules, and API token template. Note: stdio MCP servers execute as local host processes."
                .to_owned(),
        category: "cloud".to_owned(),
        mcp_servers: vec![BundleMcpTemplate {
            name: "cloudflare".to_owned(),
            transport: "stdio".to_owned(),
            command: "npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@cloudflare/mcp-server-cloudflare@0.2.0".to_owned(),
            ],
            url: String::new(),
            env: BTreeMap::from([(
                "CLOUDFLARE_API_TOKEN".to_owned(),
                "${CLOUDFLARE_API_TOKEN}".to_owned(),
            )]),
            headers: BTreeMap::new(),
            note: "Cloudflare Workers, KV, D1, R2, and DNS inspection (stdio MCP server executes as a local host process)".to_owned(),
        }],
        skills: vec![BundleSkillTemplate {
            name: "cloudflare-ops".to_owned(),
            description: "Inspect Cloudflare Workers, KV namespaces, and D1 databases safely."
                .to_owned(),
            content: "# Cloudflare Operations\n\n1. Inspect read-only state before proposing mutations.\n2. Confirm account ID and zone before any DNS or production Worker change.\n".to_owned(),
        }],
        rules: vec![BundleRuleTemplate {
            name: "cloudflare-safety".to_owned(),
            content: "# Cloudflare Connector Rules\n\n- Treat production DNS and Worker deployments as approval-required actions.\n".to_owned(),
        }],
        secrets: vec![BundleSecretTemplate {
            key: "CLOUDFLARE_API_TOKEN".to_owned(),
            label: "Cloudflare API Token".to_owned(),
            hint: "Scoped API token from Cloudflare Dashboard -> My Profile -> API Tokens"
                .to_owned(),
            oauth: None,
        }],
    }
}

fn spotify_bundle() -> BundleManifest {
    BundleManifest {
        version: 1,
        id: "spotify".to_owned(),
        name: "Spotify Connector".to_owned(),
        description: "Spotify MCP integration with playback skill and OAuth client template. Note: stdio MCP servers execute as local host processes."
            .to_owned(),
        category: "media".to_owned(),
        mcp_servers: vec![BundleMcpTemplate {
            name: "spotify".to_owned(),
            transport: "stdio".to_owned(),
            command: "uvx".to_owned(),
            args: vec!["spotify-mcp==0.2.1".to_owned()],
            url: String::new(),
            env: BTreeMap::from([
                (
                    "SPOTIFY_CLIENT_ID".to_owned(),
                    "${SPOTIFY_CLIENT_ID}".to_owned(),
                ),
                (
                    "SPOTIFY_CLIENT_SECRET".to_owned(),
                    "${SPOTIFY_CLIENT_SECRET}".to_owned(),
                ),
            ]),
            headers: BTreeMap::new(),
            note: "Spotify playback, search, and playlist lookup (stdio MCP server executes as a local host process)".to_owned(),
        }],
        skills: vec![BundleSkillTemplate {
            name: "spotify-playback".to_owned(),
            description: "Search tracks, inspect queues, and manage Spotify playback.".to_owned(),
            content: "# Spotify Playback\n\n- Confirm before modifying collaborative or personal playlists.\n".to_owned(),
        }],
        rules: vec![],
        secrets: vec![
            BundleSecretTemplate {
                key: "SPOTIFY_CLIENT_ID".to_owned(),
                label: "Spotify Client ID".to_owned(),
                hint: "Client ID from Spotify Developer Dashboard".to_owned(),
                oauth: Some(BundleOAuthTemplate {
                    authorize_url: "https://accounts.spotify.com/authorize".to_owned(),
                    token_url: "https://accounts.spotify.com/api/token".to_owned(),
                    scopes: vec![
                        "user-read-playback-state".to_owned(),
                        "user-modify-playback-state".to_owned(),
                        "playlist-read-private".to_owned(),
                    ],
                    docs_url: "https://developer.spotify.com/dashboard".to_owned(),
                }),
            },
            BundleSecretTemplate {
                key: "SPOTIFY_CLIENT_SECRET".to_owned(),
                label: "Spotify Client Secret".to_owned(),
                hint: "Client Secret from Spotify Developer Dashboard".to_owned(),
                oauth: None,
            },
        ],
    }
}

fn postgres_bundle() -> BundleManifest {
    BundleManifest {
        version: 1,
        id: "postgres".to_owned(),
        name: "PostgreSQL Read-Only".to_owned(),
        description:
            "Read-only PostgreSQL MCP server with SQL review skill and connection secret. Note: stdio MCP servers execute as local host processes."
                .to_owned(),
        category: "data".to_owned(),
        mcp_servers: vec![BundleMcpTemplate {
            name: "postgres".to_owned(),
            transport: "stdio".to_owned(),
            command: "npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@modelcontextprotocol/server-postgres@0.6.2".to_owned(),
            ],
            url: String::new(),
            env: BTreeMap::from([("DATABASE_URL".to_owned(), "${POSTGRES_URL}".to_owned())]),
            headers: BTreeMap::new(),
            note: "Read-only PostgreSQL schema and query inspection (stdio MCP server executes as a local host process)".to_owned(),
        }],
        skills: vec![BundleSkillTemplate {
            name: "postgres-inspect".to_owned(),
            description: "Inspect tables, indexes, and EXPLAIN plans safely on PostgreSQL."
                .to_owned(),
            content: "# PostgreSQL Inspection\n\n- Always limit exploratory SELECT queries with LIMIT.\n- Use EXPLAIN (ANALYZE, BUFFERS) only on read-only queries.\n".to_owned(),
        }],
        rules: vec![BundleRuleTemplate {
            name: "postgres-readonly".to_owned(),
            content: "# PostgreSQL Safety Rule\n\n- Never execute destructive DDL/DML without explicit approval.\n".to_owned(),
        }],
        secrets: vec![BundleSecretTemplate {
            key: "POSTGRES_URL".to_owned(),
            label: "PostgreSQL Connection URI".to_owned(),
            hint: "Read-only connection string (postgres://user:pass@host/db)".to_owned(),
            oauth: None,
        }],
    }
}

fn filesystem_bundle() -> BundleManifest {
    BundleManifest {
        version: 1,
        id: "filesystem".to_owned(),
        name: "Local Filesystem".to_owned(),
        description: "Scoped local filesystem MCP server with workspace hygiene rule. Note: stdio MCP servers execute as local host processes.".to_owned(),
        category: "local".to_owned(),
        mcp_servers: vec![BundleMcpTemplate {
            name: "filesystem".to_owned(),
            transport: "stdio".to_owned(),
            command: "npx".to_owned(),
            args: vec![
                "-y".to_owned(),
                "@modelcontextprotocol/server-filesystem@2025.3.28".to_owned(),
                "~/Documents".to_owned(),
            ],
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: "Scoped local filesystem access (stdio MCP server executes as a local host process)".to_owned(),
        }],
        skills: vec![],
        rules: vec![BundleRuleTemplate {
            name: "filesystem-scope".to_owned(),
            content:
                "# Filesystem Scope\n\n- Restrict file access to explicitly allowed directories.\n"
                    .to_owned(),
        }],
        secrets: vec![],
    }
}

fn gueltige_bundle_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 48
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

fn gueltige_https_url(url: &str, leer_erlaubt: bool) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return leer_erlaubt;
    }
    if trimmed.len() > 512
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@') && !authority.starts_with(':')
}

fn validate_manifest(m: &BundleManifest) -> Result<(), (StatusCode, &'static str)> {
    if m.version != 1 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Unsupported bundle version (expected 1)",
        ));
    }
    if !gueltige_bundle_id(&m.id) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Invalid bundle id (lowercase letters, digits, hyphens)",
        ));
    }
    let name = m.name.trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "Invalid bundle name"));
    }
    if m.description.chars().count() > 400 || m.description.chars().any(char::is_control) {
        return Err((StatusCode::BAD_REQUEST, "Invalid bundle description"));
    }
    if m.mcp_servers.len() > MAX_BUNDLE_SERVERS
        || m.skills.len() > MAX_BUNDLE_SKILLS
        || m.rules.len() > MAX_BUNDLE_RULES
        || m.secrets.len() > MAX_BUNDLE_SECRETS
    {
        return Err((StatusCode::BAD_REQUEST, "Bundle exceeds item count limits"));
    }
    for srv in &m.mcp_servers {
        if !gueltiger_mcp_name(srv.name.trim()) {
            return Err((StatusCode::BAD_REQUEST, "Invalid MCP server name in bundle"));
        }
    }
    for sk in &m.skills {
        if skill_slug_ableiten(&sk.name).is_none() {
            return Err((StatusCode::BAD_REQUEST, "Invalid skill name in bundle"));
        }
        skill_markdown_bauen(&sk.name, &sk.description, &sk.content)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid skill content in bundle"))?;
    }
    for rule in &m.rules {
        if !gueltiger_skill_slug(rule.name.trim()) {
            return Err((StatusCode::BAD_REQUEST, "Invalid rule name in bundle"));
        }
        if rule.content.len() > MAX_RULE_BYTES || rule.content.contains('\0') {
            return Err((StatusCode::BAD_REQUEST, "Invalid rule content in bundle"));
        }
    }
    for sec in &m.secrets {
        if !gueltiger_secret_name(sec.key.trim()) {
            return Err((StatusCode::BAD_REQUEST, "Invalid secret key name in bundle"));
        }
        if let Some(oauth) = &sec.oauth
            && (!gueltige_https_url(&oauth.authorize_url, false)
                || !gueltige_https_url(&oauth.token_url, false)
                || !gueltige_https_url(&oauth.docs_url, true))
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "Invalid OAuth URL in bundle (expected https://)",
            ));
        }
    }
    Ok(())
}

fn registry_path(konfig_dir: &Path) -> PathBuf {
    konfig_dir.join("bundles.v1.json")
}

fn rules_dir(konfig_dir: &Path) -> PathBuf {
    konfig_dir.join("rules")
}

fn load_registry(konfig_dir: &Path) -> BundleRegistry {
    let path = registry_path(konfig_dir);
    let Ok(raw) = fs::read_to_string(path) else {
        return BundleRegistry {
            version: 1,
            bundles: BTreeMap::new(),
        };
    };
    serde_json::from_str(&raw).unwrap_or_else(|_| BundleRegistry {
        version: 1,
        bundles: BTreeMap::new(),
    })
}

fn save_registry(konfig_dir: &Path, reg: &BundleRegistry) -> Result<(), &'static str> {
    dir_0700(konfig_dir)?;
    let mut text =
        serde_json::to_string_pretty(reg).map_err(|_| "Bundle registry could not be serialized")?;
    text.push('\n');
    atomar_schreiben_modus(&registry_path(konfig_dir), text.as_bytes(), 0o600)
        .map_err(|_| "Bundle registry could not be written")
}

pub(super) fn bundles_zusammenfassen(
    konfig_dir: &Path,
    env_datei: &Path,
    secrets_dir: &Path,
) -> Value {
    let reg = load_registry(konfig_dir);
    let mcp_env_pfad = secrets_dir.join("mcp.env");
    let gesetzte_secrets = parse_env_keys(&mcp_env_pfad);
    let builtins = builtin_bundles();
    let builtin_ids: BTreeSet<String> = builtins.iter().map(|b| b.id.clone()).collect();

    let mut items = Vec::new();
    let format_bundle = |m: &BundleManifest, builtin: bool, rec: Option<&InstalledBundleRecord>| {
        let missing_secrets: Vec<String> = m
            .secrets
            .iter()
            .filter(|s| !gesetzte_secrets.contains(&s.key))
            .map(|s| s.key.clone())
            .collect();
        let secrets_view: Vec<Value> = m
            .secrets
            .iter()
            .map(|s| {
                json!({
                    "key": s.key,
                    "label": s.label,
                    "hint": s.hint,
                    "set": gesetzte_secrets.contains(&s.key),
                    "oauth": s.oauth,
                })
            })
            .collect();
        json!({
            "id": m.id,
            "name": m.name,
            "description": m.description,
            "category": m.category,
            "builtin": builtin,
            "installed": rec.is_some(),
            "enabled": rec.is_some_and(|r| r.enabled),
            "mcp_count": m.mcp_servers.len(),
            "skill_count": m.skills.len(),
            "rule_count": m.rules.len(),
            "mcp_servers": m.mcp_servers.iter().map(|s| &s.name).collect::<Vec<_>>(),
            "skills": m.skills.iter().map(|s| &s.name).collect::<Vec<_>>(),
            "rules": m.rules.iter().map(|r| &r.name).collect::<Vec<_>>(),
            "secrets": secrets_view,
            "missing_secrets": missing_secrets,
        })
    };

    for m in &builtins {
        let rec = reg.bundles.get(&m.id);
        items.push(format_bundle(m, true, rec));
    }
    for (id, rec) in &reg.bundles {
        if !builtin_ids.contains(id) {
            items.push(format_bundle(&rec.manifest, false, Some(rec)));
        }
    }
    json!({
        "env_exists": env_datei.is_file(),
        "bundles": items,
    })
}

fn stage_and_apply_mcps(
    konfig_dir: &Path,
    env_datei: &Path,
    servers: &[BundleMcpTemplate],
) -> Result<Vec<String>, (StatusCode, &'static str)> {
    let mcp_forms: Vec<crate::web::konfig_ui::mcps::McpForm> = servers
        .iter()
        .map(|srv| crate::web::konfig_ui::mcps::McpForm {
            action: "upsert".to_owned(),
            name: srv.name.clone(),
            transport: srv.transport.clone(),
            command: srv.command.clone(),
            args: srv.args.clone(),
            url: srv.url.clone(),
            env: srv.env.clone(),
            headers: srv.headers.clone(),
            note: srv.note.clone(),
            enabled: Some(true),
        })
        .collect();
    if !mcp_forms.is_empty() {
        let staging_dir = env_datei.parent().unwrap_or(konfig_dir);
        dir_0700(staging_dir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let staging = staging_dir.join(format!(
            ".environment.bundle-stage-{}.json",
            std::process::id()
        ));
        if env_datei.is_file() {
            let _ = fs::copy(env_datei, &staging);
        }
        let stage_res = mcp_forms
            .iter()
            .try_for_each(|form| mcp_bearbeiten_in(&staging, form));
        let _ = fs::remove_file(&staging);
        stage_res?;
    }
    let mut installed = Vec::new();
    for form in &mcp_forms {
        mcp_bearbeiten_in(env_datei, form)?;
        installed.push(form.name.trim().to_owned());
    }
    Ok(installed)
}

pub(super) fn bundle_installieren_in(
    konfig_dir: &Path,
    env_datei: &Path,
    skills_root: &Path,
    secrets_dir: &Path,
    manifest: BundleManifest,
) -> Result<Value, (StatusCode, &'static str)> {
    validate_manifest(&manifest)?;
    let installed_servers = stage_and_apply_mcps(konfig_dir, env_datei, &manifest.mcp_servers)?;

    let mut installed_skills = Vec::new();
    if !manifest.skills.is_empty() {
        dir_0700(skills_root).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        for sk in &manifest.skills {
            let slug = skill_slug_ableiten(&sk.name)
                .ok_or((StatusCode::BAD_REQUEST, "Invalid skill name in bundle"))?;
            let md = skill_markdown_bauen(&sk.name, &sk.description, &sk.content)
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
            let sk_dir = skills_root.join(&slug);
            dir_0700(&sk_dir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            atomar_schreiben_modus(&sk_dir.join("SKILL.md"), md.as_bytes(), 0o600).map_err(
                |_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Could not write bundle skill",
                    )
                },
            )?;
            installed_skills.push(slug);
        }
    }

    let mut installed_rules = Vec::new();
    if !manifest.rules.is_empty() {
        let rdir = rules_dir(konfig_dir);
        dir_0700(&rdir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        for rule in &manifest.rules {
            let slug = rule.name.trim().to_owned();
            let path = rdir.join(format!("{slug}.md"));
            atomar_schreiben_modus(&path, rule.content.as_bytes(), 0o600).map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not write bundle rule",
                )
            })?;
            installed_rules.push(slug);
        }
    }

    let mcp_env_pfad = secrets_dir.join("mcp.env");
    let gesetzte_secrets = parse_env_keys(&mcp_env_pfad);
    let missing_secrets: Vec<String> = manifest
        .secrets
        .iter()
        .filter(|s| !gesetzte_secrets.contains(&s.key))
        .map(|s| s.key.clone())
        .collect();

    let id = manifest.id.clone();
    let mut reg = load_registry(konfig_dir);
    reg.version = 1;
    reg.bundles.insert(
        id.clone(),
        InstalledBundleRecord {
            manifest,
            enabled: true,
            installed_servers: installed_servers.clone(),
            installed_skills: installed_skills.clone(),
            installed_rules: installed_rules.clone(),
        },
    );
    save_registry(konfig_dir, &reg).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;

    Ok(json!({
        "ok": true,
        "id": id,
        "installed_servers": installed_servers,
        "installed_skills": installed_skills,
        "installed_rules": installed_rules,
        "missing_secrets": missing_secrets,
    }))
}

pub(super) fn bundle_umschalten_in(
    konfig_dir: &Path,
    env_datei: &Path,
    id: &str,
    enabled: bool,
) -> Result<(), (StatusCode, &'static str)> {
    let mut reg = load_registry(konfig_dir);
    let Some(rec) = reg.bundles.get_mut(id) else {
        return Err((StatusCode::NOT_FOUND, "Bundle is not installed"));
    };
    for srv in &rec.installed_servers {
        let form = crate::web::konfig_ui::mcps::McpForm {
            action: "toggle".to_owned(),
            name: srv.clone(),
            transport: String::new(),
            command: String::new(),
            args: Vec::new(),
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: Some(enabled),
        };
        let _ = mcp_bearbeiten_in(env_datei, &form);
    }
    let rdir = rules_dir(konfig_dir);
    if enabled {
        if !rec.manifest.rules.is_empty() {
            dir_0700(&rdir).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
            for rule in &rec.manifest.rules {
                let slug = rule.name.trim();
                if gueltiger_skill_slug(slug) {
                    let _ = atomar_schreiben_modus(
                        &rdir.join(format!("{slug}.md")),
                        rule.content.as_bytes(),
                        0o600,
                    );
                }
            }
        }
    } else {
        for slug in &rec.installed_rules {
            if gueltiger_skill_slug(slug) {
                let _ = fs::remove_file(rdir.join(format!("{slug}.md")));
            }
        }
    }
    rec.enabled = enabled;
    save_registry(konfig_dir, &reg).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

pub(super) fn bundle_deinstallieren_in(
    konfig_dir: &Path,
    env_datei: &Path,
    skills_root: &Path,
    id: &str,
) -> Result<(), (StatusCode, &'static str)> {
    let mut reg = load_registry(konfig_dir);
    let Some(rec) = reg.bundles.remove(id) else {
        return Err((StatusCode::NOT_FOUND, "Bundle is not installed"));
    };
    for srv in &rec.installed_servers {
        let form = crate::web::konfig_ui::mcps::McpForm {
            action: "delete".to_owned(),
            name: srv.clone(),
            transport: String::new(),
            command: String::new(),
            args: Vec::new(),
            url: String::new(),
            env: BTreeMap::new(),
            headers: BTreeMap::new(),
            note: String::new(),
            enabled: None,
        };
        let _ = mcp_bearbeiten_in(env_datei, &form);
    }
    for slug in &rec.installed_skills {
        if gueltiger_skill_slug(slug) {
            let sk_dir = skills_root.join(slug);
            let _ = fs::remove_file(sk_dir.join("SKILL.md"));
            let _ = fs::remove_dir(&sk_dir);
        }
    }
    let rdir = rules_dir(konfig_dir);
    for slug in &rec.installed_rules {
        if gueltiger_skill_slug(slug) {
            let _ = fs::remove_file(rdir.join(format!("{slug}.md")));
        }
    }
    save_registry(konfig_dir, &reg).map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct BundleInstallForm {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    manifest: Option<BundleManifest>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct BundleToggleForm {
    id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct BundleUninstallForm {
    id: String,
}

/// `GET /api/settings/bundles`: lists built-in and installed connector bundles with status.
pub(in crate::web) async fn bundles_lesen() -> Response {
    let res = tokio::task::spawn_blocking(|| {
        let konfig =
            crate::konfig::konfig_verzeichnis().ok_or("Configuration directory unknown")?;
        let secrets_dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .unwrap_or_else(|| konfig.clone())
            .join("secrets");
        let env_datei = aktive_env_datei(&konfig);
        Ok::<Value, &'static str>(bundles_zusammenfassen(&konfig, &env_datei, &secrets_dir))
    })
    .await;
    match res {
        Ok(Ok(val)) => Json(val).into_response(),
        Ok(Err(msg)) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// `POST /api/settings/bundles/install`: 1-click installs a built-in or custom connector bundle.
pub(in crate::web) async fn bundle_installieren(
    State(zustand): State<AppState>,
    koerper: Result<Json<BundleInstallForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/bundles/install";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input: bundle");
    };
    let manifest = match (form.id, form.manifest) {
        (Some(id), None) => {
            let Some(found) = builtin_bundles().into_iter().find(|b| b.id == id.trim()) else {
                return json_fehler(StatusCode::NOT_FOUND, "Unknown built-in bundle");
            };
            found
        }
        (None, Some(m)) => m,
        _ => {
            return json_fehler(
                StatusCode::BAD_REQUEST,
                "Provide either built-in bundle id or custom manifest",
            );
        }
    };
    let id_audit = manifest.id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Configuration directory unknown",
        ))?;
        let secrets_dir = crate::konfig::konfig_verzeichnis_fuer_geheimnisse()
            .unwrap_or_else(|| konfig.clone())
            .join("secrets");
        let env_datei = aktive_env_datei(&konfig);
        let (skills_root, _) = skill_wurzeln(&konfig);
        bundle_installieren_in(&konfig, &env_datei, &skills_root, &secrets_dir, manifest)
    })
    .await;
    match res {
        Ok(Ok(val)) => {
            audit_lokal(
                &zustand,
                "bundle_install",
                "ok",
                "bundles",
                Some(("id", &id_audit)),
            );
            Json(val).into_response()
        }
        Ok(Err((status, msg))) => {
            audit_lokal(
                &zustand,
                "bundle_install",
                "rejected",
                "bundles",
                Some(("reason", msg)),
            );
            json_fehler(status, msg)
        }
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// `POST /api/settings/bundles/toggle`: enables or disables an installed bundle.
pub(in crate::web) async fn bundle_umschalten(
    State(zustand): State<AppState>,
    koerper: Result<Json<BundleToggleForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/bundles/toggle";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let id = form.id.trim().to_owned();
    let enabled = form.enabled;
    let id_audit = id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Configuration directory unknown",
        ))?;
        let env_datei = aktive_env_datei(&konfig);
        bundle_umschalten_in(&konfig, &env_datei, &id, enabled)
    })
    .await;
    match res {
        Ok(Ok(())) => {
            audit_lokal(
                &zustand,
                "bundle_toggle",
                "ok",
                "bundles",
                Some(("id", &id_audit)),
            );
            Json(json!({ "ok": true, "id": id_audit, "enabled": enabled })).into_response()
        }
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

/// `POST /api/settings/bundles/uninstall`: removes an installed bundle's MCPs, skills, and rules.
pub(in crate::web) async fn bundle_deinstallieren(
    State(zustand): State<AppState>,
    koerper: Result<Json<BundleUninstallForm>, JsonRejection>,
) -> Response {
    const PFAD: &str = "/api/settings/bundles/uninstall";
    let Ok(Json(form)) = koerper else {
        audit_abgewiesen(&zustand, StatusCode::BAD_REQUEST, "Invalid JSON", PFAD);
        return json_fehler(StatusCode::BAD_REQUEST, "Invalid input");
    };
    let id = form.id.trim().to_owned();
    let id_audit = id.clone();
    let res = tokio::task::spawn_blocking(move || {
        let konfig = crate::konfig::konfig_verzeichnis().ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Configuration directory unknown",
        ))?;
        let env_datei = aktive_env_datei(&konfig);
        let (skills_root, _) = skill_wurzeln(&konfig);
        bundle_deinstallieren_in(&konfig, &env_datei, &skills_root, &id)
    })
    .await;
    match res {
        Ok(Ok(())) => {
            audit_lokal(
                &zustand,
                "bundle_uninstall",
                "ok",
                "bundles",
                Some(("id", &id_audit)),
            );
            Json(json!({ "ok": true, "id": id_audit })).into_response()
        }
        Ok(Err((status, msg))) => json_fehler(status, msg),
        Err(_) => json_fehler(StatusCode::INTERNAL_SERVER_ERROR, "Server error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_toggle_and_uninstall_builtin_github_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let konfig = dir.path().join("konfig");
        let env_file = konfig.join("environment.json");
        let skills_root = konfig.join("skills");
        let secrets_dir = konfig.join("secrets");

        let github = builtin_bundles()
            .into_iter()
            .find(|b| b.id == "github")
            .unwrap();
        let out =
            bundle_installieren_in(&konfig, &env_file, &skills_root, &secrets_dir, github).unwrap();
        assert_eq!(out["ok"], true);
        assert_eq!(out["missing_secrets"], json!(["GITHUB_TOKEN"]));
        assert!(skills_root.join("github-pr-review/SKILL.md").is_file());
        assert!(konfig.join("rules/github-safety.md").is_file());
        assert!(env_file.is_file());

        for b in builtin_bundles() {
            assert!(
                b.description.contains("local host processes"),
                "bundle {} missing host process note",
                b.id
            );
            for srv in &b.mcp_servers {
                if srv.command == "npx" {
                    assert!(
                        srv.args.iter().any(|a| a.starts_with('@')
                            && a.rsplit_once('@')
                                .is_some_and(|(p, v)| !p.is_empty() && !v.is_empty())),
                        "npx server {} must pin explicit version: {:?}",
                        srv.name,
                        srv.args
                    );
                }
            }
        }

        bundle_umschalten_in(&konfig, &env_file, "github", false).unwrap();
        // Disabling removes active rule file; re-enabling restores it.
        assert!(!konfig.join("rules/github-safety.md").exists());
        let summary = bundles_zusammenfassen(&konfig, &env_file, &secrets_dir);
        let gh = summary["bundles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == "github")
            .unwrap();
        assert_eq!(gh["installed"], true);
        assert_eq!(gh["enabled"], false);

        bundle_umschalten_in(&konfig, &env_file, "github", true).unwrap();
        assert!(konfig.join("rules/github-safety.md").is_file());

        bundle_deinstallieren_in(&konfig, &env_file, &skills_root, "github").unwrap();
        assert!(!skills_root.join("github-pr-review/SKILL.md").exists());
        assert!(!konfig.join("rules/github-safety.md").exists());
    }

    #[test]
    fn rejects_plaintext_secret_in_custom_bundle_mcp_env_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let konfig = dir.path().join("konfig");
        let env_file = konfig.join("environment.json");
        let bad = BundleManifest {
            version: 1,
            id: "bad-bundle".to_owned(),
            name: "Bad Bundle".to_owned(),
            description: "Contains valid first server and plaintext secret in second".to_owned(),
            category: "custom".to_owned(),
            mcp_servers: vec![
                BundleMcpTemplate {
                    name: "good-srv".to_owned(),
                    transport: "stdio".to_owned(),
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "pkg-a".to_owned()],
                    url: String::new(),
                    env: BTreeMap::new(),
                    headers: BTreeMap::new(),
                    note: String::new(),
                },
                BundleMcpTemplate {
                    name: "bad-srv".to_owned(),
                    transport: "stdio".to_owned(),
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "pkg-b".to_owned()],
                    url: String::new(),
                    env: BTreeMap::from([("TOKEN".to_owned(), "ghp_plaintext_secret".to_owned())]),
                    headers: BTreeMap::new(),
                    note: String::new(),
                },
            ],
            skills: vec![],
            rules: vec![],
            secrets: vec![],
        };
        let res = bundle_installieren_in(
            &konfig,
            &env_file,
            &konfig.join("skills"),
            &konfig.join("secrets"),
            bad,
        );
        assert!(res.is_err());
        // First server must NOT have been partially committed.
        assert!(!env_file.exists());
    }

    #[test]
    fn rejects_non_https_oauth_urls_in_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let konfig = dir.path().join("konfig");
        let bad = BundleManifest {
            version: 1,
            id: "bad-oauth".to_owned(),
            name: "Bad OAuth".to_owned(),
            description: "Invalid OAuth scheme".to_owned(),
            category: "custom".to_owned(),
            mcp_servers: vec![],
            skills: vec![],
            rules: vec![],
            secrets: vec![BundleSecretTemplate {
                key: "DEMO_TOKEN".to_owned(),
                label: "Demo".to_owned(),
                hint: String::new(),
                oauth: Some(BundleOAuthTemplate {
                    authorize_url: "javascript:alert(1)".to_owned(),
                    token_url: "https://example.com/token".to_owned(),
                    scopes: vec![],
                    docs_url: String::new(),
                }),
            }],
        };
        let res = bundle_installieren_in(
            &konfig,
            &konfig.join("environment.json"),
            &konfig.join("skills"),
            &konfig.join("secrets"),
            bad,
        );
        assert!(res.is_err());
    }
}
