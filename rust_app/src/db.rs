//! Small SQLite helpers shared by the account, migration and session modules.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use std::path::Path;

pub fn open_ro(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

pub fn open_rw(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open(path)
}

pub fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

pub fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

pub fn value_ref_to_json(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::String(format!("<{} bytes>", bytes.len())),
    }
}

/// Convert the current row of a prepared query into a JSON object.
pub fn row_to_json(row: &rusqlite::Row<'_>, columns: &[String]) -> rusqlite::Result<Value> {
    let mut map = Map::new();
    for (i, name) in columns.iter().enumerate() {
        let value = row.get_ref(i).map(value_ref_to_json).unwrap_or(Value::Null);
        map.insert(name.clone(), value);
    }
    Ok(Value::Object(map))
}

pub fn json_to_sql(value: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as SqlValue;
    match value {
        Value::Null => SqlValue::Null,
        Value::Bool(b) => SqlValue::Integer(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlValue::Integer(i)
            } else if let Some(u) = n.as_u64() {
                SqlValue::Integer(u.min(i64::MAX as u64) as i64)
            } else {
                SqlValue::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Text(other.to_string()),
    }
}

pub fn json_str(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

pub fn json_i64(value: &Value, key: &str) -> i64 {
    match value.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|v| v.min(i64::MAX as u64) as i64))
            .or_else(|| n.as_f64().map(|v| v as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => 0,
    }
}

pub fn json_f64(value: &Value, key: &str) -> f64 {
    match value.get(key) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        Some(Value::Bool(b)) => f64::from(i32::from(*b)),
        _ => 0.0,
    }
}

/// INSERT OR REPLACE a JSON object row into `table`, keeping only columns that
/// exist in the target database.
pub fn insert_json_row(
    conn: &Connection,
    table: &str,
    row: &Value,
    columns: &[String],
) -> rusqlite::Result<usize> {
    let Some(obj) = row.as_object() else {
        return Ok(0);
    };
    let cols: Vec<&String> = obj
        .keys()
        .filter(|k| columns.iter().any(|c| c == *k))
        .collect();
    if cols.is_empty() {
        return Ok(0);
    }
    let names = cols
        .iter()
        .map(|c| format!("\"{c}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (0..cols.len())
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("INSERT OR REPLACE INTO {table} ({names}) VALUES ({placeholders})");
    let values: Vec<rusqlite::types::Value> = cols
        .iter()
        .map(|c| json_to_sql(obj.get(*c).unwrap_or(&Value::Null)))
        .collect();
    let params: Vec<&dyn rusqlite::ToSql> = values.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    conn.execute(&sql, params.as_slice())
}

/// Query `SELECT * FROM table WHERE ...` returning rows as JSON objects.
pub fn query_json_rows(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let columns: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let rows = stmt.query_map(params, |row| row_to_json(row, &columns))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_accessors_handle_types() {
        let value = json!({
            "s": "text",
            "n": 42,
            "f": 1.5,
            "b": true,
            "strnum": " 12 "
        });
        assert_eq!(json_str(&value, "s"), "text");
        assert_eq!(json_str(&value, "n"), "42");
        assert_eq!(json_str(&value, "b"), "true");
        assert_eq!(json_str(&value, "missing"), "");
        assert_eq!(json_i64(&value, "n"), 42);
        assert_eq!(json_i64(&value, "f"), 1);
        assert_eq!(json_i64(&value, "strnum"), 12);
        assert_eq!(json_i64(&value, "b"), 1);
        assert_eq!(json_i64(&value, "missing"), 0);
        assert_eq!(json_f64(&value, "f"), 1.5);
        assert_eq!(json_f64(&value, "strnum"), 12.0);
        assert_eq!(json_f64(&value, "b"), 1.0);
        assert_eq!(json_f64(&value, "missing"), 0.0);
    }

    #[test]
    fn table_and_row_helpers_roundtrip() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id TEXT PRIMARY KEY, count INTEGER, ratio REAL, note TEXT);
             INSERT INTO items VALUES ('a', 2, 0.5, 'hello');",
        )
        .unwrap();
        assert!(table_exists(&conn, "items"));
        assert!(!table_exists(&conn, "missing"));
        assert_eq!(table_columns(&conn, "items"), vec!["id", "count", "ratio", "note"]);
        assert!(table_columns(&conn, "missing").is_empty());

        let rows = query_json_rows(&conn, "SELECT * FROM items WHERE id = ?1", &[&"a"]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["count"], json!(2));
        assert_eq!(rows[0]["ratio"], json!(0.5));
        assert_eq!(rows[0]["note"], json!("hello"));

        let cols = table_columns(&conn, "items");
        let inserted = insert_json_row(
            &conn,
            "items",
            &json!({"id": "b", "count": 3, "ratio": 0.25, "note": "ok", "ignored": "x"}),
            &cols,
        )
        .unwrap();
        assert_eq!(inserted, 1);
        // INSERT OR REPLACE updates an existing row.
        insert_json_row(
            &conn,
            "items",
            &json!({"id": "b", "count": 9, "ratio": 0.75, "note": null}),
            &cols,
        )
        .unwrap();
        let row = query_json_rows(&conn, "SELECT * FROM items WHERE id = ?1", &[&"b"]).unwrap();
        assert_eq!(row[0]["count"], json!(9));
        assert_eq!(row[0]["note"], Value::Null);
        // Non-object rows are ignored.
        assert_eq!(insert_json_row(&conn, "items", &json!([]), &cols).unwrap(), 0);

        let sql = json_to_sql(&json!({"a": 1}));
        assert!(matches!(sql, rusqlite::types::Value::Text(_)));
    }
}
