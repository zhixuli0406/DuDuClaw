//! One optional Claude Code discovery probe before the four evidence messages.
//! Reject the newer dialect explicitly. Do not grant capabilities or save client metadata.
use serde::Deserialize;
use serde_json::{json, Value};
use std::io;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    jsonrpc: String,
    method: String,
    id: String,
    params: Params,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    #[serde(rename = "_meta")]
    meta: Metadata,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    #[serde(rename = "io.modelcontextprotocol/protocolVersion")]
    version: String,
    #[serde(rename = "io.modelcontextprotocol/clientInfo")]
    info: serde_json::Map<String, Value>,
    #[serde(rename = "io.modelcontextprotocol/clientCapabilities")]
    capabilities: serde_json::Map<String, Value>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unexpected MCP discovery")
}

pub(super) fn unsupported(line: &str) -> io::Result<Option<Value>> {
    let object: Value = serde_json::from_str(line).map_err(|_| invalid())?;
    if object["method"] != "server/discover" {
        return Ok(None);
    }
    if line.len() > 8192 {
        return Err(invalid());
    }
    let p: Probe = serde_json::from_str(line).map_err(|_| invalid())?;
    let meta = p.params.meta;
    if p.jsonrpc != "2.0"
        || p.method != "server/discover"
        || p.id != "server-discover-probe-1"
        || meta.version != "2026-07-28"
        || meta.info.is_empty()
        || meta.capabilities.is_empty()
    {
        return Err(invalid());
    }
    Ok(Some(json!({"jsonrpc":"2.0", "id":p.id,
        "error":{"code":-32601,"message":"Method not found"}})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn discovery() -> Value {
        json!({"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover",
            "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientInfo":{"name":"not echoed"},
                "io.modelcontextprotocol/clientCapabilities":{"roots":{}}}}})
    }

    #[test]
    fn return_only_method_not_found_and_id() {
        let result = unsupported(&discovery().to_string()).unwrap().unwrap();
        assert_eq!(
            result,
            json!({"jsonrpc":"2.0","id":"server-discover-probe-1",
            "error":{"code":-32601,"message":"Method not found"}})
        );
    }

    #[test]
    fn normal_initialization_is_left_for_the_existing_parser() {
        assert!(unsupported(r#"{"method":"initialize"}"#).unwrap().is_none());
        assert!(unsupported(r#"{"method":"tools/call"}"#).unwrap().is_none());
    }

    #[test]
    fn reject_invalid_probe_without_returning_client_metadata() {
        for field in ["jsonrpc", "id", "params", "extra"] {
            let mut value = discovery();
            value[field] = json!(false);
            assert!(unsupported(&value.to_string()).is_err());
        }
        let mut value = discovery();
        value["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
        assert!(unsupported(&value.to_string()).is_err());
        let dup = discovery()
            .to_string()
            .replacen('{', r#"{"id":"extra","#, 1);
        assert!(unsupported(&dup).is_err());
        let mut value = discovery();
        value["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"] =
            json!("z".repeat(8192));
        assert!(unsupported(&value.to_string()).is_err());
    }
}
