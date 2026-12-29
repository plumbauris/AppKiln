use crate::error::KilnCoreError;
use crate::manifest::AppKind;
use rusqlite::{params, types::Type, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppState {
    Importing,
    Draft,
    Installed,
    Uninstalling,
}

impl AppState {
    fn as_db_str(self) -> &'static str {
        match self {
            Self::Importing => "importing",
            Self::Draft => "draft",
            Self::Installed => "installed",
            Self::Uninstalling => "uninstalling",
        }
    }

    fn from_db_str(raw: &str) -> Result<Self, KilnCoreError> {
        match raw {
            "importing" => Ok(Self::Importing),
            "draft" => Ok(Self::Draft),
            "installed" => Ok(Self::Installed),
            "uninstalling" => Ok(Self::Uninstalling),
            other => Err(KilnCoreError::InvalidManifest(format!(
                "unknown app state: {other}"
            ))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppRecord {
    pub id: String,
    pub name: String,
    pub state: AppState,
    pub kind: AppKind,
    pub sandbox_path: PathBuf,
    pub shortcut_paths: Vec<String>,
    pub installed_tag: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

pub struct RegistryDb {
    conn: Connection,
}

impl RegistryDb {
    pub fn open(path: &Path) -> Result<Self, KilnCoreError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS apps (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 state TEXT NOT NULL,
                 kind TEXT NOT NULL,
                 sandbox_path TEXT NOT NULL,
                 shortcut_paths_json TEXT NOT NULL,
                 installed_tag TEXT,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );",
        )?;
        Ok(Self { conn })
    }

    pub fn upsert_app(&self, record: &AppRecord) -> Result<(), KilnCoreError> {
        let shortcut_paths_json = serde_json::to_string(&record.shortcut_paths)?;
        let sandbox_path = record.sandbox_path.to_string_lossy();
        self.conn.execute(
            "INSERT INTO apps (
                 id, name, state, kind, sandbox_path, shortcut_paths_json,
                 installed_tag, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 state = excluded.state,
                 kind = excluded.kind,
                 sandbox_path = excluded.sandbox_path,
                 shortcut_paths_json = excluded.shortcut_paths_json,
                 installed_tag = excluded.installed_tag,
                 updated_at = excluded.updated_at",
            params![
                record.id,
                record.name,
                record.state.as_db_str(),
                record.kind.as_db_str(),
                sandbox_path.as_ref(),
                shortcut_paths_json,
                record.installed_tag,
                record.created_at,
                record.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_app(&self, id: &str) -> Result<Option<AppRecord>, KilnCoreError> {
        let record = self
            .conn
            .query_row(
                "SELECT id, name, state, kind, sandbox_path, shortcut_paths_json,
                        installed_tag, created_at, updated_at
                 FROM apps WHERE id = ?1",
                params![id],
                row_to_app_record,
            )
            .optional()?;
        Ok(record)
    }

    pub fn list_apps(&self) -> Result<Vec<AppRecord>, KilnCoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, state, kind, sandbox_path, shortcut_paths_json,
                    installed_tag, created_at, updated_at
             FROM apps ORDER BY updated_at DESC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_app_record)?;
        let mut apps = Vec::new();
        for row in rows {
            apps.push(row?);
        }
        Ok(apps)
    }

    pub fn delete_app(&self, id: &str) -> Result<(), KilnCoreError> {
        self.conn
            .execute("DELETE FROM apps WHERE id = ?1", params![id])?;
        Ok(())
    }
}

fn row_to_app_record(row: &Row<'_>) -> rusqlite::Result<AppRecord> {
    let state_raw: String = row.get(2)?;
    let kind_raw: String = row.get(3)?;
    let sandbox_raw: String = row.get(4)?;
    let shortcuts_raw: String = row.get(5)?;

    let state = AppState::from_db_str(&state_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, Type::Text, Box::new(e))
    })?;
    let kind = AppKind::from_db_str(&kind_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(e))
    })?;
    let shortcut_paths: Vec<String> = serde_json::from_str(&shortcuts_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, Type::Text, Box::new(e))
    })?;

    Ok(AppRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        state,
        kind,
        sandbox_path: PathBuf::from(sandbox_raw),
        shortcut_paths,
        installed_tag: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_configures_busy_timeout_foreign_keys_and_wal_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let db = RegistryDb::open(&tmp.path().join("registry.db")).unwrap();

        let busy_timeout: i64 = db
            .conn
            .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
            .unwrap();
        let foreign_keys: i64 = db
            .conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        let journal_mode: String = db
            .conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();

        assert_eq!(busy_timeout, 5000);
        assert_eq!(foreign_keys, 1);
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    }
}
