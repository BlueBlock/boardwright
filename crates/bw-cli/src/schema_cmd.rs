//! Machine-readable JSON Schema generator (`BP-042` / `IDEA-019`):
//! `boardwright schema <config|plugin|theme|features>`

use anyhow::{Result, bail};
use bw_core::features::{CORE_FORUM_CAPABILITIES, FEATURE_CATALOG, FEATURE_PACKS};
use serde_json::{Value, json};

pub fn cmd_schema(target: &str) -> Result<()> {
    let doc = build_schema(target)?;
    println!("{}", serde_json::to_string_pretty(&doc)?);
    Ok(())
}

pub fn build_schema(target: &str) -> Result<Value> {
    match target.trim().to_ascii_lowercase().as_str() {
        "config" => Ok(config_schema()),
        "plugin" => Ok(plugin_manifest_schema()),
        "theme" => Ok(theme_manifest_schema()),
        "features" => Ok(features_catalog_schema()),
        other => bail!(
            "unknown schema target '{other}' (expected 'config', 'plugin', 'theme', or 'features')"
        ),
    }
}

fn config_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://boardwright.org/schemas/boardwright.config.schema.json",
        "title": "Boardwright Configuration (boardwright.toml)",
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "server": {
                "type": "object",
                "properties": {
                    "bind": { "type": "string", "default": "127.0.0.1:8080", "description": "TCP socket bind address (ip:port)" },
                    "shutdown_grace_seconds": { "type": "integer", "minimum": 1, "default": 30 },
                    "max_request_body_bytes": { "type": "integer", "minimum": 65536, "default": 16777216 }
                }
            },
            "site": {
                "type": "object",
                "properties": {
                    "public_url": { "type": "string", "format": "uri", "default": "http://127.0.0.1:8080" },
                    "base_path": { "type": "string", "default": "/", "description": "Subpath mount prefix (e.g. '/' or '/forum')" },
                    "legacy_base_paths": { "type": "array", "items": { "type": "string" }, "default": [] }
                }
            },
            "database": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "PostgreSQL connection URL (or set DATABASE_URL)" },
                    "max_connections": { "type": "integer", "minimum": 1, "default": 20 }
                }
            },
            "storage": {
                "type": "object",
                "properties": {
                    "data_dir": { "type": "string", "default": "./data" },
                    "static_cdn_url": { "type": "string", "default": "" },
                    "media_cdn_url": { "type": "string", "default": "" },
                    "x_accel_prefix": { "type": "string", "default": "" },
                    "s3": {
                        "type": ["object", "null"],
                        "properties": {
                            "bucket": { "type": "string" },
                            "region": { "type": "string" },
                            "endpoint": { "type": "string" },
                            "access_key_id": { "type": "string" },
                            "secret_access_key": { "type": "string" },
                            "presign_ttl_seconds": { "type": "integer", "minimum": 30 }
                        }
                    }
                }
            },
            "network": {
                "type": "object",
                "properties": {
                    "trusted_proxies": { "type": "array", "items": { "type": "string" }, "default": ["127.0.0.1/32", "::1/128"] },
                    "client_ip_header": { "type": "string", "enum": ["peer", "x-forwarded-for", "cf-connecting-ip", "true-client-ip"], "default": "peer" }
                }
            },
            "security": {
                "type": "object",
                "properties": {
                    "totp_encryption_key": { "type": "string", "description": "32-byte base64/hex key" },
                    "totp_previous_keys": { "type": "array", "items": { "type": "string" }, "default": [] },
                    "webhook_encryption_key": { "type": "string", "description": "32-byte base64/hex key" },
                    "webhook_previous_keys": { "type": "array", "items": { "type": "string" }, "default": [] },
                    "secret_cipher": { "type": "string", "enum": ["cascade_v2", "xchacha20_v1"], "default": "cascade_v2" },
                    "max_concurrent_hashes": { "type": "integer", "minimum": 1, "default": 4 },
                    "argon2_memory_kib": { "type": "integer", "minimum": 8192, "default": 19456 },
                    "argon2_iterations": { "type": "integer", "minimum": 1, "default": 2 },
                    "argon2_parallelism": { "type": "integer", "minimum": 1, "default": 1 },
                    "register_min_submit_seconds": { "type": "integer", "minimum": 0, "default": 3 }
                }
            },
            "theme": {
                "type": "object",
                "properties": {
                    "themes_dir": { "type": "string", "default": "./themes" }
                }
            },
            "plugins": {
                "type": "object",
                "properties": {
                    "plugins_dir": { "type": "string", "default": "./plugins" },
                    "allow_unsigned_local": { "type": "boolean", "default": false },
                    "signature_policy": { "type": "string", "enum": ["any_pqc", "require_dual_pqc"], "default": "any_pqc" }
                }
            },
            "search": {
                "type": "object",
                "properties": {
                    "backend": { "type": "string", "enum": ["postgres", "meilisearch"], "default": "postgres" },
                    "meilisearch_url": { "type": "string", "default": "" },
                    "meilisearch_api_key": { "type": "string", "default": "" },
                    "meilisearch_index": { "type": "string", "default": "boardwright_posts" }
                }
            },
            "smtp": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "default": false },
                    "host": { "type": "string" },
                    "port": { "type": "integer", "default": 587 },
                    "username": { "type": "string" },
                    "password": { "type": "string" },
                    "from_address": { "type": "string" },
                    "allow_insecure_plaintext": { "type": "boolean", "default": false }
                }
            },
            "metrics": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean", "default": false },
                    "bind": { "type": "string", "default": "127.0.0.1:9090" }
                }
            }
        }
    })
}

fn plugin_manifest_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://boardwright.org/schemas/plugin.toml.schema.json",
        "title": "Boardwright WASM Plugin Manifest (plugin.toml)",
        "type": "object",
        "required": ["id", "name", "version", "api_compat"],
        "additionalProperties": false,
        "properties": {
            "id": { "type": "string", "pattern": "^[a-z0-9_]{1,48}$" },
            "name": { "type": "string", "minLength": 1 },
            "version": { "type": "string", "minLength": 1 },
            "author": { "type": "string", "default": "" },
            "description": { "type": "string", "default": "" },
            "api_compat": { "type": "string", "const": "1" },
            "capabilities": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": [
                        "ui.slots",
                        "guard.post",
                        "guard.register",
                        "content.post_render",
                        "events.subscribe",
                        "kv.store",
                        "http.outbound",
                        "frontend.js"
                    ]
                },
                "default": []
            },
            "http_allowlist": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Explicit hostnames allowed for outbound HTTP when http.outbound is approved",
                "default": []
            },
            "permissions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["key"],
                    "properties": {
                        "key": { "type": "string" },
                        "scope": { "type": "string", "enum": ["board", "global"], "default": "board" },
                        "description": { "type": "string", "default": "" },
                        "default_groups": { "type": "array", "items": { "type": "string" }, "default": [] }
                    }
                },
                "default": []
            },
            "settings_schema": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["key"],
                    "properties": {
                        "key": { "type": "string" },
                        "type": { "type": "string", "enum": ["string", "bool", "int", "text"], "default": "string" },
                        "default": {},
                        "label": { "type": "string", "default": "" }
                    }
                },
                "default": []
            }
        }
    })
}

fn theme_manifest_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://boardwright.org/schemas/theme.toml.schema.json",
        "title": "Boardwright Theme Manifest (theme.toml)",
        "type": "object",
        "required": ["id", "name", "version", "engine_compat", "color_schemes", "default_color_scheme"],
        "additionalProperties": false,
        "properties": {
            "id": { "type": "string", "pattern": "^[a-z0-9][a-z0-9_-]{0,47}$" },
            "name": { "type": "string", "minLength": 1 },
            "version": { "type": "string", "minLength": 1 },
            "author": { "type": "string", "default": "" },
            "description": { "type": "string", "default": "" },
            "extends": { "type": ["string", "null"], "description": "Parent theme ID (e.g. 'default')" },
            "engine_compat": { "type": "string", "const": "1" },
            "color_schemes": {
                "type": "array",
                "minItems": 1,
                "items": { "type": "string" }
            },
            "default_color_scheme": { "type": "string" },
            "assets": {
                "type": "object",
                "properties": {
                    "stylesheets": { "type": "array", "items": { "type": "string" }, "default": [] },
                    "scripts": { "type": "array", "items": { "type": "string" }, "default": [] }
                }
            },
            "overrides": {
                "type": "object",
                "properties": {
                    "smileys_dir": { "type": ["string", "null"] }
                }
            }
        }
    })
}

fn features_catalog_schema() -> Value {
    let core: Vec<Value> = CORE_FORUM_CAPABILITIES
        .iter()
        .map(|(name, desc)| json!({ "name": name, "description": desc }))
        .collect();
    let packs: Vec<Value> = FEATURE_PACKS
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "tagline": p.tagline,
                "description": p.description,
                "included_features": p.included_features,
                "optional_features": p.optional_features,
            })
        })
        .collect();
    let features: Vec<Value> = FEATURE_CATALOG
        .iter()
        .map(|f| {
            json!({
                "id": f.id,
                "label": f.label,
                "description": f.description,
                "category": f.category,
                "category_label": f.category.label(),
                "default_enabled": f.default_enabled,
                "outbound_network": f.outbound_network,
            })
        })
        .collect();

    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://boardwright.org/schemas/features.catalog.json",
        "title": "Boardwright Feature Packs & Individual Features Catalog",
        "core_capabilities": core,
        "packs": packs,
        "features": features,
    })
}
