use poe2_price_core::{app_data_dir, PriceThresholds, SearchConfig};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub league: String,
    pub hotkey: String,
    pub toggle_overlay_hotkey: String,
    pub capture_toggle_hotkey: String,
    pub hud_toggle_hotkey: String,
    pub hud_enabled: bool,
    pub inv_grid_left: i32,
    pub inv_grid_top: i32,
    pub inv_grid_width: i32,
    pub inv_grid_height: i32,
    pub standard_pct: f64,
    pub narrow_pct: f64,
    pub broad_pct: f64,
    pub vendor_threshold_ex: f64,
    pub narrow_threshold_ex: f64,
    pub listing_status: String,
    pub max_listings: usize,
    pub restore_clipboard: bool,
    pub hide_on_focus_loss: bool,
    pub auto_price_session: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            league: "Conquerors of Wraeclast".to_string(),
            hotkey: "Alt+L".to_string(),
            toggle_overlay_hotkey: "Alt+O".to_string(),
            capture_toggle_hotkey: "Alt+K".to_string(),
            hud_toggle_hotkey: "Alt+I".to_string(),
            hud_enabled: true,
            inv_grid_left: 0,
            inv_grid_top: 0,
            inv_grid_width: 0,
            inv_grid_height: 0,
            standard_pct: 85.0,
            narrow_pct: 90.0,
            broad_pct: 70.0,
            vendor_threshold_ex: 1.0,
            narrow_threshold_ex: 5.0,
            listing_status: "online".to_string(),
            max_listings: 30,
            restore_clipboard: true,
            hide_on_focus_loss: true,
            auto_price_session: true,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        app_data_dir().join("config.json")
    }

    pub fn load_or_create() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) {
                return cfg;
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, json).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn search_config(&self) -> SearchConfig {
        SearchConfig {
            standard_pct: self.standard_pct,
            narrow_pct: self.narrow_pct,
            broad_pct: self.broad_pct,
            listing_status: self.listing_status.clone(),
        }
    }

    pub fn thresholds(&self) -> PriceThresholds {
        PriceThresholds {
            vendor_threshold_ex: self.vendor_threshold_ex,
            narrow_threshold_ex: self.narrow_threshold_ex,
        }
    }
}
