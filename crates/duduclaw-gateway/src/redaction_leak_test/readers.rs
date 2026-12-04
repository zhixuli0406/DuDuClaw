//! Gateway-only read adapters. No CLI registration, ambient home or tool audit
//! containing arguments. The RPC writes the fixed-schema operation audit.
use super::*;
use duduclaw_db::{Filter, FilterOp, SelectRequest};

pub(super) async fn read(home: &Path, agent: &str, tool: &str, args: &Value) -> Result<Value> {
    let payload = match tool {
        "db_select" | "db_query" => read_database(home, agent, tool, args).await?,
        "csv_read" | "xlsx_read" => read_table(home, args, tool == "xlsx_read")?,
        _ => return Err(failure()),
    };
    Ok(json!({"content": [{"type": "text", "text": payload.to_string()}]}))
}

fn text<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("").trim()
}
fn number(args: &Value, key: &str) -> Option<usize> {
    let value = args.get(key)?;
    value.as_u64().and_then(|n| usize::try_from(n).ok())
        .or_else(|| value.as_str()?.trim().parse().ok())
}
fn array(args: &Value, key: &str) -> Result<Vec<Value>> {
    let value = args.get(key).cloned().unwrap_or(Value::Null);
    let value = match value {
        Value::String(raw) => serde_json::from_str(&raw).map_err(|_| failure())?,
        other => other,
    };
    match value { Value::Null => Ok(vec![]), Value::Array(items) => Ok(items), _ => Err(failure()) }
}

async fn read_database(home: &Path, agent: &str, tool: &str, args: &Value) -> Result<Value> {
    let agent: duduclaw_core::types::AgentConfig = toml::from_str(
        &read_private_source(&home.join("agents").join(agent).join("agent.toml"))?).map_err(|_| failure())?;
    let name = text(args, "source");
    if name.is_empty() || !agent.capabilities.db_sources.iter().any(|grant| grant.trim().eq_ignore_ascii_case(name)) {
        return Err(failure());
    }
    let loaded = duduclaw_db::load_db_sources(home).await;
    let entry = loaded.get(name).ok_or_else(failure)?;
    if tool == "db_query" && (!entry.allows_all_tables() || text(args, "sql").is_empty()) {
        return Err(failure());
    }
    let request = if tool == "db_select" {
        let table = text(args, "table");
        if table.is_empty() { return Err(failure()); }
        let columns = array(args, "columns")?.iter().map(|v|
            v.as_str().map(|s| s.trim().to_owned()).ok_or_else(failure)).collect::<Result<Vec<_>>>()?;
        let filter = array(args, "filter")?.iter().map(|v| {
            let column = text(v, "column");
            if column.is_empty() { return Err(failure()); }
            let op = match text(v, "op") { "" => "=", op => op };
            Ok(Filter { column: column.into(), op: FilterOp::parse(op).ok_or_else(failure)?,
                value: v.get("value").cloned().unwrap_or(Value::Null) })
        }).collect::<Result<Vec<_>>>()?;
        Some(SelectRequest { table: table.into(), columns, filter,
            order_by: args.get("order_by").and_then(Value::as_str).map(str::trim)
                .filter(|s| !s.is_empty()).map(str::to_owned), limit: number(args, "limit") })
    } else { None };
    // The connector enforces read-only transactions, table grants and caps.
    let source = duduclaw_db::open_source(entry, home).await.map_err(|_| failure())?;
    let result = match request {
        Some(request) => source.select(&request).await,
        None => source.query(text(args, "sql"), number(args, "limit")).await,
    };
    source.close().await;
    let output = result.map_err(|_| failure())?;
    Ok(json!({"rows": output.rows, "row_count": output.row_count, "truncated": output.truncated}))
}

fn read_table(home: &Path, args: &Value, spreadsheet: bool) -> Result<Value> {
    use duduclaw_parse_worker::worker::{TableCell, TableFormat, TableOptions};
    let path = Path::new(text(args, "path"));
    if !path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir) {
        return Err(failure());
    }
    let path = path.canonicalize().map_err(|_| failure())?;
    let config: toml::Value = toml::from_str(&read_private_source(&home.join("config.toml"))?).map_err(|_| failure())?;
    let roots = config.get("files").and_then(|v| v.get("allowed_roots"))
        .and_then(toml::Value::as_array).ok_or_else(failure)?;
    // Live-home paths were already refused by the executor. External file
    // reads still need a deployed, absolute allowlisted root.
    if !roots.iter().filter_map(toml::Value::as_str).map(str::trim).map(Path::new)
        .filter(|p| p.is_absolute()).filter_map(|p| p.canonicalize().ok()).any(|root| path.starts_with(root)) {
        return Err(failure());
    }
    let max_bytes = if spreadsheet { 32 * 1024 * 1024 } else { 64 * 1024 * 1024 };
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = open.open(&path).map_err(|_| failure())?;
    let meta = file.metadata().map_err(|_| failure())?;
    if !meta.is_file() || meta.len() > max_bytes { return Err(failure()); }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 { return Err(failure()); }
    }
    let delimiter = match text(args, "delimiter") {
        "" => b',', "\\t" | "\t" | "tab" | "TAB" => b'\t',
        value if value.len() == 1 && value.is_ascii() => value.as_bytes()[0],
        _ => return Err(failure()),
    };
    let sheet = match text(args, "sheet") {
        "" => None,
        value if spreadsheet => Some(duduclaw_parse_worker::bounded::Text::new(value.to_owned()).map_err(|_| failure())?),
        _ => None,
    };
    let output = duduclaw_parse_worker::adapters::read_table_file(&mut file, TableOptions {
        format: if spreadsheet { TableFormat::Spreadsheet } else { TableFormat::Csv }, delimiter,
        has_header: spreadsheet || args.get("has_header").and_then(Value::as_bool).unwrap_or(true),
        offset: u32::try_from(number(args, "offset").unwrap_or(0)).map_err(|_| failure())?,
        limit: number(args, "limit").unwrap_or(200).clamp(1, 2000) as u16, sheet,
    }).map_err(|_| failure())?;
    let columns: Vec<&str> = output.columns.as_slice().iter().map(|s| s.as_str()).collect();
    let rows: Vec<Value> = output.rows.as_slice().iter().map(|row| {
        let mut cells = row.as_slice().iter().map(|cell| match cell {
            TableCell::Null => Value::Null, TableCell::Bool(v) => json!(v),
            TableCell::Number(v) => json!(v), TableCell::String(v) => json!(v.as_str()),
        });
        let mut object = serde_json::Map::new();
        for column in &columns {
            object.insert((*column).to_owned(), cells.next().unwrap_or_else(|| if spreadsheet { Value::Null } else { json!("") }));
        }
        for (index, cell) in cells.enumerate() { object.insert(format!("c{}", columns.len() + index + 1), cell); }
        Value::Object(object)
    }).collect();
    let mut payload = json!({"path": path.to_string_lossy(), "table": path.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
        "columns": columns, "row_count": rows.len(), "rows": rows, "truncated": output.truncated});
    if spreadsheet {
        payload["sheet"] = json!(output.sheet.as_ref().map(|s| s.as_str()));
        payload["sheets"] = json!(output.sheets.as_slice());
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn redaction_leak_reader_preserves_database_grants_and_read_only_policy() {
        let (home, _data, _) = super::super::test_fixture();
        let args = json!({"source":"test", "table":"customers", "columns":["email"],
            "filter":[{"column":"email", "op":"=", "value":"fixture@example.invalid"}], "limit":1});
        let result = read_database(home.path(), "hr-a", "db_select", &args).await.unwrap();
        assert_eq!(result["row_count"], 1);
        assert!(read_database(home.path(), "hr-a", "db_query", &json!({"source":"test", "sql":"DELETE FROM customers"})).await.is_err());
        let config_path = home.path().join("config.toml");
        let config = std::fs::read_to_string(&config_path).unwrap().replace("allowed_tables = [\"*\"]", "allowed_tables = [\"customers\"]");
        std::fs::write(&config_path, config).unwrap();
        assert!(read_database(home.path(), "hr-a", "db_query", &json!({"source":"test", "sql":"SELECT * FROM customers"})).await.is_err());
        let mut forbidden = args.clone(); forbidden["table"] = json!("private_table");
        assert!(read_database(home.path(), "hr-a", "db_select", &forbidden).await.is_err());
        let agent_path = home.path().join("agents/hr-a/agent.toml");
        let agent = std::fs::read_to_string(&agent_path).unwrap().replace("db_sources = [\"test\"]", "db_sources = []");
        std::fs::write(agent_path, agent).unwrap();
        assert!(read_database(home.path(), "hr-a", "db_select", &args).await.is_err());
    }

    #[test]
    fn redaction_leak_reader_refuses_files_outside_declared_roots() {
        let (home, _data, _) = super::super::test_fixture();
        let outside = tempfile::NamedTempFile::new().unwrap();
        assert!(read_table(home.path(), &json!({"path":outside.path()}), false).is_err());
        assert!(read_table(home.path(), &json!({"path":"relative.csv"}), false).is_err());
    }
}
