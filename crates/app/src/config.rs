use crate::session_secret;
use poe2_price_core::{app_data_dir, PriceThresholds, SearchConfig, TradeCurrency};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub league: String,
    pub hotkey: String,
    pub toggle_overlay_hotkey: String,
    pub capture_toggle_hotkey: String,
    pub standard_pct: f64,
    pub narrow_pct: f64,
    pub broad_pct: f64,
    pub vendor_threshold_ex: f64,
    pub narrow_threshold_ex: f64,
    pub listing_status: String,
    pub trade_currency: TradeCurrency,
    pub max_listings: usize,
    pub restore_clipboard: bool,
    pub hide_on_focus_loss: bool,
    pub auto_price_session: bool,
    pub auto_live_search: bool,
    pub smart_live_refine: bool,
    pub background_harvest: bool,
    pub overlay_width: f32,
    pub overlay_height: f32,
    pub history_width: f32,
    pub compare_width: f32,
    pub ui_scale: f32,
    pub show_history_panel: bool,
    #[serde(skip_serializing)]
    poesessid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    protected_poesessid: Option<Vec<u8>>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            league: "Conquerors of Wraeclast".to_string(),
            hotkey: "Alt+E".to_string(),
            toggle_overlay_hotkey: "Alt+O".to_string(),
            capture_toggle_hotkey: "Alt+K".to_string(),
            standard_pct: 85.0,
            narrow_pct: 90.0,
            broad_pct: 70.0,
            vendor_threshold_ex: 1.0,
            narrow_threshold_ex: 5.0,
            listing_status: "securable".to_string(),
            trade_currency: TradeCurrency::Any,
            max_listings: 20,
            restore_clipboard: true,
            hide_on_focus_loss: true,
            auto_price_session: true,
            auto_live_search: true,
            smart_live_refine: true,
            background_harvest: false,
            overlay_width: 780.0,
            overlay_height: 660.0,
            history_width: 220.0,
            compare_width: 480.0,
            ui_scale: 1.0,
            show_history_panel: true,
            poesessid: String::new(),
            protected_poesessid: None,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        app_data_dir().join("config.json")
    }

    pub fn load_or_create() -> (Self, Option<String>) {
        let path = Self::config_path();
        Self::load_from(&path, Self::can_store_session(&path))
    }

    fn load_from(path: &Path, can_store_session: bool) -> (Self, Option<String>) {
        let mut cfg = match fs::read(path) {
            Ok(raw) => match serde_json::from_slice::<Self>(&raw) {
                Ok(cfg) => cfg,
                Err(_) => {
                    let cfg = Self::default();
                    let warning = if cfg.save_to(path).is_ok() {
                        "Invalid settings were reset."
                    } else {
                        "Could not replace invalid settings."
                    };
                    return (cfg, Some(warning.to_string()));
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let cfg = Self::default();
                let warning = cfg.save_to(path).err();
                return (cfg, warning);
            }
            Err(_) => {
                return (
                    Self::default(),
                    Some("Could not read settings.".to_string()),
                )
            }
        };

        let legacy = std::mem::take(&mut cfg.poesessid);
        let mut warning = None;
        if !legacy.is_empty() {
            if cfg.protected_poesessid.is_none() {
                let legacy = legacy.trim();
                if can_store_session && valid_session(legacy) {
                    cfg.protected_poesessid = session_secret::protect(legacy).ok();
                }
                if cfg.protected_poesessid.is_none() {
                    warning = Some(
                        "The old account session could not be migrated. Sign in again.".to_string(),
                    );
                }
            }

            // The new config replaces the old file only after the protected data is written.
            if cfg.save_to(path).is_err() {
                cfg.protected_poesessid = None;
                return (cfg, Some("Could not remove the old plaintext session from settings. Check that the settings file is writable.".to_string()));
            }
        }

        if let Some(protected) = &cfg.protected_poesessid {
            let session = can_store_session
                .then(|| session_secret::unprotect(protected).ok())
                .flatten()
                .filter(|sid| valid_session(sid));
            match session {
                Some(sid) => cfg.poesessid = sid,
                None => {
                    warning =
                        Some("Could not open the saved account session. Sign in again.".to_string())
                }
            }
        }

        (cfg, warning)
    }

    fn can_store_session(path: &Path) -> bool {
        account_data_dir().is_some_and(|dir| path.parent() == Some(dir.as_path()))
    }

    pub fn session(&self) -> Option<&str> {
        (!self.poesessid.is_empty()).then_some(self.poesessid.as_str())
    }

    pub fn has_saved_session(&self) -> bool {
        self.protected_poesessid.is_some()
    }

    pub fn set_session(&mut self, sid: &str) -> Result<(), String> {
        let path = Self::config_path();
        self.set_session_at(&path, Self::can_store_session(&path), sid)
    }

    fn set_session_at(
        &mut self,
        path: &Path,
        can_store_session: bool,
        sid: &str,
    ) -> Result<(), String> {
        let sid = sid.trim();
        if !valid_session(sid) {
            return Err("Invalid account session.".to_string());
        }
        if !can_store_session {
            return Err("The Windows AppData folder is unavailable.".to_string());
        }
        let protected = session_secret::protect(sid)
            .map_err(|_| "Windows could not protect the account session.".to_string())?;
        let previous = self.protected_poesessid.replace(protected);
        if let Err(err) = self.save_to(path) {
            self.protected_poesessid = previous;
            return Err(err);
        }
        self.poesessid = sid.to_string();
        Ok(())
    }

    pub fn clear_session(&mut self) -> Result<(), String> {
        self.clear_session_at(&Self::config_path())
    }

    fn clear_session_at(&mut self, path: &Path) -> Result<(), String> {
        self.poesessid.clear();
        self.protected_poesessid = None;
        self.save_to(path)
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::config_path())
    }

    fn save_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self)
            .map_err(|_| "Could not encode settings.".to_string())?;
        write_atomic(path, &json).map_err(|err| format!("Could not save settings. {err}"))
    }

    pub fn search_config(&self) -> SearchConfig {
        SearchConfig {
            standard_pct: self.standard_pct,
            narrow_pct: self.narrow_pct,
            broad_pct: self.broad_pct,
            listing_status: self.listing_status.clone(),
            trade_currency: self.trade_currency,
            use_pseudo: true,
            force_base_preset: None,
            indexed: None,
        }
    }

    pub fn thresholds(&self) -> PriceThresholds {
        PriceThresholds {
            vendor_threshold_ex: self.vendor_threshold_ex,
            narrow_threshold_ex: self.narrow_threshold_ex,
        }
    }
}

pub fn account_data_dir() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("APPDATA")?);
    path.is_absolute().then(|| path.join("poe2-price-overlay"))
}

pub fn valid_session(sid: &str) -> bool {
    (16..=4096).contains(&sid.len())
        && sid.bytes().all(|byte| {
            matches!(
                byte,
                0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e
            )
        })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static FILE_ID: AtomicU64 = AtomicU64::new(0);

    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let (temp, mut file) = loop {
        let id = FILE_ID.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".config-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "0123456789abcdef-session-test";
    const REPLACEMENT: &str = "9876543210fedcba-session-test";

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir();
            loop {
                let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
                let path = dir.join(format!("poe2-config-test-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => panic!("Could not create test directory: {err}"),
                }
            }
        }

        fn config_path(&self) -> PathBuf {
            self.0.join("config.json")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn migrates_legacy_session_to_dpapi_and_preserves_settings() {
        let dir = TestDir::new();
        let path = dir.config_path();
        fs::write(
            &path,
            format!(r#"{{"poesessid":"{SESSION}","league":"Test League"}}"#),
        )
        .unwrap();

        let (cfg, warning) = AppConfig::load_from(&path, true);
        assert!(warning.is_none(), "{warning:?}");
        assert!(cfg.session() == Some(SESSION));
        assert_eq!(cfg.league, "Test League");

        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(SESSION));
        assert!(!saved.contains(r#""poesessid":"#));
        let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(saved["protected_poesessid"].is_array());

        let (cfg, warning) = AppConfig::load_from(&path, true);
        assert!(warning.is_none(), "{warning:?}");
        assert!(cfg.session() == Some(SESSION));
        assert_eq!(cfg.league, "Test League");
    }

    #[test]
    fn fallback_scrubs_legacy_and_never_stores_a_session() {
        let dir = TestDir::new();
        let path = dir.config_path();
        fs::write(
            &path,
            format!(r#"{{"poesessid":"{SESSION}","league":"Test League"}}"#),
        )
        .unwrap();

        let (mut cfg, warning) = AppConfig::load_from(&path, false);
        assert!(warning.is_some());
        assert!(cfg.session().is_none());
        assert_eq!(cfg.league, "Test League");
        assert!(cfg.set_session_at(&path, false, SESSION).is_err());
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(SESSION));
        assert!(!saved.contains("poesessid"));
    }

    #[test]
    fn corrupted_protected_session_does_not_fall_back_to_plaintext() {
        let dir = TestDir::new();
        let path = dir.config_path();
        fs::write(
            &path,
            format!(r#"{{"protected_poesessid":[1,2,3],"poesessid":"{SESSION}"}}"#),
        )
        .unwrap();

        let (cfg, warning) = AppConfig::load_from(&path, true);
        assert!(warning.is_some());
        assert!(cfg.session().is_none());
        assert!(!fs::read_to_string(&path).unwrap().contains(SESSION));
    }

    #[test]
    fn failed_replacement_preserves_active_session_and_sign_out_clears_storage() {
        let dir = TestDir::new();
        let path = dir.config_path();
        let mut cfg = AppConfig::default();
        cfg.set_session_at(&path, true, SESSION).unwrap();
        assert!(cfg.set_session_at(&dir.0, true, REPLACEMENT).is_err());
        assert!(cfg.session() == Some(SESSION));
        let (saved, _) = AppConfig::load_from(&path, true);
        assert!(saved.session() == Some(SESSION));

        cfg.clear_session_at(&path).unwrap();
        let (cfg, warning) = AppConfig::load_from(&path, true);
        assert!(warning.is_none(), "{warning:?}");
        assert!(cfg.session().is_none());
        assert!(!fs::read_to_string(&path).unwrap().contains("poesessid"));
    }
}
