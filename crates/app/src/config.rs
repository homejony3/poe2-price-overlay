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
    pub auto_live_search: bool,
    pub smart_live_refine: bool,
    pub background_harvest: bool,
    pub overlay_width: f32,
    pub overlay_height: f32,
    pub history_width: f32,
    pub compare_width: f32,
    pub ui_scale: f32,
    pub show_history_panel: bool,
    pub poesessid: String,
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
