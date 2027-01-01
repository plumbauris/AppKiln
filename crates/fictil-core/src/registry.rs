use crate::error::FictilCoreError;
use crate::manifest::{AppKind, WidgetLayer, DEFAULT_WIDGET_HEIGHT, DEFAULT_WIDGET_OPACITY, DEFAULT_WIDGET_WIDTH};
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

    fn from_db_str(raw: &str) -> Result<Self, FictilCoreError> {
        match raw {
            "importing" => Ok(Self::Importing),
            "draft" => Ok(Self::Draft),
            "installed" => Ok(Self::Installed),
            "uninstalling" => Ok(Self::Uninstalling),
            other => Err(FictilCoreError::InvalidManifest(format!(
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

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WidgetRecord {
    pub app_id: String,
    pub enabled: bool,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub monitor_id: Option<String>,
    pub layer: WidgetLayer,
    pub locked: bool,
    pub opacity: f64,
}

impl WidgetRecord {
    pub fn from_spec(app_id: impl Into<String>, spec: &crate::manifest::WidgetSpec) -> Self {
        Self::default_for_app(
            app_id,
            spec.default_width,
            spec.default_height,
            spec.default_layer,
        )
    }

    pub fn default_for_app(app_id: impl Into<String>, width: u32, height: u32, layer: WidgetLayer) -> Self {
        Self {
            app_id: app_id.into(),
            enabled: false,
            x: None,
            y: None,
            width: if width == 0 { DEFAULT_WIDGET_WIDTH } else { width },
            height: if height == 0 { DEFAULT_WIDGET_HEIGHT } else { height },
            monitor_id: None,
            layer,
            locked: false,
            opacity: DEFAULT_WIDGET_OPACITY,
        }
    }
}

pub struct RegistryDb {
    conn: Connection,
}

impl RegistryDb {
    pub fn open(path: &Path) -> Result<Self, FictilCoreError> {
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
             );
             CREATE TABLE IF NOT EXISTS widgets (
                 app_id TEXT PRIMARY KEY REFERENCES apps(id) ON DELETE CASCADE,
                 enabled INTEGER NOT NULL DEFAULT 0,
                 x INTEGER,
                 y INTEGER,
                 width INTEGER NOT NULL DEFAULT 320,
                 height INTEGER NOT NULL DEFAULT 240,
                 monitor_id TEXT,
                 layer TEXT NOT NULL DEFAULT 'desktop',
                 locked INTEGER NOT NULL DEFAULT 0,
                 opacity REAL NOT NULL DEFAULT 0.92
             );",
        )?;
        Ok(Self { conn })
    }

    pub fn upsert_app(&self, record: &AppRecord) -> Result<(), FictilCoreError> {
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

    pub fn get_app(&self, id: &str) -> Result<Option<AppRecord>, FictilCoreError> {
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

    pub fn list_apps(&self) -> Result<Vec<AppRecord>, FictilCoreError> {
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

    pub fn delete_app(&self, id: &str) -> Result<(), FictilCoreError> {
        self.conn
            .execute("DELETE FROM apps WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_widget(&self, record: &WidgetRecord) -> Result<(), FictilCoreError> {
        let opacity = if record.opacity.is_finite() {
            record.opacity.clamp(0.3, 1.0)
        } else {
            DEFAULT_WIDGET_OPACITY
        };
        self.conn.execute(
            "INSERT INTO widgets (
                 app_id, enabled, x, y, width, height, monitor_id, layer, locked, opacity
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(app_id) DO UPDATE SET
                 enabled = excluded.enabled,
                 x = excluded.x,
                 y = excluded.y,
                 width = excluded.width,
                 height = excluded.height,
                 monitor_id = excluded.monitor_id,
                 layer = excluded.layer,
                 locked = excluded.locked,
                 opacity = excluded.opacity",
            params![
                record.app_id,
                i32::from(record.enabled),
                record.x,
                record.y,
                i64::from(record.width),
                i64::from(record.height),
                record.monitor_id,
                record.layer.as_str(),
                i32::from(record.locked),
                opacity,
            ],
        )?;
        Ok(())
    }

    pub fn get_widget(&self, app_id: &str) -> Result<Option<WidgetRecord>, FictilCoreError> {
        let record = self
            .conn
            .query_row(
                "SELECT app_id, enabled, x, y, width, height, monitor_id, layer, locked, opacity
                 FROM widgets WHERE app_id = ?1",
                params![app_id],
                row_to_widget_record,
            )
            .optional()?;
        Ok(record)
    }

    pub fn list_widgets(&self) -> Result<Vec<WidgetRecord>, FictilCoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT app_id, enabled, x, y, width, height, monitor_id, layer, locked, opacity
             FROM widgets ORDER BY app_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_widget_record)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_enabled_widgets(&self) -> Result<Vec<WidgetRecord>, FictilCoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT app_id, enabled, x, y, width, height, monitor_id, layer, locked, opacity
             FROM widgets WHERE enabled = 1 ORDER BY app_id ASC",
        )?;
        let rows = stmt.query_map([], row_to_widget_record)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_widget(&self, app_id: &str) -> Result<(), FictilCoreError> {
        self.conn
            .execute("DELETE FROM widgets WHERE app_id = ?1", params![app_id])?;
        Ok(())
    }
}

fn row_to_widget_record(row: &Row<'_>) -> rusqlite::Result<WidgetRecord> {
    let enabled_i: i64 = row.get(1)?;
    let width_i: i64 = row.get(4)?;
    let height_i: i64 = row.get(5)?;
    let layer_raw: String = row.get(7)?;
    let locked_i: i64 = row.get(8)?;
    let opacity: f64 = row.get(9)?;

    let layer = WidgetLayer::from_db_str(&layer_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, Type::Text, Box::new(e))
    })?;
    let width = u32::try_from(width_i).unwrap_or(DEFAULT_WIDGET_WIDTH);
    let height = u32::try_from(height_i).unwrap_or(DEFAULT_WIDGET_HEIGHT);

    Ok(WidgetRecord {
        app_id: row.get(0)?,
        enabled: enabled_i != 0,
        x: row.get(2)?,
        y: row.get(3)?,
        width,
        height,
        monitor_id: row.get(6)?,
        layer,
        locked: locked_i != 0,
        opacity: if opacity.is_finite() {
            opacity.clamp(0.3, 1.0)
        } else {
            DEFAULT_WIDGET_OPACITY
        },
    })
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

    #[test]
    fn widgets_table_supports_crud_and_cascades_on_app_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let db = RegistryDb::open(&tmp.path().join("registry.db")).unwrap();

        let app = AppRecord {
            id: "notes1".into(),
            name: "Notes Widget".into(),
            state: AppState::Installed,
            kind: AppKind::Web,
            sandbox_path: tmp.path().join("sandboxes/notes1"),
            shortcut_paths: vec![],
            installed_tag: Some("v1".into()),
            created_at: "2027-01-02T00:00:00Z".into(),
            updated_at: "2027-01-02T00:00:00Z".into(),
        };
        db.upsert_app(&app).unwrap();

        let mut widget = WidgetRecord::default_for_app("notes1", 340, 260, WidgetLayer::Desktop);
        widget.enabled = true;
        widget.x = Some(120);
        widget.y = Some(80);
        widget.monitor_id = Some("DISPLAY1".into());
        widget.opacity = 1.5; // should clamp to 1.0
        db.upsert_widget(&widget).unwrap();

        let fetched = db.get_widget("notes1").unwrap().expect("widget row");
        assert!(fetched.enabled);
        assert_eq!(fetched.x, Some(120));
        assert_eq!(fetched.y, Some(80));
        assert_eq!(fetched.width, 340);
        assert_eq!(fetched.height, 260);
        assert_eq!(fetched.layer, WidgetLayer::Desktop);
        assert_eq!(fetched.opacity, 1.0);
        assert_eq!(db.list_enabled_widgets().unwrap().len(), 1);

        // Update layer & lock state
        let mut updated = fetched;
        updated.layer = WidgetLayer::Top;
        updated.locked = true;
        updated.enabled = false;
        db.upsert_widget(&updated).unwrap();
        assert!(db.list_enabled_widgets().unwrap().is_empty());
        assert_eq!(db.list_widgets().unwrap().len(), 1);
        assert_eq!(db.get_widget("notes1").unwrap().unwrap().layer, WidgetLayer::Top);

        // Deleting app cascades to widgets row automatically.
        db.delete_app("notes1").unwrap();
        assert!(db.get_widget("notes1").unwrap().is_none());
    }
}
