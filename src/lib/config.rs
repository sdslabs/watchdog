use crate::{constants::CONFIG_PATH, errors::*};
use serde_derive::Deserialize;
use std::fs;
use std::path::PathBuf;
use toml_edit::{value, Document};
use watchdog_utils_II::config::KeyhouseConf;

#[derive(Deserialize, Clone)]
pub struct NotifiersConf {
    pub token: String,
    pub channel: String,
}

#[derive(Deserialize, Clone)]
pub struct LoggingConf {
    pub debug: String,
    pub offset: String,
    pub verbosity: String,
}

#[derive(Deserialize, Clone)]
pub struct Config {
    pub hostname: String,
    pub keyhouse: KeyhouseConf,
    pub notifiers: NotifiersConf,
    pub logging: LoggingConf,
    #[serde(default = "Config::default_cache_path")]
    pub cache_path: PathBuf,
    #[serde(default = "Config::default_create_user_dir")]
    pub create_user_dir: bool,
    #[serde(default = "Config::default_use_ebpf")]
    pub use_ebpf: bool,
}

impl Config {
    pub fn default_cache_path() -> PathBuf {
        PathBuf::from("/opt/watchdog/cache")
    }

    pub fn default_create_user_dir() -> bool {
        false
    }

    pub fn default_use_ebpf() -> bool {
        false
    }
}

pub fn read_config() -> Result<Config> {
    let toml_str = fs::read_to_string(CONFIG_PATH)?;
    let config: Config = toml::from_str(&toml_str)?;
    Ok(config)
}

pub fn set_config_value(key: &str, val: &str) -> Result<()> {
    let toml_str = fs::read_to_string(CONFIG_PATH)?;
    let mut doc = toml_str.parse::<Document>().chain_err(|| {
        "Invalid TOML file. Please reverify if /opt/watchdog/config.toml is a valid toml file."
    })?;
    match key {
        "hostname" => {
            doc["hostname"] = value(val);
        }
        "keyhouse.base_url" => {
            doc["keyhouse"]["base_url"] = value(val);
        }
        "keyhouse.token" => {
            doc["keyhouse"]["token"] = value(val);
        }
        "notifiers.token" => {
            doc["notifiers"]["token"] = value(val);
        }
        "notifiers.channel" => {
            doc["notifiers"]["channel"] = value(val);
        }
        "logging.debug" => {
            doc["logging"]["debug"] = value(val);
        }
        "logging.offset" => {
            doc["logging"]["offset"] = value(val);
        }
        "logging.verbosity" => {
            doc["logging"]["verbosity"] = value(val);
        }
        "cache_path" => {
            doc["cache_path"] = value(val);
        }
        "create_user_dir" => {
            doc["create_user_dir"] = value(val == "true");
        }
        "use_ebpf" => {
            doc["use_ebpf"] = value(val == "true");
        }
        _ => {
            return Err("Invalid Key passed".into());
        }
    }
    fs::write(CONFIG_PATH, doc.to_string())?;
    Ok(())
}

pub fn get_config_value(key: &str) -> Result<String> {
    let toml_str = fs::read_to_string(CONFIG_PATH)?;
    let doc = toml_str.parse::<Document>().chain_err(|| {
        "Invalid TOML file. Please reverify if /opt/watchdog/config.toml is a valid toml file."
    })?;
    if key == "create_user_dir" || key == "use_ebpf" {
        return match doc[key].as_bool() {
            Some(enabled) => Ok(enabled.to_string()),
            None => Err("config.toml file doesn't contain that key.".into()),
        };
    }

    let val = match key {
        "hostname" => doc["hostname"].as_str(),
        "keyhouse.base_url" => doc["keyhouse"]["base_url"].as_str(),
        "keyhouse.token" => doc["keyhouse"]["token"].as_str(),
        "notifiers.token" => doc["notifiers"]["token"].as_str(),
        "notifiers.channel" => doc["notifiers"]["channel"].as_str(),
        "logging.debug" => doc["logging"]["debug"].as_str(),
        "logging.offset" => doc["logging"]["offset"].as_str(),
        "logging.verbosity" => doc["logging"]["verbosity"].as_str(),
        "cache_path" => doc["cache_path"].as_str(),
        _ => {
            return Err("Invalid Key passed".into());
        }
    };
    match val {
        Some(s) => Ok(String::from(s)),
        None => Err("config.toml file doesn't contain that key.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    const BASE_TOML: &str = r#"
hostname = 'test-host'
[keyhouse]
base_url = 'https://example.com'
token = 'tok'
[notifiers]
token = 'bot_token'
channel = 'C0123456789'
[logging]
debug = 'true'
offset = '+0:00'
verbosity = 'v'
"#;

    #[test]
    fn use_ebpf_defaults_to_false_and_parses_true() {
        let default_cfg: Config = toml::from_str(BASE_TOML).expect("valid config");
        assert!(!default_cfg.use_ebpf);

        let enabled_toml = format!("use_ebpf = true\n{}", BASE_TOML);
        let enabled_cfg: Config = toml::from_str(&enabled_toml).expect("valid config");
        assert!(enabled_cfg.use_ebpf);
    }
}
