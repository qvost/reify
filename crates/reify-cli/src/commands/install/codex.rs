//! Codex uses the same HTTP transport in user and trusted project TOML files.
use crate::{CliError, args::InstallArgs, failure};
use std::path::Path;
use toml_edit::{DocumentMut, InlineTable, Item, Table, value};

const BEARER_ENV: &str = "REIFY_GATEWAY_TOKEN";

fn entry(endpoint: &str, mount: Option<&str>, bearer: bool) -> Table {
    let mut server = Table::new();
    server.insert("url", value(endpoint));
    if bearer {
        server.insert("bearer_token_env_var", value(BEARER_ENV));
    }
    if let Some(mount) = mount {
        let mut headers = InlineTable::new();
        headers.insert("Reify-Mount", mount.into());
        server.insert("http_headers", value(headers));
    }
    server
}

pub(crate) fn snippet(endpoint: &str, mount: Option<&str>, bearer: bool) -> String {
    format!("[mcp_servers.reify]\n{}", entry(endpoint, mount, bearer))
}

pub(super) fn edit(
    path: &Path,
    original: &[u8],
    endpoint: &str,
    options: &InstallArgs,
) -> Result<Option<Vec<u8>>, CliError> {
    // Parser diagnostics may include whole source lines containing secrets.
    let invalid = || failure(format!("{}: invalid TOML", path.display()));
    let mut document = std::str::from_utf8(original)
        .map_err(|_| invalid())?
        .parse::<DocumentMut>()
        .map_err(|_| invalid())?;
    let servers = document
        .entry("mcp_servers")
        .or_insert_with(|| {
            let mut table = Table::new();
            table.set_implicit(true);
            Item::Table(table)
        })
        .as_table_like_mut()
        .ok_or_else(|| {
            failure(format!(
                "{}: expected mcp_servers to be a table",
                path.display()
            ))
        })?;
    let conflict = || {
        failure(format!(
            "{}: existing mcp_servers.reify has a different endpoint or transport. Review the entry before retrying.",
            path.display()
        ))
    };
    let mount = options.mount_token.as_deref();
    let bearer = options.bearer_token.is_some();
    if let Some(existing) = servers.get_mut("reify") {
        let server = existing.as_table_like_mut().ok_or_else(conflict)?;
        if server.get("url").and_then(Item::as_str) != Some(endpoint)
            || server.contains_key("command")
        {
            return Err(conflict());
        }
        // Keep user settings such as tool approvals. Refuse to modify or
        // remove a transport with custom authentication.
        let current_bearer = server.get("bearer_token_env_var");
        if current_bearer.is_some_and(|item| item.as_str() != Some(BEARER_ENV))
            || server.contains_key("env_http_headers")
            || server.contains_key("http_headers_helper")
            || server.contains_key("bearer_token")
        {
            return Err(conflict());
        }
        let current_mount = match server.get("http_headers") {
            None => None,
            Some(headers) => Some(
                headers
                    .as_table_like()
                    .filter(|table| table.len() == 1)
                    .and_then(|table| table.get("Reify-Mount"))
                    .and_then(Item::as_str)
                    .ok_or_else(conflict)?,
            ),
        };
        if options.uninstall {
            servers.remove("reify");
        } else {
            if current_bearer.is_some() == bearer && current_mount == mount {
                return Ok(None);
            }
            let mut desired = entry(endpoint, mount, bearer);
            for key in ["bearer_token_env_var", "http_headers"] {
                if let Some(item) = desired.remove(key) {
                    server.insert(key, item);
                } else {
                    server.remove(key);
                }
            }
        }
    } else if options.uninstall {
        return Ok(None);
    } else {
        servers.insert("reify", Item::Table(entry(endpoint, mount, bearer)));
    }
    Ok(Some(document.to_string().into_bytes()))
}
