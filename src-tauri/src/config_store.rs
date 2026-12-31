//! Persistence adapter for the saved configuration.
//!
//! The configuration domain parses and validates values. This module owns the database
//! boundary so `config` does not depend on storage infrastructure.

use anyhow::{anyhow, Result};

use crate::config::{self, Config};

/// Load the saved configuration from the database, using defaults when no record exists.
pub fn load_saved(validate: bool) -> Result<Config> {
    let Some(text) = crate::db::config_text() else {
        if validate {
            return Err(anyhow!(
                "no configuration yet; finish the setup in the Nod window first"
            ));
        }
        return Ok(Config::default());
    };
    let cfg = config::parse(&text).map_err(|e| anyhow!("saved configuration: {e}"))?;
    if validate {
        cfg.validate()
    } else {
        Ok(cfg)
    }
}

/// Whether a configuration has been saved.
pub fn exists() -> bool {
    crate::db::config_text().is_some()
}

/// Save a validated or draft configuration to the database.
pub fn save(cfg: &Config) -> Result<()> {
    crate::db::save_config_text(&config::dumps(cfg))
}
