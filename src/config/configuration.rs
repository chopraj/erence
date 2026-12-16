use serde::Deserialize;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

/// Read only the display settings from existing Lumen JSON files.
#[derive(Debug, Default, Deserialize)]
pub struct ViewerConfig {
    pub theme: Option<String>,
    pub wrap: Option<bool>,
}

impl ViewerConfig {
    pub fn load(path: Option<&Path>) -> io::Result<Self> {
        if let Some(path) = path {
            return Self::from_file(path);
        }

        let Some(home) = dirs::home_dir() else {
            return Ok(Self::default());
        };
        match Self::from_file(&home.join(".config/lumen/lumen.config.json")) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            result => result,
        }
    }

    fn from_file(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        serde_json::from_reader(BufReader::new(file)).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid configuration in {}: {err}", path.display()),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_display_settings_and_ignores_obsolete_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(
            &path,
            r#"{"theme":"nord","wrap":true,"provider":"unknown","model":42,"draft":false}"#,
        )
        .unwrap();

        let config = ViewerConfig::load(Some(&path)).unwrap();
        assert_eq!(config.theme.as_deref(), Some("nord"));
        assert_eq!(config.wrap, Some(true));
    }

    #[test]
    fn explicit_config_must_exist_and_have_valid_display_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        assert_eq!(
            ViewerConfig::load(Some(&path)).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::write(&path, r#"{"wrap":"yes"}"#).unwrap();
        assert_eq!(
            ViewerConfig::load(Some(&path)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
