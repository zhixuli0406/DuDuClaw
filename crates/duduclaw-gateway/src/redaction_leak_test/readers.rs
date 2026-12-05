//! Gateway-only read adapters. No CLI registration, ambient home or tool audit
//! containing arguments. The RPC writes the fixed-schema operation audit.
use super::*;
use duduclaw_db::{Filter, FilterOp, SelectRequest};

pub(super) async fn read(home: &Path, config: &TrialConfig, tool: &str, args: &Value) -> Result<Value> {
    let payload = match tool {
        "db_select" | "db_query" => read_database(home, config, tool, args).await?,
        "csv_read" | "xlsx_read" => read_table(home, &config.config, args, tool == "xlsx_read")?,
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

async fn read_database(home: &Path, config: &TrialConfig, tool: &str, args: &Value) -> Result<Value> {
    let agent = &config.agent;
    let name = text(args, "source");
    if name.is_empty() || !agent.capabilities.db_sources.iter().any(|grant| grant.trim().eq_ignore_ascii_case(name)) {
        return Err(failure());
    }
    let loaded = duduclaw_db::parse_db_sources(&config.config);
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
    if entry.driver != duduclaw_db::Driver::Sqlite { return Err(failure()); }
    let url = config.config.get("db_sources").and_then(|v| v.get(name))
        .and_then(|v| v.get("url")).and_then(toml::Value::as_str).ok_or_else(failure)?;
    if url.contains('?') || url.starts_with("file:") { return Err(failure()); }
    let path = Path::new(url.strip_prefix("sqlite://").or_else(|| url.strip_prefix("sqlite:")).unwrap_or(url));
    let mut file = open_data_file(home, &config.config, path, false, 64 * 1024 * 1024)?;
    // SQLite consumes this verified descriptor's bytes, never reopens a name.
    // Sidecars and WAL mode require a live SQLite VFS; diagnostics refuse them.
    refuse_sqlite_sidecars(&file.path)?;
    let mut bytes = Vec::new();
    (&mut file.file).take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes).map_err(|_| failure())?;
    file.verify()?;
    refuse_sqlite_sidecars(&file.path)?;
    if bytes.len() > 64 * 1024 * 1024 || bytes.len() < 100
        || !bytes.starts_with(b"SQLite format 3\0") || bytes[18] != 1 || bytes[19] != 1 {
        return Err(failure());
    }
    let cfg = duduclaw_db::DbSourceConfig::new(&entry.name, duduclaw_db::Driver::Sqlite,
        "", entry.allowed_tables.clone()).with_max_rows(entry.max_rows).with_timeout_ms(entry.timeout_ms);
    let source = duduclaw_db::DbSource::from_sqlite_snapshot(cfg, bytes).map_err(|_| failure())?;
    let result = match request {
        Some(request) => source.select(&request).await,
        None => source.query(text(args, "sql"), number(args, "limit")).await,
    };
    source.close().await;
    let output = result.map_err(|_| failure())?;
    Ok(json!({"rows": output.rows, "row_count": output.row_count, "truncated": output.truncated}))
}

fn read_table(home: &Path, config: &toml::Table, args: &Value, spreadsheet: bool) -> Result<Value> {
    use duduclaw_parse_worker::worker::{TableCell, TableFormat, TableOptions};
    let path = Path::new(text(args, "path"));
    let max_bytes = if spreadsheet { 32 * 1024 * 1024 } else { 64 * 1024 * 1024 };
    let mut file = open_data_file(home, config, path, true, max_bytes)?;
    let path = file.path.clone();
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
    let output = duduclaw_parse_worker::adapters::read_table_file(&mut file.file, TableOptions {
        format: if spreadsheet { TableFormat::Spreadsheet } else { TableFormat::Csv }, delimiter,
        has_header: spreadsheet || args.get("has_header").and_then(Value::as_bool).unwrap_or(true),
        offset: u32::try_from(number(args, "offset").unwrap_or(0)).map_err(|_| failure())?,
        limit: number(args, "limit").unwrap_or(200).clamp(1, 2000) as u16, sheet,
    }).map_err(|_| failure())?;
    file.verify()?;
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

fn refuse_sqlite_sidecars(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        match std::fs::symlink_metadata(std::path::PathBuf::from(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
            _ => return Err(failure()),
        }
    }
    Ok(())
}

pub(super) fn validate_roots(home: &Path, config: &toml::Table) -> Result<Vec<std::path::PathBuf>> {
    let home = home.canonicalize().map_err(|_| failure())?;
    let Some(roots) = config.get("files").and_then(|v| v.get("allowed_roots")) else { return Ok(vec![]); };
    roots.as_array().ok_or_else(failure)?.iter().map(|root| {
        let path = Path::new(root.as_str().ok_or_else(failure)?.trim());
        if !path.is_absolute() { return Err(failure()); }
        let root = path.canonicalize().map_err(|_| failure())?;
        if !root.is_dir() || home.starts_with(&root) || root.starts_with(&home) { return Err(failure()); }
        Ok(root)
    }).collect()
}

pub(super) struct VerifiedFile {
    file: std::fs::File,
    path: std::path::PathBuf,
    metadata: std::fs::Metadata,
    home: std::path::PathBuf,
    roots: Vec<std::path::PathBuf>,
    require_root: bool,
}

impl VerifiedFile {
    fn verify(&self) -> Result<()> {
        let actual = opened_path(&self.file)?;
        let opened = self.file.metadata().map_err(|_| failure())?;
        let named = std::fs::symlink_metadata(&self.path).map_err(|_| failure())?;
        if actual != self.path || actual.starts_with(&self.home)
            || (self.require_root && !self.roots.iter().any(|root| actual.starts_with(root)))
            || !same_file(&opened, &self.metadata) || !same_file(&opened, &named)
            || opened.len() != self.metadata.len()
            || opened.modified().map_err(|_| failure())? != self.metadata.modified().map_err(|_| failure())? {
            return Err(failure());
        }
        Ok(())
    }
}

#[cfg(unix)]
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.is_file() && b.is_file() && a.nlink() == 1 && b.nlink() == 1 && a.dev() == b.dev() && a.ino() == b.ino()
}
#[cfg(not(unix))]
fn same_file(_: &std::fs::Metadata, _: &std::fs::Metadata) -> bool { false }

#[cfg(target_os = "linux")]
fn opened_path(file: &std::fs::File) -> Result<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|_| failure())
}
#[cfg(target_os = "macos")]
fn opened_path(file: &std::fs::File) -> Result<std::path::PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes to this live buffer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) } < 0 { return Err(failure()); }
    let end = buffer.iter().position(|byte| *byte == 0).ok_or_else(failure)?;
    Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..end])))
}
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn opened_path(_: &std::fs::File) -> Result<std::path::PathBuf> { Err(failure()) }

pub(super) fn open_data_file(home: &Path, config: &toml::Table, path: &Path,
    require_root: bool, max_bytes: u64) -> Result<VerifiedFile> {
    open_data_file_with(home, config, path, require_root, max_bytes, || {})
}

fn open_data_file_with(home: &Path, config: &toml::Table, path: &Path,
    require_root: bool, max_bytes: u64, before_open: impl FnOnce()) -> Result<VerifiedFile> {
    let roots = validate_roots(home, config)?;
    let home = home.canonicalize().map_err(|_| failure())?;
    if !path.is_absolute() || path.components().any(|c| c == std::path::Component::ParentDir) { return Err(failure()); }
    let path = path.canonicalize().map_err(|_| failure())?;
    let metadata = std::fs::symlink_metadata(&path).map_err(|_| failure())?;
    if path.starts_with(&home) || !metadata.is_file() || metadata.len() > max_bytes
        || (require_root && !roots.iter().any(|root| path.starts_with(root))) { return Err(failure()); }
    before_open();
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    { use std::os::unix::fs::OpenOptionsExt; options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK); }
    let file = options.open(&path).map_err(|_| failure())?;
    let verified = VerifiedFile { file, path, metadata, home, roots, require_root };
    verified.verify()?;
    Ok(verified)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn redaction_leak_reader_preserves_database_grants_and_read_only_policy() {
        let (home, _data, _) = super::super::test_fixture();
        let args = json!({"source":"test", "table":"customers", "columns":["email"],
            "filter":[{"column":"email", "op":"=", "value":"fixture@example.invalid"}], "limit":1});
        let result = read_database(home.path(), &prepare_config(home.path(), "hr-a").unwrap(), "db_select", &args).await.unwrap();
        assert_eq!(result["row_count"], 1);
        assert!(read_database(home.path(), &prepare_config(home.path(), "hr-a").unwrap(), "db_query", &json!({"source":"test", "sql":"DELETE FROM customers"})).await.is_err());
        let config_path = home.path().join("config.toml");
        let config = std::fs::read_to_string(&config_path).unwrap().replace("allowed_tables = [\"*\"]", "allowed_tables = [\"customers\"]");
        std::fs::write(&config_path, config).unwrap();
        assert!(read_database(home.path(), &prepare_config(home.path(), "hr-a").unwrap(), "db_query", &json!({"source":"test", "sql":"SELECT * FROM customers"})).await.is_err());
        let mut forbidden = args.clone(); forbidden["table"] = json!("private_table");
        assert!(read_database(home.path(), &prepare_config(home.path(), "hr-a").unwrap(), "db_select", &forbidden).await.is_err());
        let agent_path = home.path().join("agents/hr-a/agent.toml");
        let agent = std::fs::read_to_string(&agent_path).unwrap().replace("db_sources = [\"test\"]", "db_sources = []");
        std::fs::write(agent_path, agent).unwrap();
        assert!(read_database(home.path(), &prepare_config(home.path(), "hr-a").unwrap(), "db_select", &args).await.is_err());
    }

    #[test]
    fn redaction_leak_reader_refuses_files_outside_declared_roots() {
        let (home, _data, _) = super::super::test_fixture();
        let outside = tempfile::NamedTempFile::new().unwrap();
        assert!(read_table(home.path(), &prepare_config(home.path(), "hr-a").unwrap().config, &json!({"path":outside.path()}), false).is_err());
        assert!(read_table(home.path(), &prepare_config(home.path(), "hr-a").unwrap().config, &json!({"path":"relative.csv"}), false).is_err());
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn redaction_leak_reader_refuses_swaps_before_open_and_after_validation() {
        for symlink in [false, true] {
            let (home, data, _) = super::super::test_fixture();
            let trial = prepare_config(home.path(), "hr-a").unwrap();
            let path = data.path().join("customers.csv");
            let original = data.path().join("original.csv");
            assert!(open_data_file_with(home.path(), &trial.config, &path, true, LIMIT, || {
                std::fs::rename(&path, &original).unwrap();
                if symlink {
                    std::os::unix::fs::symlink(home.path().join("redaction/vault.db"), &path).unwrap();
                } else {
                    std::fs::write(&path, "replacement").unwrap();
                }
            }).is_err());
            std::fs::remove_file(&path).unwrap();
            std::fs::rename(&original, &path).unwrap();
            let file = open_data_file(home.path(), &trial.config, &path, true, LIMIT).unwrap();
            std::fs::rename(&path, &original).unwrap();
            std::os::unix::fs::symlink(home.path().join("redaction/vault.db"), &path).unwrap();
            assert!(file.verify().is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn redaction_leak_reader_refuses_sqlite_swap_and_roots_containing_home() {
        let (home, data, _) = super::super::test_fixture();
        let mut trial = prepare_config(home.path(), "hr-a").unwrap();
        let path = data.path().join("customers.db");
        assert!(open_data_file_with(home.path(), &trial.config, &path, false, LIMIT, || {
            std::fs::rename(&path, data.path().join("old.db")).unwrap();
            std::os::unix::fs::symlink(home.path().join("redaction/vault.db"), &path).unwrap();
        }).is_err());
        trial.config.get_mut("files").unwrap()["allowed_roots"] = toml::Value::Array(vec![
            toml::Value::String(home.path().canonicalize().unwrap().parent().unwrap().display().to_string())]);
        assert!(validate_roots(home.path(), &trial.config).is_err());
    }

    #[tokio::test]
    async fn redaction_leak_reader_refuses_sqlite_wal_and_sidecars() {
        let (home, data, _) = super::super::test_fixture();
        let trial = prepare_config(home.path(), "hr-a").unwrap();
        let args = json!({"source":"test", "table":"customers"});
        for suffix in ["-wal", "-shm", "-journal"] {
            let path = data.path().join(format!("customers.db{suffix}"));
            std::fs::write(&path, b"unverified-sidecar").unwrap();
            assert!(read_database(home.path(), &trial, "db_select", &args).await.is_err());
            std::fs::remove_file(path).unwrap();
        }
        let db = rusqlite::Connection::open(data.path().join("customers.db")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        drop(db);
        assert!(read_database(home.path(), &trial, "db_select", &args).await.is_err());
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn redaction_leak_reader_refuses_without_handle_path_verification() {
        let (home, data, _) = super::super::test_fixture();
        let trial = prepare_config(home.path(), "hr-a").unwrap();
        assert!(open_data_file(home.path(), &trial.config, &data.path().join("customers.db"), false, LIMIT).is_err());
    }

}
